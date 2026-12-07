//! Pure-Rust Hardware Display Backend & Software Compositor for `winos-dwm`.
//!
//! Automatically initializes:
//! 1. **Linux DRM/KMS Dumb-Buffer Modesetting** (`/dev/dri/card0` / `card1`) — works directly on
//!    `virtio-gpu`, `bochs-drm`, `simpledrm`, Intel, and AMD without C `libdrm` headers.
//! 2. **Linux Framebuffer (`fbdev`)** (`/dev/fb0`) fallback via `FBIOGET_VSCREENINFO` + `mmap`.
//! 3. **Offscreen Memory** backend for headless mode and deterministic pixel verification tests.

use crate::cursor::CursorRenderer;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::ptr;

// ==================== Exact Linux x86_64 DRM/KMS UAPI ====================

const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = 0xc040_64a0;
const DRM_IOCTL_MODE_GETCONNECTOR: libc::c_ulong = 0xc050_64a7;
const DRM_IOCTL_MODE_GETENCODER: libc::c_ulong = 0xc014_64a6;
const DRM_IOCTL_MODE_SETCRTC: libc::c_ulong = 0xc068_64a2;
const DRM_IOCTL_MODE_CREATE_DUMB: libc::c_ulong = 0xc020_64b2;
const DRM_IOCTL_MODE_MAP_DUMB: libc::c_ulong = 0xc010_64b3;
const DRM_IOCTL_MODE_DESTROY_DUMB: libc::c_ulong = 0xc004_64b4;
const DRM_IOCTL_MODE_ADDFB: libc::c_ulong = 0xc01c_64ae;
const DRM_IOCTL_MODE_DIRTYFB: libc::c_ulong = 0xc018_64b1;
const DRM_IOCTL_MODE_PAGE_FLIP: libc::c_ulong = 0xc018_64b0;
const DRM_MODE_PAGE_FLIP_EVENT: u32 = 0x01;

const DRM_MODE_CONNECTED: u32 = 1;
const DRM_MODE_TYPE_PREFERRED: u32 = 1 << 3;

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
const KDSETMODE: libc::c_ulong = 0x4B3A;
const KD_TEXT: libc::c_ulong = 0x00;
const KD_GRAPHICS: libc::c_ulong = 0x01;

/// Switches the active Linux virtual console (`/dev/tty0` / `/dev/tty1`) into `KD_GRAPHICS`
/// mode and disables `fbcon` cursor blinking so kernel text/blinking cursors NEVER bleed
/// over the DRM/KMS or fbdev Wayland compositor output. Restores `KD_TEXT` on clean exit.
struct VtGraphicsGuard {
    tty: Option<File>,
}

impl VtGraphicsGuard {
    fn acquire() -> Self {
        let _ = std::fs::write("/sys/class/graphics/fbcon/cursor_blink", "0\n");
        let _ = std::fs::write("/proc/sys/kernel/printk", "0 0 0 0\n");
        for dev in ["/dev/tty0", "/dev/tty1"] {
            if let Ok(mut f) = OpenOptions::new().read(true).write(true).open(dev) {
                let _ = f.write_all(b"\x1b[?25l\x1b[2J\x1b[H");
                let _ = f.flush();
                let rc = unsafe { libc::ioctl(f.as_raw_fd(), KDSETMODE as _, KD_GRAPHICS) };
                if rc == 0 {
                    return Self { tty: Some(f) };
                }
            }
        }
        Self { tty: None }
    }
}

