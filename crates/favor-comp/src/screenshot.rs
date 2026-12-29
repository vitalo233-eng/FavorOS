use crate::readback::{Readback, Taken};
use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use image::{
    codecs::png::{CompressionType, FilterType, PngEncoder},
    ExtendedColorType, ImageEncoder,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        drm::DrmDeviceFd,
        renderer::{
            damage::OutputDamageTracker,
            element::RenderElement,
            gles::{GlesRenderbuffer, GlesRenderer, GlesTexture},
            multigpu::{gbm::GbmGlesBackend, MultiRenderer},
            pixman::PixmanRenderer,
            Bind, Color32F, ExportMem, Offscreen, Renderer, Texture,
        },
    },
    output::Output,
    reexports::{calloop::RegistrationToken, pixman},
    utils::{Buffer as BufferCoord, Logical, Rectangle, Scale, Size, Transform},
};

/// A taken screenshot, not yet in its file.
pub type CaptureResult = (PathBuf, Result<Shot, String>);
/// One that is in its file, or could not be written.
pub type SavedShot = (PathBuf, Result<Option<Picture>, String>);

/// RGBA pixels of a screenshot, and what it looks like.
#[derive(Clone)]
pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub rgba: std::sync::Arc<Vec<u8>>,
    pub picture: Option<Picture>,
}

impl std::fmt::Debug for Shot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Shot({}x{})", self.width, self.height)
    }
}

impl Shot {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self { width, height, picture: Picture::of(width, height, &rgba), rgba: std::sync::Arc::new(rgba) }
    }

    pub fn save(self, path: &Path) -> Result<Option<Picture>, String> {
        save_rgba_png(path, self.width, self.height, &self.rgba).map(|()| self.picture)
    }
}

/// A saved screenshot, small enough to be shown on the screen: RGBA, its colours multiplied by the
/// alpha.
#[derive(Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}x{})", self.width, self.height)
    }
}

impl Picture {
    /// Its longer side is at most so long.
    const SIDE: u32 = 1280;

    /// Whole pixels go together: quick, and even.
    pub fn of(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let k = width.max(height).div_ceil(Self::SIDE).max(1);
        let (w, h) = (width / k, height / k);
        if w == 0 || h == 0 || rgba.len() < width as usize * height as usize * 4 {
            return None;
        }
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0u32; 4];
                for dy in 0..k {
                    let from = (((y * k + dy) * width + x * k) * 4) as usize;
                    for p in rgba[from..from + (k * 4) as usize].chunks_exact(4) {
                        let a = u32::from(p[3]);
                        for c in 0..3 {
                            sum[c] += u32::from(p[c]) * a / 255;
                        }
                        sum[3] += a;
                    }
                }
                out.extend(sum.map(|v| (v / (k * k)) as u8));
            }
        }
        Some(Self { width: w, height: h, rgba: out })
    }
}

/// One pending output capture target (full output, cropped logical region, or standalone window).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureTarget {
    pub path: PathBuf,
    pub crop: Option<Rectangle<i32, Logical>>,
    /// Standalone window id when capturing an individual window with rounded corners & shadow.
    pub window_id: Option<u64>,
    /// Whether the hardware/software pointer cursor should appear in the capture.
    pub include_pointer: bool,
}

/// Completed compositor-initiated (non-IPC) screenshot for flash, clipboard copy, and notification.
#[derive(Debug, Clone)]
pub struct CompletedUserCapture {
    pub output_name: String,
    pub path: PathBuf,
    pub flash_rect: Option<Rectangle<i32, Logical>>,
    pub picture: Option<Picture>,
    /// It has been on the screen already.
    pub shown: bool,
    pub result: Result<(), String>,
}

#[derive(Debug)]
struct OutputCapture {
    output_name: String,
    path: PathBuf,
    crop: Option<Rectangle<i32, Logical>>,
    window_id: Option<u64>,
    include_pointer: bool,
    flash_rect: Option<Rectangle<i32, Logical>>,
    picture: Option<Picture>,
    /// Taken; its file is being written.
    taken: bool,
    shown: bool,
    result: Option<Result<(), String>>,
}

#[derive(Debug)]
struct PendingScreenshot {
    client_id: Option<u64>,
    targets: Vec<OutputCapture>,
}

/// Tracks in-flight IPC and shortcut screenshot requests across one or more outputs.
#[derive(Debug, Default)]
pub struct ScreenshotQueue {
    pending: Vec<PendingScreenshot>,
    completed_user: Vec<CompletedUserCapture>,
    /// A program that waits for a picture (through the portal).
    pub(crate) asker: Option<PictureAsker>,
}

/// Pictures for programs that nobody else needs: root's folder, the files are the person's.
const PROGRAM_SHOTS: &str = "/run/favor-shots";
/// The program has long read its picture by then.
const PROGRAM_SHOT_LIFE: Duration = Duration::from_secs(600);

/// Gets the answer when the picture is there; dropped, it reads that there is none.
#[derive(Debug)]
pub(crate) struct PictureAsker {
    stream: std::os::unix::net::UnixStream,
    /// Whose program it is.
    uid: u32,
    /// Files being written for it; none yet while the person chooses what to take.
    base: Option<PathBuf>,
}

impl PictureAsker {
    pub(crate) fn person_chooses(&self) -> bool {
        self.base.is_none()
    }
}

/// A new name in the programs' folder, old pictures cleared away.
pub(crate) fn program_shot_path() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let dir = Path::new(PROGRAM_SHOTS);
    std::fs::create_dir_all(dir).ok()?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o711)).ok()?;
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if old.is_some_and(|t| t > PROGRAM_SHOT_LIFE) {
            let _ = std::fs::remove_file(f.path());
        }
    }
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(dir.join(format!("{}-{n}.png", std::process::id())))
}

