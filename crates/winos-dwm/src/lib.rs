//! Pure-Rust Wayland Display Server & Hardware Compositor for WiLi OS (`winos-dwm`).
//!
//! Advertises core Wayland globals (`wl_compositor`, `wl_shm`, `wl_output`,
//! `wl_seat`, `wl_data_device_manager`, and `xdg_wm_base`) over a real Unix
//! domain socket (`WAYLAND_DISPLAY`), maps real client `wl_shm` framebuffers,
//! delivers `evdev` keyboard/mouse events + a valid US+RU XKB keymap, manages
//! virtual workspaces & Windows Snap geometry, and composites all visible
//! windows directly onto Linux DRM/KMS (`/dev/dri/card0`) or `/dev/fb0`.

pub mod cursor;
pub mod display;
pub mod input;
pub mod keyboard;
pub mod shortcuts;
pub mod vnc;

use cursor::CursorRenderer;
use display::{BlitWindow, DisplaySurface};
use input::{
    InputEvent,
};
use std::collections::BTreeMap;
use std::os::unix::io::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use wayland_protocols::xdg::decoration::zv1::server::{
    zxdg_decoration_manager_v1::{self, ZxdgDecorationManagerV1},
    zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
};
use wayland_protocols::xdg::shell::server::{
    xdg_positioner::XdgPositioner,
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use wayland_server::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::WlCallback,
    wl_compositor::{self, WlCompositor},
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::{self, WlDataDeviceManager},
    wl_data_source::{self, WlDataSource},
    wl_keyboard::{self, KeyState, KeymapFormat, WlKeyboard},
    wl_output::{self, WlOutput},
    wl_pointer::{self, Axis, ButtonState, WlPointer},
    wl_region::{self, WlRegion},
    wl_seat::{self, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::{self, WlShmPool},
    wl_subcompositor::{self, WlSubcompositor},
    wl_subsurface::{self, WlSubsurface},
    wl_surface::{self, WlSurface},
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, GlobalDispatch, ListeningSocket, New, Resource,
};

const TOPBAR_HEIGHT: i32 = 34;
/// Number of virtual workspaces (kept in sync with the shell).
pub const WORKSPACES: usize = 4;

/// Compact valid XKB keymap (evdev keycodes, US + RU layout groups) delivered to Wayland clients.
const MINIMAL_XKB_KEYMAP: &str = r#"xkb_keymap {
xkb_keycodes "evdev" {
    minimum = 8; maximum = 255;
    <ESC> = 9; <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
    <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19; <AE11> = 20;
    <AE12> = 21; <BKSP> = 22; <TAB> = 23;
    <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28; <AD06> = 29;
    <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33; <AD11> = 34; <AD12> = 35;
    <RTRN> = 36; <LCTL> = 37;
    <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42; <AC06> = 43;
    <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47; <AC11> = 48; <TLDE> = 49;
    <LFSH> = 50; <BKSL> = 51;
    <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56; <AB06> = 57;
    <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61; <RTSH> = 62;
    <LALT> = 64; <SPCE> = 65; <CAPS> = 66;
    <FK01> = 67; <FK02> = 68; <FK03> = 69; <FK04> = 70;
    <RCTL> = 105; <RALT> = 108; <UP> = 111; <LEFT> = 113; <RGHT> = 114; <DOWN> = 116; <DELE> = 119;
};
xkb_types "complete" {
    virtual_modifiers NumLock,Alt,LevelThree;
    type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
    type "TWO_LEVEL" { modifiers = Shift; map[Shift] = Level2; level_name[Level1] = "Base"; level_name[Level2] = "Shift"; };
    type "ALPHABETIC" { modifiers = Shift+Lock; map[Shift] = Level2; map[Lock] = Level2; level_name[Level1] = "Base"; level_name[Level2] = "Caps"; };
};
xkb_compatibility "complete" {
    interpret Any+AnyOf(all) { action = SetMods(modifiers=modMapMods,clearLocks); };
};
xkb_symbols "winos_us_ru" {
    name[group1] = "English (US)";
    name[group2] = "Russian";
    key <ESC>  { [ Escape ] };
    key <AE01> { [ 1, exclam ] };       key <AE02> { [ 2, at ] };
    key <AE03> { [ 3, numbersign ] };   key <AE04> { [ 4, dollar ] };
    key <AE05> { [ 5, percent ] };      key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] };    key <AE08> { [ 8, asterisk ] };
    key <AE09> { [ 9, parenleft ] };    key <AE10> { [ 0, parenright ] };
    key <AE11> { [ minus, underscore ] }; key <AE12> { [ equal, plus ] };
    key <BKSP> { [ BackSpace ] };       key <TAB>  { [ Tab ] };
    key <AD01> { [ q, Q ], [ Cyrillic_shorti, Cyrillic_SHORTI ] };
    key <AD02> { [ w, W ], [ Cyrillic_tse, Cyrillic_TSE ] };
    key <AD03> { [ e, E ], [ Cyrillic_u, Cyrillic_U ] };
    key <AD04> { [ r, R ], [ Cyrillic_ka, Cyrillic_KA ] };
    key <AD05> { [ t, T ], [ Cyrillic_ie, Cyrillic_IE ] };
    key <AD06> { [ y, Y ], [ Cyrillic_en, Cyrillic_EN ] };
    key <AD07> { [ u, U ], [ Cyrillic_ghe, Cyrillic_GHE ] };
    key <AD08> { [ i, I ], [ Cyrillic_sha, Cyrillic_SHA ] };
    key <AD09> { [ o, O ], [ Cyrillic_shcha, Cyrillic_SHCHA ] };
    key <AD10> { [ p, P ], [ Cyrillic_ze, Cyrillic_ZE ] };
    key <AD11> { [ bracketleft, braceleft ], [ Cyrillic_ha, Cyrillic_HA ] };
    key <AD12> { [ bracketright, braceright ], [ Cyrillic_hardsign, Cyrillic_HARDSIGN ] };
    key <RTRN> { [ Return ] };
    key <AC01> { [ a, A ], [ Cyrillic_ef, Cyrillic_EF ] };
    key <AC02> { [ s, S ], [ Cyrillic_yeru, Cyrillic_YERU ] };
    key <AC03> { [ d, D ], [ Cyrillic_ve, Cyrillic_VE ] };
    key <AC04> { [ f, F ], [ Cyrillic_a, Cyrillic_A ] };
    key <AC05> { [ g, G ], [ Cyrillic_pe, Cyrillic_PE ] };
    key <AC06> { [ h, H ], [ Cyrillic_er, Cyrillic_ER ] };
    key <AC07> { [ j, J ], [ Cyrillic_o, Cyrillic_O ] };
    key <AC08> { [ k, K ], [ Cyrillic_el, Cyrillic_EL ] };
    key <AC09> { [ l, L ], [ Cyrillic_de, Cyrillic_DE ] };
    key <AC10> { [ semicolon, colon ], [ Cyrillic_zhe, Cyrillic_ZHE ] };
    key <AC11> { [ apostrophe, quotedbl ], [ Cyrillic_e, Cyrillic_E ] };
    key <BKSL> { [ backslash, bar ] };
    key <AB01> { [ z, Z ], [ Cyrillic_ya, Cyrillic_YA ] };
    key <AB02> { [ x, X ], [ Cyrillic_che, Cyrillic_CHE ] };
    key <AB03> { [ c, C ], [ Cyrillic_es, Cyrillic_ES ] };
    key <AB04> { [ v, V ], [ Cyrillic_em, Cyrillic_EM ] };
    key <AB05> { [ b, B ], [ Cyrillic_i, Cyrillic_I ] };
    key <AB06> { [ n, N ], [ Cyrillic_te, Cyrillic_TE ] };
    key <AB07> { [ m, M ], [ Cyrillic_softsign, Cyrillic_SOFTSIGN ] };
    key <AB08> { [ comma, less ], [ Cyrillic_be, Cyrillic_BE ] };
    key <AB09> { [ period, greater ], [ Cyrillic_yu, Cyrillic_YU ] };
    key <AB10> { [ slash, question ] };
    key <SPCE> { [ space ] };
    key <FK01> { [ F1 ] }; key <FK02> { [ F2 ] }; key <FK03> { [ F3 ] }; key <FK04> { [ F4 ] };
    key <UP>   { [ Up ] }; key <DOWN> { [ Down ] }; key <LEFT> { [ Left ] }; key <RGHT> { [ Right ] };
    key <DELE> { [ Delete ] };
    key <LFSH> { [ Shift_L ] };   key <RTSH> { [ Shift_R ] };
    key <LCTL> { [ Control_L ] }; key <RCTL> { [ Control_R ] };
    key <LALT> { [ Alt_L ] };     key <RALT> { [ Alt_R ] };
    modifier_map Shift   { <LFSH>, <RTSH> };
    modifier_map Control { <LCTL>, <RCTL> };
    modifier_map Mod1    { <LALT>, <RALT> };
};
};
"#;

