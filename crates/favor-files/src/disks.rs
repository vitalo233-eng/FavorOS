//! Block device & removable disk management:
//! - Lists mounted and unmounted disks/partitions via `lsblk --json -b` (with `/proc/mounts` fallback)
//! - Mounts unmounted partitions into `/run/media/<name>` on click
//! - Safe USB ejection (`sync` + `umount` + `udisksctl power-off` when available) + desktop notification
//! - Background hotplug monitor using Linux `inotify` on `/dev/disk/by-id` and `/run/media`.

use crate::fsops;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use favor_sysroot::WinSysroot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskItem {
    pub id: String,
    pub label: String,
    /// Block device path (e.g. `/dev/sdb1`) if known.
    pub device: Option<PathBuf>,
    /// Parent whole-disk device path (e.g. `/dev/sdb`) for power-off.
    pub parent_device: Option<PathBuf>,
    /// Mount point if currently mounted.
    pub mount_point: Option<PathBuf>,
    pub fs_type: String,
    pub total: u64,
    pub free: u64,
    pub removable: bool,
    pub is_system: bool,
}

impl DiskItem {
    pub fn is_mounted(&self) -> bool {
        self.mount_point.is_some()
    }

    pub fn usage(&self) -> f32 {
        if self.is_mounted() && self.total > 0 {
            1.0 - (self.free as f32 / self.total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Discovers C: plus external/removable/extra disks & partitions via `lsblk --json`.
pub fn list_disks(sys: &WinSysroot) -> Vec<DiskItem> {
    let mut out = Vec::new();
    let c_path = sys.drive_c();
    let (c_total, c_free) = fsops::space(&c_path).unwrap_or((0, 0));
    out.push(DiskItem {
        id: "drive-c".into(),
        label: "C:".into(),
        device: None,
        parent_device: None,
        mount_point: Some(c_path),
        fs_type: detect_fs_type_for_path(&sys.drive_c()).unwrap_or_else(|| "ext4".into()),
        total: c_total,
        free: c_free,
        removable: false,
        is_system: true,
    });

    if let Ok(output) = Command::new("lsblk")
        .args([
            "--json",
            "-b",
            "-o",
            "NAME,PATH,LABEL,FSTYPE,PARTLABEL,PARTTYPE,SIZE,MOUNTPOINT,RM,HOTPLUG,TRAN,TYPE,PKNAME",
        ])
        .stderr(Stdio::null())
        .output()
    {
        if output.status.success() {
            let json = String::from_utf8_lossy(&output.stdout);
            let parsed = parse_lsblk_json(&json);
            for mut d in parsed {
                if let Some(ref mp) = d.mount_point {
                    if let Some((tot, fr)) = fsops::space(mp) {
                        d.total = tot;
                        d.free = fr;
                    }
                }
                out.push(d);
            }
            return out;
        }
    }

    // Fallback: `/proc/mounts`
    for (path, label) in fsops::extra_mounts(&fs::read_to_string("/proc/mounts").unwrap_or_default())
    {
        let (total, free) = fsops::space(&path).unwrap_or((0, 0));
        out.push(DiskItem {
            id: path.to_string_lossy().into_owned(),
            label,
            device: None,
            parent_device: None,
            mount_point: Some(path),
            fs_type: String::new(),
            total,
            free,
            removable: true,
            is_system: false,
        });
    }
    out
}

/// Finds the filesystem type for a path by inspecting `/proc/mounts` (longest prefix match).
pub fn detect_fs_type_for_path(path: &Path) -> Option<String> {
    let mounts = fs::read_to_string("/proc/mounts").ok()?;
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut best: Option<(usize, String)> = None;
    for line in mounts.lines() {
        let mut it = line.split_whitespace();
        let (_dev, mp, fstype) = (it.next()?, it.next()?, it.next()?);
        let mp_unesc = mp.replace("\\040", " ");
        let mp_path = Path::new(&mp_unesc);
        if canon.starts_with(mp_path) {
            let len = mp_unesc.len();
            if best.as_ref().is_none_or(|(bl, _)| len > *bl) {
                best = Some((len, fstype.to_string()));
            }
        }
    }
    best.map(|(_, fs)| fs)
}

/// Mounts an unmounted block partition into `/run/media/<sanitized_label>`.
pub fn mount_partition(disk: &DiskItem) -> Result<PathBuf, String> {
    if let Some(ref mp) = disk.mount_point {
        return Ok(mp.clone());
    }
    let dev = disk
        .device
        .as_ref()
        .ok_or_else(|| "No block device path".to_string())?;

    // Try `udisksctl mount -b <dev>` first (works without root on desktop sessions).
    if let Ok(out) = Command::new("udisksctl")
        .args(["mount", "-b"])
        .arg(dev)
        .output()
    {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(idx) = stdout.find(" at ") {
                let mp = stdout[idx + 4..].trim().trim_end_matches('.');
                if !mp.is_empty() {
                    return Ok(PathBuf::from(mp));
                }
            }
        }
    }

    // The names lsblk gives when there is no label are those of the device.
    favor_fileops::drives::mount(dev, &disk.label, false, None).map_err(|e| e.to_string())
}

/// Disk images opened like a drive (double click, «Mount image»).
pub fn is_disk_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
}

/// Where the image is mounted now, from `/proc/self/mountinfo` and the loop devices' backing files.
fn image_mount_point(image: &Path) -> Option<PathBuf> {
    let image = fs::canonicalize(image).ok()?;
    let mounts = fs::read_to_string("/proc/self/mountinfo").ok()?;
    for line in mounts.lines() {
        let f: Vec<&str> = line.split(' ').collect();
        let Some(sep) = f.iter().position(|x| *x == "-") else { continue };
        let (Some(mp), Some(src)) = (f.get(4), f.get(sep + 2)) else { continue };
        let Some(loopname) = src.strip_prefix("/dev/") .filter(|n| n.starts_with("loop")) else { continue };
        let backing = fs::read_to_string(format!("/sys/block/{loopname}/loop/backing_file")).unwrap_or_default();
        if Path::new(backing.trim()) == image {
            return Some(PathBuf::from(mp.replace("\\040", " ")));
        }
    }
    None
}

/// Mounts a disk image read-only into `/run/media/<name>` (or returns where it already is).
pub fn mount_image(image: &Path) -> Result<PathBuf, String> {
    if let Some(mp) = image_mount_point(image) {
        return Ok(mp);
    }
    let stem: String = image
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ') { c } else { '_' })
        .collect();
    let stem = if stem.trim().trim_matches('.').is_empty() { "image".to_string() } else { stem.trim().to_string() };
    let mut target = PathBuf::from("/run/media").join(&stem);
    let mut n = 2;
    while target.exists() && fs::read_dir(&target).map_or(true, |mut d| d.next().is_some()) {
        target = PathBuf::from("/run/media").join(format!("{stem} ({n})"));
        n += 1;
    }
    fs::create_dir_all(&target).map_err(|e| format!("mkdir {}: {e}", target.display()))?;
    let out = Command::new("mount")
        .args(["-o", "loop,ro,nosuid,nodev"])
        .arg(image)
        .arg(&target)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(target)
    } else {
        let _ = fs::remove_dir(&target);
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if msg.is_empty() { "mount failed".into() } else { msg })
    }
}