impl<BackendData: crate::state::Backend + 'static> crate::state::FavorState<BackendData> {
    /// `ask`: the screenshot window, for the person to choose; `here`: the monitor with the
    /// pointer; `screens`: all of them. The answer goes down the stream.
    pub(crate) fn take_picture_for_program(&mut self, how: &str, uid: u32, stream: std::os::unix::net::UnixStream) {
        if self.is_session_locked() {
            return;
        }
        if how == "ask" {
            self.screenshots.asker = None;
            self.open_screenshot_ui(favor_shell::screenshot::CaptureMode::Region, favor_shell::screenshot::CaptureKind::Screenshot);
            if self.builtin_shell.is_screenshot_ui_visible() {
                self.screenshots.asker = Some(PictureAsker { stream, uid, base: None });
            }
            return;
        }
        let here = self.pointer.current_location();
        let names: Vec<String> = self
            .space
            .outputs()
            .filter(|o| how == "screens" || self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(here)))
            .map(|o| o.name())
            .collect();
        let Some(base) = program_shot_path() else { return };
        // For the eyedropper and for screenshot programs alike, the pointer would be in the way.
        if self.screenshots.enqueue_user(base.clone(), &names, None, None, false, None).is_ok() {
            self.screenshots.asker = Some(PictureAsker { stream, uid, base: Some(base) });
            self.mark_dirty();
        }
    }

    /// Hands finished pictures to the program that waits for them; the rest are the person's own.
    /// The second half is what the program got from the person's choice: it is saved like any
    /// screenshot, only without telling about it twice.
    pub(crate) fn give_pictures_to_program(&mut self, done: Vec<CompletedUserCapture>) -> (Vec<CompletedUserCapture>, Vec<CompletedUserCapture>) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let Some(mut asker) = self.screenshots.asker.take() else { return (done, Vec::new()) };
        let base = asker.base.clone();
        let stem = base.as_ref().map(|b| b.with_extension("").to_string_lossy().into_owned());
        let (mine, own): (Vec<_>, Vec<_>) = done.into_iter().partition(|c| match &stem {
            Some(stem) => {
                let rest = c.path.to_str().and_then(|p| p.strip_prefix(stem.as_str()));
                rest.is_some_and(|r| r.starts_with(['.', '-']))
            }
            None => true,
        });
        if mine.is_empty() {
            self.screenshots.asker = Some(asker);
            return (own, Vec::new());
        }
        let parts: Vec<favor_config::open_request::ShotPart> = mine
            .iter()
            .filter(|c| c.result.is_ok())
            .map(|c| {
                if base.is_some() {
                    let _ = std::os::unix::fs::chown(&c.path, Some(asker.uid), None);
                    let _ = std::fs::set_permissions(&c.path, std::fs::Permissions::from_mode(0o400));
                }
                let geo = self.space.outputs().find(|o| o.name() == c.output_name).and_then(|o| self.space.output_geometry(o)).unwrap_or_default();
                favor_config::open_request::ShotPart { path: c.path.clone(), x: geo.loc.x, y: geo.loc.y, w: geo.size.w, h: geo.size.h }
            })
            .collect();
        let _ = asker.stream.write_all(favor_config::open_request::shot_answer(&parts).as_bytes());
        // What a program takes by itself is silent: no flash, no copy, no note.
        (own, if base.is_some() { Vec::new() } else { mine })
    }
}

impl ScreenshotQueue {
    pub fn enqueue(
        &mut self,
        client_id: u64,
        base_path: PathBuf,
        output_names: &[String],
    ) -> Result<(), String> {
        self.enqueue_internal(Some(client_id), base_path, output_names, None, None, true, None)
    }

    /// Queue a compositor-initiated screenshot (no IPC client to notify on completion).
    pub fn enqueue_local(
        &mut self,
        base_path: PathBuf,
        output_names: &[String],
        crop: Option<Rectangle<i32, Logical>>,
    ) -> Result<(), String> {
        self.enqueue_internal(None, base_path, output_names, crop, None, false, crop)
    }