#[derive(Debug, Error)]
pub enum DwmError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to bind Wayland listening socket: {0}")]
    Bind(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutGroup {
    Ru = 0,
    En = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSnap {
    Floating,
    LeftHalf,
    RightHalf,
    Maximized,
    DesktopShell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputGeometry {
    pub width: i32,
    pub height: i32,
    pub scale: i32,
    pub refresh_mhz: i32,
}

impl Default for OutputGeometry {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            scale: 1,
            refresh_mhz: 60_000,
        }
    }
}

/// Real `mmap`-backed Wayland `wl_shm_pool` memory region (supports dynamic `wl_shm_pool::resize`).
pub struct MappedShmPool {
    fd: OwnedFd,
    ptr: *const u8,
    len: usize,
}

// SAFETY: Read-only shared memory pool accessed under Mutex on the compositor thread.
unsafe impl Send for MappedShmPool {}
unsafe impl Sync for MappedShmPool {}

impl MappedShmPool {
    fn new(fd: OwnedFd, size: i32) -> Self {
        let mut pool = Self {
            fd,
            ptr: ptr::null(),
            len: 0,
        };
        pool.remap(size);
        pool
    }

    fn remap(&mut self, size: i32) {
        let new_len = size.max(0) as usize;
        if new_len == self.len && !self.ptr.is_null() {
            return;
        }
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr as *mut libc::c_void, self.len);
            }
            self.ptr = ptr::null();
            self.len = 0;
        }
        if new_len > 0 {
            let p = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    new_len,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    self.fd.as_raw_fd(),
                    0,
                )
            };
            if p != libc::MAP_FAILED {
                self.ptr = p as *const u8;
                self.len = new_len;
            }
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

impl Drop for MappedShmPool {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr as *mut libc::c_void, self.len);
            }
        }
    }
}

#[derive(Clone)]
pub struct ShmPoolInfo {
    pub mapped: Arc<Mutex<MappedShmPool>>,
}

#[derive(Clone)]
pub struct ShmBufferInfo {
    pub offset: i32,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub format: u32,
    pub pool: Arc<Mutex<MappedShmPool>>,
}

impl ShmBufferInfo {
    pub fn is_opaque(&self) -> bool {
        self.format == wl_shm::Format::Xrgb8888 as u32
    }

    /// Copies committed `wl_shm` pixel rows into `dst` (reusing the allocation whenever size
    /// matches!). When `damage` contains sub-rectangles covering part of the buffer, copies ONLY
    /// those damaged rectangles and returns `true`; otherwise copies the full surface (`false`).
    pub fn copy_pixels_into(
        &self,
        dst: &mut Vec<u32>,
        damage: &[(i32, i32, i32, i32)],
        keep_alpha: bool,
    ) -> bool {
        if self.width <= 0 || self.height <= 0 || self.stride < self.width * 4 {
            dst.clear();
            return false;
        }
        let Ok(guard) = self.pool.lock() else {
            return false;
        };
        let bytes = guard.as_slice();
        let base = self.offset.max(0) as usize;
        let w = self.width as usize;
        let h = self.height as usize;
        let stride = self.stride as usize;
        // The desktop shell renders with tiny-skia into an XRGB buffer but leaves real
        // (premultiplied) alpha in the top byte, so its wallpaper can come from the compositor.
        let opaque = self.is_opaque() && !keep_alpha;
        let needed = w * h;

        let full_copy = dst.len() != needed || damage.is_empty();
        if dst.len() != needed {
            dst.resize(needed, 0);
        }

        if !full_copy {
            let mut copied_any = false;
            let wi = self.width;
            let hi = self.height;
            for &(dx, dy, dw, dh) in damage {
                if dw <= 0 || dh <= 0 {
                    continue;
                }
                let x0 = dx.clamp(0, wi);
                let y0 = dy.clamp(0, hi);
                let x1 = dx.saturating_add(dw).clamp(0, wi);
                let y1 = dy.saturating_add(dh).clamp(0, hi);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                copied_any = true;
                let rw = (x1 - x0) as usize;
                let row_bytes = rw * 4;
                let ux0 = x0 as usize;
                for y in y0 as usize..y1 as usize {
                    let row_off = base + y * stride + ux0 * 4;
                    if row_off + row_bytes > bytes.len() {
                        break;
                    }
                    let d_off = y * w + ux0;
                    unsafe {
                        ptr::copy_nonoverlapping(
                            bytes.as_ptr().add(row_off),
                            dst.as_mut_ptr().add(d_off) as *mut u8,
                            row_bytes,
                        );
                    }
                    if opaque {
                        for px in &mut dst[d_off..d_off + rw] {
                            *px |= 0xFF00_0000;
                        }
                    }
                }
            }
            if copied_any {
                return true;
            }
        }

        let row_bytes = w * 4;
        if stride == row_bytes && base + h * row_bytes <= bytes.len() {
            unsafe {
                ptr::copy_nonoverlapping(
                    bytes.as_ptr().add(base),
                    dst.as_mut_ptr() as *mut u8,
                    h * row_bytes,
                );
            }
            if opaque {
                for px in dst.iter_mut() {
                    *px |= 0xFF00_0000;
                }
            }
        } else {
            for y in 0..h {
                let row_off = base + y * stride;
                if row_off + row_bytes > bytes.len() {
                    break;
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        bytes.as_ptr().add(row_off),
                        dst.as_mut_ptr().add(y * w) as *mut u8,
                        row_bytes,
                    );
                }
                if opaque {
                    for px in &mut dst[y * w..(y + 1) * w] {
                        *px |= 0xFF00_0000;
                    }
                }
            }
        }
        false
    }
}

pub struct SurfaceState {
    pub id: u32,
    pub wl_surface: WlSurface,
    pub attached_buffer: Option<(ShmBufferInfo, WlBuffer)>,
    pub commit_count: u64,
    pub pending_callbacks: Vec<WlCallback>,
    pub pending_damage: Vec<(i32, i32, i32, i32)>,
}

pub struct ManagedWindow {
    pub id: u32,
    pub surface_id: u32,
    pub wl_surface: Option<WlSurface>,
    pub title: String,
    pub app_id: String,
    pub workspace: usize,
    pub snap: WindowSnap,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub committed_buffer: Option<ShmBufferInfo>,
    pub committed_pixels: Vec<u32>,
    pub xdg_surface: XdgSurface,
    pub xdg_toplevel: XdgToplevel,
    /// `xdg_surface.set_window_geometry` (x, y, w, h in surface coordinates): the visible
    /// window inside a buffer that may also contain client-side shadows. With it, `x`/`y`
    /// are the screen position of that visible frame.
    pub geom: Option<(i32, i32, i32, i32)>,
}