/// Safely ejects a removable USB disk: `sync` + `umount` + `udisksctl power-off` (when available).
pub fn safe_eject_disk(
    mount_point: &Path,
    parent_device: Option<&Path>,
    notify_title: &str,
    notify_body: &str,
) -> Result<(), String> {
    fsops::eject_drive(mount_point)?;
    if let Some(parent_dev) = parent_device {
        let _ = Command::new("udisksctl")
            .args(["power-off", "-b"])
            .arg(parent_dev)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    send_desktop_notification(notify_title, notify_body);
    Ok(())
}

/// Sends a desktop notification (via `notify-send` if available; non-fatal if absent).
pub fn send_desktop_notification(summary: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args(["-a", "FavorOS Files", "-i", "drive-removable-media", summary, body])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

// ---------- Minimal pure-Rust JSON parser for `lsblk --json` ----------

#[derive(Debug, Clone)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            JsonVal::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            JsonVal::Num(n) => Some(*n),
            JsonVal::Str(s) => s.parse().ok(),
            _ => None,
        }
    }
    fn as_bool(&self) -> bool {
        match self {
            JsonVal::Bool(b) => *b,
            JsonVal::Num(n) => *n != 0,
            JsonVal::Str(s) => s == "1" || s.eq_ignore_ascii_case("true"),
            _ => false,
        }
    }
    fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_val(&mut self) -> Option<JsonVal> {
        match self.peek()? {
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b'"' => self.parse_str().map(JsonVal::Str),
            b't' if self.bytes[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Some(JsonVal::Bool(true))
            }
            b'f' if self.bytes[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Some(JsonVal::Bool(false))
            }
            b'n' if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Some(JsonVal::Null)
            }
            b'0'..=b'9' | b'-' => self.parse_num(),
            _ => None,
        }
    }

    fn parse_str(&mut self) -> Option<String> {
        self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Some(out);
            }
            if b == b'\\' && self.pos < self.bytes.len() {
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' if self.pos + 4 <= self.bytes.len() => {
                        if let Ok(hex) = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]) {
                            if let Ok(cp) = u32::from_str_radix(hex, 16) {
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                }
                            }
                        }
                        self.pos += 4;
                    }
                    other => out.push(other as char),
                }
            } else {
                // Decode UTF-8 safely from remaining slice
                let start = self.pos - 1;
                let s = std::str::from_utf8(&self.bytes[start..]).ok()?;
                let ch = s.chars().next()?;
                out.push(ch);
                self.pos = start + ch.len_utf8();
            }
        }
        None
    }

    fn parse_num(&mut self) -> Option<JsonVal> {
        self.skip_ws();
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_digit()
                || matches!(self.bytes[self.pos], b'.' | b'e' | b'E' | b'+' | b'-'))
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        Some(JsonVal::Num(s.parse::<u64>().unwrap_or(0)))
    }

    fn parse_arr(&mut self) -> Option<JsonVal> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return None,
            }
        }
        Some(JsonVal::Arr(items))
    }

    fn parse_obj(&mut self) -> Option<JsonVal> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(JsonVal::Obj(entries));
        }
        loop {
            let key = self.parse_str()?;
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let val = self.parse_val()?;
            entries.push((key, val));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return None,
            }
        }
        Some(JsonVal::Obj(entries))
    }
}

