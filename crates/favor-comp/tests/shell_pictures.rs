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

const SCREENS: [&str; 84] = [
    "pin",    "desktop", "desktop-widgets", "desktop-widget-size", "desktop-widget-list", "desktop-carry", "desktop-pages", "desktop-folder", "desktop-folder-open", "desktop-folder-pages", "desktop-program-menu", "desktop-remove", "desktop-removed", "desktop-menu", "apps", "app-menu", "program-menu", "dock-menu", "folder", "windows", "quick", "quick-wifi",
    "quick-bluetooth", "quick-modes", "quick-sound", "quick-edit", "quick-shelf", "quick-reset", "quick-torch", "quick-media", "notes", "notes-quiet", "notes-media", "banner", "volume", "sound", "sound-play", "sound-all", "sound-outputs", "rings", "ring-hint", "lock", "lock-media", "lock-video",
    "power", "window", "switcher", "shot", "shot-flies", "split", "clip", "clip-word", "clip-image", "pen", "pen-0350", "pen-0700", "pen-0950", "pen-1250", "pen-comes", "pen-searches", "pen-missing", "pen-lock", "pen-full", "pen-connects", "pen-done", "pen-counts", "pen-failed", "camera", "camera-dot", "camera-list", "camera-close", "camera-full", "camera-lock", "one-hand", "record", "record-app", "record-apps", "record-choice", "saver", "notes-held", "notes-silent", "notes-off", "notes-snooze", "notes-snooze-list",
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
        torch: Some(true),
        torch_level: Some((70, 100)),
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
        note(5, "Файлы", "favor-files", "Копирование фотографий", "Осталось 2 минуты", 20),
    ];
    v[4].value = 42;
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
        let mut elements = elements;
        let hint = self.state.builtin_shell.render_one_hand(&self.output, Some(OUTPUT_NAME), &mut self.renderer);
        let (above, down) = (usize::from(hint.is_some()), self.state.builtin_shell.one_hand_px(&self.output, Some(OUTPUT_NAME)));
        if let Some(e) = hint {
            elements.insert(0, e);
        }
        let elements = favor_comp::one_hand::lowered(&elements, above, down);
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

    /// Pressed until it is known for a hold.
    fn hold(&mut self, x: i32, y: i32) {
        let time_us = self.time_ms * 1000;
        self.send(InputEvent::PointerMotionAbsolute { event: MockAbsMotion { x: x.into(), y: y.into(), time_us } });
        self.send(InputEvent::PointerButton { event: MockButton { code: BTN_LEFT, state: ButtonState::Pressed, time_us } });
        self.settle();
        std::thread::sleep(Duration::from_millis(450));
        self.settle();
        let time_us = self.time_ms * 1000;
        self.send(InputEvent::PointerButton { event: MockButton { code: BTN_LEFT, state: ButtonState::Released, time_us } });
        self.settle();
    }

    fn show(&mut self, screen: &str) -> bool {
        let tablet = self.state.wm.settings.desktop.tablet_mode;
        match screen {
            "desktop" => {}
            "desktop-widgets" | "desktop-widget-size" | "desktop-widget-list" => {
                if !tablet {
                    return false;
                }
                use favor_shell::desktop::WidgetKind as K;
                let desk = self.state.builtin_shell.desktop_mut().unwrap();
                desk.set_player(Some(&favor_shell::tray::Player::sample()));
                desk.set_news("card\tagenda\tСегодня ничего не запланировано.\nrow\tВстреча с Ириной\tКафе на Подоле\t12:30\t-1\nrow\tТренировка\t\t19:00\t-1\ncard\tbatteries\t\nrow\tПланшет\t\t82%\t82\nrow\tПеро\t\t15%\t15\ncard\tnotes\t\nrow\tСписок покупок\tМолоко, хлеб, яблоки\t\t-1\n");
                if screen == "desktop-widget-list" {
                    desk.open_picker();
                    let button = desk.picker_card(K::Calendar).unwrap().1.center();
                    desk.on_pointer_motion(button.0, button.1);
                    desk.on_pointer_button(BTN_LEFT, true, false);
                    desk.on_pointer_button(BTN_LEFT, false, false);
                } else {
                    let kinds = if screen == "desktop-widgets" { &[K::Digital, K::Music, K::Calendar, K::Analog][..] } else { &[K::Analog][..] };
                    for k in kinds {
                        desk.add_widget(*k);
                    }
                    if screen == "desktop-widgets" {
                        desk.close_open();
                    }
                }
                for _ in 0..4 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    self.settle();
                }
            }
            // The first icon held over the third one, that has made room.
            "desktop-pages" => {
                if !tablet {
                    return false;
                }
                let desk = self.state.builtin_shell.desktop_mut().unwrap();
                let main = desk.main_screen();
                let Some(p) = desk.placed().get(2).map(|p| (p.x + 40.0, p.y + 30.0)) else { return false };
                desk.on_pointer_motion(p.0, p.1);
                desk.on_pointer_button(BTN_LEFT, true, false);
                desk.on_pointer_motion(p.0 + 20.0, p.1);
                desk.on_pointer_motion(main.right() - 4.0, p.1);
                std::thread::sleep(std::time::Duration::from_millis(520));
                desk.tick_animations(std::time::Instant::now());
                std::thread::sleep(std::time::Duration::from_millis(800));
                desk.tick_animations(std::time::Instant::now());
                desk.on_pointer_motion(p.0, p.1);
                desk.on_pointer_button(BTN_LEFT, false, false);
                std::thread::sleep(std::time::Duration::from_millis(900));
                desk.tick_animations(std::time::Instant::now());
                // Half way to the first page.
                desk.pan_begin(100.0, 0);
                desk.pan_to(100.0 + main.w * 0.4, 400);
            }
            "desktop-remove" | "desktop-removed" => {
                if !tablet {
                    return false;
                }
                let desk = self.state.builtin_shell.desktop_mut().unwrap();
                let Some(at) = desk.placed().first().map(|p| (p.x + 40.0, p.y + 30.0)) else { return false };
                desk.on_pointer_motion(at.0, at.1);
                desk.on_pointer_button(BTN_LEFT, true, false);
                desk.on_pointer_motion(at.0 + 20.0, at.1);
                let to = desk.target_rect(favor_shell::desktop::DropPlace::Remove).unwrap().center();
                desk.on_pointer_motion(to.0, to.1 + 10.0);
                if screen == "desktop-removed" {
                    desk.on_pointer_button(BTN_LEFT, false, false);
                    desk.flush_background_ops();
                }
                for _ in 0..4 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    self.settle();
                    self.state.builtin_shell.desktop_mut().unwrap().tick_animations(std::time::Instant::now());
                }
            }
            "desktop-carry" => {
                let Some(desk) = self.state.builtin_shell.desktop() else { return false };
                let at: Vec<(f32, f32)> = desk.placed().iter().map(|p| (p.x + 40.0, p.y + 30.0)).collect();
                let (Some(&a), Some(&b)) = (at.first(), at.get(2)) else { return false };
                if !tablet {
                    return false;
                }
                let desk = self.state.builtin_shell.desktop_mut().unwrap();
                desk.on_pointer_motion(a.0, a.1);
                desk.on_pointer_button(BTN_LEFT, true, false);
                desk.on_pointer_motion(a.0 + 20.0, a.1);
                desk.on_pointer_motion(b.0 - 14.0, b.1 + 8.0);
                desk.tick_animations(std::time::Instant::now() + std::time::Duration::from_millis(700));
                std::thread::sleep(std::time::Duration::from_millis(900));
                desk.tick_animations(std::time::Instant::now());
            }
            "apps" => self.state.open_overview(1),
            "windows" => {
                self.open_windows(&WINDOWS);
                self.state.open_overview(0);
            }
            "window" => self.open_windows(&WINDOWS[..1]),
            // The question before a program is pinned.
            "pin" => {
                if !tablet {
                    return false;
                }
                self.open_windows(&WINDOWS[..1]);
                self.settle();
                self.state.wm.settings.desktop.app_pinning = true;
                let id = self.state.wm.active_window_id.unwrap();
                self.state.run_window_command(id, &favor_comp::window_menu::WindowCommand::Pin);
                self.state.wm.settings.desktop.app_pinning = false;
            }
            // A folder of programs, and one program held over another.
            "desktop-folder" | "desktop-folder-open" | "desktop-folder-pages" | "desktop-program-menu" => {
                if !tablet {
                    return false;
                }
                let desk = self.state.builtin_shell.desktop_mut().unwrap();
                let dir = desk.desktop_path().to_path_buf();
                let folder = dir.join("Игры");
                std::fs::create_dir_all(&folder).unwrap();
                for (i, (dir, id)) in [(&folder, "gimp"), (&folder, "vlc"), (&folder, "krita"), (&dir, "obs"), (&dir, "blender")].into_iter().enumerate() {
                    let icon = ["favor-files", "favor-store", "favor-terminal", "favor-settings", "favor-notes"][i];
                    let text = format!("[Desktop Entry]\nType=Application\nName={id}\nExec={id}\nIcon={icon}\n");
                    std::fs::write(dir.join(format!("{id}.desktop")), text).unwrap();
                }
                if screen == "desktop-program-menu" {
                    let text = "[Desktop Entry]\nType=Application\nName=Файлы\nExec=favor-files\nIcon=favor-files\nActions=a;b;\n\n[Desktop Action a]\nName=Загрузки\nExec=favor-files a\n\n[Desktop Action b]\nName=Корзина\nExec=favor-files b\n";
                    std::fs::write(dir.join("favor-files.desktop"), text).unwrap();
                    desk.refresh_icons();
                    let p = desk.placed().iter().find(|p| p.name == "favor-files.desktop").map(|p| (p.x + 40.0, p.y + 30.0)).unwrap();
                    self.click(p.0 as i32, p.1 as i32, BTN_RIGHT);
                    return true;
                }
                desk.refresh_icons();
                if screen == "desktop-folder-pages" {
                    for i in 0..18 {
                        let icon = ["favor-files", "favor-store", "favor-terminal", "favor-settings"][i % 4];
                        let text = format!("[Desktop Entry]\nType=Application\nName=Игра {i}\nExec=g\nIcon={icon}\n");
                        std::fs::write(folder.join(format!("g{i:02}.desktop")), text).unwrap();
                    }
                    desk.refresh_icons();
                }
                if screen.starts_with("desktop-folder-") {
                    let p = desk.placed().iter().find(|p| p.name == "Игры").map(|p| (p.x + 40.0, p.y + 30.0)).unwrap();
                    desk.on_pointer_motion(p.0, p.1);
                    desk.on_pointer_button(BTN_LEFT, true, false);
                    desk.on_pointer_button(BTN_LEFT, false, false);
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    desk.tick_animations(std::time::Instant::now());
                    if screen == "desktop-folder-pages" {
                        desk.pan_begin(300.0, 0);
                        desk.pan_to(200.0, 40);
                    }
                    return true;
                }
                let at = |n: &str| desk.placed().iter().find(|p| p.name == n).map(|p| (p.x + 40.0, p.y + 30.0)).unwrap();
                let (a, b) = (at("obs.desktop"), at("blender.desktop"));
                desk.on_pointer_motion(a.0, a.1);
                desk.on_pointer_button(BTN_LEFT, true, false);
                desk.on_pointer_motion(a.0 + 10.0, a.1);
                desk.on_pointer_motion(b.0 + 14.0, b.1 + 10.0);
            }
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
            "program-menu" => {
                self.state.open_overview(1);
                self.settle();
                let Some(r) = self.state.builtin_shell.overview().and_then(|o| o.menu_icon(if self.size.1 < 500 { "vlc" } else { "favor-files" })) else { return false };
                self.click((r.x + r.w * 0.5) as i32, (r.y + r.h * 0.5) as i32, BTN_RIGHT);
                let menu = self.state.builtin_shell.context_menu_rect().expect("a menu");
                let apart = menu.right() <= r.x || menu.x >= r.right() || menu.bottom() <= r.y || menu.y >= r.bottom();
                assert!(!tablet || apart, "{screen}: {menu:?} over {r:?}");
            }
            "dock-menu" => {
                let Some(r) = self.state.builtin_shell.dock().and_then(|d| d.icon_rect_for_app("favor-files")) else { return false };
                self.click((r.x + r.w * 0.5) as i32, (r.y + r.h * 0.5) as i32, BTN_RIGHT);
                let menu = self.state.builtin_shell.context_menu_rect().expect("a menu");
                let apart = menu.right() <= r.x || menu.x >= r.right() || menu.bottom() <= r.y || menu.y >= r.bottom();
                assert!(!tablet || apart, "{screen}: {menu:?} over {r:?}");
            }
            "folder" => {
                self.state.open_overview(1);
                self.settle();
                let Some(r) = self.state.builtin_shell.overview().and_then(|o| o.folder_tile_rect("Творчество")) else { return false };
                self.click((r.x + r.w * 0.5) as i32, (r.y + r.h * 0.5) as i32, BTN_LEFT);
            }
            "quick-media" | "notes-media" => {
                self.state.show_player(Some(favor_shell::tray::Player::sample()));
                if screen == "quick-media" { self.state.open_control_center() } else { self.state.open_calendar_popover() }
            }
            "quick" => self.state.open_control_center(),
            "quick-torch" => {
                if !tablet {
                    return false;
                }
                self.state.open_control_center();
                self.settle();
                // The computer the pictures are made on has no lamp.
                self.state.apply_shell_system_status(status());
                let Some(cc) = self.state.builtin_shell.control_center() else { return false };
                cc.show_torch_card();
                (0..4).for_each(|_| self.settle());
            }
            "quick-wifi" | "quick-bluetooth" | "quick-modes" | "quick-sound" | "quick-edit" | "quick-shelf" | "quick-reset" => {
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
                if matches!(screen, "quick-shelf" | "quick-reset") {
                    if !tablet {
                        return false;
                    }
                    for _ in 0..3 {
                        self.settle();
                        let r = self.state.builtin_shell.control_center().unwrap().panel_rect();
                        self.click((r.x + r.w - 40.0) as i32, (r.y + 32.0) as i32, BTN_LEFT);
                    }
                    self.settle();
                    self.state.builtin_shell.control_center().unwrap().show_edit_end(screen == "quick-reset");
                }
            }
            "notes" => self.state.open_calendar_popover(),
            "notes-quiet" => {
                self.state.wm.settings.notifications.silent_apps = vec!["Telegram Desktop".into()];
                self.state.open_calendar_popover();
                self.settle();
                self.state.wm.settings.notifications.silent_apps.clear();
            }
            "notes-held" | "notes-silent" | "notes-off" | "notes-snooze" | "notes-snooze-list" => {
                if !tablet {
                    return false;
                }
                self.state.wm.settings.notifications.snooze = screen.starts_with("notes-snooze");
                self.state.open_calendar_popover();
                self.settle();
                let r = self.state.builtin_shell.calendar().unwrap().panel_rect();
                let (x, y, w) = (r.x as i32, r.y as i32, if r.w < 700.0 { r.w as i32 } else { 392 });
                if screen.starts_with("notes-snooze") {
                    self.click(x + w - 16 - 32, y + 54 + 98, BTN_LEFT);
                    if screen == "notes-snooze-list" {
                        self.click(x + 80, y + 54 + 42, BTN_LEFT);
                    }
                } else {
                    self.hold(x + 120, y + 54 + 30);
                    match screen {
                        "notes-silent" => self.click(x + 120, y + 54 + 170, BTN_LEFT),
                        "notes-off" => self.click(x + 170, y + 54 + 235, BTN_LEFT),
                        _ => {}
                    }
                }
            }
            "banner" => {
                let mut n = notes().remove(0);
                n.id = 9;
                self.state.handle_notify_client_event(NotifyClientEvent::Show(n));
            }
            "volume" => self.state.show_osd(OsdKind::Volume, 62.0, false),
            "rings" | "ring-hint" => {
                if !tablet {
                    return false;
                }
                self.state.feeler.shakes = true;
                self.state.show_osd(OsdKind::Volume, 62.0, false);
                self.settle();
                let r = self.state.builtin_shell.osd().unwrap().panel_rect();
                self.click((r.x + 30.0) as i32, (r.y + 30.0) as i32, BTN_LEFT);
                if screen == "ring-hint" {
                    self.settle();
                    let one = 52.0;
                    let (dx, dy) = if self.state.builtin_shell.osd().unwrap().panel_rect().x < r.x { (one, 0.0) } else { (0.0, one) };
                    self.click((r.x + 30.0 - dx) as i32, (r.y + 30.0 - dy) as i32, BTN_LEFT);
                    assert!(self.state.builtin_shell.is_hint_shown(), "a ring mode is said in words");
                }
            }
            "lock" | "lock-media" | "lock-video" => {
                if screen == "lock-video" {
                    self.state.wm.settings.desktop.lock_right = favor_config::LockShortcut::VideoCamera;
                }
                if screen == "lock-media" {
                    self.state.show_player(Some(favor_shell::tray::Player::sample()));
                }
                favor_shell::lock::pretend_camera();
                self.state.lock_builtin_session();
            }
            "power" => self.state.open_power_menu(),
            "split" => {
                if !tablet {
                    return false;
                }
                self.open_windows(&WINDOWS);
                self.state.open_overview(0);
                (0..3).for_each(|_| self.settle());
                let id = self.state.wm.windows.last().expect("a window").id;
                self.state.tablet_stage(id);
                (0..5).for_each(|_| self.settle());
            }
            "shot" | "shot-flies" => {
                if !tablet {
                    return false;
                }
                self.open_windows(&WINDOWS);
                let (w, h) = (self.size.0 as u32, self.size.1 as u32);
                let rgba = (0..w * h).flat_map(|i| [(i % w * 200 / w) as u8 + 30, (i / w * 160 / h) as u8 + 40, 190, 255]).collect();
                self.state.show_shot_card("/nowhere.png".into(), favor_comp::screenshot::Picture { width: w, height: h, rgba }, OUTPUT_NAME, None);
                if screen == "shot" {
                    (0..5).for_each(|_| self.settle());
                }
            }
            "clip" | "clip-word" | "clip-image" => {
                if !tablet {
                    return false;
                }
                use favor_shell::clip_card::Copied;
                self.open_windows(&WINDOWS);
                self.state.clip_card_for_tests(match screen {
                    "clip" => Copied::Text("Встреча в пятницу в 18:30, адрес пришлю ближе к делу".into()),
                    "clip-word" => Copied::Text("Привет".into()),
                    _ => Copied::Image { width: 160, height: 120, rgba: (0..160 * 120).flat_map(|i| [(i % 160) as u8, (i / 160) as u8 + 60, 190, 255]).collect() },
                });
                (0..5).for_each(|_| self.settle());
            }
            "pen-0350" | "pen-0700" | "pen-0950" | "pen-1250" => {
                self.state.wm.settings.appearance.animations = true;
                self.open_windows(&WINDOWS);
                self.settle();
                self.state.pen_card_for_tests("Lenovo Tab Pen Plus", favor_shell::pen_card::Stage::Found);
                // `picture` settles once more.
                let until = std::time::Instant::now() + Duration::from_millis(screen[4..].parse::<u64>().unwrap() - 200);
                while std::time::Instant::now() < until {
                    self.state.prepare_shell_render(&self.output, &mut self.renderer);
                    std::thread::sleep(Duration::from_millis(8));
                }
            }
            "pen" | "pen-comes" | "pen-searches" | "pen-missing" | "pen-counts" | "pen-connects" | "pen-done" | "pen-failed" => {
                use favor_shell::pen_card::Stage;
                self.state.wm.settings.appearance.animations = true;
                self.open_windows(&WINDOWS);
                self.state.pen_card_for_tests("Lenovo Tab Pen Plus", if screen == "pen-comes" { Stage::Coming } else if matches!(screen, "pen-searches" | "pen-missing") { Stage::Searching } else { Stage::Found });
                (0..10).for_each(|_| self.settle());
                let stage = match screen {
                    "pen-connects" => Stage::Pairing,
                    "pen-done" | "pen-counts" => Stage::Done(Some(82)),
                    "pen-failed" => Stage::Failed,
                    "pen-missing" => Stage::Missing,
                    _ => return true,
                };
                self.state.pen_card_for_tests("Lenovo Tab Pen Plus", stage);
                (0..if screen == "pen-counts" { 1 } else if screen == "pen-done" { 9 } else { 3 }).for_each(|_| self.settle());
            }
            "pen-lock" | "pen-full" => {
                use favor_comp::{builtin_shell::ShellLayerId, focus::PointerFocusTarget};
                if screen == "pen-lock" {
                    self.state.lock_builtin_session();
                } else {
                    self.open_windows(&WINDOWS);
                    let window = self.state.wm.windows.last().expect("a window").window.clone();
                    let output = self.output.clone();
                    self.state.wm_place_fullscreen(&window, &output);
                }
                (0..5).for_each(|_| self.settle());
                assert_eq!(screen == "pen-full", self.state.active_fullscreen_on_output(&self.output).is_some());
                self.state.pen_card_for_tests("Lenovo Tab Pen Plus", favor_shell::pen_card::Stage::Searching);
                (0..10).for_each(|_| self.settle());
                let (w, h) = (f64::from(self.size.0), f64::from(self.size.1));
                let mut under = |y: f64| self.state.surface_under((w / 2.0, y).into()).map(|(t, _)| t);
                assert!((1..20).any(|i| matches!(under(h * f64::from(i) / 20.0), Some(PointerFocusTarget::ShellLayer(ShellLayerId::PenCard)))), "the card takes touches");
                let beside = matches!(under(h * 0.02), Some(PointerFocusTarget::ShellLayer(ShellLayerId::LockScreen)));
                assert_eq!(beside, screen == "pen-lock", "beside it is what was there before");
            }
            "sound" | "sound-play" | "sound-all" | "sound-outputs" => {
                if !tablet {
                    return false;
                }
                if matches!(screen, "sound-play" | "sound-all") {
                    self.state.show_player(Some(favor_shell::tray::Player::sample()));
                }
                self.state.open_sound_sheet();
                self.settle();
                self.state.sound_sheet_for_tests(&screen["sound".len()..], &["Динамики планшета", "Sony WH-1000XM5", "HDMI / LG UltraGear"]);
                (0..5).for_each(|_| self.settle());
            }
            "record" | "record-app" | "record-apps" | "record-choice" => {
                self.open_windows(&WINDOWS);
                self.settle();
                self.state.open_record_panel();
                (0..5).for_each(|_| self.settle());
                self.state.record_panel_for_tests(&screen["record".len()..]);
                (0..5).for_each(|_| self.settle());
            }
            "saver" => {
                if !tablet {
                    return false;
                }
                self.open_windows(&WINDOWS[..1]);
                let c = favor_config::power_tuning::PowerTuningConfig { low_battery_saver: false, ..Default::default() };
                c.save(&self.state.wm.config_root().to_path_buf()).unwrap();
                self.state.battery_for_tests(false, 21);
                self.state.battery_for_tests(false, 20);
                (0..8).for_each(|_| self.settle());
            }
            "one-hand" => {
                if !tablet || self.size.0 > self.size.1 {
                    return false;
                }
                self.open_windows(&WINDOWS[..1]);
                (0..3).for_each(|_| self.settle());
                self.state.wm.settings.desktop.one_hand = true;
                self.state.one_hand_starts();
                let now: Duration = self.state.clock.now().into();
                for ms in [0, 700] {
                    let output = self.output.clone();
                    self.state.advance_animations_for_output(now + Duration::from_millis(ms), &output);
                }
                self.state.wm.settings.desktop.one_hand = false;
            }
            "camera-full" | "camera-lock" => {
                use favor_config::privacy::Sensors;
                if screen == "camera-lock" {
                    self.state.lock_builtin_session();
                } else {
                    self.open_windows(&WINDOWS[..1]);
                    self.settle();
                    let window = self.state.wm.windows.last().expect("a window").window.clone();
                    let output = self.output.clone();
                    self.state.wm_place_fullscreen(&window, &output);
                }
                self.state.privacy_for_tests(Sensors { camera: true, ..Default::default() }, Vec::new());
                (0..5).for_each(|_| self.settle());
            }
            "camera" | "camera-dot" | "camera-list" | "camera-close" => {
                use favor_config::privacy::{Sensors, Usage};
                let of = |sensor: &str, app: &str| Usage { sensor: sensor.into(), app: app.into(), program: std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into() };
                self.open_windows(&WINDOWS);
                let both = Sensors { camera: true, microphone: true, screen: false };
                self.state.privacy_for_tests(both, vec![of("camera", "Телефон"), of("microphone", "Телефон")]);
                if screen == "camera-dot" {
                    self.settle();
                    std::thread::sleep(Duration::from_millis(3600));
                } else if screen != "camera" && tablet {
                    self.state.privacy_list_for_tests();
                }
                (0..5).for_each(|_| self.settle());
                if screen == "camera-close" && tablet {
                    self.click(self.size.0 - 190, 339, BTN_LEFT);
                    (0..2).for_each(|_| self.settle());
                }
            }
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
        // News of the system (a level, a network, the time) may move something for less than half a
        // second; what goes on moves in all of the last second.
        if late > 55 {
            restless.push(format!("{screen}: {late} of {frames}"));
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    assert!(restless.is_empty(), "{restless:?}");
}