impl ManagedWindow {
    /// Screen position of the buffer's top-left corner.
    pub fn origin(&self) -> (i32, i32) {
        match self.geom {
            Some((gx, gy, _, _)) => (self.x - gx, self.y - gy),
            None => (self.x, self.y),
        }
    }

    /// Visible frame on screen (x, y, w, h).
    pub fn frame(&self) -> (i32, i32, i32, i32) {
        match self.geom {
            Some((_, _, gw, gh)) => (self.x, self.y, gw, gh),
            None => (self.x, self.y, self.width, self.height),
        }
    }
}

#[derive(Default)]
struct WinOsClientData;

impl ClientData for WinOsClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// Core compositor state managed inside the Wayland event loop.
pub struct CompositorState {
    pub output: OutputGeometry,
    pub current_workspace: usize,
    pub layout_group: LayoutGroup,
    /// Real XKB keymap/state (None -> built-in US+RU keymap and manual group switching).
    pub xkb: Option<keyboard::Keyboard>,
    /// Global shortcuts (reloaded from shortcuts.conf).
    pub shortcuts: shortcuts::Shortcuts,
    /// Physical modifier keys currently held: ctrl, alt, shift, super.
    held: [bool; 4],
    /// Super went down and no other key followed yet (bare Super tap -> its action).
    super_tap: bool,
    /// Keys whose press triggered a shortcut; their release is not forwarded either.
    swallowed: Vec<u32>,
    /// Shell is recording a new shortcut: pass every key through untouched.
    pub capture_mode: bool,
    /// Commands for the desktop shell, drained by the main loop into its FIFO.
    pub shell_commands: Vec<String>,
    /// Print Screen pressed: the main loop dumps the next composed frame.
    pub screenshot_requested: bool,
    /// Bound wl_output resources (to announce mode changes).
    pub outputs: Vec<WlOutput>,
    pub surfaces: BTreeMap<u32, SurfaceState>,
    pub windows: Vec<ManagedWindow>,
    pub keyboards: Vec<WlKeyboard>,
    pub pointers: Vec<WlPointer>,
    pub focused_window_id: Option<u32>,
    pub pointer_entered_window_id: Option<u32>,
    /// wl_pointer objects that have received `enter` for `pointer_entered_window_id`.
    /// A client may bind several pointers (winit + sctk): every one must get `enter`.
    pub entered_pointers: Vec<WlPointer>,
    pub cursor_pos: (f64, f64),
    pub dragging_window: Option<(u32, i32, i32)>,
    pub dirty: bool,
    pub dirty_full: bool,
    pub dirty_rects: Vec<(i32, i32, i32, i32)>,
    pub pending_frame_callbacks: Vec<WlCallback>,
    pub dirty_cursor: bool,
    pub cursor_anim_dirty: bool,
    pub app_window_just_mapped: bool,
    next_id: AtomicU32,
    next_serial: AtomicU32,
}

impl CompositorState {
    pub fn new(output: OutputGeometry) -> Self {
        Self {
            output,
            current_workspace: 0,
            layout_group: LayoutGroup::Ru,
            shortcuts: shortcuts::Shortcuts::load(&winos_root()),
            held: [false; 4],
            super_tap: false,
            swallowed: Vec::new(),
            capture_mode: false,
            shell_commands: Vec::new(),
            screenshot_requested: false,
            outputs: Vec::new(),
            xkb: {
                let cfg = keyboard::InputConfig::load(&winos_root());
                let kb = keyboard::Keyboard::new(&cfg);
                if kb.is_none() {
                    eprintln!("[winos-dwm] libxkbcommon/XKB data unavailable, using built-in US+RU keymap");
                }
                kb
            },
            surfaces: BTreeMap::new(),
            windows: Vec::new(),
            keyboards: Vec::new(),
            pointers: Vec::new(),
            focused_window_id: None,
            pointer_entered_window_id: None,
            entered_pointers: Vec::new(),
            cursor_pos: (output.width as f64 * 0.5, output.height as f64 * 0.5),
            dragging_window: None,
            dirty: true,
            dirty_full: true,
            dirty_rects: Vec::new(),
            pending_frame_callbacks: Vec::new(),
            dirty_cursor: false,
            cursor_anim_dirty: false,
            app_window_just_mapped: false,
            next_id: AtomicU32::new(1),
            next_serial: AtomicU32::new(1),
        }
    }

    fn alloc_id(&self) -> u32 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn next_serial(&self) -> u32 {
        self.next_serial.fetch_add(1, Ordering::Relaxed)
    }

    /// Computes exact Windows Snap / Maximized / DesktopShell geometry.
    pub fn compute_snap_rect(&self, snap: WindowSnap) -> (i32, i32, i32, i32) {
        let usable_h = (self.output.height - TOPBAR_HEIGHT).max(200);
        match snap {
            WindowSnap::Floating => (
                ((self.output.width - 960) / 2).max(24),
                TOPBAR_HEIGHT + 32,
                960.min(self.output.width - 48).max(320),
                620.min(usable_h - 48).max(240),
            ),
            WindowSnap::LeftHalf => (0, TOPBAR_HEIGHT, self.output.width / 2, usable_h),
            WindowSnap::RightHalf => (
                self.output.width / 2,
                TOPBAR_HEIGHT,
                self.output.width - self.output.width / 2,
                usable_h,
            ),
            WindowSnap::Maximized => (0, TOPBAR_HEIGHT, self.output.width, usable_h),
            WindowSnap::DesktopShell => (0, 0, self.output.width, self.output.height),
        }
    }

    /// Snaps an external Wayland window and sends an `xdg_toplevel::configure` resize event.
    pub fn snap_window(&mut self, window_id: u32, snap: WindowSnap) -> bool {
        let (x, y, w, h) = self.compute_snap_rect(snap);
        let serial = self.next_serial();
        let Some(win) = self.windows.iter_mut().find(|w| w.id == window_id) else {
            return false;
        };
        win.snap = snap;
        win.x = x;
        win.y = y;
        win.width = w;
        win.height = h;

        let mut states = Vec::new();
        states.extend_from_slice(&(xdg_toplevel::State::Activated as u32).to_ne_bytes());
        if snap == WindowSnap::Maximized || snap == WindowSnap::DesktopShell {
            states.extend_from_slice(&(xdg_toplevel::State::Maximized as u32).to_ne_bytes());
        }
        win.xdg_toplevel.configure(w, h, states);
        win.xdg_surface.configure(serial);
        self.dirty = true;
        self.dirty_full = true;
        true
    }

    /// Switches active virtual workspace (0..=3).
    pub fn switch_workspace(&mut self, workspace: usize) {
        self.current_workspace = workspace.min(WORKSPACES - 1);
        self.dirty = true;
        self.dirty_full = true;
    }

    /// Returns windows on the currently active workspace (plus any DesktopShell backdrop) in Z-order.
    pub fn visible_windows(&self) -> Vec<&ManagedWindow> {
        self.windows
            .iter()
            .filter(|w| w.snap == WindowSnap::DesktopShell || w.workspace == self.current_workspace)
            .collect()
    }

    /// Cycles window focus (Alt+Tab) on the current workspace.
    pub fn cycle_focus(&mut self) -> Option<u32> {
        let first_idx = self
            .windows
            .iter()
            .position(|w| w.workspace == self.current_workspace && w.snap != WindowSnap::DesktopShell)?;
        let win = self.windows.remove(first_idx);
        let id = win.id;
        self.windows.push(win);
        self.set_keyboard_focus(Some(id));
        self.dirty = true;
        self.dirty_full = true;
        Some(id)
    }

