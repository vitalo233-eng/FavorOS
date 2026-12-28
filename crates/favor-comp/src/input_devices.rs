use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs, io,
    mem::MaybeUninit,
    os::unix::{
        ffi::OsStrExt,
        io::{AsFd, BorrowedFd, OwnedFd},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use smithay::reexports::{
    input::{
        self, AccelProfile, ClickMethod, DeviceCapability, Libinput, ScrollMethod, TapButtonMap,
    },
    rustix::fs::inotify,
};
use tracing::{debug, info, warn};
use favor_config::{
    AccelProfile as ConfigAccelProfile, ClickMethod as ConfigClickMethod, Pointer as PointerConfig,
};

/// Path to the systemd-udevd control socket used to detect an active udev daemon.
pub const UDEV_CONTROL_PATH: &str = "/run/udev/control";

/// Directory containing Linux evdev input device nodes (`/dev/input/event*`).
pub const INPUT_DEV_DIR: &str = "/dev/input";

/// Directory polling interval used when inotify is unavailable.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Delay before a single hotplug retry if libinput initially rejects a newly created node.
pub const HOTPLUG_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Returns true when a running udev daemon is available (`/run/udev/control` exists).
pub fn has_udev_daemon() -> bool {
    has_udev_daemon_at(Path::new(UDEV_CONTROL_PATH))
}

fn has_udev_daemon_at(control_path: &Path) -> bool {
    control_path.exists()
}

/// Returns true if `name` matches an evdev node name (`event<digits>`).
pub fn is_event_device_name(name: &OsStr) -> bool {
    let Some(s) = name.to_str() else {
        return false;
    };
    let Some(suffix) = s.strip_prefix("event") else {
        return false;
    };
    !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
}

/// Lists all `/dev/input/event*`-style device paths inside `dir`, sorted numerically.
pub fn scan_event_devices(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut devices: Vec<(u32, PathBuf)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                debug!(dir = %dir.display(), %err, "Skipping unreadable directory entry");
                continue;
            }
        };
        let name = entry.file_name();
        if is_event_device_name(&name) {
            let num = name
                .to_str()
                .and_then(|s| s.strip_prefix("event"))
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or(u32::MAX);
            devices.push((num, entry.path()));
        }
    }
    devices.sort_by_key(|(num, _)| *num);
    Ok(devices.into_iter().map(|(_, path)| path).collect())
}

/// Applies FavorOS mouse and touchpad settings from `favor.toml` to a libinput device.
pub fn configure_input_device(device: &mut input::Device, cfg: &PointerConfig) {
    if !device.has_capability(DeviceCapability::Pointer) {
        return;
    }

    let name = device.name().to_string();
    let has_tap = device.config_tap_finger_count() > 0;
    let is_touchpad = has_tap || device.has_capability(DeviceCapability::Gesture);

    let (speed, accel_profile, natural_scroll) = if is_touchpad {
        (
            cfg.touchpad_speed.clamp(-1.0, 1.0),
            to_libinput_accel(cfg.touchpad_accel_profile),
            cfg.touchpad_natural_scroll,
        )
    } else {
        (
            cfg.mouse_speed.clamp(-1.0, 1.0),
            to_libinput_accel(cfg.mouse_accel_profile),
            cfg.mouse_natural_scroll,
        )
    };

    if device.config_accel_is_available() {
        if let Err(err) = device.config_accel_set_speed(speed) {
            warn!(device = %name, speed, ?err, "Failed to set pointer acceleration speed");
        }
        if device.config_accel_profiles().contains(&accel_profile) {
            if let Err(err) = device.config_accel_set_profile(accel_profile) {
                warn!(device = %name, ?accel_profile, ?err, "Failed to set acceleration profile");
            }
        }
    }

    if device.config_left_handed_is_available() {
        if let Err(err) = device.config_left_handed_set(cfg.left_handed) {
            warn!(device = %name, ?err, "Failed to set left-handed mode");
        }
    }
    if !is_touchpad && device.config_middle_emulation_is_available() {
        if let Err(err) = device.config_middle_emulation_set_enabled(cfg.middle_click_emulation) {
            warn!(device = %name, ?err, "Failed to set middle-click emulation");
        }
    }

    if device.config_scroll_has_natural_scroll() {
        if let Err(err) = device.config_scroll_set_natural_scroll_enabled(natural_scroll) {
            warn!(device = %name, natural_scroll, ?err, "Failed to set natural scrolling");
        }
    }

    if is_touchpad {
        if has_tap {
            if let Err(err) = device.config_tap_set_enabled(cfg.tap_to_click) {
                warn!(device = %name, tap = cfg.tap_to_click, ?err, "Failed to configure tap-to-click");
            }
            if let Err(err) = device.config_tap_set_button_map(TapButtonMap::LeftRightMiddle) {
                debug!(device = %name, ?err, "Failed to configure touchpad tap button map (LRM)");
            }
        }

        let scroll_methods = device.config_scroll_methods();
        let target_scroll = if cfg.two_finger_scroll {
            scroll_methods
                .contains(&ScrollMethod::TwoFinger)
                .then_some(ScrollMethod::TwoFinger)
        } else if scroll_methods.contains(&ScrollMethod::Edge) {
            Some(ScrollMethod::Edge)
        } else if scroll_methods.contains(&ScrollMethod::NoScroll) {
            Some(ScrollMethod::NoScroll)
        } else {
            None
        };
        if let Some(method) = target_scroll {
            if let Err(err) = device.config_scroll_set_method(method) {
                warn!(device = %name, ?method, ?err, "Failed to configure touchpad scroll method");
            }
        }

        let click_method = match cfg.click_method {
            ConfigClickMethod::Clickfinger => ClickMethod::Clickfinger,
            ConfigClickMethod::ButtonAreas => ClickMethod::ButtonAreas,
        };
        if device.config_click_methods().contains(&click_method) {
            if let Err(err) = device.config_click_set_method(click_method) {
                warn!(device = %name, ?click_method, ?err, "Failed to configure touchpad click method");
            }
        }
    }

    if device.config_dwt_is_available() {
        if let Err(err) = device.config_dwt_set_enabled(cfg.disable_while_typing) {
            warn!(device = %name, dwt = cfg.disable_while_typing, ?err, "Failed to configure DWT");
        }
    }

    debug!(
        device = %name,
        is_touchpad,
        speed,
        ?accel_profile,
        natural_scroll,
        dwt = cfg.disable_while_typing,
        "Applied pointer configuration"
    );
}