    /// Queue a user-initiated screenshot with explicit pointer visibility, optional window id,
    /// and flash highlight rectangle.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_user(
        &mut self,
        base_path: PathBuf,
        output_names: &[String],
        crop: Option<Rectangle<i32, Logical>>,
        window_id: Option<u64>,
        include_pointer: bool,
        flash_rect: Option<Rectangle<i32, Logical>>,
    ) -> Result<(), String> {
        self.enqueue_internal(
            None,
            base_path,
            output_names,
            crop,
            window_id,
            include_pointer,
            flash_rect,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_internal(
        &mut self,
        client_id: Option<u64>,
        base_path: PathBuf,
        output_names: &[String],
        crop: Option<Rectangle<i32, Logical>>,
        window_id: Option<u64>,
        include_pointer: bool,
        flash_rect: Option<Rectangle<i32, Logical>>,
    ) -> Result<(), String> {
        if output_names.is_empty() {
            return Err("no outputs available".to_string());
        }

        let targets = build_output_paths(&base_path, output_names)
            .into_iter()
            .map(|(output_name, path)| OutputCapture {
                output_name,
                path,
                crop,
                window_id,
                include_pointer,
                flash_rect,
                picture: None,
                taken: false,
                shown: false,
                result: None,
            })
            .collect();

        self.pending.push(PendingScreenshot { client_id, targets });
        Ok(())
    }

    /// Nobody waits for the picture at `path` any more.
    pub(crate) fn forget(&mut self, path: &Path) {
        self.pending.retain(|req| req.targets.iter().all(|t| t.path != path));
    }

    pub fn has_any_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn has_pending_for_output(&self, output_name: &str) -> bool {
        self.pending.iter().any(|req| {
            req.targets
                .iter()
                .any(|t| t.output_name == output_name && t.result.is_none() && !t.taken)
        })
    }

    pub fn has_pending_for_client(&self, client_id: u64) -> bool {
        self.pending
            .iter()
            .any(|req| req.client_id == Some(client_id))
    }

    /// Collect all target paths and capture options waiting for `output_name`.
    pub fn targets_for_output(&self, output_name: &str) -> Vec<CaptureTarget> {
        let mut targets = Vec::new();
        for req in &self.pending {
            for target in &req.targets {
                if target.output_name == output_name && target.result.is_none() && !target.taken {
                    let entry = CaptureTarget {
                        path: target.path.clone(),
                        crop: target.crop,
                        window_id: target.window_id,
                        include_pointer: target.include_pointer,
                    };
                    if !targets.contains(&entry) {
                        targets.push(entry);
                    }
                }
            }
        }
        targets
    }

    /// Those of `output_name` at `paths` are taken and on their way into their files. The person's
    /// own ones, with what of the screen they are; `shown`: they are shown now.
    pub fn note_taken(&mut self, output_name: &str, paths: &[PathBuf], shown: bool) -> Vec<(PathBuf, Option<Rectangle<i32, Logical>>)> {
        let mut own = Vec::new();
        for req in &mut self.pending {
            for t in req.targets.iter_mut().filter(|t| t.output_name == output_name && t.result.is_none() && paths.contains(&t.path)) {
                t.taken = true;
                if req.client_id.is_none() {
                    t.shown = shown;
                    own.push((t.path.clone(), t.flash_rect));
                }
            }
        }
        own
    }

    /// Record capture results for `output_name` and return `(client_id, response)` pairs
    /// for all IPC requests that are now complete. User captures are queued for
    /// [`Self::take_completed_user_captures`].
    pub fn record_output_results(
        &mut self,
        output_name: &str,
        results: &[SavedShot],
    ) -> Vec<(u64, String)> {
        for req in &mut self.pending {
            for target in &mut req.targets {
                if target.output_name == output_name && target.result.is_none() {
                    if let Some((_, res)) = results.iter().find(|(path, _)| path == &target.path) {
                        target.picture = res.as_ref().ok().cloned().flatten();
                        target.result = Some(res.as_ref().map(|_| ()).map_err(Clone::clone));
                    }
                }
            }
        }
        self.drain_completed()
    }

    /// Drain completed user-initiated captures (for flash, clipboard, and notification handling).
    pub fn take_completed_user_captures(&mut self) -> Vec<CompletedUserCapture> {
        std::mem::take(&mut self.completed_user)
    }

    /// Fail pending captures for an output that was disconnected before rendering.
    pub fn remove_output(&mut self, output_name: &str) -> Vec<(u64, String)> {
        for req in &mut self.pending {
            for target in &mut req.targets {
                if target.output_name == output_name && target.result.is_none() && !target.taken {
                    target.result = Some(Err(format!("output {output_name} disconnected")));
                }
            }
        }
        self.drain_completed()
    }

    /// Drop any pending requests owned by a disconnected IPC client.
    pub fn cancel_client(&mut self, client_id: u64) {
        self.pending.retain(|req| req.client_id != Some(client_id));
    }

    fn drain_completed(&mut self) -> Vec<(u64, String)> {
        let mut completed = Vec::new();
        let mut remaining = Vec::with_capacity(self.pending.len());

        for req in self.pending.drain(..) {
            if req.targets.iter().all(|t| t.result.is_some()) {
                let first_error = req.targets.iter().find_map(|t| match &t.result {
                    Some(Err(err)) => Some(err.clone()),
                    _ => None,
                });
                let response = match first_error {
                    Some(err) => format!("err {err}"),
                    None => {
                        let paths = req
                            .targets
                            .iter()
                            .map(|t| t.path.to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join(" ");
                        format!("ok {paths}")
                    }
                };
                if let Some(client_id) = req.client_id {
                    completed.push((client_id, response));
                } else {
                    tracing::info!(result = %response, "Completed shortcut screenshot");
                    for target in req.targets {
                        if let Some(res) = target.result {
                            self.completed_user.push(CompletedUserCapture {
                                output_name: target.output_name,
                                path: target.path,
                                flash_rect: target.flash_rect,
                                picture: target.picture,
                                shown: target.shown,
                                result: res,
                            });
                        }
                    }
                }
            } else {
                remaining.push(req);
            }
        }

        self.pending = remaining;
        completed
    }
}

/// Target surface/region captured by an active screen recording session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordTarget {
    Output {
        output_name: String,
        crop: Option<Rectangle<i32, Logical>>,
    },
    Window {
        output_name: String,
        window_id: u64,
    },
}

impl RecordTarget {
    pub fn output_name(&self) -> &str {
        match self {
            Self::Output { output_name, .. } | Self::Window { output_name, .. } => output_name,
        }
    }
}

/// Capture scheduling decision for one render pass of an output during screen recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordCapturePlan {
    Skip,
    CaptureNow,
    Defer(Duration),
}

/// What is heard on a recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecordSound {
    pub microphone: bool,
    pub device: bool,
}

/// Active screen recording session owned by `FavorState`.
#[derive(Debug)]
pub struct ActiveRecording {
    pub recorder: favor_record::ScreenRecorder,
    pub target: RecordTarget,
    pub include_pointer: bool,
    pub sound: RecordSound,
    pub fps: u32,
    pub started_at: Instant,
    pub last_capture: Option<Instant>,
    pub frame_timer: Option<RegistrationToken>,
    pub elapsed_timer: Option<RegistrationToken>,
    pub force_capture: bool,
}

impl ActiveRecording {
    /// The window that alone is recorded.
    pub fn window(&self) -> Option<u64> {
        match self.target {
            RecordTarget::Window { window_id, .. } => Some(window_id),
            _ => None,
        }
    }
}

/// Compositor-side screen recording state machine and frame pacer.
#[derive(Debug, Default)]
pub struct RecordingState {
    active: Option<ActiveRecording>,
}