    pub fn set_keyboard_focus(&mut self, window_id: Option<u32>) {
        let serial = self.next_serial();
        self.keyboards.retain(|kb| kb.is_alive());

        if let Some(old_id) = self.focused_window_id {
            if Some(old_id) != window_id {
                if let Some(old_surf) = self
                    .windows
                    .iter()
                    .find(|w| w.id == old_id)
                    .and_then(|w| w.wl_surface.clone())
                {
                    for kb in &self.keyboards {
                        if kb.client() == old_surf.client() {
                            kb.leave(serial, &old_surf);
                        }
                    }
                }
            }
        }

        self.focused_window_id = window_id;
        if let Some(new_id) = window_id {
            if let Some(pos) = self
                .windows
                .iter()
                .position(|w| w.id == new_id && w.snap != WindowSnap::DesktopShell)
            {
                let last_idx = self.windows.len() - 1;
                if pos != last_idx {
                    let win = self.windows.remove(pos);
                    self.windows.push(win);
                    self.dirty = true;
                    self.dirty_full = true;
                }
            }
            if let Some(new_surf) = self
                .windows
                .iter()
                .find(|w| w.id == new_id)
                .and_then(|w| w.wl_surface.clone())
            {
                let serial = self.next_serial();
                for kb in &self.keyboards {
                    if kb.client() == new_surf.client() {
                        kb.enter(serial, &new_surf, Vec::new());
                    }
                }
            }
        }
    }

    /// Modifier state for `wl_keyboard.modifiers`: XKB when available, else evdev-derived.
    fn wire_mods(&self, fallback_depressed: u32) -> (u32, u32, u32, u32) {
        match self.xkb.as_ref() {
            Some(x) => {
                let m = x.mods();
                (m.depressed, m.latched, m.locked, m.group)
            }
            None => (fallback_depressed, 0, 0, self.layout_group as u32),
        }
    }

    /// Sends the current modifiers/layout to every keyboard and publishes the active layout.
    pub fn broadcast_modifiers(&mut self) {
        self.shell_commands.push("layout".into());
        let (d, l, k, g) = self.wire_mods(0);
        let serial = self.next_serial();
        self.keyboards.retain(|kb| kb.is_alive());
        for kb in &self.keyboards {
            kb.modifiers(serial, d, l, k, g);
        }
        self.publish_input_state();
    }

    /// Writes `/run/wili-input-state` (`layout=<index>` and the layout names) for the shell.
    pub fn publish_input_state(&self) {
        let (names, group) = match self.xkb.as_ref() {
            Some(x) => (x.layout_names().join(","), x.mods().group),
            None => ("us,ru".to_string(), self.layout_group as u32),
        };
        let _ = std::fs::write(
            "/run/wili-input-state.tmp",
            format!("layout={group}\nnames={names}\n"),
        );
        let _ = std::fs::rename("/run/wili-input-state.tmp", "/run/wili-input-state");
    }

    /// Recompiles the keymap from `input.conf` and sends it to all clients.
    pub fn reload_keyboard(&mut self) {
        let cfg = keyboard::InputConfig::load(&winos_root());
        let Some(kb) = keyboard::Keyboard::new(&cfg) else {
            eprintln!("[winos-dwm] Failed to compile keymap for layouts {:?}", cfg.layouts);
            return;
        };
        println!("[winos-dwm] Keyboard layouts: {}", kb.layout_names().join(", "));
        let text = kb.keymap_text().to_string();
        self.xkb = Some(kb);
        self.keyboards.retain(|kb| kb.is_alive());
        for kb in &self.keyboards {
            if let Some((fd, size)) = create_keymap_memfd(&text) {
                kb.keymap(KeymapFormat::XkbV1, fd.as_fd(), size);
            }
        }
        self.broadcast_modifiers();
    }

    /// Applies a new output size/refresh: tells clients and re-fits shell/maximized windows.
    pub fn set_output_mode(&mut self, width: i32, height: i32, refresh_mhz: i32) {
        self.output.width = width;
        self.output.height = height;
        self.output.refresh_mhz = refresh_mhz;
        self.outputs.retain(|o| o.is_alive());
        for o in &self.outputs {
            o.mode(
                wl_output::Mode::Current | wl_output::Mode::Preferred,
                width,
                height,
                refresh_mhz,
            );
            o.done();
        }
        let refit: Vec<(u32, WindowSnap)> = self
            .windows
            .iter()
            .filter(|w| w.snap != WindowSnap::Floating)
            .map(|w| (w.id, w.snap))
            .collect();
        for (id, snap) in refit {
            self.snap_window(id, snap);
        }
        self.dirty = true;
        self.dirty_full = true;
    }

    /// Global shortcut handling. Returns true when the key event was consumed.
    fn handle_shortcut_key(&mut self, code: u32, pressed: bool) -> bool {
        let c = code as u16;
        let slot = match c {
            29 | 97 => Some(0),
            56 | 100 => Some(1),
            42 | 54 => Some(2),
            shortcuts::KEY_LEFTMETA | shortcuts::KEY_RIGHTMETA => Some(3),
            _ => None,
        };
        if let Some(i) = slot {
            self.held[i] = pressed;
        }
        if self.capture_mode {
            self.super_tap = false;
            return false;
        }
        if !pressed {
            if let Some(pos) = self.swallowed.iter().position(|&k| k == code) {
                self.swallowed.remove(pos);
                return true;
            }
            // Bare Super tap (pressed and released alone).
            if slot == Some(3) && self.super_tap {
                self.super_tap = false;
                let bare = shortcuts::Combo { sup: true, ..Default::default() };
                if let Some(action) = self.shortcuts.lookup(bare).map(str::to_string) {
                    self.fire_action(&action);
                }
            }
            return false;
        }
        if slot == Some(3) {
            self.super_tap = !self.held[0] && !self.held[1] && !self.held[2];
            return false;
        }
        if slot.is_some() {
            self.super_tap = false;
            return false;
        }
        self.super_tap = false;
        if let Some((_, action)) = shortcuts::FIXED_KEYS.iter().find(|(k, _)| *k == c) {
            self.fire_action(action);
            self.swallowed.push(code);
            return true;
        }
        let combo = shortcuts::Combo {
            ctrl: self.held[0],
            alt: self.held[1],
            shift: self.held[2],
            sup: self.held[3],
            key: c,
        };
        if let Some(action) = self.shortcuts.lookup(combo).map(str::to_string) {
            self.fire_action(&action);
            self.swallowed.push(code);
            return true;
        }
        false
    }

    /// Focused application window (not the desktop shell), if any.
    fn focused_app_window(&self) -> Option<u32> {
        let id = self.focused_window_id?;
        let w = self.windows.iter().find(|w| w.id == id)?;
        (w.snap != WindowSnap::DesktopShell && w.workspace == self.current_workspace).then_some(id)
    }

