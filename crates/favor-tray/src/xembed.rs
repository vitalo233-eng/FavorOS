//! XEmbed tray bridge (like KDE's xembedsniproxy): owns `_NET_SYSTEM_TRAY_S0` on XWayland, so
//! Windows programs (Wine's X11 driver) and older X11 programs dock their tray icons here.
//! Each icon window is embedded in an off-screen container, its pixels are captured into PNG
//! files for the panel, and clicks are sent back as button events.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

/// Icon size inside its container (the panel draws it at 18 px, 2× for HiDPI-ish sharpness).
const SIZE: u16 = 32;

#[derive(Clone, Debug)]
pub struct XIcon {
    pub key: String,
    pub title: String,
    pub icon: PathBuf,
}

struct Docked {
    icon: Window,
    container: Window,
    title: String,
    png: PathBuf,
    last_pixels: u64,
    /// Programs hide their icon by unmapping it.
    visible: bool,
}

struct Atoms {
    selection: Atom,
    opcode: Atom,
    manager: Atom,
    xembed: Atom,
    visual: Atom,
    orientation: Atom,
    colors: Atom,
    net_wm_name: Atom,
    utf8: Atom,
}

pub struct Bridge {
    conn: RustConnection,
    root: Window,
    depth: u8,
    visual: Visualid,
    colormap: Colormap,
    owner: Window,
    atoms: Atoms,
    icons: HashMap<Window, Docked>,
    icon_dir: PathBuf,
}

/// Shared list the main loop merges into items.json, and the clicks queue.
#[derive(Default)]
pub struct Shared {
    pub icons: Vec<XIcon>,
    /// (icon, button, screen x, screen y) — where the panel icon was clicked.
    pub clicks: Vec<(Window, u8, i16, i16)>,
}

pub type SharedRef = Arc<Mutex<Shared>>;

fn atom(conn: &RustConnection, name: &str) -> Result<Atom, Box<dyn std::error::Error>> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

impl Bridge {
    fn connect(icon_dir: &Path) -> Result<Bridge, Box<dyn std::error::Error>> {
        let (conn, screen_num) = RustConnection::connect(None)?;
        let screen = conn.setup().roots[screen_num].clone();
        let root = screen.root;
        // A 32-bit visual: icons with real transparency.
        let argb = screen
            .allowed_depths
            .iter()
            .find(|d| d.depth == 32)
            .and_then(|d| d.visuals.iter().find(|v| v.class == VisualClass::TRUE_COLOR).map(|v| v.visual_id));
        let (depth, visual, colormap) = match argb {
            Some(v) => {
                let cm = conn.generate_id()?;
                conn.create_colormap(ColormapAlloc::NONE, cm, root, v)?;
                (32u8, v, cm)
            }
            None => (screen.root_depth, screen.root_visual, screen.default_colormap),
        };
        let atoms = Atoms {
            selection: atom(&conn, &format!("_NET_SYSTEM_TRAY_S{screen_num}"))?,
            opcode: atom(&conn, "_NET_SYSTEM_TRAY_OPCODE")?,
            manager: atom(&conn, "MANAGER")?,
            xembed: atom(&conn, "_XEMBED")?,
            visual: atom(&conn, "_NET_SYSTEM_TRAY_VISUAL")?,
            orientation: atom(&conn, "_NET_SYSTEM_TRAY_ORIENTATION")?,
            colors: atom(&conn, "_NET_SYSTEM_TRAY_COLORS")?,
            net_wm_name: atom(&conn, "_NET_WM_NAME")?,
            utf8: atom(&conn, "UTF8_STRING")?,
        };
        let _ = conn.composite_query_version(0, 4)?.reply();
        // Selection owner window (never mapped).
        let owner = conn.generate_id()?;
        conn.create_window(
            screen.root_depth,
            owner,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new().override_redirect(1).event_mask(EventMask::STRUCTURE_NOTIFY),
        )?;
        conn.change_property32(PropMode::REPLACE, owner, atoms.visual, AtomEnum::VISUALID, &[visual])?;
        conn.change_property32(PropMode::REPLACE, owner, atoms.orientation, AtomEnum::CARDINAL, &[0])?;
        // Colours for symbolic icons (GTK): light foreground for the dark glass panel;
        // error, warning, success as in the FavorOS palette (16-bit channels).
        let c = |r: u32, g: u32, b: u32| [r * 257, g * 257, b * 257];
        let mut colors = vec![];
        for rgb in [c(0xE8, 0xEC, 0xF4), c(0xF4, 0x3F, 0x5E), c(0xF5, 0x9E, 0x0B), c(0x22, 0xC5, 0x5E)] {
            colors.extend_from_slice(&rgb);
        }
        conn.change_property32(PropMode::REPLACE, owner, atoms.colors, AtomEnum::CARDINAL, &colors)?;
        conn.set_selection_owner(owner, atoms.selection, CURRENT_TIME)?;
        let got = conn.get_selection_owner(atoms.selection)?.reply()?.owner;
        if got != owner {
            return Err("another tray already owns the X11 tray selection".into());
        }
        // Announce the new tray manager (programs waiting for a tray dock now).
        let ev = ClientMessageEvent::new(32, root, atoms.manager, [CURRENT_TIME, atoms.selection, owner, 0, 0]);
        conn.send_event(false, root, EventMask::STRUCTURE_NOTIFY, ev)?;
        conn.flush()?;
        Ok(Bridge { conn, root, depth, visual, colormap, owner, atoms, icons: HashMap::new(), icon_dir: icon_dir.to_path_buf() })
    }

