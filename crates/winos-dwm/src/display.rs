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

// ==================== Public Blit Types ====================

/// A client window's RGBA/XRGB buffer ready to be composited onto the output screen.
pub struct BlitWindow<'a> {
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

struct MappedScanout {
    _file: File,
    ptr: *mut u8,
    map_len: usize,
    stride_bytes: usize,
    drm_fb_id: u32,
    drm_handle: u32,
    is_drm: bool,
}

// SAFETY: DisplaySurface owns the mmap'd scanout exclusively on the compositor thread.
unsafe impl Send for MappedScanout {}

impl Drop for MappedScanout {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.map_len > 0 {
            unsafe {
                libc::munmap(self.ptr as *mut libc::c_void, self.map_len);
            }
        }
        if self.is_drm && self.drm_handle != 0 {
            let mut destroy = DrmModeDestroyDumb {
                handle: self.drm_handle,
            };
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
            if let Some(surface) = Self::try_open_drm(Path::new(&card_path), &drv) {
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
        }
    }

    fn try_open_drm(path: &Path, driver: &str) -> Option<Self> {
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
        let mut chosen: Option<(u8, u32, Vec<u32>, u32, DrmModeModeInfo)> = None;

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
                chosen = Some((prio, conn_id, enc_list, conn.encoder_id, best));
            }
        }

        let Some((_, chosen_conn_id, enc_list, active_enc_id, chosen_mode)) = chosen else {
            return None;
        };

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

        // 4. Create 32bpp dumb buffer, attach as KMS FB, mmap
        let width = chosen_mode.hdisplay as u32;
        let height = chosen_mode.vdisplay as u32;
        let mut dumb = DrmModeCreateDumb {
            width,
            height,
            bpp: 32,
            ..Default::default()
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB as _, &mut dumb) } < 0 {
            return None;
        }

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
            return None;
        }

        let mut map_req = DrmModeMapDumb {
            handle: dumb.handle,
            pad: 0,
            offset: 0,
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB as _, &mut map_req) } < 0 {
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
            return None;
        }

        // 5. Commit modeset (SETCRTC)
        let conn_arr = [chosen_conn_id];
        let mut crtc = DrmModeCrtc {
            set_connectors_ptr: conn_arr.as_ptr() as u64,
            count_connectors: 1,
            crtc_id,
            fb_id: fb_cmd.fb_id,
            x: 0,
            y: 0,
            gamma_size: 0,
            mode_valid: 1,
            mode: chosen_mode,
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_SETCRTC as _, &mut crtc) } < 0 {
            unsafe {
                libc::munmap(ptr, dumb.size as usize);
            }
            return None;
        }

        let vt_guard = VtGraphicsGuard::acquire();
        let wallpaper = generate_aurora_wallpaper(width, height);
        let refresh_mhz = (chosen_mode.vrefresh.max(60) as i32) * 1000;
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
            scanout: Some(MappedScanout {
                _file: file,
                ptr: ptr as *mut u8,
                map_len: dumb.size as usize,
                stride_bytes: dumb.pitch as usize,
                drm_fb_id: fb_cmd.fb_id,
                drm_handle: dumb.handle,
                is_drm: true,
            }),
            _vt_guard: Some(vt_guard),
        };
        surf.present();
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
                ptr: ptr as *mut u8,
                map_len: smem_len,
                stride_bytes: line_length,
                drm_fb_id: 0,
                drm_handle: 0,
                is_drm: false,
            }),
            _vt_guard: Some(vt_guard),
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
            let mut drm_clips: Vec<DrmClipRect> = Vec::with_capacity(clamped.len() + 2);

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
                self.present_rect_no_dirty(rx0 as u32, ry0 as u32, rx1 as u32, ry1 as u32);
                drm_clips.push(DrmClipRect {
                    x1: rx0 as u16,
                    y1: ry0 as u16,
                    x2: rx1 as u16,
                    y2: ry1 as u16,
                });
            }
            if let Some((ox0, oy0, ox1, oy1)) = prev_cursor {
                if ox1 > ox0 && oy1 > oy0 {
                    self.present_rect_no_dirty(ox0 as u32, oy0 as u32, ox1 as u32, oy1 as u32);
                    drm_clips.push(DrmClipRect {
                        x1: ox0 as u16,
                        y1: oy0 as u16,
                        x2: ox1 as u16,
                        y2: oy1 as u16,
                    });
                }
            }
            if let Some((nx0, ny0, nx1, ny1)) = self.last_cursor_rect {
                if nx1 > nx0 && ny1 > ny0 {
                    self.present_rect_no_dirty(nx0 as u32, ny0 as u32, nx1 as u32, ny1 as u32);
                    drm_clips.push(DrmClipRect {
                        x1: nx0 as u16,
                        y1: ny0 as u16,
                        x2: nx1 as u16,
                        y2: ny1 as u16,
                    });
                }
            }
            self.flush_drm_clips(&drm_clips);
            return;
        }

        // Full-screen composite path
        if !covered {
            self.backbuffer.copy_from_slice(&self.wallpaper);
        }

        for win in windows {
            if win.draw_shadow && !(win.x == 0 && win.y == 0 && win.width >= sw && win.height >= sh)
            {
                self.draw_soft_shadow(win.x, win.y, win.width, win.height);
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

    fn flush_drm_clips(&self, clips: &[DrmClipRect]) {
        if clips.is_empty() {
            return;
        }
        if let Some(ref scan) = self.scanout {
            if scan.is_drm {
                let mut dirty = DrmModeFbDirtyCmd {
                    fb_id: scan.drm_fb_id,
                    flags: 0,
                    color: 0,
                    num_clips: clips.len() as u32,
                    clips_ptr: clips.as_ptr() as u64,
                };
                unsafe {
                    libc::ioctl(
                        scan._file.as_raw_fd(),
                        DRM_IOCTL_MODE_DIRTYFB as _,
                        &mut dirty,
                    );
                }
            }
        }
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
        let sw = self.width as i32;
        let sh = self.height as i32;
        let mut clips: Vec<DrmClipRect> = Vec::with_capacity(2);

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
            return;
        }

        if let Some((ox0, oy0, ox1, oy1)) = self.last_cursor_rect {
            if ox1 > ox0 && oy1 > oy0 {
                let stride = self.width as usize;
                for y in oy0 as usize..oy1 as usize {
                    let s = y * stride + ox0 as usize;
                    let e = y * stride + ox1 as usize;
                    self.backbuffer[s..e].copy_from_slice(&self.scene_cache[s..e]);
                }
                self.present_rect_no_dirty(ox0 as u32, oy0 as u32, ox1 as u32, oy1 as u32);
                clips.push(DrmClipRect {
                    x1: ox0 as u16,
                    y1: oy0 as u16,
                    x2: ox1 as u16,
                    y2: oy1 as u16,
                });
            }
        }

        if let Some((nx0, ny0, nx1, ny1)) = new_rect {
            cursor_renderer.blit_into(&mut self.backbuffer, sw, sh, cursor.0, cursor.1);
            self.last_cursor_rect = new_rect;
            if nx1 > nx0 && ny1 > ny0 {
                self.present_rect_no_dirty(nx0 as u32, ny0 as u32, nx1 as u32, ny1 as u32);
                clips.push(DrmClipRect {
                    x1: nx0 as u16,
                    y1: ny0 as u16,
                    x2: nx1 as u16,
                    y2: ny1 as u16,
                });
            }
        } else {
            self.last_cursor_rect = None;
        }

        if !clips.is_empty() {
            if let Some(ref scan) = self.scanout {
                if scan.is_drm {
                    let mut dirty = DrmModeFbDirtyCmd {
                        fb_id: scan.drm_fb_id,
                        flags: 0,
                        color: 0,
                        num_clips: clips.len() as u32,
                        clips_ptr: clips.as_ptr() as u64,
                    };
                    unsafe {
                        libc::ioctl(
                            scan._file.as_raw_fd(),
                            DRM_IOCTL_MODE_DIRTYFB as _,
                            &mut dirty,
                        );
                    }
                }
            }
        }
    }

    fn present_rect_no_dirty(&self, x0: u32, y0: u32, x1: u32, y1: u32) {
        let Some(ref scan) = self.scanout else {
            return;
        };
        let copy_bytes = ((x1 - x0) as usize) * 4;
        let w = self.width as usize;
        for y in y0 as usize..y1 as usize {
            let src_start = y * w + x0 as usize;
            let dst_off = y * scan.stride_bytes + (x0 as usize) * 4;
            if dst_off + copy_bytes > scan.map_len {
                break;
            }
            unsafe {
                ptr::copy_nonoverlapping(
                    self.backbuffer.as_ptr().add(src_start) as *const u8,
                    scan.ptr.add(dst_off),
                    copy_bytes,
                );
            }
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
        let (cx0, cy0, cx1, cy1) = clip;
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
        let Some(ref scan) = self.scanout else {
            return;
        };
        let row_bytes = (self.width as usize) * 4;
        let total_bytes = row_bytes * (self.height as usize);
        if scan.stride_bytes == row_bytes && total_bytes <= scan.map_len {
            // Single contiguous streaming memcpy into Write-Combining VRAM
            unsafe {
                ptr::copy_nonoverlapping(
                    self.backbuffer.as_ptr() as *const u8,
                    scan.ptr,
                    total_bytes,
                );
            }
        } else {
            for y in 0..self.height as usize {
                let src_start = y * (self.width as usize);
                let dst_off = y * scan.stride_bytes;
                if dst_off + row_bytes > scan.map_len {
                    break;
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        self.backbuffer.as_ptr().add(src_start) as *const u8,
                        scan.ptr.add(dst_off),
                        row_bytes,
                    );
                }
            }
        }

        if scan.is_drm {
            let clip = DrmClipRect {
                x1: 0,
                y1: 0,
                x2: self.width as u16,
                y2: self.height as u16,
            };
            let mut dirty = DrmModeFbDirtyCmd {
                fb_id: scan.drm_fb_id,
                flags: 0,
                color: 0,
                num_clips: 1,
                clips_ptr: (&clip as *const DrmClipRect) as u64,
            };
            unsafe {
                libc::ioctl(
                    scan._file.as_raw_fd(),
                    DRM_IOCTL_MODE_DIRTYFB as _,
                    &mut dirty,
                );
            }
        }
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