    /// Runs a shortcut action: window actions apply to a focused app window directly,
    /// everything else goes to the desktop shell.
    pub fn fire_action(&mut self, action: &str) {
        let ws_target = match action {
            "ws_1" => Some(0),
            "ws_2" => Some(1),
            "ws_3" => Some(2),
            "ws_4" => Some(3),
            "ws_prev" => Some(self.current_workspace.saturating_sub(1)),
            "ws_next" => Some((self.current_workspace + 1).min(WORKSPACES - 1)),
            _ => None,
        };
        if let Some(ws) = ws_target {
            self.switch_workspace(ws);
            self.shell_commands.push(format!("ws {ws}"));
            return;
        }
        if action == "layout_next" {
            self.next_keyboard_layout();
            return;
        }
        if action == "screenshot" {
            self.screenshot_requested = true;
            return;
        }
        if let Some(id) = self.focused_app_window() {
            match action {
                "close" => {
                    if let Some(w) = self.windows.iter().find(|w| w.id == id) {
                        w.xdg_toplevel.close();
                    }
                    return;
                }
                "maximize" => {
                    self.snap_window(id, WindowSnap::Maximized);
                    return;
                }
                "restore" => {
                    self.snap_window(id, WindowSnap::Floating);
                    return;
                }
                "snap_left" => {
                    self.snap_window(id, WindowSnap::LeftHalf);
                    return;
                }
                "snap_right" => {
                    self.snap_window(id, WindowSnap::RightHalf);
                    return;
                }
                "move_ws_prev" | "move_ws_next" => {
                    let ws = if action == "move_ws_prev" {
                        self.current_workspace.saturating_sub(1)
                    } else {
                        (self.current_workspace + 1).min(WORKSPACES - 1)
                    };
                    if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
                        w.workspace = ws;
                    }
                    self.switch_workspace(ws);
                    self.shell_commands.push(format!("ws {ws}"));
                    return;
                }
                "switch_window" => {
                    self.cycle_focus();
                    return;
                }
                _ => {}
            }
        }
        self.shell_commands.push(action.to_string());
    }

    /// Handles a command line from the shell (`/run/wili-dwm.fifo`).
    pub fn handle_shell_command(&mut self, line: &str) {
        let mut it = line.split_whitespace();
        match (it.next(), it.next()) {
            (Some("workspace"), Some(n)) => {
                if let Ok(n) = n.parse::<usize>() {
                    self.switch_workspace(n);
                }
            }
            (Some("layout_next"), _) => self.next_keyboard_layout(),
            (Some("layout"), Some(n)) => {
                if let (Ok(n), Some(x)) = (n.parse::<u32>(), self.xkb.as_mut()) {
                    x.set_layout(n);
                    self.broadcast_modifiers();
                }
            }
            (Some("capture"), Some(v)) => self.capture_mode = v == "on",
            (Some("reload_shortcuts"), _) => {
                self.shortcuts = shortcuts::Shortcuts::load(&winos_root());
            }
            _ => {}
        }
    }

    /// Switches to the next keyboard layout (indicator click / fallback hotkey).
    pub fn next_keyboard_layout(&mut self) {
        if let Some(x) = self.xkb.as_mut() {
            x.next_layout();
            self.broadcast_modifiers();
        } else {
            self.toggle_keyboard_layout();
            self.publish_input_state();
        }
    }

    /// Toggles global keyboard layout (`RU` ↔ `EN`) and broadcasts `wl_keyboard::modifiers`.
    pub fn toggle_keyboard_layout(&mut self) -> LayoutGroup {
        self.layout_group = match self.layout_group {
            LayoutGroup::Ru => LayoutGroup::En,
            LayoutGroup::En => LayoutGroup::Ru,
        };
        let serial = self.next_serial();
        let group = self.layout_group as u32;
        self.keyboards.retain(|kb| kb.is_alive());
        for kb in &self.keyboards {
            kb.modifiers(serial, 0, 0, 0, group);
        }
        self.layout_group
    }

    /// Routes an `evdev` hardware input event (global hotkeys, pointer, keyboard) to Wayland clients.
    pub fn handle_input_event(&mut self, ev: InputEvent, alt_down: bool, shift_down: bool, mods: u32, time_ms: u32) {
        match ev {
            InputEvent::Key { code, pressed } => {
                let prev_group = self.xkb.as_ref().map(|x| x.mods().group);
                if let Some(x) = self.xkb.as_mut() {
                    x.update_key(code, pressed);
                    if std::env::var_os("WILI_DEBUG_KEYS").is_some() || std::path::Path::new("/run/wili-debug-keys").exists() {
                        let m = x.mods();
                        println!("[winos-dwm] key {code} {} -> mods {:?}", if pressed { "down" } else { "up" }, m);
                    }
                }
                if prev_group.is_some() && prev_group != self.xkb.as_ref().map(|x| x.mods().group) {
                    self.broadcast_modifiers();
                }
                if self.handle_shortcut_key(code, pressed) {
                    return;
                }
                let _ = (alt_down, shift_down);

                // Auto-focus top visible window if nothing is focused yet
                if self.focused_window_id.is_none() {
                    if let Some(top_id) = self.windows.last().map(|w| w.id) {
                        self.set_keyboard_focus(Some(top_id));
                    }
                }

                // Forward key + modifiers to focused Wayland client
                self.keyboards.retain(|kb| kb.is_alive());
                let target_client = self
                    .focused_window_id
                    .and_then(|id| self.windows.iter().find(|w| w.id == id))
                    .and_then(|w| w.wl_surface.as_ref())
                    .and_then(|s| s.client());
                let serial = self.next_serial();
                let state = if pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };
                let (md, ml, mk, mg) = self.wire_mods(mods);
                for kb in &self.keyboards {
                    if target_client.is_none() || kb.client() == target_client {
                        kb.key(serial, time_ms, code, state);
                        kb.modifiers(serial, md, ml, mk, mg);
                    }
                }
            }
            InputEvent::PointerMotion { x, y } => {
                self.dirty_cursor = true;
                self.cursor_pos = (x, y);
                if let Some((drag_id, off_x, off_y)) = self.dragging_window {
                    if let Some(w) = self.windows.iter_mut().find(|w| w.id == drag_id) {
                        w.x = (x as i32 - off_x).clamp(-w.width + 80, self.output.width - 80);
                        w.y = (y as i32 - off_y).clamp(TOPBAR_HEIGHT, self.output.height - 48);
                        self.dirty = true;
                        self.dirty_full = true;
                    }
                } else {
                    self.update_pointer_focus(time_ms, true);
                }
            }
            InputEvent::PointerButton { button, pressed } => {
                self.pointers.retain(|p| p.is_alive());
                if !pressed && self.dragging_window.is_some() {
                    self.dragging_window = None;
                }
                if pressed {
                    if let Some(hit_id) = self.pointer_entered_window_id {
                        self.set_keyboard_focus(Some(hit_id));
                    }
                }
                let serial = self.next_serial();
                let bstate = if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                };
                for ptr in &self.entered_pointers {
                    if ptr.is_alive() {
                        ptr.button(serial, time_ms, button, bstate);
                        if ptr.version() >= 5 {
                            ptr.frame();
                        }
                    }
                }
            }
            InputEvent::PointerScroll { delta_y } => {
                for ptr in &self.entered_pointers {
                    if ptr.is_alive() {
                        ptr.axis(time_ms, Axis::VerticalScroll, delta_y);
                        if ptr.version() >= 5 {
                            ptr.frame();
                        }
                    }
                }
            }
        }
    }

    /// Hit-tests the cursor and keeps `enter`/`leave` consistent for *every* wl_pointer
    /// of the client under the cursor. With `send_motion` pointers that already
    /// entered also get `motion`.
    pub fn update_pointer_focus(&mut self, time_ms: u32, send_motion: bool) {
        let (x, y) = self.cursor_pos;
        self.pointers.retain(|p| p.is_alive());
        self.entered_pointers.retain(|p| p.is_alive());
        let hit = self
            .windows
            .iter()
            .rev()
            .find(|w| {
                let (fx, fy, fw, fh) = w.frame();
                (w.snap == WindowSnap::DesktopShell || w.workspace == self.current_workspace)
                    && w.wl_surface.is_some()
                    && x >= fx as f64
                    && x < (fx + fw) as f64
                    && y >= fy as f64
                    && y < (fy + fh) as f64
            })
            .map(|w| {
                let (ox, oy) = w.origin();
                (w.id, ox as f64, oy as f64, w.wl_surface.clone().unwrap())
            });

        let new_id = hit.as_ref().map(|h| h.0);
        if new_id != self.pointer_entered_window_id {
            if let Some(old_surf) = self
                .pointer_entered_window_id
                .and_then(|id| self.windows.iter().find(|w| w.id == id))
                .and_then(|w| w.wl_surface.clone())
            {
                let serial = self.next_serial();
                for ptr in &self.entered_pointers {
                    ptr.leave(serial, &old_surf);
                    if ptr.version() >= 5 {
                        ptr.frame();
                    }
                }
            }
            self.entered_pointers.clear();
            self.pointer_entered_window_id = new_id;
        }

        let Some((_, wx, wy, surf)) = hit else {
            return;
        };
        let (sx, sy) = (x - wx, y - wy);
        let client = surf.client();
        let mut newly_entered = Vec::new();
        for ptr in &self.pointers {
            if ptr.client() != client {
                continue;
            }
            if self.entered_pointers.contains(ptr) {
                if send_motion {
                    ptr.motion(time_ms, sx, sy);
                    if ptr.version() >= 5 {
                        ptr.frame();
                    }
                }
            } else {
                let serial = self.next_serial();
                ptr.enter(serial, &surf, sx, sy);
                if ptr.version() >= 5 {
                    ptr.frame();
                }
                newly_entered.push(ptr.clone());
            }
        }
        self.entered_pointers.extend(newly_entered);
    }

    /// Requests graceful close on an external Wayland window.
    pub fn close_window(&self, window_id: u32) -> bool {
        if let Some(win) = self.windows.iter().find(|w| w.id == window_id) {
            win.xdg_toplevel.close();
            true
        } else {
            false
        }
    }
}

