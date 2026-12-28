//! Pictures of the whole shell as each kind of device shows it, drawn without a graphics card and
//! without a screen, for looking at sizes and layout:
//!
//! `FAVOR_LOOK_DIR=/tmp/look cargo test -p favor-comp --test shell_pictures -- --ignored`
//!
//! `FAVOR_LOOK_ON=phone,tablet` and `FAVOR_LOOK_AT=apps,quick` choose devices and screens,
//! `FAVOR_LOOK_LANG=de`, `FAVOR_LOOK_LIGHT=1`, `FAVOR_LOOK_TEXT=1.3`, `FAVOR_LOOK_ELEMENTS=0.85` and
//! `FAVOR_LOOK_SCALE=2.5` the rest, `FAVOR_LOOK_CABLE=weak` or `charging` a cable. Programs, files, messages and networks are made up.

use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event, InputBackend, InputEvent,
            PointerButtonEvent, PointerMotionAbsoluteEvent, TouchDownEvent, TouchEvent, TouchSlot,
            TouchUpEvent, UnusedEvent,
        },
        renderer::pixman::PixmanRenderer,
    },
    input::keyboard::LedState,
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_server::{protocol::wl_surface::WlSurface, Display},
    },
    utils::{Rectangle, Size, Transform},
};

use favor_comp::{
    display::{DisplayMode, OutputInfo},
    frame_stats::BackendKind,
    render::output_elements,
    screenshot::ScreenshotRenderer,
    state::{Backend, ClientState, FavorState},
    sys_monitor::NotifyClientEvent,
};
use favor_shell::{
    control::{BtDeviceStatus, MobileStatus, OsdKind, StreamStatus, SystemStatus, WifiNetworkStatus},
    notify::NotifyNote,
};

const OUTPUT_NAME: &str = "Virtual-1";
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

struct HeadlessBackend;