fn to_libinput_accel(profile: ConfigAccelProfile) -> AccelProfile {
    match profile {
        ConfigAccelProfile::Adaptive => AccelProfile::Adaptive,
        ConfigAccelProfile::Flat => AccelProfile::Flat,
    }
}

/// Abstraction over libinput's path device operations for unit testing.
pub trait PathDeviceBackend {
    type Device: PartialEq;

    fn add_device(&mut self, path: &str) -> Option<Self::Device>;
    fn remove_device(&mut self, device: Self::Device);
    fn device_label(device: &Self::Device) -> String;
}

impl PathDeviceBackend for Libinput {
    type Device = input::Device;

    fn add_device(&mut self, path: &str) -> Option<Self::Device> {
        let mut device = self.path_add_device(path)?;
        configure_input_device(&mut device, &PointerConfig::default());
        Some(device)
    }

    fn remove_device(&mut self, device: Self::Device) {
        self.path_remove_device(device);
    }

    fn device_label(device: &Self::Device) -> String {
        device.name().to_string()
    }
}

/// Outcome of attempting to add a single device path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Added,
    AlreadyTracked,
    Rejected,
    SessionInactive,
}

/// Tracks `/dev/input/event*` devices registered with a libinput path context.
pub struct PathDeviceTracker<B: PathDeviceBackend = Libinput> {
    backend: B,
    dir: PathBuf,
    tracked: HashMap<PathBuf, B::Device>,
    rejected: HashSet<PathBuf>,
    session_active: bool,
}

impl<B: PathDeviceBackend> PathDeviceTracker<B> {
    pub fn new(backend: B, dir: PathBuf) -> Self {
        Self {
            backend,
            dir,
            tracked: HashMap::new(),
            rejected: HashSet::new(),
            session_active: true,
        }
    }

    pub fn set_session_active(&mut self, active: bool) {
        self.session_active = active;
    }