impl Drop for VtGraphicsGuard {
    fn drop(&mut self) {
        if let Some(ref mut f) = self.tty {
            unsafe {
                let _ = libc::ioctl(f.as_raw_fd(), KDSETMODE as _, KD_TEXT);
            }
            let _ = f.write_all(b"\x1b[?25h");
            let _ = f.flush();
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeCardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DrmModeModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

impl Default for DrmModeModeInfo {
    fn default() -> Self {
        Self {
            clock: 0,
            hdisplay: 0,
            hsync_start: 0,
            hsync_end: 0,
            htotal: 0,
            hskew: 0,
            vdisplay: 0,
            vsync_start: 0,
            vsync_end: 0,
            vtotal: 0,
            vscan: 0,
            vrefresh: 0,
            flags: 0,
            type_: 0,
            name: [0; 32],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeGetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeGetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeCreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeMapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeDestroyDumb {
    handle: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeFbCmd {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DrmModeCrtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: DrmModeModeInfo,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmClipRect {
    x1: u16,
    y1: u16,
    x2: u16,
    y2: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeFbDirtyCmd {
    fb_id: u32,
    flags: u32,
    color: u32,
    num_clips: u32,
    clips_ptr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeCrtcPageFlip {
    crtc_id: u32,
    fb_id: u32,
    flags: u32,
    reserved: u32,
    user_data: u64,
}

// ==================== Public Blit Types ====================

/// A client window's RGBA/XRGB buffer ready to be composited onto the output screen.
pub struct BlitWindow<'a> {
    /// Visible frame (x, y, w, h) when the buffer also carries client-side shadows.
    pub frame: Option<(i32, i32, i32, i32)>,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub opaque: bool,
    pub draw_shadow: bool,
    pub pixels_argb: &'a [u32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayBackendKind {
    DrmKms,
    Fbdev,
    Memory,
}

/// One mapped scanout buffer (a DRM dumb buffer with its KMS framebuffer, or the fbdev map).
struct ScanBuf {
    ptr: *mut u8,
    map_len: usize,
    fb_id: u32,
    handle: u32,
}

/// Screen rectangle in pixels: (x0, y0, x1, y1), exclusive right/bottom edges.
type Rect = (u32, u32, u32, u32);

struct MappedScanout {
    _file: File,
    bufs: Vec<ScanBuf>,
    stride_bytes: usize,
    is_drm: bool,
    crtc_id: u32,
    conn_id: u32,
    mode: DrmModeModeInfo,
    /// Index of the buffer currently scanned out (or queued to be).
    front: usize,
    /// Double buffering with vblank-synced page flips. When the driver refuses flips we fall
    /// back to drawing into the visible buffer and announcing damage via DIRTYFB.
    flip_ok: bool,
    flip_pending: bool,
    /// Damage drawn into the other buffer by the previous frame (it must be repeated there).
    prev_rects: Vec<Rect>,
}

// SAFETY: DisplaySurface owns the mmap'd scanout exclusively on the compositor thread.
unsafe impl Send for MappedScanout {}

impl Drop for MappedScanout {
    fn drop(&mut self) {
        for b in &self.bufs {
            if !b.ptr.is_null() && b.map_len > 0 {
                unsafe {
                    libc::munmap(b.ptr as *mut libc::c_void, b.map_len);
                }
            }
            if self.is_drm && b.handle != 0 {
                let mut destroy = DrmModeDestroyDumb { handle: b.handle };
                unsafe {
                    libc::ioctl(
                        self._file.as_raw_fd(),
                        DRM_IOCTL_MODE_DESTROY_DUMB as _,
                        &mut destroy,
                    );
                }
            }
        }
    }
}

impl MappedScanout {
    fn fd(&self) -> i32 {
        self._file.as_raw_fd()
    }

    /// Waits up to `timeout_ms` for the pending page flip to complete.
    fn wait_flip(&mut self, timeout_ms: i32) -> bool {
        if !self.flip_pending {
            return true;
        }
        let mut pfd = libc::pollfd {
            fd: self.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let rc = unsafe { libc::poll(&mut pfd, 1, left.as_millis() as i32) };
            if rc > 0 {
                let mut buf = [0u8; 1024];
                let n = unsafe { libc::read(self.fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if n > 0 {
                    // Any DRM event here is the flip completion (we request no others).
                    self.flip_pending = false;
                    return true;
                }
            }
            if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
        }
    }

    fn copy_rects(&self, idx: usize, src: &[u32], width: u32, rects: &[Rect]) {
        let b = &self.bufs[idx];
        let w = width as usize;
        for &(x0, y0, x1, y1) in rects {
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let copy_bytes = ((x1 - x0) as usize) * 4;
            if self.stride_bytes == w * 4 && x0 == 0 && x1 == width {
                let off = (y0 as usize) * self.stride_bytes;
                let len = ((y1 - y0) as usize) * self.stride_bytes;
                if off + len <= b.map_len {
                    unsafe {
                        ptr::copy_nonoverlapping(
                            src.as_ptr().add(y0 as usize * w) as *const u8,
                            b.ptr.add(off),
                            len,
                        );
                    }
                    continue;
                }
            }
            for y in y0 as usize..y1 as usize {
                let src_start = y * w + x0 as usize;
                let dst_off = y * self.stride_bytes + (x0 as usize) * 4;
                if dst_off + copy_bytes > b.map_len || src_start + (x1 - x0) as usize > src.len() {
                    break;
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        src.as_ptr().add(src_start) as *const u8,
                        b.ptr.add(dst_off),
                        copy_bytes,
                    );
                }
            }
        }
    }

    fn dirtyfb(&self, rects: &[Rect]) {
        if !self.is_drm || rects.is_empty() {
            return;
        }
        let clips: Vec<DrmClipRect> = rects
            .iter()
            .map(|&(x0, y0, x1, y1)| DrmClipRect {
                x1: x0 as u16,
                y1: y0 as u16,
                x2: x1 as u16,
                y2: y1 as u16,
            })
            .collect();
        let mut dirty = DrmModeFbDirtyCmd {
            fb_id: self.bufs[self.front].fb_id,
            flags: 0,
            color: 0,
            num_clips: clips.len() as u32,
            clips_ptr: clips.as_ptr() as u64,
        };
        unsafe {
            libc::ioctl(self.fd(), DRM_IOCTL_MODE_DIRTYFB as _, &mut dirty);
        }
    }

    /// Leaves double buffering: shows buffer 0 with the full frame and keeps using DIRTYFB.
    fn fall_back_to_dirtyfb(&mut self, src: &[u32], width: u32, height: u32, why: &str) {
        eprintln!("[winos-dwm] Page flips disabled ({why}); using DIRTYFB front-buffer mode");
        self.flip_ok = false;
        self.flip_pending = false;
        self.front = 0;
        self.copy_rects(0, src, width, &[(0, 0, width, height)]);
        let conn_arr = [self.conn_id];
        let mut crtc = DrmModeCrtc {
            set_connectors_ptr: conn_arr.as_ptr() as u64,
            count_connectors: 1,
            crtc_id: self.crtc_id,
            fb_id: self.bufs[0].fb_id,
            x: 0,
            y: 0,
            gamma_size: 0,
            mode_valid: 1,
            mode: self.mode,
        };
        unsafe {
            libc::ioctl(self.fd(), DRM_IOCTL_MODE_SETCRTC as _, &mut crtc);
        }
    }

    /// Puts `rects` of `src` on screen.
    fn commit(&mut self, src: &[u32], width: u32, height: u32, rects: &[Rect]) {
        if rects.is_empty() {
            return;
        }
        if self.flip_ok && self.bufs.len() == 2 {
            if self.flip_pending && !self.wait_flip(250) {
                self.fall_back_to_dirtyfb(src, width, height, "flip event timed out");
                return;
            }
            let back = 1 - self.front;
            let prev = std::mem::take(&mut self.prev_rects);
            self.copy_rects(back, src, width, &prev);
            self.copy_rects(back, src, width, rects);
            let mut flip = DrmModeCrtcPageFlip {
                crtc_id: self.crtc_id,
                fb_id: self.bufs[back].fb_id,
                flags: DRM_MODE_PAGE_FLIP_EVENT,
                reserved: 0,
                user_data: 0,
            };
            let rc = unsafe { libc::ioctl(self.fd(), DRM_IOCTL_MODE_PAGE_FLIP as _, &mut flip) };
            if rc == 0 {
                self.front = back;
                self.flip_pending = true;
                self.prev_rects = rects.to_vec();
            } else {
                let err = std::io::Error::last_os_error();
                self.fall_back_to_dirtyfb(src, width, height, &format!("PAGE_FLIP: {err}"));
            }
            return;
        }
        let front = self.front;
        self.copy_rects(front, src, width, rects);
        self.dirtyfb(rects);
    }
}

/// Frame timing counters, printed to the compositor log every 10 seconds.
#[derive(Default)]
struct FrameStats {
    since: Option<std::time::Instant>,
    frames: u32,
    cursor_frames: u32,
    total_us: u64,
    max_us: u64,
}

/// Hardware or offscreen display surface managed by `winos-dwm`.
pub struct DisplaySurface {
    pub kind: DisplayBackendKind,
    pub driver_name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: i32,
    wallpaper: Vec<u32>,
    scene_cache: Vec<u32>,
    backbuffer: Vec<u32>,
    last_cursor_rect: Option<(i32, i32, i32, i32)>,
    scanout: Option<MappedScanout>,
    _vt_guard: Option<VtGraphicsGuard>,
    stats: FrameStats,
    pending_rects: Vec<Rect>,
    /// Modes offered by the connected monitor (DRM only).
    pub modes: Vec<ModeInfo>,
}

/// A display mode of the connected monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeInfo {
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    pub preferred: bool,
    pub current: bool,
}

/// Creates a 32bpp dumb buffer, registers it as a KMS framebuffer and maps it.
fn create_dumb_fb(fd: i32, width: u32, height: u32) -> Option<(ScanBuf, u32)> {
    let mut dumb = DrmModeCreateDumb {
        width,
        height,
        bpp: 32,
        ..Default::default()
    };
    if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB as _, &mut dumb) } < 0 {
        return None;
    }
    let destroy = |h: u32| {
        let mut d = DrmModeDestroyDumb { handle: h };
        unsafe {
            libc::ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB as _, &mut d);
        }
    };
    let mut fb_cmd = DrmModeFbCmd {
        fb_id: 0,
        width,
        height,
        pitch: dumb.pitch,
        bpp: 32,
        depth: 24,
        handle: dumb.handle,
    };
    if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_ADDFB as _, &mut fb_cmd) } < 0 {
        destroy(dumb.handle);
        return None;
    }
    let mut map_req = DrmModeMapDumb {
        handle: dumb.handle,
        pad: 0,
        offset: 0,
    };
    if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB as _, &mut map_req) } < 0 {
        destroy(dumb.handle);
        return None;
    }
    let ptr = unsafe {
        libc::mmap(
            ptr::null_mut(),
            dumb.size as usize,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            map_req.offset as libc::off_t,
        )
    };
    if ptr == libc::MAP_FAILED {
        destroy(dumb.handle);
        return None;
    }
    Some((
        ScanBuf {
            ptr: ptr as *mut u8,
            map_len: dumb.size as usize,
            fb_id: fb_cmd.fb_id,
            handle: dumb.handle,
        },
        dumb.pitch,
    ))
}

fn drm_card_driver(card_name: &str) -> String {
    let link = format!("/sys/class/drm/{card_name}/device/driver");
    std::fs::read_link(link)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "drm".to_string())
}

impl DisplaySurface {
    /// Automatically probes DRM/KMS (`/dev/dri/card0..3`, preferring real hardware GPU drivers
    /// `i915`/`xe`/`amdgpu`/`nouveau`/`virtio-gpu` ahead of `simpledrm`) -> `/dev/fb0` -> Memory.
    pub fn open_auto(fallback_w: u32, fallback_h: u32) -> Self {
        Self::open_auto_with_mode(fallback_w, fallback_h, None)
    }