/// Complete Wayland Display Server wrapping `ListeningSocket` + `Display<CompositorState>`.
pub struct WinOsCompositor {
    pub display: Display<CompositorState>,
    pub state: CompositorState,
    pub cursor_renderer: CursorRenderer,
    pub socket: ListeningSocket,
    pub socket_name: String,
    pub runtime_dir: PathBuf,
}

impl WinOsCompositor {
    /// Binds a real Wayland Unix domain socket (e.g. `winos-0`) and registers all globals.
    pub fn bind(socket_name: &str, output: OutputGeometry) -> Result<Self, DwmError> {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let _ = std::fs::create_dir_all(&runtime_dir);
        let socket_path = runtime_dir.join(socket_name);
        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
        }

        let socket = ListeningSocket::bind(&socket_path)
            .map_err(|e| DwmError::Bind(format!("{}: {e}", socket_path.display())))?;

        let display: Display<CompositorState> =
            Display::new().map_err(|e| DwmError::Bind(e.to_string()))?;
        let dh = display.handle();

        dh.create_global::<CompositorState, WlCompositor, ()>(4, ());
        dh.create_global::<CompositorState, WlSubcompositor, ()>(1, ());
        dh.create_global::<CompositorState, WlShm, ()>(1, ());
        dh.create_global::<CompositorState, WlOutput, ()>(3, ());
        dh.create_global::<CompositorState, WlSeat, ()>(7, ());
        dh.create_global::<CompositorState, WlDataDeviceManager, ()>(3, ());
        dh.create_global::<CompositorState, XdgWmBase, ()>(5, ());
        dh.create_global::<CompositorState, ZxdgDecorationManagerV1, ()>(1, ());

        let cursor_renderer = CursorRenderer::new(&runtime_dir);
        Ok(Self {
            display,
            state: CompositorState::new(output),
            cursor_renderer,
            socket,
            socket_name: socket_name.to_string(),
            runtime_dir,
        })
    }

    /// Accepts pending clients, dispatches Wayland requests, and flushes outgoing events.
    pub fn poll_once(&mut self) -> Result<usize, DwmError> {
        let mut accepted = 0usize;
        while let Some(stream) = self.socket.accept()? {
            let _ = self
                .display
                .handle()
                .insert_client(stream, Arc::new(WinOsClientData));
            accepted += 1;
        }
        self.display.dispatch_clients(&mut self.state)?;
        // Clients that crash or are killed never send destroy requests: drop their windows.
        let before = self.state.windows.len();
        self.state.windows.retain(|w| w.xdg_toplevel.is_alive());
        if self.state.windows.len() != before {
            let alive: Vec<u32> = self.state.windows.iter().map(|w| w.id).collect();
            if self.state.focused_window_id.is_some_and(|id| !alive.contains(&id)) {
                self.state.focused_window_id = None;
            }
            if self.state.dragging_window.is_some_and(|(id, _, _)| !alive.contains(&id)) {
                self.state.dragging_window = None;
            }
            self.state.dirty = true;
            self.state.dirty_full = true;
            self.state.update_pointer_focus(0, false);
        }
        if self.state.app_window_just_mapped {
            self.state.app_window_just_mapped = false;
            self.cursor_renderer.notify_app_window_mapped();
            self.state.dirty_cursor = true;
            self.state.cursor_anim_dirty = true;
        }
        self.display.flush_clients()?;
        Ok(accepted)
    }

    /// Advances busy-token polling and the liquid metaball droplet spinner physics.
    pub fn tick_cursor(&mut self) {
        if self.cursor_renderer.tick() {
            self.state.dirty_cursor = true;
            self.state.cursor_anim_dirty = true;
        }
    }

    /// Fires queued Wayland `wl_surface::frame` callbacks paced to monitor refresh cadence.
    pub fn fire_frame_callbacks(&mut self, time_ms: u32) {
        if self.state.pending_frame_callbacks.is_empty() {
            return;
        }
        let cbs = std::mem::take(&mut self.state.pending_frame_callbacks);
        for cb in cbs {
            cb.done(time_ms);
        }
        let _ = self.display.flush_clients();
    }

    /// Composites all visible Wayland windows + wallpaper + cursor onto `surface`
    /// using tight Wayland damage rectangles whenever possible.
    pub fn composite_into(
        &mut self,
        surface: &mut DisplaySurface,
        cursor: (i32, i32),
        show_cursor: bool,
    ) {
        let visible = self.state.visible_windows();
        let mut blits = Vec::with_capacity(visible.len());
        // Draw DesktopShell windows first (as wallpaper/desktop layer), then floating/snapped apps on top
        for pass in 0..2 {
            for win in &visible {
                let is_desktop = win.snap == WindowSnap::DesktopShell;
                if (pass == 0) != is_desktop {
                    continue;
                }
                if let Some(ref buf) = win.committed_buffer {
                    if !win.committed_pixels.is_empty() {
                        let (ox, oy) = win.origin();
                        blits.push(BlitWindow {
                            frame: win.geom.map(|_| win.frame()),
                            x: ox,
                            y: oy,
                            width: buf.width,
                            height: buf.height,
                            // The desktop shell draws over the compositor-owned wallpaper.
                            opaque: buf.is_opaque() && !is_desktop,
                            draw_shadow: !is_desktop,
                            pixels_argb: &win.committed_pixels,
                        });
                    }
                }
            }
        }
        let damage_slice = if !self.state.dirty_full && !self.state.dirty_rects.is_empty() {
            Some(self.state.dirty_rects.as_slice())
        } else {
            None
        };
        surface.composite_frame_damaged(&blits, damage_slice, cursor, show_cursor, &self.cursor_renderer);
        self.state.dirty = false;
        self.state.dirty_full = false;
        self.state.dirty_rects.clear();
        self.state.dirty_cursor = false;
        self.state.cursor_anim_dirty = false;
    }

    /// Forces the next frame to be composited in full (e.g. after the wallpaper changed).
    pub fn invalidate_all(&mut self) {
        self.state.dirty = true;
        self.state.dirty_full = true;
    }

    /// Ultra-fast cursor-only present when no window buffer changed.
    pub fn present_cursor_only(
        &mut self,
        surface: &mut DisplaySurface,
        cursor: (i32, i32),
        show_cursor: bool,
    ) {
        let force = self.state.cursor_anim_dirty;
        surface.update_cursor_only(cursor, show_cursor, &self.cursor_renderer, force);
        self.state.dirty_cursor = false;
        self.state.cursor_anim_dirty = false;
    }
}

impl Drop for WinOsCompositor {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.runtime_dir.join(&self.socket_name));
    }
}

fn create_keymap_memfd(text: &str) -> Option<(OwnedFd, u32)> {
    let bytes = text.as_bytes();
    let len = bytes.len() + 1; // NUL-terminated for libxkbcommon
    unsafe {
        let name = std::ffi::CString::new("winos-xkb-keymap").ok()?;
        let fd = libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return None;
        }
        if libc::ftruncate(fd, len as libc::off_t) != 0 {
            libc::close(fd);
            return None;
        }
        let ptr = libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        );
        if ptr == libc::MAP_FAILED {
            libc::close(fd);
            return None;
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        *(ptr as *mut u8).add(bytes.len()) = 0;
        libc::munmap(ptr, len);
        Some((OwnedFd::from_raw_fd(fd), len as u32))
    }
}