/// Parses `lsblk --json -b` output into user-relevant mounted & unmounted partitions/USB drives.
pub fn parse_lsblk_json(json: &str) -> Vec<DiskItem> {
    let Some(root) = JsonParser::new(json).parse_val() else {
        return Vec::new();
    };
    let Some(devices) = root.get("blockdevices").and_then(JsonVal::as_arr) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dev in devices {
        collect_lsblk_node(dev, None, false, &mut out);
    }
    // A RAID array (md) is listed under each of its member disks: show it once.
    let mut seen = std::collections::HashSet::new();
    out.retain(|d: &DiskItem| d.device.as_ref().is_none_or(|p| seen.insert(p.clone())));
    out
}

fn collect_lsblk_node(
    node: &JsonVal,
    parent_dev: Option<&Path>,
    parent_removable: bool,
    out: &mut Vec<DiskItem>,
) {
    let name = node.get("name").and_then(JsonVal::as_str).unwrap_or("");
    let path_str = node
        .get("path")
        .and_then(JsonVal::as_str)
        .map(String::from)
        .unwrap_or_else(|| format!("/dev/{name}"));
    let dev_path = PathBuf::from(&path_str);
    let dev_type = node.get("type").and_then(JsonVal::as_str).unwrap_or("");
    let tran = node.get("tran").and_then(JsonVal::as_str).unwrap_or("");
    let rm = node.get("rm").is_some_and(JsonVal::as_bool)
        || node.get("hotplug").is_some_and(JsonVal::as_bool)
        || tran.eq_ignore_ascii_case("usb")
        || parent_removable
        // A mounted disk image: ejected like a stick.
        || dev_type == "loop";
    let fstype = node
        .get("fstype")
        .and_then(JsonVal::as_str)
        .unwrap_or("")
        .to_string();
    let label = node
        .get("label")
        .and_then(JsonVal::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let size = node.get("size").and_then(JsonVal::as_u64).unwrap_or(0);
    let mount_point = node
        .get("mountpoint")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let pkname = node.get("pkname").and_then(JsonVal::as_str);

    // Recurse into children (partitions on a disk).
    let children = node.get("children").and_then(JsonVal::as_arr);
    if let Some(ch) = children {
        if !ch.is_empty() {
            let text = |n: &JsonVal, k: &str| n.get(k).and_then(JsonVal::as_str).unwrap_or("").to_string();
            let names: Vec<String> = ch.iter().map(|c| text(c, "partlabel")).collect();
            let android = favor_fileops::firmware::android_drive(names.iter().map(String::as_str));
            for child in ch {
                // Modem, calibration and the like of an Android device are no place for files.
                if android && favor_fileops::firmware::devices_own(&text(child, "partlabel"), &text(child, "parttype")) {
                    continue;
                }
                collect_lsblk_node(child, Some(&dev_path), rm, out);
            }
            return;
        }
    }

    // Skip loop, swap, zram, root/boot system mounts, and empty unformatted block devices.
    if matches!(dev_type, "loop" | "rom") && mount_point.is_none() {
        return;
    }
    if fstype.is_empty()
        || matches!(
            fstype.as_str(),
            "swap" | "squashfs" | "LVM2_member" | "linux_raid_member"
        )
    {
        return;
    }
    // The boot partition of a built-in drive is not a place for files. A USB stick keeps its own:
    // on some sticks it is the only partition.
    let esp = node
        .get("parttype")
        .and_then(JsonVal::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("c12a7328-f81f-11d2-ba4b-00a0c93ec93b") || t == "0xef");
    if esp && !rm {
        return;
    }
    if let Some(ref mp) = mount_point {
        let s = mp.to_string_lossy();
        if s == "/"
            || s.starts_with("/boot")
            || s.starts_with("/efi")
            || s.starts_with("/snap")
            || s.starts_with("/var")
            || s.starts_with("/usr")
            || s.starts_with("/home")
            || s.starts_with("/mnt/ro")
            || s.starts_with("/mnt/rw")
        {
            return;
        }
    }

    let display_label = if !label.is_empty() {
        label
    } else if let Some(ref mp) = mount_point {
        mp.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| name.to_string())
    } else {
        name.to_string()
    };

    let parent_device = parent_dev
        .map(Path::to_path_buf)
        .or_else(|| pkname.map(|pk| PathBuf::from(format!("/dev/{pk}"))))
        .or_else(|| Some(dev_path.clone()));

    out.push(DiskItem {
        id: path_str,
        label: display_label,
        device: Some(dev_path),
        parent_device,
        mount_point,
        fs_type: fstype,
        total: size,
        free: 0,
        removable: rm,
        is_system: false,
    });
}