    /// Attempts to register `path` with libinput.
    ///
    /// Devices rejected by libinput are recorded and skipped without error.
    pub fn add_path(&mut self, path: &Path, retry_rejected: bool) -> AddOutcome {
        if !self.session_active {
            return AddOutcome::SessionInactive;
        }
        if self.tracked.contains_key(path) {
            return AddOutcome::AlreadyTracked;
        }
        if !retry_rejected && self.rejected.contains(path) {
            return AddOutcome::Rejected;
        }

        let Some(path_str) = path.to_str() else {
            debug!(path = %path.display(), "Skipping non-UTF-8 input device path");
            self.rejected.insert(path.to_path_buf());
            return AddOutcome::Rejected;
        };

        // The keyboard Android programs type with repeats what we sent them; with a udev daemon
        // `71-favoros-android.rules` keeps it away.
        let name = path.file_name().map(|n| Path::new("/sys/class/input").join(n).join("device/name"));
        if name.and_then(|n| fs::read_to_string(n).ok()).is_some_and(|n| n.trim() == "FavorOS Keyboard") {
            self.rejected.insert(path.to_path_buf());
            return AddOutcome::Rejected;
        }

        match self.backend.add_device(path_str) {
            Some(device) => {
                let label = B::device_label(&device);
                info!(path = %path.display(), device = %label, "Added input device via libinput path backend");
                self.rejected.remove(path);
                self.tracked.insert(path.to_path_buf(), device);
                AddOutcome::Added
            }
            None => {
                debug!(path = %path.display(), "Skipping input device rejected by libinput");
                self.rejected.insert(path.to_path_buf());
                AddOutcome::Rejected
            }
        }
    }

    /// Removes `path` from libinput if currently tracked.
    pub fn remove_path(&mut self, path: &Path) -> bool {
        self.rejected.remove(path);
        if let Some(device) = self.tracked.remove(path) {
            let label = B::device_label(&device);
            info!(path = %path.display(), device = %label, "Removed input device from libinput path backend");
            self.backend.remove_device(device);
            true
        } else {
            false
        }
    }

    /// Drops a device from tracking when libinput itself already emitted `DeviceRemoved`.
    pub fn on_device_removed(&mut self, device: &B::Device) {
        self.tracked.retain(|_, tracked_dev| tracked_dev != device);
    }

    /// Reconciles tracked devices with the current contents of the input directory.
    pub fn sync_directory(&mut self, retry_rejected: bool) {
        if !self.session_active {
            return;
        }

        let present_list = match scan_event_devices(&self.dir) {
            Ok(list) => list,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                warn!(dir = %self.dir.display(), %err, "Failed to scan input device directory");
                return;
            }
        };

        let present_set: HashSet<PathBuf> = present_list.iter().cloned().collect();

        // Remove devices whose node disappeared from the directory.
        let removed_paths: Vec<PathBuf> = self
            .tracked
            .keys()
            .filter(|path| !present_set.contains(*path))
            .cloned()
            .collect();
        for path in removed_paths {
            self.remove_path(&path);
        }

        // Forget previously rejected paths once their node disappears (or when retrying).
        if retry_rejected {
            self.rejected.clear();
        } else {
            self.rejected.retain(|path| present_set.contains(path));
        }

        // Add newly present devices.
        for path in present_list {
            self.add_path(&path, retry_rejected);
        }
    }
}

/// Filesystem change notification emitted by [`InotifyInputWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Created(PathBuf),
    AttributeChanged(PathBuf),
    Removed(PathBuf),
    Rescan,
}

/// Non-blocking inotify watcher for `/dev/input/event*` hotplug events.
pub struct InotifyInputWatcher {
    fd: OwnedFd,
    dir: PathBuf,
}

impl InotifyInputWatcher {
    pub fn new(dir: PathBuf) -> io::Result<Self> {
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)
            .map_err(io::Error::from)?;
        let flags = inotify::WatchFlags::CREATE
            | inotify::WatchFlags::DELETE
            | inotify::WatchFlags::MOVED_TO
            | inotify::WatchFlags::MOVED_FROM
            | inotify::WatchFlags::ATTRIB;
        inotify::add_watch(&fd, &dir, flags).map_err(io::Error::from)?;
        Ok(Self { fd, dir })
    }

    pub fn read_events(&self) -> io::Result<Vec<WatchEvent>> {
        let mut events = Vec::new();
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut reader = inotify::Reader::new(&self.fd, &mut buf);

        loop {
            match reader.next() {
                Ok(entry) => {
                    let flags = entry.events();

                    if flags.intersects(
                        inotify::ReadFlags::QUEUE_OVERFLOW
                            | inotify::ReadFlags::DELETE_SELF
                            | inotify::ReadFlags::MOVE_SELF
                            | inotify::ReadFlags::IGNORED,
                    ) {
                        events.push(WatchEvent::Rescan);
                        continue;
                    }

                    let Some(c_name) = entry.file_name() else {
                        continue;
                    };
                    let name = OsStr::from_bytes(c_name.to_bytes());
                    if !is_event_device_name(name) {
                        continue;
                    }
                    let path = self.dir.join(name);

                    if flags
                        .intersects(inotify::ReadFlags::DELETE | inotify::ReadFlags::MOVED_FROM)
                    {
                        events.push(WatchEvent::Removed(path.clone()));
                    }
                    if flags.intersects(inotify::ReadFlags::CREATE | inotify::ReadFlags::MOVED_TO) {
                        events.push(WatchEvent::Created(path));
                    } else if flags.contains(inotify::ReadFlags::ATTRIB) {
                        events.push(WatchEvent::AttributeChanged(path));
                    }
                }
                Err(err) => {
                    let io_err = io::Error::from(err);
                    if io_err.kind() == io::ErrorKind::WouldBlock {
                        return Ok(events);
                    }
                    if io_err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(io_err);
                }
            }
        }
    }
}