impl RecordingState {
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn active(&self) -> Option<&ActiveRecording> {
        self.active.as_ref()
    }

    pub fn active_mut(&mut self) -> Option<&mut ActiveRecording> {
        self.active.as_mut()
    }

    pub fn set_active(&mut self, rec: ActiveRecording) {
        self.active = Some(rec);
    }

    pub fn take_active(&mut self) -> Option<ActiveRecording> {
        self.active.take()
    }

    pub fn is_active_for_output(&self, output_name: &str) -> bool {
        self.active
            .as_ref()
            .is_some_and(|r| r.target.output_name() == output_name)
    }

    pub fn include_pointer(&self) -> bool {
        self.active.as_ref().is_some_and(|r| r.include_pointer)
    }

    pub fn elapsed_secs(&self, now: Instant) -> u64 {
        self.active
            .as_ref()
            .map_or(0, |r| now.saturating_duration_since(r.started_at).as_secs())
    }

    pub fn frame_interval(&self) -> Duration {
        let fps = self.active.as_ref().map_or(30, |r| r.fps.clamp(1, 60));
        Duration::from_nanos(1_000_000_000 / u64::from(fps))
    }

    /// True if a recording frame is due right now (used to wake the render loop).
    pub fn needs_immediate_capture(&self) -> bool {
        let Some(rec) = self.active.as_ref() else {
            return false;
        };
        if !rec.recorder.is_running() {
            return false;
        }
        rec.force_capture || rec.last_capture.is_none()
    }

    /// True when the background encoder thread has already exited (e.g. low disk space).
    pub fn has_worker_stopped(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|r| !r.recorder.is_running())
    }

    /// Decides whether `output_name` should capture a video frame at `now`.
    pub fn plan_capture(&mut self, output_name: &str, now: Instant) -> RecordCapturePlan {
        let Some(rec) = self.active.as_mut() else {
            return RecordCapturePlan::Skip;
        };
        if rec.target.output_name() != output_name || !rec.recorder.is_running() {
            return RecordCapturePlan::Skip;
        }
        let interval = Duration::from_nanos(1_000_000_000 / u64::from(rec.fps.clamp(1, 60)));
        if let Some(last) = rec.last_capture {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < interval {
                return RecordCapturePlan::Defer(interval - elapsed);
            }
        }
        RecordCapturePlan::CaptureNow
    }

    /// Submits a captured RGBA8 frame using wall-clock elapsed timestamp since recording start.
    pub fn submit_rgba(&mut self, width: u32, height: u32, rgba: Vec<u8>, now: Instant) -> bool {
        let Some(rec) = self.active.as_mut() else {
            return false;
        };
        let ts = now.saturating_duration_since(rec.started_at);
        rec.last_capture = Some(now);
        rec.force_capture = false;
        rec.recorder.push_rgba_frame(width, height, rgba, ts)
    }

    /// Submits a captured RGBA8 frame with an explicit timestamp (used by headless tests).
    pub fn submit_rgba_at(
        &mut self,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        timestamp: Duration,
    ) -> bool {
        let Some(rec) = self.active.as_mut() else {
            return false;
        };
        rec.last_capture = Some(Instant::now());
        rec.force_capture = false;
        rec.recorder.push_rgba_frame(width, height, rgba, timestamp)
    }
}

/// Build per-output PNG paths: `<path>` for a single output, or `<stem>-<output>.png` for multiple.
pub fn build_output_paths(base_path: &Path, output_names: &[String]) -> Vec<(String, PathBuf)> {
    if output_names.len() == 1 {
        return vec![(output_names[0].clone(), base_path.to_path_buf())];
    }

    let raw = base_path.to_string_lossy();
    let stem = if raw.len() >= 4 && raw[raw.len() - 4..].eq_ignore_ascii_case(".png") {
        &raw[..raw.len() - 4]
    } else {
        raw.as_ref()
    };

    output_names
        .iter()
        .map(|name| {
            let safe_name = name.replace('/', "_");
            (name.clone(), PathBuf::from(format!("{stem}-{safe_name}.png")))
        })
        .collect()
}