impl Backend for HeadlessBackend {
    fn seat_name(&self) -> String {
        String::from("seat-look")
    }
    fn reset_buffers(&mut self, _output: &Output) {}
    fn early_import(&mut self, _surface: &WlSurface) {}
    fn update_led_state(&mut self, _led_state: LedState) {}
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MockDevice;

impl Device for MockDevice {
    fn id(&self) -> String {
        String::from("mock-input")
    }
    fn name(&self) -> String {
        String::from("Mock Input")
    }
    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(capability, DeviceCapability::Pointer | DeviceCapability::Keyboard)
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct MockAbsMotion {
    x: f64,
    y: f64,
    time_us: u64,
}

impl Event<MockInputBackend> for MockAbsMotion {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockDevice {
        MockDevice
    }
}

impl AbsolutePositionEvent<MockInputBackend> for MockAbsMotion {
    fn x(&self) -> f64 {
        self.x
    }
    fn y(&self) -> f64 {
        self.y
    }
    fn x_transformed(&self, _width: i32) -> f64 {
        self.x
    }
    fn y_transformed(&self, _height: i32) -> f64 {
        self.y
    }
}

impl PointerMotionAbsoluteEvent<MockInputBackend> for MockAbsMotion {}
impl TouchEvent<MockInputBackend> for MockAbsMotion {
    fn slot(&self) -> TouchSlot {
        Some(0).into()
    }
}
impl TouchDownEvent<MockInputBackend> for MockAbsMotion {}
impl TouchUpEvent<MockInputBackend> for MockAbsMotion {}

struct MockButton {
    code: u32,
    state: ButtonState,
    time_us: u64,
}

impl Event<MockInputBackend> for MockButton {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockDevice {
        MockDevice
    }
}

impl PointerButtonEvent<MockInputBackend> for MockButton {
    fn button_code(&self) -> u32 {
        self.code
    }
    fn state(&self) -> ButtonState {
        self.state
    }
}

struct MockInputBackend;

impl InputBackend for MockInputBackend {
    type Device = MockDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = MockButton;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = MockAbsMotion;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = MockAbsMotion;
    type TouchUpEvent = MockAbsMotion;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

/// Name, logical size, tablet mode.
const DEVICES: [(&str, i32, i32, bool); 6] = [
    ("pc", 1600, 900, false),
    ("tablet", 1280, 854, true),
    ("tablet-upright", 854, 1280, true),
    ("phone", 432, 960, true),
    ("phone-aside", 960, 432, true),
    ("phone-large", 540, 1200, true),
];

const SCREENS: [&str; 19] = [
    "desktop", "desktop-menu", "apps", "app-menu", "folder", "windows", "quick", "quick-wifi",
    "quick-bluetooth", "quick-modes", "quick-sound", "quick-edit", "notes", "banner", "volume", "lock",
    "power", "window", "switcher",
];

const WINDOWS: [(&str, &str, u32); 3] = [
    ("favor-settings", "Параметры", 0x1E293B),
    ("firefox", "Погода в Киеве на неделю — Favor Browser", 0x334155),
    ("favor-notes", "Список покупок", 0x0F766E),
];

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn chosen(name: &str, what: &str) -> bool {
    var(name).is_none_or(|v| v.split(',').any(|w| w.trim() == what))
}

/// Programs, a person's folders and a picture of them, nothing from this computer.
fn made_up_home(root: &Path) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let apps = root.join("share/applications");
    std::fs::create_dir_all(&apps).unwrap();
    for from in ["config/applications", "os-builder/browser"] {
        for e in std::fs::read_dir(repo.join(from)).unwrap().flatten() {
            if e.path().extension().is_some_and(|x| x == "desktop") {
                std::fs::copy(e.path(), apps.join(e.file_name())).unwrap();
            }
        }
    }
    for (id, name) in [
        ("gimp", "GIMP"),
        ("telegram", "Telegram Desktop"),
        ("libreoffice", "LibreOffice Writer"),
        ("blender", "Blender"),
        ("vlc", "VLC"),
        ("obs", "OBS Studio"),
        ("krita", "Krita"),
    ] {
        let text = format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id}\nIcon={id}\n");
        std::fs::write(apps.join(format!("{id}.desktop")), text).unwrap();
    }
    let desk = root.join("drive_c/Users/Anna/Desktop");
    std::fs::create_dir_all(desk.join("Проекты")).unwrap();
    std::fs::create_dir_all(desk.join("Фотографии с отпуска")).unwrap();
    for f in ["План.md", "Отчёт за квартал.pdf", "Смета.xlsx", "Setup.exe", "архив.zip"] {
        std::fs::write(desk.join(f), "x").unwrap();
    }
    std::fs::create_dir_all(root.join("system")).unwrap();
}

fn status() -> SystemStatus {
    let cable = var("FAVOR_LOOK_CABLE").unwrap_or_default();
    let net = |ssid: &str, bars, secured, saved, connected| WifiNetworkStatus { ssid: ssid.into(), signal_bars: bars, secured, saved, connected, connecting: false };
    SystemStatus {
        has_wifi: true,
        wifi_on: true,
        wifi_signal: 3,
        wifi_ssid: "Home-5G".into(),
        wifi_networks: vec![
            net("Home-5G", 3, true, true, true),
            net("Office-5G", 3, true, false, false),
            net("Studio_Guest", 2, true, true, false),
            net("CoffeeSpot Free", 1, false, false, false),
        ],
        has_bt: true,
        bt_on: true,
        bt_device: "Sony WH-1000XM5".into(),
        bt_devices: vec![BtDeviceStatus { mac: "AA:BB:CC:11:22:33".into(), name: "Sony WH-1000XM5".into(), icon: "audio-headphones".into(), connected: true, battery: Some(85), busy: false }],
        volume: 62.0,
        has_backlight: true,
        brightness: 78.0,
        battery: Some(76),
        battery_minutes: Some(320),
        charging: cable == "charging",
        plugged: !cable.is_empty(),
        weak_source: cable == "weak",
        power_mode: Some(1),
        nfc: Some(true),
        torch: Some(false),
        kbd_light: Some((2, 3)),
        vpn: Some(("Office".into(), 2)),
        hotspot: Some(Default::default()),
        mobile: Some(MobileStatus { state: 4, data: true, online: true, bars: 3, generation: "5G".into(), operator: "Kyivstar".into(), ..Default::default() }),
        streams: vec![StreamStatus { app: "Favor Browser".into(), volume: 80.0, ..Default::default() }],
        ..Default::default()
    }
}

fn notes() -> Vec<NotifyNote> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let note = |id, app: &str, desktop: &str, summary: &str, body: &str, ago| NotifyNote {
        id,
        app: app.into(),
        desktop: desktop.into(),
        icon: desktop.into(),
        summary: summary.into(),
        body: body.into(),
        time: now - ago,
        ..Default::default()
    };
    let mut v = vec![
        note(1, "Telegram Desktop", "telegram", "Олена", "Зустрінемось о сьомій біля входу? Квитки в мене.", 120),
        note(2, "Обновления", "favor-settings", "Обновления установлены", "Перезагрузите устройство, когда будет удобно.", 1500),
        note(3, "Магазин приложений", "favor-store", "Krita обновлена", "Версия 5.3 готова к работе.", 4000),
        note(4, "Календарь", "favor-calendar", "Встреча через 10 минут", "Планёрка, комната 4", 7200),
    ];
    v[0].actions = vec![("reply".into(), "Ответить".into()), ("read".into(), "Прочитано".into())];
    v
}