impl AsFd for InotifyInputWatcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "favor-comp-input-test-{prefix}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[derive(Default)]
    struct MockBackend {
        reject_paths: HashSet<String>,
        added: Vec<String>,
        removed: Vec<String>,
        next_id: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct MockDevice {
        id: u32,
        path: String,
    }

    impl PathDeviceBackend for MockBackend {
        type Device = MockDevice;

        fn add_device(&mut self, path: &str) -> Option<Self::Device> {
            if self.reject_paths.contains(path) {
                return None;
            }
            self.next_id += 1;
            self.added.push(path.to_string());
            Some(MockDevice {
                id: self.next_id,
                path: path.to_string(),
            })
        }

        fn remove_device(&mut self, device: Self::Device) {
            self.removed.push(device.path);
        }

        fn device_label(device: &Self::Device) -> String {
            format!("mock-{}", device.id)
        }
    }

    #[test]
    fn event_device_name_filter() {
        assert!(is_event_device_name(OsStr::new("event0")));
        assert!(is_event_device_name(OsStr::new("event1")));
        assert!(is_event_device_name(OsStr::new("event42")));

        assert!(!is_event_device_name(OsStr::new("event")));
        assert!(!is_event_device_name(OsStr::new("event0a")));
        assert!(!is_event_device_name(OsStr::new("event-1")));
        assert!(!is_event_device_name(OsStr::new("mice")));
        assert!(!is_event_device_name(OsStr::new("mouse0")));
        assert!(!is_event_device_name(OsStr::new("js0")));
        assert!(!is_event_device_name(OsStr::new("by-id")));
        assert!(!is_event_device_name(OsStr::new("")));
    }

    #[test]
    fn udev_daemon_detection_checks_control_socket_path() {
        let dir = TempDir::new("udev-detect");
        let missing = dir.path.join("control");
        assert!(!has_udev_daemon_at(&missing));

        fs::write(&missing, b"").expect("create control marker");
        assert!(has_udev_daemon_at(&missing));
    }

    #[test]
    fn scan_event_devices_filters_and_sorts_numerically() {
        let dir = TempDir::new("scan");
        for name in ["event10", "event2", "event0", "mice", "mouse0", "eventX"] {
            fs::write(dir.path.join(name), b"").expect("create mock dev entry");
        }

        let found = scan_event_devices(&dir.path).expect("scan directory");
        let names: Vec<&str> = found
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
            .collect();
        assert_eq!(names, vec!["event0", "event2", "event10"]);
    }

    #[test]
    fn tracker_sync_adds_skips_rejected_and_removes_unplugged() {
        let dir = TempDir::new("tracker");
        let ev0 = dir.path.join("event0");
        let ev1 = dir.path.join("event1");
        let ev2 = dir.path.join("event2");
        fs::write(&ev0, b"").expect("create event0");
        fs::write(&ev1, b"").expect("create event1");

        let mut backend = MockBackend::default();
        backend
            .reject_paths
            .insert(ev0.to_string_lossy().into_owned());

        let mut tracker = PathDeviceTracker::new(backend, dir.path.clone());
        tracker.sync_directory(false);

        assert_eq!(tracker.backend.added, vec![ev1.to_string_lossy().into_owned()]);
        assert!(tracker.backend.removed.is_empty());

        // Repeated poll does not re-add tracked devices or retry rejected ones.
        tracker.sync_directory(false);
        assert_eq!(tracker.backend.added.len(), 1);

        // Hotplug event2 and unplug event1.
        fs::write(&ev2, b"").expect("create event2");
        fs::remove_file(&ev1).expect("remove event1");
        tracker.sync_directory(false);

        assert_eq!(
            tracker.backend.added,
            vec![
                ev1.to_string_lossy().into_owned(),
                ev2.to_string_lossy().into_owned(),
            ]
        );
        assert_eq!(
            tracker.backend.removed,
            vec![ev1.to_string_lossy().into_owned()]
        );

        // If a previously rejected path disappears and is recreated, it is tried again.
        fs::remove_file(&ev0).expect("remove rejected event0");
        tracker.sync_directory(false);
        tracker
            .backend
            .reject_paths
            .remove(&ev0.to_string_lossy().into_owned());
        fs::write(&ev0, b"").expect("recreate event0");
        tracker.sync_directory(false);
        assert_eq!(tracker.backend.added.len(), 3);
        assert_eq!(tracker.backend.added[2], ev0.to_string_lossy().into_owned());
    }

    #[test]
    fn tracker_respects_session_pause_and_resyncs_on_resume() {
        let dir = TempDir::new("session");
        let ev0 = dir.path.join("event0");
        let ev1 = dir.path.join("event1");
        fs::write(&ev0, b"").expect("create event0");

        let mut tracker = PathDeviceTracker::new(MockBackend::default(), dir.path.clone());
        tracker.sync_directory(false);
        assert_eq!(tracker.backend.added.len(), 1);

        tracker.set_session_active(false);
        fs::write(&ev1, b"").expect("create event1 while paused");
        assert_eq!(tracker.add_path(&ev1, true), AddOutcome::SessionInactive);
        assert_eq!(tracker.backend.added.len(), 1);

        tracker.set_session_active(true);
        tracker.sync_directory(true);
        assert_eq!(tracker.backend.added.len(), 2);
        assert_eq!(tracker.backend.added[1], ev1.to_string_lossy().into_owned());
    }

    #[test]
    fn inotify_watcher_detects_event_create_and_delete() {
        let dir = TempDir::new("inotify");
        let watcher = InotifyInputWatcher::new(dir.path.clone()).expect("init inotify watcher");

        let ev3 = dir.path.join("event3");
        let mice = dir.path.join("mice");
        fs::write(&mice, b"").expect("create mice");
        fs::write(&ev3, b"").expect("create event3");
        fs::remove_file(&ev3).expect("remove event3");

        let events = watcher.read_events().expect("read inotify events");
        assert!(events.contains(&WatchEvent::Created(ev3.clone())));
        assert!(events.contains(&WatchEvent::Removed(ev3)));
        assert!(!events.iter().any(|ev| match ev {
            WatchEvent::Created(p) | WatchEvent::AttributeChanged(p) | WatchEvent::Removed(p) => {
                p == &mice
            }
            WatchEvent::Rescan => false,
        }));
    }

    #[test]
    fn inotify_watcher_drains_multiple_buffers() {
        let dir = TempDir::new("inotify-burst");
        let watcher = InotifyInputWatcher::new(dir.path.clone()).expect("init inotify watcher");

        let count = 160usize;
        for i in 0..count {
            let p = dir.path.join(format!("event{i}"));
            fs::write(&p, b"").expect("create burst event file");
            fs::remove_file(&p).expect("remove burst event file");
        }

        let events = watcher.read_events().expect("read burst inotify events");
        let created = events
            .iter()
            .filter(|ev| matches!(ev, WatchEvent::Created(_)))
            .count();
        let removed = events
            .iter()
            .filter(|ev| matches!(ev, WatchEvent::Removed(_)))
            .count();
        assert_eq!(created, count);
        assert_eq!(removed, count);
    }

    #[test]
    fn on_device_removed_ignores_stale_device_at_reused_path() {
        let dir = TempDir::new("reused-path");
        let ev0 = dir.path.join("event0");
        fs::write(&ev0, b"").expect("create event0");

        let mut tracker = PathDeviceTracker::new(MockBackend::default(), dir.path.clone());
        assert_eq!(tracker.add_path(&ev0, true), AddOutcome::Added);
        let first_device = tracker
            .tracked
            .get(&ev0)
            .cloned()
            .expect("first device tracked");

        assert!(tracker.remove_path(&ev0));
        assert_eq!(tracker.add_path(&ev0, true), AddOutcome::Added);
        let second_device = tracker
            .tracked
            .get(&ev0)
            .cloned()
            .expect("second device tracked");
        assert_ne!(first_device, second_device);

        // Stale DeviceRemoved for the first device must not untrack the replacement.
        tracker.on_device_removed(&first_device);
        assert_eq!(tracker.tracked.get(&ev0), Some(&second_device));

        // DeviceRemoved for the active device untracks it.
        tracker.on_device_removed(&second_device);
        assert!(!tracker.tracked.contains_key(&ev0));
    }
}