// ==================== Wayland Global & Object Dispatch ====================

impl GlobalDispatch<WlCompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &wayland_server::DisplayHandle,
        _client: &Client,
        resource: New<WlCompositor>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlCompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlCompositor,
        request: wl_compositor::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                let surf_id = state.alloc_id();
                let wl_surface = data_init.init(id, surf_id);
                state.surfaces.insert(
                    surf_id,
                    SurfaceState {
                        id: surf_id,
                        wl_surface,
                        attached_buffer: None,
                        commit_count: 0,
                        pending_callbacks: Vec::new(),
                        pending_damage: Vec::new(),
                    },
                );
            }
            wl_compositor::Request::CreateRegion { id } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegion, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlRegion,
        _request: wl_region::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlCallback, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlCallback,
        _request: wayland_server::protocol::wl_callback::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlSurface, u32> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlSurface,
        request: wl_surface::Request,
        &surface_id: &u32,
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_surface::Request::Attach { buffer, .. } => {
                let attached = buffer.and_then(|b| {
                    b.data::<ShmBufferInfo>()
                        .cloned()
                        .map(|info| (info, b))
                });
                if let Some(s) = state.surfaces.get_mut(&surface_id) {
                    s.attached_buffer = attached;
                }
            }
            wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            }
            | wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if width > 0 && height > 0 {
                    if let Some(s) = state.surfaces.get_mut(&surface_id) {
                        s.pending_damage.push((x, y, width, height));
                    }
                }
            }
            wl_surface::Request::Frame { callback } => {
                let cb = data_init.init(callback, ());
                if let Some(s) = state.surfaces.get_mut(&surface_id) {
                    s.pending_callbacks.push(cb);
                }
            }
            wl_surface::Request::Commit => {
                let mut attached = None;
                let mut cbs = Vec::new();
                let mut damage = Vec::new();
                if let Some(s) = state.surfaces.get_mut(&surface_id) {
                    s.commit_count += 1;
                    attached = s.attached_buffer.take();
                    std::mem::swap(&mut cbs, &mut s.pending_callbacks);
                    std::mem::swap(&mut damage, &mut s.pending_damage);
                }
                if let Some((buf, wl_buf)) = attached {
                    let mut first_commit = false;
                    let mut mapped_win_id = None;
                    let mut mapped_is_app = false;
                    if let Some(win) = state
                        .windows
                        .iter_mut()
                        .find(|w| w.surface_id == surface_id)
                    {
                        first_commit = win.committed_buffer.is_none();
                        let size_changed =
                            win.width != buf.width || win.height != buf.height || first_commit;
                        let keep_alpha = win.snap == WindowSnap::DesktopShell;
                        let used_partial = if size_changed {
                            buf.copy_pixels_into(&mut win.committed_pixels, &[], keep_alpha)
                        } else {
                            buf.copy_pixels_into(&mut win.committed_pixels, &damage, keep_alpha)
                        };
                        let first_commit = win.committed_buffer.is_none();
                        win.width = buf.width;
                        win.height = buf.height;
                        if first_commit && win.snap == WindowSnap::Floating {
                            let (_, _, fw, fh) = match win.geom {
                                Some((_, _, gw, gh)) => (0, 0, gw, gh),
                                None => (0, 0, buf.width, buf.height),
                            };
                            win.x = ((state.output.width - fw) / 2).max(16);
                            win.y = ((state.output.height - fh) / 2).max(TOPBAR_HEIGHT + 12);
                        }
                        let (wx, wy) = win.origin();
                        let ww = win.width;
                        let wh = win.height;
                        win.committed_buffer = Some(buf);
                        state.dirty = true;
                        if size_changed || !used_partial {
                            state.dirty_full = true;
                        } else {
                            for &(dx, dy, dw, dh) in &damage {
                                let x0 = dx.clamp(0, ww);
                                let y0 = dy.clamp(0, wh);
                                let x1 = dx.saturating_add(dw).clamp(0, ww);
                                let y1 = dy.saturating_add(dh).clamp(0, wh);
                                if x1 > x0 && y1 > y0 {
                                    state.dirty_rects.push((wx + x0, wy + y0, wx + x1, wy + y1));
                                }
                            }
                        }
                        if first_commit {
                            mapped_win_id = Some(win.id);
                            mapped_is_app = win.snap != WindowSnap::DesktopShell;
                            println!(
                                "[winos-dwm] Window '{}' mapped & committed ({}x{} at {},{})",
                                win.title, win.width, win.height, win.x, win.y
                            );
                        }
                    }
                    // Immediately release client wl_shm buffer after copying damaged pixels
                    wl_buf.release();
                    if first_commit {
                        if mapped_is_app {
                            state.app_window_just_mapped = true;
                        }
                        if let Some(win_id) = mapped_win_id {
                            state.set_keyboard_focus(Some(win_id));
                        }
                        state.update_pointer_focus(0, false);
                    }
                }
                if !cbs.is_empty() {
                    state.pending_frame_callbacks.extend(cbs);
                }
            }
            wl_surface::Request::Destroy => {
                state.surfaces.remove(&surface_id);
                state.windows.retain(|w| w.surface_id != surface_id);
                state.dirty = true;
                state.dirty_full = true;
                state.update_pointer_focus(0, false);
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<WlShm, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &wayland_server::DisplayHandle,
        _client: &Client,
        resource: New<WlShm>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let shm = data_init.init(resource, ());
        shm.format(wl_shm::Format::Argb8888);
        shm.format(wl_shm::Format::Xrgb8888);
    }
}

impl Dispatch<WlShm, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlShm,
        request: wl_shm::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = request {
            let mapped = Arc::new(Mutex::new(MappedShmPool::new(fd, size)));
            data_init.init(id, ShmPoolInfo { mapped });
        }
    }
}

impl Dispatch<WlShmPool, ShmPoolInfo> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlShmPool,
        request: wl_shm_pool::Request,
        pool_info: &ShmPoolInfo,
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_shm_pool::Request::Resize { size } => {
                if let Ok(mut guard) = pool_info.mapped.lock() {
                    guard.remap(size);
                }
            }
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let fmt = match format {
                    wayland_server::WEnum::Value(v) => v as u32,
                    wayland_server::WEnum::Unknown(u) => u,
                };
                data_init.init(
                    id,
                    ShmBufferInfo {
                        offset,
                        width,
                        height,
                        stride,
                        format: fmt,
                        pool: pool_info.mapped.clone(),
                    },
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ShmBufferInfo> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlBuffer,
        _request: wl_buffer::Request,
        _data: &ShmBufferInfo,
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<WlOutput, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _handle: &wayland_server::DisplayHandle,
        _client: &Client,
        resource: New<WlOutput>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let out = data_init.init(resource, ());
        out.geometry(
            0,
            0,
            520,
            300,
            wl_output::Subpixel::Unknown,
            "WiLi OS".into(),
            "DRM-KMS-Display".into(),
            wl_output::Transform::Normal,
        );
        out.mode(
            wl_output::Mode::Current | wl_output::Mode::Preferred,
            state.output.width,
            state.output.height,
            state.output.refresh_mhz,
        );
        out.scale(state.output.scale);
        out.done();
        state.outputs.push(out);
    }
}

impl Dispatch<WlOutput, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlOutput,
        _request: wl_output::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<WlSeat, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &wayland_server::DisplayHandle,
        _client: &Client,
        resource: New<WlSeat>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let seat = data_init.init(resource, ());
        seat.capabilities(wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard);
        if seat.version() >= 2 {
            seat.name("winos-seat0".into());
        }
    }
}