    fn title_of(&self, w: Window) -> String {
        let read = |prop: Atom, ty: Atom| {
            self.conn
                .get_property(false, w, prop, ty, 0, 256)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| String::from_utf8_lossy(&r.value).trim_end_matches('\0').to_string())
                .filter(|s| !s.is_empty())
        };
        read(self.atoms.net_wm_name, self.atoms.utf8)
            .or_else(|| read(AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()))
            .or_else(|| read(AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into()).map(|c| c.split('\0').last().unwrap_or("").to_string()))
            .unwrap_or_default()
    }

    fn dock(&mut self, icon: Window) -> Result<(), Box<dyn std::error::Error>> {
        if self.icons.contains_key(&icon) {
            return Ok(());
        }
        let n = self.icons.len() as i16;
        let container = self.conn.generate_id()?;
        // Off-screen, override-redirect: the compositor never shows it.
        self.conn.create_window(
            self.depth,
            container,
            self.root,
            -2000 - n * (SIZE as i16 + 8),
            -2000,
            SIZE,
            SIZE,
            0,
            WindowClass::INPUT_OUTPUT,
            self.visual,
            &CreateWindowAux::new().override_redirect(1).background_pixel(0).border_pixel(0).colormap(self.colormap),
        )?;
        self.conn.composite_redirect_subwindows(container, Redirect::AUTOMATIC)?;
        self.conn.change_window_attributes(icon, &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE))?;
        self.conn.reparent_window(icon, container, 0, 0)?;
        self.conn.configure_window(icon, &ConfigureWindowAux::new().x(0).y(0).width(SIZE as u32).height(SIZE as u32))?;
        self.conn.map_window(icon)?;
        self.conn.map_window(container)?;
        // XEMBED_EMBEDDED_NOTIFY.
        let ev = ClientMessageEvent::new(32, icon, self.atoms.xembed, [CURRENT_TIME, 0, 0, container, 0]);
        self.conn.send_event(false, icon, EventMask::NO_EVENT, ev)?;
        self.conn.flush()?;
        let title = self.title_of(icon);
        let png = self.icon_dir.join(format!("xembed-{icon:x}.png"));
        self.icons.insert(icon, Docked { icon, container, title, png, last_pixels: 0, visible: true });
        Ok(())
    }

    fn undock(&mut self, icon: Window) {
        if let Some(d) = self.icons.remove(&icon) {
            let _ = self.conn.destroy_window(d.container);
            let _ = self.conn.flush();
            let _ = std::fs::remove_file(&d.png);
        }
    }

    /// Captures the icon pixels (only rewrites the PNG when they changed).
    fn capture(&mut self, icon: Window) {
        let Some(d) = self.icons.get(&icon) else { return };
        let Ok(cookie) = self.conn.get_image(ImageFormat::Z_PIXMAP, d.icon, 0, 0, SIZE, SIZE, !0) else { return };
        let Ok(img) = cookie.reply() else { return };
        let rgba = to_rgba(&img.data, img.depth, SIZE as usize);
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        rgba.hash(&mut h);
        let hash = h.finish();
        let Some(d) = self.icons.get_mut(&icon) else { return };
        if hash != d.last_pixels {
            let (side, rgba) = crate::icons::crop_square(&rgba, SIZE as usize);
            if let Some(buf) = image::RgbaImage::from_raw(side as u32, side as u32, rgba) {
                let tmp = d.png.with_extension("tmp.png");
                if buf.save(&tmp).is_ok() {
                    let _ = std::fs::rename(&tmp, &d.png);
                    d.last_pixels = hash;
                }
            }
        }
    }

    /// Click on an icon. Toolkits read real input (XInput2), not synthetic events, so the icon
    /// is briefly placed exactly under the pointer — over its own picture in the panel — and
    /// the click is injected with XTest; menus then open at the pointer, as on any tray.
    fn click(&self, icon: Window, button: u8, x: i16, y: i16) {
        let Some(d) = self.icons.get(&icon) else { return };
        let half = (SIZE / 2) as i32;
        // `y` is the bottom of the panel: the icon sits inside the panel, and the pointer goes to
        // its lower edge so the program's own menu opens just below the panel.
        let (cx, cy) = (x as i32 - half, (y as i32 - SIZE as i32).max(0));
        let _ = self.conn.configure_window(d.container, &ConfigureWindowAux::new().x(cx).y(cy).stack_mode(StackMode::ABOVE));
        let _ = self.conn.flush();
        let _ = self.conn.get_input_focus().map(|c| c.reply()); // round trip: moved before input
        let (px, py) = (x, (cy + SIZE as i32 - 2) as i16);
        let _ = self.conn.xtest_fake_input(MOTION_NOTIFY_EVENT, 0, CURRENT_TIME, self.root, px, py, 0);
        let _ = self.conn.xtest_fake_input(BUTTON_PRESS_EVENT, button, CURRENT_TIME, self.root, px, py, 0);
        let _ = self.conn.xtest_fake_input(BUTTON_RELEASE_EVENT, button, CURRENT_TIME, self.root, px, py, 0);
        let _ = self.conn.flush();
        let _ = self.conn.get_input_focus().map(|c| c.reply());
        std::thread::sleep(Duration::from_millis(120));
        // Back off-screen.
        let n = self.icons.keys().position(|k| *k == icon).unwrap_or(0) as i32;
        let _ = self.conn.configure_window(d.container, &ConfigureWindowAux::new().x(-2000 - n * (SIZE as i32 + 8)).y(-2000));
        let _ = self.conn.flush();
    }

    fn handle(&mut self, ev: Event) {
        match ev {
            Event::ClientMessage(e) if e.type_ == self.atoms.opcode => {
                let d = e.data.as_data32();
                // SYSTEM_TRAY_REQUEST_DOCK
                if d[1] == 0 && d[2] != 0 {
                    let _ = self.dock(d[2]);
                }
            }
            Event::DestroyNotify(e) => self.undock(e.window),
            Event::UnmapNotify(e) => {
                // Programs hide icons by unmapping; keep it docked but drop it from the panel.
                if let Some(d) = self.icons.get_mut(&e.window) {
                    d.visible = false;
                }
            }
            Event::MapNotify(e) => {
                if let Some(d) = self.icons.get_mut(&e.window) {
                    d.visible = true;
                }
            }
            Event::ReparentNotify(e) => {
                if let Some(d) = self.icons.get(&e.window) {
                    if e.parent != d.container {
                        self.undock(e.window);
                    }
                }
            }
            Event::PropertyNotify(e) if self.icons.contains_key(&e.window) => {
                let t = self.title_of(e.window);
                if let Some(d) = self.icons.get_mut(&e.window) {
                    d.title = t;
                }
            }
            Event::SelectionClear(e) if e.owner == self.owner => {
                // Someone else took the tray over; give up our icons.
                let all: Vec<Window> = self.icons.keys().copied().collect();
                for w in all {
                    self.undock(w);
                }
            }
            _ => {}
        }
    }

    fn publish(&self, shared: &SharedRef) {
        let list = self
            .icons
            .values()
            .filter(|d| d.visible && d.png.exists())
            .map(|d| XIcon { key: format!("xembed:{}", d.icon), title: d.title.clone(), icon: d.png.clone() })
            .collect();
        if let Ok(mut s) = shared.lock() {
            s.icons = list;
        }
    }
}