/// A program with plain windows, by the bare protocol.
struct Program {
    sock: UnixStream,
    read: Vec<u8>,
    last_id: u32,
    globals: HashMap<String, u32>,
    serial: u32,
}

impl Program {
    fn id(&mut self) -> u32 {
        self.last_id += 1;
        self.last_id
    }

    fn send(&mut self, object: u32, opcode: u32, words: &[u32]) {
        let head = [object, ((8 + words.len() as u32 * 4) << 16) | opcode];
        let bytes: Vec<u8> = head.iter().chain(words).flat_map(|w| w.to_ne_bytes()).collect();
        self.sock.write_all(&bytes).expect("send");
    }

    fn text(s: &str) -> Vec<u32> {
        let mut raw = [s.as_bytes(), &[0]].concat();
        let len = raw.len() as u32;
        raw.resize(raw.len().next_multiple_of(4), 0);
        std::iter::once(len).chain(raw.chunks(4).map(|c| u32::from_ne_bytes(c.try_into().unwrap()))).collect()
    }

    /// Reads what came: globals of the registry (object 2) and the serial of a configure.
    fn receive(&mut self, xdg_surface: u32) {
        let mut part = [0; 4096];
        while let Ok(n @ 1..) = self.sock.read(&mut part) {
            self.read.extend(&part[..n]);
        }
        while self.read.len() >= 8 {
            let word = |at: usize| u32::from_ne_bytes(self.read[at..at + 4].try_into().unwrap());
            let (object, size, opcode) = (word(0), (word(4) >> 16) as usize, word(4) & 0xffff);
            if self.read.len() < size {
                break;
            }
            if object == 2 && opcode == 0 {
                let len = word(12) as usize;
                let (name, interface) = (word(8), String::from_utf8_lossy(&self.read[16..15 + len]).into_owned());
                self.globals.insert(interface, name);
            } else if object == xdg_surface && opcode == 0 {
                self.serial = word(8);
            }
            self.read.drain(..size);
        }
    }

    fn bind(&mut self, interface: &str, version: u32) -> u32 {
        let id = self.id();
        let mut words = vec![self.globals[interface]];
        words.extend(Self::text(interface));
        words.extend([version, id]);
        self.send(2, 0, &words);
        id
    }
}

struct Look {
    event_loop: EventLoop<'static, FavorState<HeadlessBackend>>,
    state: FavorState<HeadlessBackend>,
    output: Output,
    renderer: PixmanRenderer,
    size: (i32, i32),
    time_ms: u64,
    /// Kept connected.
    programs: Vec<Program>,
}