// ---------- Drive watcher: mount table + udev device links, no timers ----------
//
// Like GIO's GUnixMountMonitor (which Nautilus's sidebar listens to): `/proc/self/mountinfo`
// reports POLLPRI when anything is mounted or unmounted anywhere; inotify on the udev links in
// `/dev/disk/by-*` reports drives plugged in, pulled out, formatted or relabelled. The thread
// sleeps in poll until one of them (or the stop eventfd) fires; a burst is reported once, 250 ms
// after it starts.

pub struct DiskWatcher {
    stop: libc::c_int,
}

impl DiskWatcher {
    pub fn new<F>(on_change: F) -> Self
    where
        F: Fn() + Send + 'static,
    {
        // SAFETY: eventfd with valid flags; the thread owns and closes it.
        let stop = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if stop >= 0 {
            let _ = std::thread::Builder::new().name("files-disks".into()).spawn(move || run_disk_watch(stop, on_change));
        }
        Self { stop }
    }
}

impl Drop for DiskWatcher {
    fn drop(&mut self) {
        if self.stop >= 0 {
            let one: u64 = 1;
            // SAFETY: writing 8 bytes to the eventfd.
            unsafe { libc::write(self.stop, (&one as *const u64).cast(), 8) };
        }
    }
}

// `/dev/bus/usb/*`: phones (MTP) have no block device.
const DEV_LINK_DIRS: [&str; 8] = [
    "/dev/disk/by-id",
    "/dev/disk/by-uuid",
    "/dev/disk/by-label",
    "/dev/disk",
    "/dev/bus/usb/001",
    "/dev/bus/usb/002",
    "/dev/bus/usb/003",
    "/dev/bus/usb/004",
];