/// X image (BGRA little-endian ZPixmap, depth 24 or 32) → RGBA.
fn to_rgba(data: &[u8], depth: u8, size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size * size * 4);
    for px in data.chunks_exact(4).take(size * size) {
        let a = if depth == 32 { px[3] } else { 255 };
        out.extend_from_slice(&[px[2], px[1], px[0], a]);
    }
    out.resize(size * size * 4, 0);
    out
}

/// Runs the bridge forever (reconnects when XWayland restarts with the compositor).
pub fn run(icon_dir: PathBuf, shared: SharedRef) {
    loop {
        if std::env::var_os("DISPLAY").is_none() {
            std::env::set_var("DISPLAY", ":0");
        }
        let mut b = match Bridge::connect(&icon_dir) {
            Ok(b) => b,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        let mut last_capture = Instant::now() - Duration::from_secs(5);
        'session: loop {
            loop {
                match b.conn.poll_for_event() {
                    Ok(Some(ev)) => b.handle(ev),
                    Ok(None) => break,
                    Err(_) => break 'session, // X server gone
                }
            }
            let clicks: Vec<(Window, u8, i16, i16)> = shared.lock().map(|mut s| std::mem::take(&mut s.clicks)).unwrap_or_default();
            for (w, button, x, y) in clicks {
                b.click(w, button, x, y);
            }
            if last_capture.elapsed() >= Duration::from_millis(800) {
                let all: Vec<Window> = b.icons.keys().copied().collect();
                for w in all {
                    b.capture(w);
                }
                b.publish(&shared);
                last_capture = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        if let Ok(mut s) = shared.lock() {
            s.icons.clear();
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_rgba() {
        let px = [10u8, 20, 30, 128];
        assert_eq!(&to_rgba(&px.repeat(4), 32, 2)[..4], &[30, 20, 10, 128]);
        assert_eq!(&to_rgba(&px.repeat(4), 24, 2)[..4], &[30, 20, 10, 255]);
    }
}