    /// Like [`open_auto`], preferring the `(width, height, refresh_hz)` mode when available
    /// (`refresh_hz` 0 = any).
    pub fn open_auto_with_mode(fallback_w: u32, fallback_h: u32, want: Option<(u32, u32, u32)>) -> Self {
        let mut cards: Vec<(u8, String, String)> = Vec::new();
        for idx in 0..4 {
            let name = format!("card{idx}");
            let path = format!("/dev/dri/{name}");
            if Path::new(&path).exists() {
                let drv = drm_card_driver(&name);
                let prio = if drv.contains("simple") { 1 } else { 0 };
                cards.push((prio, path, drv));
            }
        }
        cards.sort_by_key(|(prio, path, _)| (*prio, path.clone()));

        for (_, card_path, drv) in cards {
            if let Some(surface) = Self::try_open_drm(Path::new(&card_path), &drv, want) {
                return surface;
            }
        }
        if Path::new("/dev/fb0").exists() {
            if let Some(surface) = Self::try_open_fbdev(Path::new("/dev/fb0")) {
                return surface;
            }
        }
        Self::new_memory(fallback_w, fallback_h)
    }

    /// Creates an offscreen memory display (for headless operation and E2E pixel tests).
    pub fn new_memory(width: u32, height: u32) -> Self {
        let wallpaper = generate_aurora_wallpaper(width, height);
        Self {
            kind: DisplayBackendKind::Memory,
            driver_name: "memory".to_string(),
            width,
            height,
            refresh_mhz: 60_000,
            scene_cache: wallpaper.clone(),
            backbuffer: wallpaper.clone(),
            wallpaper,
            last_cursor_rect: None,
            scanout: None,
            _vt_guard: None,
            stats: FrameStats::default(),
            pending_rects: Vec::new(),
            modes: Vec::new(),
        }
    }

    fn try_open_drm(path: &Path, driver: &str, want: Option<(u32, u32, u32)>) -> Option<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
        let fd = file.as_raw_fd();