impl Look {
    fn new(root: &Path, w: i32, h: i32, tablet: bool, scale: f64) -> Self {
        let event_loop = EventLoop::try_new().expect("event loop");
        let display: Display<FavorState<HeadlessBackend>> = Display::new().expect("display");
        let mut state = FavorState::init_headless(display, event_loop.handle(), HeadlessBackend, BackendKind::Pixman);
        state.wm.config_root = root.to_path_buf();
        let s = &mut state.wm.settings;
        *s = favor_config::Settings::default();
        s.session.user_name = "Anna".into();
        s.locale.language = var("FAVOR_LOOK_LANG").unwrap_or("ru".into());
        s.appearance.dark = var("FAVOR_LOOK_LIGHT").is_none();
        s.desktop.tablet_mode = tablet;
        s.desktop.gestures_shown = true;
        s.apps.folders = vec![favor_config::AppFolder { name: "Творчество".into(), apps: ["gimp", "krita", "blender", "obs"].map(String::from).to_vec() }];
        // Only what the screen says is seen; the program stands still.
        s.appearance.animations = false;
        sizes(s);
        favor_ui::apply_language(&s.locale.language.clone());

        let mode = OutputMode { size: ((w as f64 * scale) as i32, (h as f64 * scale) as i32).into(), refresh: 60_000 };
        let props = PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "FavorOS".into(), model: "Look".into() };
        let output = Output::new(OUTPUT_NAME.to_string(), props);
        output.change_current_state(Some(mode), Some(Transform::Normal), Some(OutputScale::Fractional(scale)), Some((0, 0).into()));
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));
        let m = DisplayMode { width: mode.size.w as u32, height: mode.size.h as u32, refresh_mhz: 60_000, preferred: true };
        state.display_state.upsert(OutputInfo {
            name: OUTPUT_NAME.into(),
            make: "FavorOS".into(),
            model: "Look".into(),
            physical_mm: (0, 0),
            enabled: true,
            primary: true,
            current: Some(m),
            modes: vec![m],
            scale,
            transform: "normal".into(),
            position: (0, 0),
            explicit_position: None,
            vrr: false,
            vrr_capable: false,
        });
        state.enable_headless_shell(w as u32, scale as f32).expect("shell");
        state.on_shell_settings_changed();
        state.relayout_outputs();
        let now: Duration = state.clock.now().into();
        state.background.apply_appearance(&state.wm.settings.appearance.clone(), now);
        state.apply_shell_system_status(status());
        state.handle_notify_client_event(NotifyClientEvent::History(notes()));
        Self { event_loop, state, output, renderer: PixmanRenderer::new().expect("pixman"), size: (w, h), time_ms: 1000, programs: Vec::new() }
    }

    fn pump(&mut self) {
        for _ in 0..6 {
            self.event_loop.dispatch(Some(Duration::from_millis(1)), &mut self.state).expect("dispatch");
            self.state.display_handle.flush_clients().expect("flush");
        }
    }

    /// Opens windows of these programs: (program, title, colour).
    fn open_windows(&mut self, windows: &[(&str, &str, u32)]) {
        let (server, sock) = UnixStream::pair().expect("pair");
        sock.set_nonblocking(true).expect("nonblocking");
        self.state.display_handle.insert_client(server, Arc::new(ClientState::default())).expect("client");
        let mut p = Program { sock, read: Vec::new(), last_id: 1, globals: HashMap::new(), serial: 0 };
        let registry = p.id();
        p.send(1, 1, &[registry]);
        self.pump();
        p.receive(0);
        let bars = p.bind("zxdg_decoration_manager_v1", 1);
        let [compositor, shell, pixels, viewporter] =
            [("wl_compositor", 5), ("xdg_wm_base", 5), ("wp_single_pixel_buffer_manager_v1", 1), ("wp_viewporter", 1)].map(|(i, v)| p.bind(i, v));
        for &(app, title, rgb) in windows {
            let [surface, xdg, toplevel, bar, buffer, viewport] = std::array::from_fn(|_| p.id());
            p.send(compositor, 0, &[surface]);
            p.send(shell, 2, &[xdg, surface]);
            p.send(xdg, 1, &[toplevel]);
            p.send(toplevel, 2, &Program::text(title));
            p.send(toplevel, 3, &Program::text(app));
            // A title bar of the system.
            p.send(bars, 1, &[bar, toplevel]);
            p.send(bar, 1, &[2]);
            p.send(surface, 6, &[]);
            self.pump();
            p.receive(xdg);
            p.send(xdg, 4, &[p.serial]);
            let [r, g, b] = [16, 8, 0].map(|at| (rgb >> at & 0xff) * 0x0101_0101);
            p.send(pixels, 1, &[buffer, r, g, b, u32::MAX]);
            p.send(viewporter, 1, &[viewport, surface]);
            let (w, h) = if self.state.wm.settings.desktop.tablet_mode { (self.size.0, self.size.1 - 80) } else { (760, 480) };
            p.send(viewport, 2, &[w as u32, h as u32]);
            p.send(surface, 1, &[buffer, 0, 0]);
            p.send(surface, 6, &[]);
            self.pump();
            // The window took the size it was asked for.
            let known = p.serial;
            p.receive(xdg);
            if p.serial != known {
                p.send(xdg, 4, &[p.serial]);
                p.send(surface, 6, &[]);
                self.pump();
            }
        }
        self.settle();
        self.programs.push(p);
    }

    /// Lets what was opened come to its place (some of it runs by the clock of the machine).
    fn settle(&mut self) {
        for _ in 0..14 {
            self.event_loop.dispatch(Some(Duration::from_millis(1)), &mut self.state).expect("dispatch");
            self.state.sync_shell_wm_state();
            self.state.shell_tick_animations_at(self.state.clock.now().into());
            self.state.prepare_shell_render(&self.output, &mut self.renderer);
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    fn picture(&mut self, path: &Path) {
        self.settle();
        let size = Size::from(self.size);
        self.state.background.prepare_render(&mut self.renderer, &mut self.state.shader_cache, OUTPUT_NAME, size);
        let (elements, clear) = output_elements(
            &self.output,
            &self.state.space,
            &self.state.wm,
            &self.state.session_lock,
            &self.state.builtin_shell,
            Some(OUTPUT_NAME),
            std::iter::empty(),
            &mut self.state.background,
            &mut self.state.shader_cache,
            &mut self.renderer,
            false,
        );
        let (w, h, px) = self.renderer.capture_output_rgba(&self.output, &elements, clear).expect("picture");
        image::save_buffer(path, &px, w as u32, h as u32, image::ColorType::Rgba8).expect("save");
    }

    fn send(&mut self, event: InputEvent<MockInputBackend>) {
        self.state.process_input_event_windowed::<MockInputBackend>(event, OUTPUT_NAME);
        self.time_ms += 30;
    }

    fn click(&mut self, x: i32, y: i32, code: u32) {
        let time_us = self.time_ms * 1000;
        self.send(InputEvent::PointerMotionAbsolute { event: MockAbsMotion { x: x.into(), y: y.into(), time_us } });
        for state in [ButtonState::Pressed, ButtonState::Released] {
            let time_us = self.time_ms * 1000;
            self.send(InputEvent::PointerButton { event: MockButton { code, state, time_us } });
        }
        self.settle();
    }

    fn show(&mut self, screen: &str) -> bool {
        let tablet = self.state.wm.settings.desktop.tablet_mode;
        match screen {
            "desktop" => {}
            "apps" => self.state.open_overview(1),
            "windows" => {
                self.open_windows(&WINDOWS);
                self.state.open_overview(0);
            }
            "window" => self.open_windows(&WINDOWS[..1]),
            "desktop-menu" => {
                let (w, h) = self.size;
                self.click(w / 3, h / 2, BTN_RIGHT);
            }
            "app-menu" => {
                self.state.open_overview(1);
                self.settle();
                let Some(r) = self.state.builtin_shell.overview().and_then(|o| o.folder_tile_rect("Творчество")) else { return false };
                self.click((r.x + r.w * 0.5) as i32, (r.y + r.h * 0.5) as i32, BTN_RIGHT);
            }
            "folder" => {
                self.state.open_overview(1);
                self.settle();
                let Some(r) = self.state.builtin_shell.overview().and_then(|o| o.folder_tile_rect("Творчество")) else { return false };
                self.click((r.x + r.w * 0.5) as i32, (r.y + r.h * 0.5) as i32, BTN_LEFT);
            }
            "quick" => self.state.open_control_center(),
            "quick-wifi" | "quick-bluetooth" | "quick-modes" | "quick-sound" | "quick-edit" => {
                self.state.open_control_center();
                self.settle();
                let Some(cc) = self.state.builtin_shell.control_center() else { return false };
                let r = cc.panel_rect();
                // What opens a list is at the right end of its tile, of the volume slider; the
                // pencil is the fourth button from the end.
                let (button, slider) = if tablet { (48.0, 54.0) } else { (38.0, 38.0) };
                let volume = r.h - 14.0 - button - 12.0 - 10.0 - 3.0 * slider + 6.0 + (slider - 6.0) / 2.0;
                let (x, y) = match screen {
                    "quick-wifi" => cc.list_button("wifi"),
                    "quick-bluetooth" => cc.list_button("bluetooth"),
                    "quick-modes" => cc.list_button("modes"),
                    "quick-sound" if self.size.1 < 500 => (r.w - 44.0, 48.0),
                    "quick-sound" => (r.w - 14.0 - 10.0 - 20.0, volume),
                    _ => (r.w - 14.0 - 3.5 * button - 24.0, r.h - 14.0 - button / 2.0),
                };
                self.click((r.x + x) as i32, (r.y + y) as i32, BTN_LEFT);
            }
            "notes" => self.state.open_calendar_popover(),
            "banner" => {
                let mut n = notes().remove(0);
                n.id = 9;
                self.state.handle_notify_client_event(NotifyClientEvent::Show(n));
            }
            "volume" => self.state.show_osd(OsdKind::Volume, 62.0, false),
            "lock" => self.state.lock_builtin_session(),
            "power" => self.state.open_power_menu(),
            "switcher" => {
                if tablet {
                    return false;
                }
                self.open_windows(&WINDOWS);
                self.state.open_or_step_window_switcher(false);
            }
            _ => return false,
        }
        true
    }
}

/// The sizes a person chose, from the environment.
fn sizes(s: &mut favor_config::Settings) {
    let tablet = s.desktop.tablet_mode;
    let percent = |name: &str| var(name).and_then(|v| v.parse::<f32>().ok()).map(|v| (v * 100.0).round() as u32);
    if let Some(p) = percent("FAVOR_LOOK_TEXT") {
        s.set_text_percent(tablet, p);
    }
    if let Some(p) = percent("FAVOR_LOOK_ELEMENTS") {
        s.set_elements_percent(tablet, p);
    }
}

/// The dock on every monitor: it is made and goes by the switch, keeps its place from the windows
/// of its monitor, starts programs and opens its menus there. `FAVOR_LOOK_DIR` keeps pictures.
#[test]
fn every_monitor_can_have_a_dock() {
    use favor_comp::{builtin_shell::ShellLayerId, focus::PointerFocusTarget};
    let root = std::env::temp_dir().join(format!("favor-docks-{}", std::process::id()));
    made_up_home(&root);
    std::env::set_var("HOME", root.join("home"));
    std::env::set_var("FAVOR_ROOT", &root);
    std::env::set_var("XDG_DATA_DIRS", root.join("share"));
    let (w, h) = (1600, 900);
    for (position, style, top_bar) in [
        (favor_config::DockPosition::Bottom, favor_config::DockStyle::Floating, true),
        (favor_config::DockPosition::Bottom, favor_config::DockStyle::Panel, false),
        (favor_config::DockPosition::Left, favor_config::DockStyle::Floating, false),
    ] {
        let name = format!("{position:?}-{style:?}");
        let mut look = Look::new(&root, w, h, false, 1.0);
        let started = Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
        let noted = started.clone();
        look.state.builtin_shell.set_command_launcher(move |argv| noted.lock().unwrap().push(argv.to_vec()));
        let props = PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "FavorOS".into(), model: "Beside".into() };
        let second = Output::new("Look-2".to_string(), props);
        let mode = OutputMode { size: (w, h).into(), refresh: 60_000 };
        second.change_current_state(Some(mode), Some(Transform::Normal), Some(OutputScale::Fractional(1.0)), Some((w, 0).into()));
        second.set_preferred(mode);
        look.state.space.map_output(&second, (w, 0));
        let known = look.state.display_state.outputs[0].clone();
        look.state.display_state.upsert(OutputInfo { name: second.name(), primary: false, position: (w, 0), ..known });
        {
            let dock = &mut look.state.wm.settings.dock;
            (dock.position, dock.style, dock.top_bar) = (position, style, top_bar);
        }
        look.state.on_shell_settings_changed();
        look.state.relayout_outputs();
        let settle = |look: &mut Look| {
            for _ in 0..5 {
                look.settle();
                look.state.prepare_shell_render(&second, &mut look.renderer);
            }
        };
        settle(&mut look);
        let whole = Rectangle::new((w, 0).into(), (w, h).into());
        assert_eq!(look.state.work_area_for_output(&second), whole, "{name}: off, the monitor is free");
        assert!(look.state.builtin_shell.dock_glass_rect(&second, Some(OUTPUT_NAME)).is_none());

        look.state.wm.settings.dock.other_monitors = true;
        look.state.on_shell_settings_changed();
        settle(&mut look);
        let area = look.state.work_area_for_output(&second);
        assert!(area.size.w < w || area.size.h < h, "{name}: windows leave it room");
        let glass = look.state.builtin_shell.dock_glass_rect(&second, Some(OUTPUT_NAME)).expect("a dock on the second monitor");
        let main = look.state.builtin_shell.dock_glass_rect(&look.output, Some(OUTPUT_NAME)).expect("the main dock");
        assert!((glass.loc.x - main.loc.x).abs() < 200.0 && glass.size.h > 30.0, "{name}: {glass:?} beside {main:?}");

        if let Some(dir) = var("FAVOR_LOOK_DIR") {
            let (main_output, size) = (look.output.clone(), Size::from((w, h)));
            for (o, which) in [(&main_output, "main"), (&second, "second")] {
                look.state.background.prepare_render(&mut look.renderer, &mut look.state.shader_cache, &o.name(), size);
                let (elements, clear) = output_elements(
                    o,
                    &look.state.space,
                    &look.state.wm,
                    &look.state.session_lock,
                    &look.state.builtin_shell,
                    Some(OUTPUT_NAME),
                    std::iter::empty(),
                    &mut look.state.background,
                    &mut look.state.shader_cache,
                    &mut look.renderer,
                    false,
                );
                let (pw, ph, px) = look.renderer.capture_output_rgba(o, &elements, clear).expect("picture");
                let to = Path::new(&dir).join(format!("docks-{name}-{which}.png"));
                image::save_buffer(to, &px, pw as u32, ph as u32, image::ColorType::Rgba8).expect("save");
            }
        }

        // The icon of the files: it stands on both docks at the same distance from the first one.
        let icon = look.state.builtin_shell.dock().unwrap().icon_rect_for_app("favor-files").expect("pinned");
        let (dx, dy) = (glass.loc.x - main.loc.x, glass.loc.y - main.loc.y);
        let at = (w + (f64::from(icon.x + icon.w / 2.0) + dx) as i32, (f64::from(icon.y + icon.h / 2.0) + dy) as i32);
        let under = |look: &Look, x: i32, y: i32| match look.state.surface_under((f64::from(x), f64::from(y)).into()) {
            Some((PointerFocusTarget::ShellLayer(l), _)) => Some(l),
            _ => None,
        };
        assert_eq!(under(&look, at.0, at.1), Some(ShellLayerId::SideDock(0)), "{name}");
        assert_eq!(under(&look, w + w / 2, h / 3), Some(ShellLayerId::Desktop), "{name}");
        look.click(at.0, at.1, BTN_RIGHT);
        settle(&mut look);
        assert!(look.state.builtin_shell.is_context_menu_open(), "{name}");
        assert_eq!(look.state.builtin_shell.menu_origin(), whole.loc, "{name}: the menu is on the second monitor");
        look.state.close_context_menu();
        look.click(at.0, at.1, BTN_LEFT);
        assert_eq!(*started.lock().unwrap(), [["favor-files"]], "{name}");
        let from = look.state.wm.pending_dock_launches.last().expect("flies out of the icon").origin;
        assert!((from.x - f64::from(at.0)).abs() < 40.0 && (from.y - f64::from(at.1)).abs() < 40.0, "{name}: {from:?} is not {at:?}");

        // Off again: nothing is left of it.
        look.state.wm.settings.dock.other_monitors = false;
        look.state.on_shell_settings_changed();
        settle(&mut look);
        assert_eq!(look.state.work_area_for_output(&second), whole, "{name}");
        assert!(look.state.builtin_shell.dock_glass_rect(&second, Some(OUTPUT_NAME)).is_none(), "{name}");
        assert_eq!(under(&look, at.0, at.1), Some(ShellLayerId::Desktop), "{name}");

        // The monitor is unplugged with its dock on.
        look.state.wm.settings.dock.other_monitors = true;
        look.state.on_shell_settings_changed();
        settle(&mut look);
        look.state.space.unmap_output(&second);
        look.state.relayout_outputs();
        look.settle();
        assert_eq!(under(&look, at.0, at.1), None, "{name}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "draws pictures for people"]
fn pictures_of_the_shell() {
    let dir = PathBuf::from(var("FAVOR_LOOK_DIR").expect("FAVOR_LOOK_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let root = std::env::temp_dir().join(format!("favor-look-{}", std::process::id()));
    made_up_home(&root);
    std::env::set_var("HOME", root.join("home"));
    std::env::set_var("FAVOR_ROOT", &root);
    std::env::set_var("XDG_DATA_DIRS", root.join("share"));
    let scale = var("FAVOR_LOOK_SCALE").and_then(|v| v.parse().ok()).unwrap_or(1.0);
    for (name, w, h, tablet) in DEVICES {
        if !chosen("FAVOR_LOOK_ON", name) {
            continue;
        }
        for screen in SCREENS {
            if !chosen("FAVOR_LOOK_AT", screen) {
                continue;
            }
            let mut look = Look::new(&root, w, h, tablet, scale);
            look.settle();
            if look.show(screen) {
                look.picture(&dir.join(format!("{name}-{screen}.png")));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A screen nobody touches costs nothing: with animations on, everything the shell opens comes to
/// rest. What goes on drawing keeps the graphics chip of a phone at its highest speed.
#[test]
fn what_is_open_comes_to_rest() {
    let root = std::env::temp_dir().join(format!("favor-rest-{}", std::process::id()));
    made_up_home(&root);
    std::env::set_var("HOME", root.join("home"));
    std::env::set_var("FAVOR_ROOT", &root);
    std::env::set_var("XDG_DATA_DIRS", root.join("share"));
    let mut restless = Vec::new();
    for screen in ["desktop", "apps", "windows", "quick", "notes", "window"] {
        let mut look = Look::new(&root, 540, 1200, true, 1.0);
        look.state.wm.settings.appearance.animations = true;
        look.state.on_shell_settings_changed();
        look.settle();
        assert!(look.show(screen));
        let (mut frames, mut late, from) = (0, 0, std::time::Instant::now());
        while from.elapsed() < Duration::from_millis(3500) {
            look.event_loop.dispatch(Some(Duration::from_millis(1)), &mut look.state).expect("dispatch");
            look.state.sync_shell_wm_state();
            let now = look.state.clock.now().into();
            look.state.shell_tick_animations_at(now);
            look.state.wm.advance_animations(now);
            look.state.prepare_shell_render(&look.output, &mut look.renderer);
            frames += 1;
            if from.elapsed() > Duration::from_millis(2500) && look.state.builtin_shell.has_active_animations() {
                late += 1;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        if late > 0 {
            restless.push(format!("{screen}: {late} of {frames}"));
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    assert!(restless.is_empty(), "{restless:?}");
}