fn run_disk_watch<F>(stop: libc::c_int, on_change: F)
where
    F: Fn(),
{
    // SAFETY: inotify_init1 with valid flags.
    let ino = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    let add = |p: &str| {
        let Ok(c) = CString::new(Path::new(p).as_os_str().as_bytes()) else { return };
        let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_ONLYDIR;
        // SAFETY: valid inotify fd and NUL-terminated path.
        unsafe { libc::inotify_add_watch(ino, c.as_ptr(), mask) };
    };
    if ino >= 0 {
        // `/dev/disk` itself: by-label/by-uuid appear with the first labelled drive.
        DEV_LINK_DIRS.into_iter().for_each(add);
    }
    let mounts = fs::File::open("/proc/self/mountinfo").ok();
    let mfd = mounts.as_ref().map(std::os::fd::AsRawFd::as_raw_fd).unwrap_or(-1);
    let mut buf = [0u8; 4096];
    let mut due: Option<Instant> = None;
    loop {
        let timeout = due.map(|d| d.saturating_duration_since(Instant::now()).as_millis() as i32).unwrap_or(-1);
        let mut pfds = [
            libc::pollfd { fd: stop, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: ino, events: libc::POLLIN, revents: 0 },
            // Only POLLPRI: mountinfo is always readable (POLLIN).
            libc::pollfd { fd: mfd, events: libc::POLLPRI, revents: 0 },
        ];
        // SAFETY: polling our own pollfds (negative fds are ignored by poll).
        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 3, timeout) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pfds[0].revents != 0 {
            break;
        }
        let mut changed = pfds[2].revents & (libc::POLLPRI | libc::POLLERR) != 0;
        if pfds[1].revents & libc::POLLIN != 0 {
            // SAFETY: reading into our buffer from the non-blocking inotify fd.
            while unsafe { libc::read(ino, buf.as_mut_ptr().cast(), buf.len()) } > 0 {
                changed = true;
            }
            // A by-* folder that just appeared gets its own watch (re-adding is harmless).
            DEV_LINK_DIRS.into_iter().for_each(add);
        }
        if changed && due.is_none() {
            due = Some(Instant::now() + Duration::from_millis(250));
        }
        if due.is_some_and(|d| d <= Instant::now()) {
            due = None;
            on_change();
        }
    }
    // SAFETY: closing the fds this thread owns.
    unsafe {
        if ino >= 0 {
            libc::close(ino);
        }
        libc::close(stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raid_array_is_listed_once() {
        let md = r#"{"name":"md127","type":"raid0","size":1023949144064,"fstype":"ext4","label":"Raid","mountpoint":null,"rm":false,"hotplug":false}"#;
        let json = format!(
            r#"{{"blockdevices":[{{"name":"sdb","type":"disk","size":512110190592,"rm":false,"hotplug":false,"children":[{{"name":"sdb1","type":"part","size":512109142016,"fstype":"linux_raid_member","rm":false,"hotplug":false,"children":[{md}]}}]}},{{"name":"sdc","type":"disk","size":512110190592,"rm":false,"hotplug":false,"children":[{{"name":"sdc1","type":"part","size":512109142016,"fstype":"linux_raid_member","rm":false,"hotplug":false,"children":[{md}]}}]}}]}}"#
        );
        let disks = parse_lsblk_json(&json);
        assert_eq!(disks.len(), 1, "{disks:?}");
    }

    #[test]
    fn partitions_of_an_android_device_are_not_shown() {
        let part = |n: u32, label: &str, kind: &str| {
            format!(r#"{{"name":"sda{n}","path":"/dev/sda{n}","label":null,"fstype":"ext4","partlabel":"{label}","parttype":"{kind}","size":9000,"mountpoint":null,"rm":false,"type":"part"}}"#)
        };
        let linux = "0fc63daf-8483-4772-8e79-3d69d8477de4";
        let json = format!(
            r#"{{"blockdevices":[{{"name":"sda","path":"/dev/sda","type":"disk","size":90000,"rm":false,"children":[{},{},{}]}}]}}"#,
            part(1, "persist", "6c95e238-e343-4ba8-b489-8681ed22ad0b"),
            part(2, "metadata", linux),
            part(3, "ubuntu", linux)
        );
        let got: Vec<String> = parse_lsblk_json(&json).into_iter().map(|d| d.id).collect();
        assert_eq!(got, ["/dev/sda3"]);
    }

    #[test]
    fn boot_partition_is_shown_only_on_removable_drives() {
        let json = |rm: bool| {
            format!(
                r#"{{"blockdevices":[{{"name":"p1","path":"/dev/p1","label":"FAVOROS_EFI","fstype":"vfat",
                "parttype":"c12a7328-f81f-11d2-ba4b-00a0c93ec93b","size":536870912,"mountpoint":null,"rm":{rm},"type":"part"}}]}}"#
            )
        };
        assert!(parse_lsblk_json(&json(false)).is_empty());
        assert_eq!(parse_lsblk_json(&json(true)).len(), 1);
    }

    #[test]
    fn parses_lsblk_json_mounted_and_unmounted_usb_partitions() {
        let sample = r#"{
            "blockdevices": [
                {
                    "name": "nvme0n1",
                    "path": "/dev/nvme0n1",
                    "label": null,
                    "fstype": null,
                    "size": 512110190592,
                    "mountpoint": null,
                    "rm": false,
                    "hotplug": false,
                    "tran": "nvme",
                    "type": "disk",
                    "children": [
                        {
                            "name": "nvme0n1p1",
                            "path": "/dev/nvme0n1p1",
                            "label": "EFI",
                            "fstype": "vfat",
                            "size": 536870912,
                            "mountpoint": "/boot/efi",
                            "rm": false,
                            "type": "part"
                        },
                        {
                            "name": "nvme0n1p2",
                            "path": "/dev/nvme0n1p2",
                            "label": "FavorOS",
                            "fstype": "ext4",
                            "size": 511570000000,
                            "mountpoint": "/",
                            "rm": false,
                            "type": "part"
                        }
                    ]
                },
                {
                    "name": "sda",
                    "path": "/dev/sda",
                    "label": null,
                    "fstype": null,
                    "size": 32000000000,
                    "mountpoint": null,
                    "rm": true,
                    "hotplug": true,
                    "tran": "usb",
                    "type": "disk",
                    "children": [
                        {
                            "name": "sda1",
                            "path": "/dev/sda1",
                            "label": "USB Flash",
                            "fstype": "exfat",
                            "size": 31990000000,
                            "mountpoint": "/run/media/USB Flash",
                            "rm": true,
                            "type": "part",
                            "pkname": "sda"
                        },
                        {
                            "name": "sda2",
                            "path": "/dev/sda2",
                            "label": "Backup",
                            "fstype": "ext4",
                            "size": 16000000000,
                            "mountpoint": null,
                            "rm": true,
                            "type": "part",
                            "pkname": "sda"
                        }
                    ]
                }
            ]
        }"#;

        let disks = parse_lsblk_json(sample);
        assert_eq!(disks.len(), 2);
        assert_eq!(disks[0].label, "USB Flash");
        assert!(disks[0].is_mounted());
        assert!(disks[0].removable);
        assert_eq!(disks[0].fs_type, "exfat");
        assert_eq!(disks[0].parent_device, Some(PathBuf::from("/dev/sda")));

        assert_eq!(disks[1].label, "Backup");
        assert!(!disks[1].is_mounted());
        assert_eq!(disks[1].device, Some(PathBuf::from("/dev/sda2")));
        assert_eq!(disks[1].total, 16_000_000_000);
    }
}