        // 1. Query resource counts
        let mut res = DrmModeCardRes::default();
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES as _, &mut res) } < 0 {
            return None;
        }
        if res.count_connectors == 0 || res.count_crtcs == 0 {
            return None;
        }

        let mut fbs = vec![0u32; res.count_fbs.max(1) as usize];
        let mut crtcs = vec![0u32; res.count_crtcs as usize];
        let mut connectors = vec![0u32; res.count_connectors as usize];
        let mut encoders = vec![0u32; res.count_encoders.max(1) as usize];

        res.fb_id_ptr = fbs.as_mut_ptr() as u64;
        res.crtc_id_ptr = crtcs.as_mut_ptr() as u64;
        res.connector_id_ptr = connectors.as_mut_ptr() as u64;
        res.encoder_id_ptr = encoders.as_mut_ptr() as u64;

        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES as _, &mut res) } < 0 {
            return None;
        }

        // 2. Find best connected connector (prefer built-in laptop eDP=14 / LVDS=7 panel!)
        let mut chosen: Option<(u8, u32, Vec<u32>, u32, DrmModeModeInfo, Vec<DrmModeModeInfo>)> = None;

        for &conn_id in &connectors {
            let mut conn = DrmModeGetConnector {
                connector_id: conn_id,
                ..Default::default()
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR as _, &mut conn) } < 0 {
                continue;
            }
            if conn.connection != DRM_MODE_CONNECTED || conn.count_modes == 0 {
                continue;
            }

            let mut modes = vec![DrmModeModeInfo::default(); conn.count_modes as usize];
            let mut encs = vec![0u32; conn.count_encoders.max(1) as usize];
            let mut props = vec![0u32; conn.count_props.max(1) as usize];
            let mut prop_vals = vec![0u64; conn.count_props.max(1) as usize];

            conn.modes_ptr = modes.as_mut_ptr() as u64;
            conn.encoders_ptr = encs.as_mut_ptr() as u64;
            conn.props_ptr = props.as_mut_ptr() as u64;
            conn.prop_values_ptr = prop_vals.as_mut_ptr() as u64;

            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR as _, &mut conn) } < 0 {
                continue;
            }

            let best = modes
                .iter()
                .copied()
                .find(|m| (m.type_ & DRM_MODE_TYPE_PREFERRED) != 0)
                .unwrap_or(modes[0]);
            if best.hdisplay == 0 || best.vdisplay == 0 {
                continue;
            }
            let enc_list: Vec<u32> = encs
                .into_iter()
                .take(conn.count_encoders as usize)
                .filter(|&e| e != 0)
                .collect();
            let prio = if conn.connector_type == 14 || conn.connector_type == 7 {
                0
            } else {
                1
            };
            if chosen.as_ref().map(|c| prio < c.0).unwrap_or(true) {
                chosen = Some((prio, conn_id, enc_list, conn.encoder_id, best, modes.clone()));
            }
        }

        let Some((_, chosen_conn_id, enc_list, active_enc_id, preferred_mode, all_modes)) = chosen else {
            return None;
        };
        // A mode requested in display.conf wins when the monitor supports it.
        let chosen_mode = want
            .and_then(|(w, h, hz)| {
                all_modes.iter().copied().find(|m| {
                    m.hdisplay as u32 == w
                        && m.vdisplay as u32 == h
                        && (hz == 0 || m.vrefresh == hz)
                })
            })
            .unwrap_or(preferred_mode);
        let mut mode_list: Vec<ModeInfo> = Vec::new();
        for m in &all_modes {
            if m.hdisplay == 0 || m.vdisplay == 0 || m.vrefresh == 0 {
                continue;
            }
            let mi = ModeInfo {
                width: m.hdisplay as u32,
                height: m.vdisplay as u32,
                refresh: m.vrefresh,
                preferred: (m.type_ & DRM_MODE_TYPE_PREFERRED) != 0,
                current: m.hdisplay == chosen_mode.hdisplay
                    && m.vdisplay == chosen_mode.vdisplay
                    && m.vrefresh == chosen_mode.vrefresh,
            };
            if !mode_list.iter().any(|x| x.width == mi.width && x.height == mi.height && x.refresh == mi.refresh) {
                mode_list.push(mi);
            }
        }

        // 3. Resolve a valid CRTC id across active/available encoders
        let mut crtc_id = crtcs[0];
        let mut probe_encs = Vec::new();
        if active_enc_id != 0 {
            probe_encs.push(active_enc_id);
        }
        for e in enc_list {
            if !probe_encs.contains(&e) {
                probe_encs.push(e);
            }
        }
        'enc_loop: for eid in probe_encs {
            let mut enc = DrmModeGetEncoder {
                encoder_id: eid,
                ..Default::default()
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETENCODER as _, &mut enc) } == 0 {
                if enc.crtc_id != 0 {
                    crtc_id = enc.crtc_id;
                    break 'enc_loop;
                } else if enc.possible_crtcs != 0 {
                    for (idx, &cid) in crtcs.iter().enumerate() {
                        if (enc.possible_crtcs & (1 << idx)) != 0 {
                            crtc_id = cid;
                            break 'enc_loop;
                        }
                    }
                }
            }
        }

        // 4. Two 32bpp dumb buffers attached as KMS framebuffers (double buffering)
        let width = chosen_mode.hdisplay as u32;
        let height = chosen_mode.vdisplay as u32;
        let (first, pitch) = create_dumb_fb(fd, width, height)?;
        let mut bufs = vec![first];
        if let Some((second, pitch2)) = create_dumb_fb(fd, width, height) {
            if pitch2 == pitch {
                bufs.push(second);
            }
        }

        let vt_guard = VtGraphicsGuard::acquire();
        let wallpaper = generate_aurora_wallpaper(width, height);
        let refresh_mhz = (chosen_mode.vrefresh.max(60) as i32) * 1000;
        let flip_ok = bufs.len() == 2 && std::env::var("WINOS_DWM_NO_FLIP").is_err();
        let scan = MappedScanout {
            _file: file,
            bufs,
            stride_bytes: pitch as usize,
            is_drm: true,
            crtc_id,
            conn_id: chosen_conn_id,
            mode: chosen_mode,
            front: 0,
            flip_ok,
            flip_pending: false,
            prev_rects: Vec::new(),
        };
        // Both buffers start with the full frame so page flips never show stale content.
        for i in 0..scan.bufs.len() {
            scan.copy_rects(i, &wallpaper, width, &[(0, 0, width, height)]);
        }

        // 5. Commit modeset (SETCRTC)
        let conn_arr = [chosen_conn_id];
        let mut crtc = DrmModeCrtc {
            set_connectors_ptr: conn_arr.as_ptr() as u64,
            count_connectors: 1,
            crtc_id,
            fb_id: scan.bufs[0].fb_id,
            x: 0,
            y: 0,
            gamma_size: 0,
            mode_valid: 1,
            mode: chosen_mode,
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_SETCRTC as _, &mut crtc) } < 0 {
            return None;
        }
        println!(
            "[winos-dwm] Scanout: {} buffer(s), {}",
            scan.bufs.len(),
            if scan.flip_ok { "vblank page flips" } else { "DIRTYFB" }
        );

        let mut surf = Self {
            kind: DisplayBackendKind::DrmKms,
            driver_name: format!("{driver}, {}", path.display()),
            width,
            height,
            refresh_mhz,
            scene_cache: wallpaper.clone(),
            backbuffer: wallpaper.clone(),
            wallpaper,
            last_cursor_rect: None,
            scanout: Some(scan),
            _vt_guard: Some(vt_guard),
            stats: FrameStats::default(),
            pending_rects: Vec::new(),
            modes: Vec::new(),
        };
        surf.modes = mode_list;
        Some(surf)
    }

    fn try_open_fbdev(path: &Path) -> Option<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
        let fd = file.as_raw_fd();

        // Raw byte buffers matching verified x86_64 struct sizes:
        // fb_var_screeninfo = 160 bytes (xres@0, yres@4, bpp@24)
        // fb_fix_screeninfo = 80 bytes (smem_len@24, line_length@48)
        let mut var_buf = [0u8; 160];
        let mut fix_buf = [0u8; 80];
        if unsafe { libc::ioctl(fd, FBIOGET_VSCREENINFO as _, var_buf.as_mut_ptr()) } < 0 {
            return None;
        }
        if unsafe { libc::ioctl(fd, FBIOGET_FSCREENINFO as _, fix_buf.as_mut_ptr()) } < 0 {
            return None;
        }

        let width = u32::from_ne_bytes(var_buf[0..4].try_into().ok()?);
        let height = u32::from_ne_bytes(var_buf[4..8].try_into().ok()?);
        let bpp = u32::from_ne_bytes(var_buf[24..28].try_into().ok()?);
        let smem_len = u32::from_ne_bytes(fix_buf[24..28].try_into().ok()?) as usize;
        let line_length = u32::from_ne_bytes(fix_buf[48..52].try_into().ok()?) as usize;

        if width == 0 || height == 0 || bpp != 32 || smem_len == 0 {
            return None;
        }

        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                smem_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }

        let vt_guard = VtGraphicsGuard::acquire();
        let wallpaper = generate_aurora_wallpaper(width, height);
        let mut surf = Self {
            kind: DisplayBackendKind::Fbdev,
            driver_name: "fbdev".to_string(),
            width,
            height,
            refresh_mhz: 60_000,
            scene_cache: wallpaper.clone(),
            backbuffer: wallpaper.clone(),
            wallpaper,
            last_cursor_rect: None,
            scanout: Some(MappedScanout {
                _file: file,
                bufs: vec![ScanBuf {
                    ptr: ptr as *mut u8,
                    map_len: smem_len,
                    fb_id: 0,
                    handle: 0,
                }],
                stride_bytes: line_length,
                is_drm: false,
                crtc_id: 0,
                conn_id: 0,
                mode: DrmModeModeInfo::default(),
                front: 0,
                flip_ok: false,
                flip_pending: false,
                prev_rects: Vec::new(),
            }),
            _vt_guard: Some(vt_guard),
            stats: FrameStats::default(),
            pending_rects: Vec::new(),
            modes: Vec::new(),
        };
        surf.present();
        Some(surf)
    }

    /// Renders wallpaper + all visible Wayland windows in Z-order + sculpted cursor
    /// (with animated liquid metaball busy droplet when active), then presents.
    pub fn composite_frame(
        &mut self,
        windows: &[BlitWindow<'_>],
        cursor: (i32, i32),
        show_cursor: bool,
        cursor_renderer: &CursorRenderer,
    ) {
        self.composite_frame_damaged(windows, None, cursor, show_cursor, cursor_renderer);
    }

    /// High-speed damage-aware compositor: when `damage_rects` is `Some` and covers only part
    /// of the screen (e.g. button hover, typing, clock tick, dock wave), only those tight
    /// rectangles (plus old/new cursor bounds) are blitted into `backbuffer`, `scene_cache`,
    /// PCIe VRAM `scanout`, and `DRM_IOCTL_MODE_DIRTYFB`!
    pub fn composite_frame_damaged(
        &mut self,
        windows: &[BlitWindow<'_>],
        damage_rects: Option<&[(i32, i32, i32, i32)]>,
        cursor: (i32, i32),
        show_cursor: bool,
        cursor_renderer: &CursorRenderer,
    ) {
        let t0 = std::time::Instant::now();
        self.composite_frame_damaged_inner(windows, damage_rects, cursor, show_cursor, cursor_renderer);
        self.note_frame(t0, false);
    }

    fn composite_frame_damaged_inner(
        &mut self,
        windows: &[BlitWindow<'_>],
        damage_rects: Option<&[(i32, i32, i32, i32)]>,
        cursor: (i32, i32),
        show_cursor: bool,
        cursor_renderer: &CursorRenderer,
    ) {
        let sw = self.width as i32;
        let sh = self.height as i32;

        // Normalize & clamp damage rects; fall back to full-frame when empty or >= 65% screen area
        let mut clamped: Vec<(i32, i32, i32, i32)> = Vec::new();
        let mut use_partial = false;
        if let Some(rects) = damage_rects {
            if !rects.is_empty() {
                let mut total_area: u64 = 0;
                for &(rx0, ry0, rx1, ry1) in rects {
                    let x0 = rx0.clamp(0, sw);
                    let y0 = ry0.clamp(0, sh);
                    let x1 = rx1.clamp(0, sw);
                    let y1 = ry1.clamp(0, sh);
                    if x1 > x0 && y1 > y0 {
                        total_area += (x1 - x0) as u64 * (y1 - y0) as u64;
                        clamped.push((x0, y0, x1, y1));
                    }
                }
                let screen_area = (sw.max(1) as u64) * (sh.max(1) as u64);
                // If too many tiny rects, merge into bounding box so clip overhead stays tiny
                if clamped.len() > 8 {
                    let mut ux0 = sw;
                    let mut uy0 = sh;
                    let mut ux1 = 0;
                    let mut uy1 = 0;
                    for &(x0, y0, x1, y1) in &clamped {
                        ux0 = ux0.min(x0);
                        uy0 = uy0.min(y0);
                        ux1 = ux1.max(x1);
                        uy1 = uy1.max(y1);
                    }
                    clamped.clear();
                    if ux1 > ux0 && uy1 > uy0 {
                        total_area = (ux1 - ux0) as u64 * (uy1 - uy0) as u64;
                        clamped.push((ux0, uy0, ux1, uy1));
                    }
                }
                if !clamped.is_empty() && total_area * 100 < screen_area * 65 {
                    use_partial = true;
                }
            }
        }

        // Fast-path: skip copying 8-16 MB wallpaper when a fullscreen opaque window covers (0,0,sw,sh)
        let covered = windows
            .first()
            .map(|w| w.opaque && w.x <= 0 && w.y <= 0 && w.x + w.width >= sw && w.y + w.height >= sh)
            .unwrap_or(false);

        if use_partial {
            let stride = self.width as usize;

            // 1. Restore previous cursor patch from scene_cache so stale cursor pixels vanish
            let prev_cursor = self.last_cursor_rect;
            if let Some((ox0, oy0, ox1, oy1)) = prev_cursor {
                if ox1 > ox0 && oy1 > oy0 {
                    for y in oy0 as usize..oy1 as usize {
                        let s = y * stride + ox0 as usize;
                        let e = y * stride + ox1 as usize;
                        self.backbuffer[s..e].copy_from_slice(&self.scene_cache[s..e]);
                    }
                }
            }

            // 2. Re-composite ONLY the damaged rectangles into backbuffer & scene_cache
            for &(rx0, ry0, rx1, ry1) in &clamped {
                if !covered {
                    for y in ry0 as usize..ry1 as usize {
                        let s = y * stride + rx0 as usize;
                        let e = y * stride + rx1 as usize;
                        self.backbuffer[s..e].copy_from_slice(&self.wallpaper[s..e]);
                    }
                }
                for win in windows {
                    self.blit_window_clipped(win, (rx0, ry0, rx1, ry1));
                }
                for y in ry0 as usize..ry1 as usize {
                    let s = y * stride + rx0 as usize;
                    let e = y * stride + rx1 as usize;
                    self.scene_cache[s..e].copy_from_slice(&self.backbuffer[s..e]);
                }
            }

            // 3. Blit cursor on top of backbuffer
            if show_cursor {
                cursor_renderer.blit_into(&mut self.backbuffer, sw, sh, cursor.0, cursor.1);
                let (x0, y0, x1, y1) = cursor_renderer.bounds_at(cursor.0, cursor.1);
                self.last_cursor_rect = Some((
                    x0.clamp(0, sw),
                    y0.clamp(0, sh),
                    x1.clamp(0, sw),
                    y1.clamp(0, sh),
                ));
            } else {
                self.last_cursor_rect = None;
            }

            // 4. Flush ONLY damaged rects + old/new cursor rects to VRAM
            for &(rx0, ry0, rx1, ry1) in &clamped {
                self.queue_rect(rx0 as u32, ry0 as u32, rx1 as u32, ry1 as u32);
            }
            if let Some((ox0, oy0, ox1, oy1)) = prev_cursor {
                if ox1 > ox0 && oy1 > oy0 {
                    self.queue_rect(ox0 as u32, oy0 as u32, ox1 as u32, oy1 as u32);
                }
            }
            if let Some((nx0, ny0, nx1, ny1)) = self.last_cursor_rect {
                if nx1 > nx0 && ny1 > ny0 {
                    self.queue_rect(nx0 as u32, ny0 as u32, nx1 as u32, ny1 as u32);
                }
            }
            self.flush_pending();
            return;
        }

        // Full-screen composite path
        if !covered {
            self.backbuffer.copy_from_slice(&self.wallpaper);
        }

        for win in windows {
            if win.draw_shadow && !(win.x == 0 && win.y == 0 && win.width >= sw && win.height >= sh)
            {
                let (sx, sy, sw2, sh2) = win.frame.unwrap_or((win.x, win.y, win.width, win.height));
                self.draw_soft_shadow(sx, sy, sw2, sh2);
            }
            self.blit_window_clipped(win, (0, 0, sw, sh));
        }

        // Snapshot cursor-free scene so mouse movement & droplet animation only touch tiny dirty rects!
        self.scene_cache.copy_from_slice(&self.backbuffer);

        if show_cursor {
            cursor_renderer.blit_into(&mut self.backbuffer, sw, sh, cursor.0, cursor.1);
            let (x0, y0, x1, y1) = cursor_renderer.bounds_at(cursor.0, cursor.1);
            self.last_cursor_rect = Some((
                x0.clamp(0, sw),
                y0.clamp(0, sh),
                x1.clamp(0, sw),
                y1.clamp(0, sh),
            ));
        } else {
            self.last_cursor_rect = None;
        }

        self.present();
    }

    /// Ultra-fast cursor-only update: restores the previous cursor/droplet patch from
    /// `scene_cache`, blits the updated sculpted cursor + liquid spinner, and flushes
    /// ONLY those tiny dirty rectangles to VRAM!
    pub fn update_cursor_only(
        &mut self,
        cursor: (i32, i32),
        show_cursor: bool,
        cursor_renderer: &CursorRenderer,
        force_redraw: bool,
    ) {
        let t0 = std::time::Instant::now();
        if self.update_cursor_only_inner(cursor, show_cursor, cursor_renderer, force_redraw) {
            self.note_frame(t0, true);
        }
    }

    fn update_cursor_only_inner(
        &mut self,
        cursor: (i32, i32),
        show_cursor: bool,
        cursor_renderer: &CursorRenderer,
        force_redraw: bool,
    ) -> bool {
        let sw = self.width as i32;
        let sh = self.height as i32;

        let new_rect = if show_cursor {
            let (x0, y0, x1, y1) = cursor_renderer.bounds_at(cursor.0, cursor.1);
            Some((
                x0.clamp(0, sw),
                y0.clamp(0, sh),
                x1.clamp(0, sw),
                y1.clamp(0, sh),
            ))
        } else {
            None
        };

        if !force_redraw && self.last_cursor_rect == new_rect {
            return false;
        }

        if let Some((ox0, oy0, ox1, oy1)) = self.last_cursor_rect {
            if ox1 > ox0 && oy1 > oy0 {
                let stride = self.width as usize;
                for y in oy0 as usize..oy1 as usize {
                    let s = y * stride + ox0 as usize;
                    let e = y * stride + ox1 as usize;
                    self.backbuffer[s..e].copy_from_slice(&self.scene_cache[s..e]);
                }
                self.queue_rect(ox0 as u32, oy0 as u32, ox1 as u32, oy1 as u32);
            }
        }

        if let Some((nx0, ny0, nx1, ny1)) = new_rect {
            cursor_renderer.blit_into(&mut self.backbuffer, sw, sh, cursor.0, cursor.1);
            self.last_cursor_rect = new_rect;
            if nx1 > nx0 && ny1 > ny0 {
                self.queue_rect(nx0 as u32, ny0 as u32, nx1 as u32, ny1 as u32);
            }
        } else {
            self.last_cursor_rect = None;
        }

        self.flush_pending();
        true
    }

    fn queue_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32) {
        let x1 = x1.min(self.width);
        let y1 = y1.min(self.height);
        if x1 > x0 && y1 > y0 {
            self.pending_rects.push((x0, y0, x1, y1));
        }
    }

    /// Sends all queued damage rectangles to the screen in one commit.
    fn flush_pending(&mut self) {
        let rects = std::mem::take(&mut self.pending_rects);
        if let Some(scan) = self.scanout.as_mut() {
            scan.commit(&self.backbuffer, self.width, self.height, &rects);
        }
        self.pending_rects = rects;
        self.pending_rects.clear();
    }

    fn note_frame(&mut self, started: std::time::Instant, cursor_only: bool) {
        let us = started.elapsed().as_micros() as u64;
        let st = &mut self.stats;
        let since = *st.since.get_or_insert_with(std::time::Instant::now);
        if cursor_only {
            st.cursor_frames += 1;
        } else {
            st.frames += 1;
        }
        st.total_us += us;
        st.max_us = st.max_us.max(us);
        if since.elapsed() >= std::time::Duration::from_secs(10) {
            let n = (st.frames + st.cursor_frames).max(1) as u64;
            let mode = match self.scanout.as_ref() {
                Some(s) if s.flip_ok => "flip",
                Some(s) if s.is_drm => "dirtyfb",
                Some(_) => "fbdev",
                None => "memory",
            };
            println!(
                "[winos-dwm] frames/10s: {} scene + {} cursor, present avg {:.1} ms, max {:.1} ms ({mode})",
                st.frames,
                st.cursor_frames,
                st.total_us as f64 / n as f64 / 1000.0,
                st.max_us as f64 / 1000.0
            );
            *st = FrameStats::default();
            st.since = Some(std::time::Instant::now());
        }
    }

    fn draw_soft_shadow(&mut self, wx: i32, wy: i32, ww: i32, wh: i32) {
        let sw = self.width as i32;
        let sh = self.height as i32;
        let pad = 10;
        let x0 = (wx - pad + 4).max(0);
        let y0 = (wy - pad + 6).max(0);
        let x1 = (wx + ww + pad + 4).min(sw);
        let y1 = (wy + wh + pad + 6).min(sh);

        for y in y0..y1 {
            let row_off = (y as usize) * (self.width as usize);
            let inside_y = y >= wy && y < wy + wh;
            for x in x0..x1 {
                if inside_y && x >= wx && x < wx + ww {
                    continue;
                }
                let dst = self.backbuffer[row_off + x as usize];
                let r = (((dst >> 16) & 0xFF) * 165) >> 8;
                let g = (((dst >> 8) & 0xFF) * 165) >> 8;
                let b = ((dst & 0xFF) * 165) >> 8;
                self.backbuffer[row_off + x as usize] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
            }
        }
    }

    fn blit_window_clipped(&mut self, win: &BlitWindow<'_>, clip: (i32, i32, i32, i32)) {
        if win.width <= 0 || win.height <= 0 {
            return;
        }
        let (mut cx0, mut cy0, mut cx1, mut cy1) = clip;
        if let Some((fx, fy, fw, fh)) = win.frame {
            cx0 = cx0.max(fx);
            cy0 = cy0.max(fy);
            cx1 = cx1.min(fx + fw);
            cy1 = cy1.min(fy + fh);
        }
        let dst_x0 = win.x.max(cx0).max(0);
        let dst_y0 = win.y.max(cy0).max(0);
        let dst_x1 = (win.x + win.width).min(cx1).min(self.width as i32);
        let dst_y1 = (win.y + win.height).min(cy1).min(self.height as i32);

        let copy_w = dst_x1 - dst_x0;
        let copy_h = dst_y1 - dst_y0;
        if copy_w <= 0 || copy_h <= 0 {
            return;
        }
        let src_x0 = dst_x0 - win.x;
        let src_y0 = dst_y0 - win.y;

        let stride = win.width as usize;
        let dst_stride = self.width as usize;

        for row in 0..copy_h {
            let sy = (src_y0 + row) as usize;
            let dy = (dst_y0 + row) as usize;
            let s_start = sy * stride + src_x0 as usize;
            let d_start = dy * dst_stride + dst_x0 as usize;
            let len = copy_w as usize;

            if s_start + len > win.pixels_argb.len() || d_start + len > self.backbuffer.len() {
                break;
            }

            if win.opaque {
                self.backbuffer[d_start..d_start + len]
                    .copy_from_slice(&win.pixels_argb[s_start..s_start + len]);
            } else {
                for i in 0..len {
                    let src = win.pixels_argb[s_start + i];
                    let a = (src >> 24) & 0xFF;
                    if a == 255 {
                        self.backbuffer[d_start + i] = src;
                    } else if a > 0 {
                        let dst = self.backbuffer[d_start + i];
                        let inv = 255 - a;
                        // Wayland ARGB8888 is premultiplied alpha
                        let sr = (src >> 16) & 0xFF;
                        let sg = (src >> 8) & 0xFF;
                        let sb = src & 0xFF;
                        let dr = (dst >> 16) & 0xFF;
                        let dg = (dst >> 8) & 0xFF;
                        let db = dst & 0xFF;
                        let r = (sr + ((dr * inv) >> 8)).min(255);
                        let g = (sg + ((dg * inv) >> 8)).min(255);
                        let b = (sb + ((db * inv) >> 8)).min(255);
                        self.backbuffer[d_start + i] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                    }
                }
            }
        }
    }

    /// Flushes `backbuffer` into the mapped DRM/fbdev scanout and triggers DRM DIRTYFB.
    pub fn present(&mut self) {
        let (w, h) = (self.width, self.height);
        self.queue_rect(0, 0, w, h);
        self.flush_pending();
    }

    /// Replaces the wallpaper with a frame published by the desktop shell
    /// (`WILIWP01`, width u32 LE, height u32 LE, then width*height XRGB u32 LE pixels).
    /// Returns false when the file is missing, malformed or sized for another resolution.
    pub fn load_wallpaper_file(&mut self, path: &Path) -> bool {
        let Ok(bytes) = std::fs::read(path) else {
            return false;
        };
        if bytes.len() < 16 || &bytes[0..8] != b"WILIWP01" {
            return false;
        }
        let w = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let h = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let n = (self.width as usize) * (self.height as usize);
        if w != self.width || h != self.height || bytes.len() < 16 + n * 4 {
            return false;
        }
        for (dst, src) in self.wallpaper.iter_mut().zip(bytes[16..16 + n * 4].chunks_exact(4)) {
            *dst = 0xFF00_0000 | u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
        }
        true
    }

    /// Frees the scanout buffers and the DRM device (before opening another mode).
    pub fn release_scanout(&mut self) {
        self.scanout = None;
    }

    /// Writes the composed screen (without cursor) in the `WILIWP01` raw format.
    pub fn dump_bgra(&self, path: &Path) -> std::io::Result<()> {
        let mut out = Vec::with_capacity(16 + self.scene_cache.len() * 4);
        out.extend_from_slice(b"WILIWP01");
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        for px in &self.scene_cache {
            out.extend_from_slice(&px.to_le_bytes());
        }
        std::fs::write(path, out)
    }

    /// Direct read-only access to the current composited XRGB8888 backbuffer.
    pub fn pixels(&self) -> &[u32] {
        &self.backbuffer
    }

    /// Dumps the current composited screen to a binary PPM image (`P6`).
    pub fn dump_ppm(&self, path: &Path) -> std::io::Result<()> {
        let mut f = File::create(path)?;
        write!(f, "P6\n{} {}\n255\n", self.width, self.height)?;
        let mut rgb = Vec::with_capacity(self.backbuffer.len() * 3);
        for &px in &self.backbuffer {
            rgb.push(((px >> 16) & 0xFF) as u8);
            rgb.push(((px >> 8) & 0xFF) as u8);
            rgb.push((px & 0xFF) as u8);
        }
        f.write_all(&rgb)
    }
}

/// Generates the signature WiLi OS Midnight Aurora wallpaper in XRGB8888.
fn generate_aurora_wallpaper(width: u32, height: u32) -> Vec<u32> {
    let mut buf = vec![0u32; (width as usize) * (height as usize)];
    let wf = width.max(1) as f32;
    let hf = height.max(1) as f32;

    for y in 0..height {
        let ny = y as f32 / hf;
        let row = (y as usize) * (width as usize);
        for x in 0..width {
            let nx = x as f32 / wf;
            // Deep midnight base gradient
            let mut r = 10.0 + 18.0 * ny + 12.0 * (1.0 - nx);
            let mut g = 16.0 + 26.0 * ny;
            let mut b = 34.0 + 48.0 * ny;

            // Sapphire glow top-left
            let d1 = ((nx - 0.22).powi(2) * 1.4 + (ny - 0.25).powi(2) * 2.1).sqrt();
            let g1 = (1.0 - d1 * 1.35).clamp(0.0, 1.0).powi(2);
            r += g1 * 26.0;
            g += g1 * 92.0;
            b += g1 * 175.0;

            // Violet-indigo aurora bottom-right
            let d2 = ((nx - 0.78).powi(2) * 1.3 + (ny - 0.72).powi(2) * 1.8).sqrt();
            let g2 = (1.0 - d2 * 1.3).clamp(0.0, 1.0).powi(2);
            r += g2 * 96.0;
            g += g2 * 44.0;
            b += g2 * 168.0;

            // Teal sheen center-right
            let d3 = ((nx - 0.62).powi(2) * 2.2 + (ny - 0.30).powi(2) * 2.6).sqrt();
            let g3 = (1.0 - d3 * 1.6).clamp(0.0, 1.0).powi(2);
            r += g3 * 14.0;
            g += g3 * 112.0;
            b += g3 * 135.0;

            let ri = (r as u32).min(255);
            let gi = (g as u32).min(255);
            let bi = (b as u32).min(255);
            buf[row + x as usize] = 0xFF00_0000 | (ri << 16) | (gi << 8) | bi;
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn drm_uapi_struct_sizes_match_linux_x86_64() {
        assert_eq!(size_of::<DrmModeCardRes>(), 64);
        assert_eq!(size_of::<DrmModeGetConnector>(), 80);
        assert_eq!(size_of::<DrmModeGetEncoder>(), 20);
        assert_eq!(size_of::<DrmModeCrtc>(), 104);
        assert_eq!(size_of::<DrmModeCreateDumb>(), 32);
        assert_eq!(size_of::<DrmModeMapDumb>(), 16);
        assert_eq!(size_of::<DrmModeDestroyDumb>(), 4);
        assert_eq!(size_of::<DrmModeFbCmd>(), 28);
        assert_eq!(size_of::<DrmModeFbDirtyCmd>(), 24);
        assert_eq!(size_of::<DrmModeModeInfo>(), 68);
    }

    #[test]
    fn partial_damage_composite_updates_only_damaged_region() {
        let mut surf = DisplaySurface::new_memory(64, 64);
        let cursor = CursorRenderer::new(Path::new("/tmp"));
        let mut win_px = vec![0xFF11_2233u32; 64 * 64];
        let win = BlitWindow {
            frame: None,
            x: 0,
            y: 0,
            width: 64,
            height: 64,
            opaque: true,
            draw_shadow: false,
            pixels_argb: &win_px,
        };
        surf.composite_frame(&[win], (0, 0), false, &cursor);
        assert_eq!(surf.pixels()[0], 0xFF11_2233);
        assert_eq!(surf.pixels()[20 * 64 + 20], 0xFF11_2233);

        // Mutate a small 8x8 patch at (16, 16) and outside at (0, 0),
        // then commit damage ONLY for (16..24, 16..24).
        win_px[0] = 0xFFFF_0000;
        for y in 16..24 {
            for x in 16..24 {
                win_px[y * 64 + x] = 0xFF00_FF88;
            }
        }
        let win2 = BlitWindow {
            frame: None,
            x: 0,
            y: 0,
            width: 64,
            height: 64,
            opaque: true,
            draw_shadow: false,
            pixels_argb: &win_px,
        };
        surf.composite_frame_damaged(&[win2], Some(&[(16, 16, 24, 24)]), (0, 0), false, &cursor);
        assert_eq!(surf.pixels()[20 * 64 + 20], 0xFF00_FF88);
        assert_eq!(surf.pixels()[0], 0xFF11_2233);
    }
}