impl Dispatch<WlSeat, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlSeat,
        request: wl_seat::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_seat::Request::GetKeyboard { id } => {
                let kb = data_init.init(id, ());
                let keymap_text = state
                    .xkb
                    .as_ref()
                    .map(|x| x.keymap_text().to_string())
                    .unwrap_or_else(|| MINIMAL_XKB_KEYMAP.to_string());
                if let Some((fd, size)) = create_keymap_memfd(&keymap_text) {
                    kb.keymap(KeymapFormat::XkbV1, fd.as_fd(), size);
                }
                if kb.version() >= 4 {
                    kb.repeat_info(30, 400);
                }
                // Immediately deliver wl_keyboard.enter if this client already owns the focused window
                let focused_surf = state
                    .focused_window_id
                    .and_then(|wid| state.windows.iter().find(|w| w.id == wid))
                    .or_else(|| state.windows.last())
                    .and_then(|w| w.wl_surface.clone());
                if let Some(surf) = focused_surf {
                    if kb.client() == surf.client() {
                        let serial = state.next_serial();
                        kb.enter(serial, &surf, Vec::new());
                        let (md, ml, mk, mg) = state.wire_mods(0);
                        kb.modifiers(serial, md, ml, mk, mg);
                    }
                }
                state.keyboards.push(kb);
            }
            wl_seat::Request::GetPointer { id } => {
                let ptr = data_init.init(id, ());
                state.pointers.push(ptr);
                // Deliver `enter` at the real cursor position if it is over this client's window.
                state.update_pointer_focus(0, false);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlKeyboard,
        _request: wl_keyboard::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlPointer, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlPointer,
        _request: wl_pointer::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<WlDataDeviceManager, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &wayland_server::DisplayHandle,
        _client: &Client,
        resource: New<WlDataDeviceManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlDataDeviceManager, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlDataDeviceManager,
        request: wl_data_device_manager::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_data_device_manager::Request::CreateDataSource { id } => {
                data_init.init(id, ());
            }
            wl_data_device_manager::Request::GetDataDevice { id, .. } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataSource, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlDataSource,
        _request: wl_data_source::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlDataDevice, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlDataDevice,
        _request: wl_data_device::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

// ==================== XDG Shell (External GUI Windows!) ====================

impl GlobalDispatch<XdgWmBase, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &wayland_server::DisplayHandle,
        _client: &Client,
        resource: New<XdgWmBase>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgWmBase, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &XdgWmBase,
        request: xdg_wm_base::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_wm_base::Request::CreatePositioner { id } => {
                data_init.init(id, ());
            }
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                let surface_id = surface.data::<u32>().copied().unwrap_or(0);
                data_init.init(id, surface_id);
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgPositioner, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &XdgPositioner,
        _request: wayland_protocols::xdg::shell::server::xdg_positioner::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<XdgSurface, u32> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        xdg_surf: &XdgSurface,
        request: xdg_surface::Request,
        &surface_id: &u32,
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let xdg_surface::Request::SetWindowGeometry { x, y, width, height } = request {
            if let Some(w) = state.windows.iter_mut().find(|w| w.surface_id == surface_id) {
                let g = (width > 0 && height > 0).then_some((x, y, width, height));
                if w.geom != g {
                    w.geom = g;
                    state.dirty = true;
                    state.dirty_full = true;
                }
            }
            return;
        }
        if let xdg_surface::Request::GetToplevel { id } = request {
            let win_id = state.alloc_id();
            let toplevel = data_init.init(id, win_id);
            let wl_surface = state
                .surfaces
                .get(&surface_id)
                .map(|s| s.wl_surface.clone());
            let (x, y, w, h) = state.compute_snap_rect(WindowSnap::Floating);

            let serial = state.next_serial();
            let mut states = Vec::new();
            states.extend_from_slice(&(xdg_toplevel::State::Activated as u32).to_ne_bytes());
            toplevel.configure(0, 0, states);
            xdg_surf.configure(serial);

            state.windows.push(ManagedWindow {
                id: win_id,
                surface_id,
                wl_surface,
                title: "Window".to_string(),
                app_id: String::new(),
                workspace: state.current_workspace,
                snap: WindowSnap::Floating,
                x,
                y,
                width: w,
                height: h,
                committed_buffer: None,
                committed_pixels: Vec::new(),
                xdg_surface: xdg_surf.clone(),
                xdg_toplevel: toplevel,
                geom: None,
            });
            state.set_keyboard_focus(Some(win_id));
            state.dirty = true;
            state.dirty_full = true;
        }
    }
}

impl Dispatch<XdgToplevel, u32> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgToplevel,
        request: xdg_toplevel::Request,
        &win_id: &u32,
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel::Request::SetTitle { title } => {
                let is_shell = matches!(
                    title.as_str(),
                    "WiLi OS" | "Установка WiLi OS" | "WinOS" | "Установка WinOS"
                );
                if let Some(w) = state.windows.iter_mut().find(|w| w.id == win_id) {
                    w.title = title;
                }
                if is_shell {
                    state.snap_window(win_id, WindowSnap::DesktopShell);
                }
            }
            xdg_toplevel::Request::SetAppId { app_id } => {
                let is_shell = app_id.eq_ignore_ascii_case("winos-shell");
                if let Some(w) = state.windows.iter_mut().find(|w| w.id == win_id) {
                    w.app_id = app_id;
                }
                if is_shell {
                    state.snap_window(win_id, WindowSnap::DesktopShell);
                }
            }
            xdg_toplevel::Request::SetMaximized => {
                state.snap_window(win_id, WindowSnap::Maximized);
            }
            xdg_toplevel::Request::UnsetMaximized => {
                state.snap_window(win_id, WindowSnap::Floating);
            }
            xdg_toplevel::Request::Move { .. } => {
                if let Some(w) = state.windows.iter().find(|w| w.id == win_id) {
                    if w.snap != WindowSnap::DesktopShell {
                        let off_x = state.cursor_pos.0 as i32 - w.x;
                        let off_y = state.cursor_pos.1 as i32 - w.y;
                        state.dragging_window = Some((win_id, off_x, off_y));
                    }
                }
            }
            xdg_toplevel::Request::Destroy => {
                if matches!(state.dragging_window, Some((id, _, _)) if id == win_id) {
                    state.dragging_window = None;
                }
                state.windows.retain(|w| w.id != win_id);
                if state.focused_window_id == Some(win_id) {
                    state.focused_window_id = state.windows.last().map(|w| w.id);
                }
                state.dirty = true;
                state.dirty_full = true;
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<WlSubcompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &wayland_server::DisplayHandle,
        _client: &Client,
        resource: New<WlSubcompositor>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlSubcompositor, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlSubcompositor,
        request: wl_subcompositor::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_subcompositor::Request::GetSubsurface { id, .. } = request {
            data_init.init(id, ());
        }
    }
}

impl Dispatch<WlSubsurface, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlSubsurface,
        _request: wl_subsurface::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<ZxdgDecorationManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &wayland_server::DisplayHandle,
        _client: &Client,
        resource: New<ZxdgDecorationManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZxdgDecorationManagerV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZxdgDecorationManagerV1,
        request: zxdg_decoration_manager_v1::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_decoration_manager_v1::Request::GetToplevelDecoration { id, .. } = request {
            let deco = data_init.init(id, ());
            deco.configure(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        }
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ZxdgToplevelDecorationV1,
        request: zxdg_toplevel_decoration_v1::Request,
        _data: &(),
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(
            request,
            zxdg_toplevel_decoration_v1::Request::SetMode { .. }
                | zxdg_toplevel_decoration_v1::Request::UnsetMode
        ) {
            resource.configure(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        }
    }
}

/// WiLi OS data root (`WINOS_ROOT`, default `/var/lib/winos`).
pub fn winos_root() -> std::path::PathBuf {
    std::env::var_os("WINOS_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/var/lib/winos"))
}