/// Renderer capability for capturing an output's or thumbnail's render elements into an RGBA8 buffer.
pub trait ScreenshotRenderer: Renderer + Sized {
    fn capture_output_rgba<E: RenderElement<Self>>(
        &mut self,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String>;

    fn capture_elements_rgba<E: RenderElement<Self>>(
        &mut self,
        physical_size: Size<i32, smithay::utils::Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String>;

    /// Without waiting for the graphics chip, where that works.
    fn capture_beside<E: RenderElement<Self>>(
        &mut self,
        _readback: &mut Readback,
        _output: &Output,
        _elements: &[E],
        _clear_color: Color32F,
        _to: impl FnOnce(u32, u32, Vec<u32>) + Send + 'static,
    ) -> Taken {
        Taken::No
    }
}

impl ScreenshotRenderer for GlesRenderer {
    fn capture_beside<E: RenderElement<Self>>(
        &mut self,
        readback: &mut Readback,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
        to: impl FnOnce(u32, u32, Vec<u32>) + Send + 'static,
    ) -> Taken {
        readback.take(self, |r| r, output, elements, clear_color, to)
    }

    fn capture_output_rgba<E: RenderElement<Self>>(
        &mut self,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_rgba::<Self, GlesRenderbuffer, E>(self, output, elements, clear_color)
            .or_else(|_| capture_offscreen_rgba::<Self, GlesTexture, E>(self, output, elements, clear_color))
    }

    fn capture_elements_rgba<E: RenderElement<Self>>(
        &mut self,
        physical_size: Size<i32, smithay::utils::Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_size_rgba::<Self, GlesRenderbuffer, E>(
            self,
            physical_size,
            scale,
            elements,
            clear_color,
        )
        .or_else(|_| {
            capture_offscreen_size_rgba::<Self, GlesTexture, E>(
                self,
                physical_size,
                scale,
                elements,
                clear_color,
            )
        })
    }
}

impl ScreenshotRenderer
    for MultiRenderer<
        '_,
        '_,
        GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
        GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    >
{
    fn capture_beside<E: RenderElement<Self>>(
        &mut self,
        readback: &mut Readback,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
        to: impl FnOnce(u32, u32, Vec<u32>) + Send + 'static,
    ) -> Taken {
        readback.take(self, |r| r.as_mut(), output, elements, clear_color, to)
    }

    fn capture_output_rgba<E: RenderElement<Self>>(
        &mut self,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_rgba::<Self, GlesRenderbuffer, E>(self, output, elements, clear_color)
            .or_else(|_| capture_offscreen_rgba::<Self, GlesTexture, E>(self, output, elements, clear_color))
    }

    fn capture_elements_rgba<E: RenderElement<Self>>(
        &mut self,
        physical_size: Size<i32, smithay::utils::Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_size_rgba::<Self, GlesRenderbuffer, E>(
            self,
            physical_size,
            scale,
            elements,
            clear_color,
        )
        .or_else(|_| {
            capture_offscreen_size_rgba::<Self, GlesTexture, E>(
                self,
                physical_size,
                scale,
                elements,
                clear_color,
            )
        })
    }
}

impl ScreenshotRenderer for PixmanRenderer {
    fn capture_output_rgba<E: RenderElement<Self>>(
        &mut self,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_rgba::<Self, pixman::Image<'static, 'static>, E>(
            self,
            output,
            elements,
            clear_color,
        )
    }

    fn capture_elements_rgba<E: RenderElement<Self>>(
        &mut self,
        physical_size: Size<i32, smithay::utils::Physical>,
        scale: Scale<f64>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_size_rgba::<Self, pixman::Image<'static, 'static>, E>(
            self,
            physical_size,
            scale,
            elements,
            clear_color,
        )
    }
}

/// Render `elements` into a fresh upright offscreen `Abgr8888` ([R, G, B, A]) buffer and read back pixels.
fn capture_offscreen_rgba<R, T, E>(
    renderer: &mut R,
    output: &Output,
    elements: &[E],
    clear_color: Color32F,
) -> Result<(u32, u32, Vec<u8>), String>
where
    R: Renderer + Offscreen<T> + Bind<T> + ExportMem,
    R::TextureId: Texture,
    E: RenderElement<R>,
{
    let mode = output
        .current_mode()
        .ok_or_else(|| format!("output {} has no active mode", output.name()))?;
    let physical_size = output.current_transform().transform_size(mode.size);
    if physical_size.w <= 0 || physical_size.h <= 0 {
        return Err(format!(
            "output {} has invalid size {}x{}",
            output.name(),
            physical_size.w,
            physical_size.h
        ));
    }

    let scale = Scale::from(output.current_scale().fractional_scale());
    capture_offscreen_size_rgba::<R, T, E>(renderer, physical_size, scale, elements, clear_color)
}

fn capture_offscreen_size_rgba<R, T, E>(
    renderer: &mut R,
    physical_size: Size<i32, smithay::utils::Physical>,
    scale: Scale<f64>,
    elements: &[E],
    clear_color: Color32F,
) -> Result<(u32, u32, Vec<u8>), String>
where
    R: Renderer + Offscreen<T> + Bind<T> + ExportMem,
    R::TextureId: Texture,
    E: RenderElement<R>,
{
    if physical_size.w <= 0 || physical_size.h <= 0 {
        return Err(format!(
            "invalid offscreen size {}x{}",
            physical_size.w, physical_size.h
        ));
    }

    let buffer_size: Size<i32, BufferCoord> = (physical_size.w, physical_size.h).into();

    // Fourcc::Abgr8888 corresponds to [R, G, B, A] byte order on little-endian targets
    // in both GLES (GL_RGBA/GL_UNSIGNED_BYTE) and Pixman (PIXMAN_a8b8g8r8).
    let mut target = renderer
        .create_buffer(Fourcc::Abgr8888, buffer_size)
        .map_err(|err| format!("failed to allocate offscreen screenshot buffer: {err}"))?;

    let mapping = {
        let mut framebuffer = renderer
            .bind(&mut target)
            .map_err(|err| format!("failed to bind offscreen screenshot buffer: {err}"))?;

        // Rendering with Transform::Normal into an offscreen buffer yields top-to-bottom rows
        // for both GLES (via Smithay's internal flip180 + glReadPixels) and Pixman.
        let mut tracker = OutputDamageTracker::new(physical_size, scale, Transform::Normal);
        let render_result = tracker
            .render_output(renderer, &mut framebuffer, 0, elements, clear_color)
            .map_err(|err| format!("failed to render offscreen screenshot: {err}"))?;

        let _ = renderer.wait(&render_result.sync);

        renderer
            .copy_framebuffer(
                &framebuffer,
                Rectangle::from_size(buffer_size),
                Fourcc::Abgr8888,
            )
            .map_err(|err| format!("failed to read back screenshot framebuffer: {err}"))?
    };

    let pixels = {
        let slice = renderer
            .map_texture(&mapping)
            .map_err(|err| format!("failed to map screenshot pixels: {err}"))?;
        slice.to_vec()
    };
    drop(mapping);
    let _ = renderer.cleanup_texture_cache();

    let width = physical_size.w as u32;
    let height = physical_size.h as u32;
    let expected_len = (width as usize) * (height as usize) * 4;
    if pixels.len() < expected_len {
        return Err(format!(
            "screenshot buffer truncated: got {} bytes, expected {}",
            pixels.len(),
            expected_len
        ));
    }

    Ok((width, height, pixels[..expected_len].to_vec()))
}

/// Capture an output once and save each requested target (full frame or cropped logical region).
pub fn capture_output_to_targets<R, E>(
    renderer: &mut R,
    output: &Output,
    elements: &[E],
    clear_color: Color32F,
    targets: &[CaptureTarget],
) -> Vec<CaptureResult>
where
    R: ScreenshotRenderer,
    E: RenderElement<R>,
{
    let scale = output.current_scale().fractional_scale();
    match renderer.capture_output_rgba(output, elements, clear_color) {
        Ok((width, height, rgba)) => {
            let whole = std::cell::OnceCell::new();
            targets
            .iter()
            .map(|target| {
                let res = match target.crop {
                    Some(logical_crop) => {
                        let (px, py, pw, ph) =
                            logical_rect_to_physical_crop(logical_crop, scale, width, height);
                        match crop_rgba(&rgba, width, height, px, py, pw, ph) {
                            Some((cw, ch, cropped)) => Ok(Shot::new(cw, ch, cropped)),
                            None => Err("empty screenshot crop region".to_string()),
                        }
                    }
                    None => Ok(whole.get_or_init(|| Shot::new(width, height, rgba.clone())).clone()),
                };
                (target.path.clone(), res)
            })
            .collect()
        }
        Err(err) => targets
            .iter()
            .map(|target| (target.path.clone(), Err(err.clone())))
            .collect(),
    }
}

/// Converts a logical output-local crop rectangle into clamped physical pixel coordinates
/// `(x, y, w, h)`, matching `favor_shell::screenshot::logical_to_physical_crop`.
pub fn logical_rect_to_physical_crop(
    rect: Rectangle<i32, Logical>,
    scale: f64,
    phys_w: u32,
    phys_h: u32,
) -> (i32, i32, i32, i32) {
    let sc = if scale.is_finite() && scale > 0.1 {
        scale
    } else {
        1.0
    };
    let x0 = (f64::from(rect.loc.x) * sc).round().clamp(0.0, f64::from(phys_w)) as i32;
    let y0 = (f64::from(rect.loc.y) * sc).round().clamp(0.0, f64::from(phys_h)) as i32;
    let x1 = (f64::from(rect.loc.x + rect.size.w) * sc)
        .round()
        .clamp(f64::from(x0), f64::from(phys_w)) as i32;
    let y1 = (f64::from(rect.loc.y + rect.size.h) * sc)
        .round()
        .clamp(f64::from(y0), f64::from(phys_h)) as i32;
    (x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

/// Capture an output once and save the resulting PNG to each requested path.
pub fn capture_output_to_paths<R, E>(
    renderer: &mut R,
    output: &Output,
    elements: &[E],
    clear_color: Color32F,
    paths: &[PathBuf],
) -> Vec<SavedShot>
where
    R: ScreenshotRenderer,
    E: RenderElement<R>,
{
    let targets: Vec<CaptureTarget> = paths
        .iter()
        .map(|p| CaptureTarget {
            path: p.clone(),
            crop: None,
            window_id: None,
            include_pointer: true,
        })
        .collect();
    capture_output_to_targets(renderer, output, elements, clear_color, &targets)
        .into_iter()
        .map(|(path, shot)| {
            let saved = shot.and_then(|s| s.save(&path));
            (path, saved)
        })
        .collect()
}

/// Crop an RGBA8 image buffer to `(x, y, w, h)` clamped within `(src_w, src_h)`.
pub fn crop_rgba(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<(u32, u32, Vec<u8>)> {
    if src_w == 0 || src_h == 0 || w <= 0 || h <= 0 {
        return None;
    }
    let x0 = x.clamp(0, src_w as i32) as u32;
    let y0 = y.clamp(0, src_h as i32) as u32;
    let x1 = x.saturating_add(w).clamp(0, src_w as i32) as u32;
    let y1 = y.saturating_add(h).clamp(0, src_h as i32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let cw = x1 - x0;
    let ch = y1 - y0;
    let mut out = Vec::with_capacity((cw as usize) * (ch as usize) * 4);
    let src_stride = (src_w as usize) * 4;
    let row_bytes = (cw as usize) * 4;
    for row in y0..y1 {
        let start = (row as usize) * src_stride + (x0 as usize) * 4;
        let end = start + row_bytes;
        if end > rgba.len() {
            return None;
        }
        out.extend_from_slice(&rgba[start..end]);
    }
    Some((cw, ch, out))
}

/// Resolve the screenshots directory from `xdg-user-dirs` (`user-dirs.dirs`) and UI language,
/// falling back to the localized `Изображения/Снимки экрана` / `Зображення/Знімки екрана` /
/// `Pictures/Screenshots` path.
pub fn resolve_screenshots_dir(
    home: &Path,
    user_dirs_content: Option<&str>,
    lang: &str,
) -> PathBuf {
    let pictures_dir = user_dirs_content.and_then(|raw| parse_xdg_pictures_dir(home, raw));
    match pictures_dir {
        Some(pic_dir) => {
            let folder_name = pic_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let sub = if folder_name == "Изображения" || lang.starts_with("ru") {
                "Снимки экрана"
            } else if folder_name == "Зображення" || lang.starts_with("uk") {
                "Знімки екрана"
            } else {
                "Screenshots"
            };
            pic_dir.join(sub)
        }
        None => {
            if lang.starts_with("ru") {
                home.join("Изображения").join("Снимки экрана")
            } else if lang.starts_with("uk") {
                home.join("Зображення").join("Знімки екрана")
            } else {
                home.join("Pictures").join("Screenshots")
            }
        }
    }
}

/// Formats a GNOME-style localized screenshot filename (e.g. `Снимок экрана от 2026-12-07 20-15-03.png`).
pub fn format_screenshot_filename(
    lang: &str,
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    min: u32,
    sec: u32,
) -> String {
    let prefix = if lang.starts_with("ru") {
        "Снимок экрана от"
    } else if lang.starts_with("uk") {
        "Знімок екрана з"
    } else {
        "Screenshot from"
    };
    format!("{prefix} {year:04}-{month:02}-{day:02} {hour:02}-{min:02}-{sec:02}.png")
}

fn parse_xdg_pictures_dir(home: &Path, content: &str) -> Option<PathBuf> {
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "XDG_PICTURES_DIR" {
            continue;
        }
        let val = val.trim().trim_matches('"').trim_matches('\'');
        if val.is_empty() {
            continue;
        }
        if let Some(rest) = val.strip_prefix("$HOME/") {
            return Some(home.join(rest));
        }
        if val == "$HOME" {
            return Some(home.to_path_buf());
        }
        if val.starts_with('/') {
            return Some(PathBuf::from(val));
        }
    }
    None
}

/// Build a unique timestamped PNG path inside the user's localized screenshots directory.
pub fn default_screenshot_path(lang: &str) -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let user_dirs = std::fs::read_to_string(config_dir.join("user-dirs.dirs")).ok();
    let dir = resolve_screenshots_dir(&home, user_dirs.as_deref(), lang);

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (year, month, day, hour, min, sec) = favor_record::local_datetime_from_unix(secs);
    let name = format_screenshot_filename(lang, year, month, day, hour, min, sec);
    let candidate = dir.join(&name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = name.strip_suffix(".png").unwrap_or(&name);
    for idx in 1..1000 {
        let alt = dir.join(format!("{stem}-{idx}.png"));
        if !alt.exists() {
            return alt;
        }
    }
    candidate
}

/// Encode tightly packed RGBA8 pixel data to a PNG file.
pub fn save_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create directory {}: {err}", parent.display()))?;
        }
    }
    let file = File::create(path).map_err(|err| format!("failed to create {}: {err}", path.display()))?;
    let writer = BufWriter::new(file);
    let encoder = PngEncoder::new_with_quality(writer, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(rgba, width, height, ExtendedColorType::Rgba8)
        .map_err(|err| format!("failed to write PNG {}: {err}", path.display()))?;
    favor_fileops::fsops::adopt_media(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_paths_single_output_keeps_exact_path() {
        let outputs = vec!["Virtual-1".to_string()];
        let result = build_output_paths(Path::new("/tmp/a.png"), &outputs);
        assert_eq!(result, vec![("Virtual-1".to_string(), PathBuf::from("/tmp/a.png"))]);
    }

    #[test]
    fn build_paths_multiple_outputs_inserts_output_name() {
        let outputs = vec!["DP-1".to_string(), "HDMI-A-1".to_string()];
        let result = build_output_paths(Path::new("/tmp/a.png"), &outputs);
        assert_eq!(
            result,
            vec![
                ("DP-1".to_string(), PathBuf::from("/tmp/a-DP-1.png")),
                ("HDMI-A-1".to_string(), PathBuf::from("/tmp/a-HDMI-A-1.png")),
            ]
        );
    }

    #[test]
    fn build_paths_multiple_outputs_without_extension() {
        let outputs = vec!["DP-1".to_string(), "eDP-1".to_string()];
        let result = build_output_paths(Path::new("/tmp/shot"), &outputs);
        assert_eq!(
            result,
            vec![
                ("DP-1".to_string(), PathBuf::from("/tmp/shot-DP-1.png")),
                ("eDP-1".to_string(), PathBuf::from("/tmp/shot-eDP-1.png")),
            ]
        );
    }

    #[test]
    fn queue_completes_only_after_all_outputs_capture() {
        let mut queue = ScreenshotQueue::default();
        let outputs = vec!["DP-1".to_string(), "HDMI-A-1".to_string()];
        queue
            .enqueue(7, PathBuf::from("/tmp/shot.png"), &outputs)
            .expect("enqueue succeeds");

        assert!(queue.has_pending_for_output("DP-1"));
        assert!(queue.has_pending_for_output("HDMI-A-1"));

        let done = queue.record_output_results("DP-1", &[(PathBuf::from("/tmp/shot-DP-1.png"), Ok(None))]);
        assert!(done.is_empty());
        assert!(!queue.has_pending_for_output("DP-1"));
        assert!(queue.has_pending_for_output("HDMI-A-1"));

        let done = queue.record_output_results(
            "HDMI-A-1",
            &[(PathBuf::from("/tmp/shot-HDMI-A-1.png"), Ok(None))],
        );
        assert_eq!(
            done,
            vec![(7, "ok /tmp/shot-DP-1.png /tmp/shot-HDMI-A-1.png".to_string())]
        );
        assert!(!queue.has_any_pending());
    }

    #[test]
    fn queue_propagates_error_and_disconnect() {
        let mut queue = ScreenshotQueue::default();
        let outputs = vec!["DP-1".to_string()];
        queue
            .enqueue(3, PathBuf::from("/tmp/a.png"), &outputs)
            .expect("enqueue succeeds");

        let done = queue.remove_output("DP-1");
        assert_eq!(done, vec![(3, "err output DP-1 disconnected".to_string())]);
    }

    #[test]
    fn save_rgba_png_preserves_channels_and_orientation() {
        let mut path = std::env::temp_dir();
        path.push(format!("favor-comp-test-shot-{}.png", std::process::id()));

        // 2x2 RGBA image:
        // top-left: red, top-right: green, bottom-left: blue, bottom-right: white.
        let rgba: [u8; 16] = [
            255, 0, 0, 255, 0, 255, 0, 255, // row 0 (top)
            0, 0, 255, 255, 255, 255, 255, 255, // row 1 (bottom)
        ];

        save_rgba_png(&path, 2, 2, &rgba).expect("save PNG");
        let bytes = std::fs::read(&path).expect("read PNG");
        let _ = std::fs::remove_file(&path);

        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .expect("decode PNG")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(decoded.get_pixel(0, 1).0, [0, 0, 255, 255]);
        assert_eq!(decoded.get_pixel(1, 1).0, [255, 255, 255, 255]);
    }

    #[test]
    fn pixman_offscreen_capture_preserves_colors_and_orientation() {
        use smithay::{
            backend::renderer::element::{
                solid::{SolidColorBuffer, SolidColorRenderElement},
                Kind,
            },
            output::{Mode, PhysicalProperties, Subpixel},
            utils::Point,
        };

        let mut renderer = PixmanRenderer::new().expect("create PixmanRenderer");
        let output = Output::new(
            "test-pixman".to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Test".into(),
                model: "Test".into(),
            },
        );
        let mode = Mode {
            size: (16, 16).into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), Some(Transform::Normal), None, Some((0, 0).into()));
        output.set_preferred(mode);

        let red_buf = SolidColorBuffer::new((4, 4), [1.0, 0.0, 0.0, 1.0]);
        let blue_buf = SolidColorBuffer::new((4, 4), [0.0, 0.0, 1.0, 1.0]);
        let elements = vec![
            SolidColorRenderElement::from_buffer(
                &red_buf,
                Point::from((0, 0)),
                Scale::from(1.0),
                1.0,
                Kind::Unspecified,
            ),
            SolidColorRenderElement::from_buffer(
                &blue_buf,
                Point::from((12, 12)),
                Scale::from(1.0),
                1.0,
                Kind::Unspecified,
            ),
        ];

        // Clear color is green [0, 255, 0, 255].
        let clear = Color32F::new(0.0, 1.0, 0.0, 1.0);
        let mut path = std::env::temp_dir();
        path.push(format!("favor-comp-pixman-shot-{}.png", std::process::id()));

        let results = capture_output_to_paths(&mut renderer, &output, &elements, clear, std::slice::from_ref(&path));
        assert_eq!(results.len(), 1);
        assert!(results[0].1.is_ok(), "capture failed: {:?}", results[0].1);

        let bytes = std::fs::read(&path).expect("read PNG");
        let _ = std::fs::remove_file(&path);
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .expect("decode PNG")
            .to_rgba8();

        assert_eq!(decoded.dimensions(), (16, 16));
        // Top-left red square: verifies R/B channel order and top-to-bottom orientation.
        assert_eq!(decoded.get_pixel(1, 1).0, [255, 0, 0, 255]);
        // Bottom-right blue square: verifies B channel and bottom orientation.
        assert_eq!(decoded.get_pixel(14, 14).0, [0, 0, 255, 255]);
        // Uncovered top-right corner: verifies clear color (green).
        assert_eq!(decoded.get_pixel(14, 1).0, [0, 255, 0, 255]);
    }

    #[test]
    fn resolve_screenshots_dir_uses_xdg_user_dirs_and_fallback() {
        let home = Path::new("/home/tester");

        let ru_dirs = "# XDG dirs\nXDG_PICTURES_DIR=\"$HOME/Изображения\"\n";
        assert_eq!(
            resolve_screenshots_dir(home, Some(ru_dirs), "ru"),
            PathBuf::from("/home/tester/Изображения/Снимки экрана")
        );

        let uk_dirs = "XDG_PICTURES_DIR=\"$HOME/Зображення\"\n";
        assert_eq!(
            resolve_screenshots_dir(home, Some(uk_dirs), "uk"),
            PathBuf::from("/home/tester/Зображення/Знімки екрана")
        );

        let en_dirs = "XDG_PICTURES_DIR=\"$HOME/Pictures\"\n";
        assert_eq!(
            resolve_screenshots_dir(home, Some(en_dirs), "en"),
            PathBuf::from("/home/tester/Pictures/Screenshots")
        );

        assert_eq!(
            resolve_screenshots_dir(home, None, "ru"),
            PathBuf::from("/home/tester/Изображения/Снимки экрана")
        );
        assert_eq!(
            resolve_screenshots_dir(home, None, "uk"),
            PathBuf::from("/home/tester/Зображення/Знімки екрана")
        );
        assert_eq!(
            resolve_screenshots_dir(home, None, "en"),
            PathBuf::from("/home/tester/Pictures/Screenshots")
        );

        assert_eq!(
            format_screenshot_filename("ru", 2026, 12, 7, 20, 15, 3),
            "Снимок экрана от 2026-12-07 20-15-03.png"
        );
        assert_eq!(
            format_screenshot_filename("en", 2026, 12, 7, 20, 15, 3),
            "Screenshot from 2026-12-07 20-15-03.png"
        );
        assert_eq!(
            format_screenshot_filename("uk", 2026, 12, 7, 20, 15, 3),
            "Знімок екрана з 2026-12-07 20-15-03.png"
        );
    }

    #[test]
    fn a_large_picture_is_made_small_evenly() {
        let (w, h) = (2600, 1300);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [if i % 2 == 0 { 100 } else { 200 }, 50, 0, 255]).collect();
        let p = Picture::of(w, h, &rgba).unwrap();
        assert!(p.width <= 1280 && p.width * 3 <= w && p.rgba.len() == (p.width * p.height * 4) as usize);
        assert!((130..=170).contains(&p.rgba[0]) && p.rgba[1] == 50 && p.rgba[3] == 255);
        assert!(Picture::of(0, 5, &[]).is_none());
        assert_eq!(Picture::of(1, 1, &[200, 100, 0, 51]).unwrap().rgba, [40, 20, 0, 51]);
    }

    #[test]
    fn crop_rgba_extracts_clamped_subregion() {
        // 2x2 RGBA image: [R, G; B, W]
        let rgba: [u8; 16] = [
            255, 0, 0, 255, 0, 255, 0, 255,
            0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let (w, h, cropped) = crop_rgba(&rgba, 2, 2, 1, 1, 5, 5).expect("valid clamped crop");
        assert_eq!((w, h), (1, 1));
        assert_eq!(cropped, vec![255, 255, 255, 255]);
        assert!(crop_rgba(&rgba, 2, 2, 10, 10, 2, 2).is_none());
    }
}
