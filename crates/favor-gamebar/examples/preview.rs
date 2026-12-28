//! Renders Favor Game Bar screens to PNG over a background picture, without a display:
//! `cargo run -p favor-gamebar --example preview -- <background.png> <out-dir> [lang]`.

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, VecModel};

slint::include_modules!();

struct P(Rc<MinimalSoftwareWindow>);
impl Platform for P {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

const W: u32 = 1920;
const H: u32 = 1200;

fn load_bg(path: &str) -> Vec<[u8; 3]> {
    let dec = png::Decoder::new(std::fs::File::open(path).expect("background"));
    let mut r = dec.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    let ch = info.color_type.samples();
    let (bw, bh) = (info.width as usize, info.height as usize);
    let mut out = Vec::with_capacity((W * H) as usize);
    for y in 0..H as usize {
        for x in 0..W as usize {
            let sx = x * bw / W as usize;
            let sy = y * bh / H as usize;
            let i = (sy * bw + sx) * ch;
            out.push([buf[i], buf[i + 1], buf[i + 2]]);
        }
    }
    out
}

fn save(path: &str, bg: &[[u8; 3]], fg: &[PremultipliedRgbaColor]) {
    let mut rgb = Vec::with_capacity((W * H * 3) as usize);
    for (b, f) in bg.iter().zip(fg) {
        let a = f.alpha as u32;
        for (c, fc) in [(b[0], f.red), (b[1], f.green), (b[2], f.blue)] {
            rgb.push((fc as u32 + c as u32 * (255 - a) / 255).min(255) as u8);
        }
    }
    let mut e = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path).unwrap()), W, H);
    e.set_color(png::ColorType::Rgb);
    e.write_header().unwrap().write_image_data(&rgb).unwrap();
}

fn render(win: &MinimalSoftwareWindow) -> Vec<PremultipliedRgbaColor> {
    let mut buf = vec![PremultipliedRgbaColor::default(); (W * H) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        win.request_redraw();
        win.draw_if_needed(|r| {
            r.render(&mut buf, W as usize);
        });
    }
    buf
}

fn friend(id: &str, name: &str, status: &str, presence: i32) -> FriendItem {
    let initials: String = name.chars().take(2).collect::<String>().to_uppercase();
    let hue = name.bytes().map(i32::from).sum::<i32>() % 6;
    FriendItem { id: id.into(), name: name.into(), initials: initials.into(), hue, status_text: status.into(), presence, selected: false }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bg = load_bg(&args[1]);
    let out = &args[2];
    let lang = args.get(3).cloned().unwrap_or_else(|| "ru".into());
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(P(win.clone()))).unwrap();
    slint::select_bundled_translation(&lang).ok();
    win.set_size(slint::PhysicalSize::new(W, H));

    let ui = FavorGameBarWindow::new().unwrap();
    ui.show().unwrap();
    let t = ui.global::<Theme>();
    t.set_dark(true);
    ui.set_animations_enabled(false);
    ui.set_overlay_open(true);
    ui.set_clock("21:47".into());
    let g = |l: &str, v: &str, sub: &str, lv: f32| Gauge { label: l.into(), value: v.into(), sub: sub.into(), level: lv };
    ui.set_gauges(ModelRc::new(VecModel::from(vec![
        g("Процессор", "37%", "71 °C", 0.37),
        g("Видеокарта", "92%", "78 °C", 0.92),
        g("Память", "64%", "9.8 / 15.3 ГБ", 0.64),
        g("Видеопамять", "78%", "3.1 / 4.0 ГБ", 0.78),
    ])));
    let hist = |f: &dyn Fn(f32) -> f32| -> ModelRc<f32> {
        ModelRc::new(VecModel::from((0..60).map(|i| f(i as f32).clamp(0.0, 100.0) / 100.0).collect::<Vec<f32>>()))
    };
    ui.set_cpu_history(hist(&|x| 35.0 + 12.0 * (x / 4.0).sin() + 6.0 * (x / 1.3).cos()));
    ui.set_gpu_history(hist(&|x| 80.0 + 10.0 * (x / 6.0).sin() + 4.0 * (x / 1.7).sin()));
    ui.set_date("вт, 15 дек.".into());
    ui.set_online_count(2);
    ui.set_replay_enabled(true);
    ui.set_replay_recording(true);
    ui.set_replay_buffered(27);
    ui.set_replay_seconds(30);
    ui.set_captures(ModelRc::new(VecModel::from(vec![
        CaptureItem { path: "".into(), name: "favor-replay_2026-12-15_21-40-12.mp4".into(), video: true },
        CaptureItem { path: "".into(), name: "favor-shot_2026-12-15_21-38-55.png".into(), video: false },
    ])));
    ui.set_master_volume(0.62);
    ui.set_streams(ModelRc::new(VecModel::from(vec![
        StreamItem { id: 1, name: "re2.exe".into(), volume: 0.9 },
        StreamItem { id: 2, name: "Firefox".into(), volume: 0.35 },
        StreamItem { id: 3, name: "Discord".into(), volume: 0.7 },
    ])));
    ui.set_xbox_state(0);
    ui.set_xbox_gamertag("SoTiomake".into());
    ui.set_friends(ModelRc::new(VecModel::from(vec![
        friend("1", "NightOwl42", "Forza Horizon 5", 0),
        friend("2", "PixelKnight", "В сети", 1),
        friend("3", "Marta", "Отошла", 2),
        friend("4", "dimon_x", "Не в сети", 3),
    ])));
    ui.set_friends_preview(ModelRc::new(VecModel::from(vec![
        friend("1", "NightOwl42", "Forza Horizon 5", 0),
        friend("2", "PixelKnight", "В сети", 1),
        friend("3", "Marta", "Отошла", 2),
    ])));
    ui.set_accounts(ModelRc::new(VecModel::from(vec![
        AccountCardData { provider: "xbox".into(), title: "Xbox".into(), state: 0, name: "SoTiomake".into(), detail: "".into(), running: true },
        AccountCardData { provider: "steam".into(), title: "Steam".into(), state: 0, name: "sotiomake".into(), detail: "".into(), running: false },
        AccountCardData { provider: "discord".into(), title: "Discord".into(), state: 2, name: "".into(), detail: "".into(), running: true },
    ])));
    ui.set_invites(ModelRc::new(VecModel::from(vec![InviteItem { id: "i".into(), sender: "NightOwl42".into(), game: "Forza Horizon 5".into() }])));

    for (tab, name) in [(0, "overview"), (1, "capture"), (2, "audio"), (3, "xbox"), (4, "accounts")] {
        ui.set_active_tab(tab);
        save(&format!("{out}/{name}.png"), &bg, &render(&win));
    }
    // Keys as fingers, over an Android game.
    let item = |kind, x, y, r, label: &str, selected| TouchItem { kind, x, y, r, dx: 0.0, dy: -0.2, label: label.into(), selected };
    ui.set_touch_available(true);
    ui.set_touch_ready(true);
    ui.set_touch_enabled(true);
    ui.set_touch_has_look(true);
    ui.set_touch_game("Sky Racer".into());
    ui.set_touch_items(ModelRc::new(VecModel::from(vec![
        item(3, 0.16, 0.72, 0.12, "W S A D", false),
        item(4, 0.62, 0.42, 0.2, "Мышь", false),
        item(0, 0.86, 0.66, 0.0, "ЛКМ / RT", true),
        item(0, 0.94, 0.80, 0.0, "Пробел / Ⓐ", false),
        item(1, 0.70, 0.62, 0.0, "F", false),
        item(2, 0.45, 0.85, 0.0, "Q", false),
    ])));
    ui.set_active_tab(5);
    save(&format!("{out}/controls.png"), &bg, &render(&win));
    ui.set_game_x(200.0);
    ui.set_game_y(100.0);
    ui.set_game_w(1520.0);
    ui.set_game_h(900.0);
    ui.set_touch_editing(true);
    ui.set_touch_selected(2);
    ui.set_sel_keys(ModelRc::new(VecModel::from(vec!["ЛКМ".into(), "RT".into()])));
    save(&format!("{out}/editor.png"), &bg, &render(&win));
    ui.set_touch_selected(0);
    ui.set_sel_kind(3);
    ui.set_sel_keys(ModelRc::new(VecModel::from(vec!["W".into(), "S".into(), "A".into(), "D".into()])));
    ui.set_touch_waits(3);
    save(&format!("{out}/editor-stick.png"), &bg, &render(&win));
    ui.set_touch_waits(0);
    ui.set_touch_editing(false);

    ui.set_active_tab(3);
    ui.set_modal_kind(4);
    ui.set_modal_title("Пригласить друзей".into());
    ui.set_modal_body("Выберите, кого пригласить в эту игру.".into());
    let mut p = vec![friend("1", "NightOwl42", "Forza Horizon 5", 0), friend("2", "PixelKnight", "В сети", 1)];
    p[0].selected = true;
    ui.set_modal_players(ModelRc::new(VecModel::from(p)));
    ui.set_modal_min(1);
    ui.set_modal_max(16);
    ui.set_modal_selected_count(1);
    save(&format!("{out}/invite.png"), &bg, &render(&win));
    ui.set_modal_kind(0);
    ui.hide().unwrap();

    let hud = HudWindow::new().unwrap();
    let (hw, hh) = (230u32, 150u32);
    win.set_size(slint::PhysicalSize::new(hw, hh));
    hud.show().unwrap();
    hud.set_preset(2);
    hud.set_cpu("37%".into());
    hud.set_cpu_temp("71°".into());
    hud.set_gpu("92%".into());
    hud.set_gpu_temp("78°".into());
    hud.set_ram("9.8 GB".into());
    hud.set_vram("3.1 / 4.0 GB".into());
    hud.set_clock("21:47".into());
    let mut small = vec![PremultipliedRgbaColor::default(); (hw * hh) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        win.request_redraw();
        win.draw_if_needed(|r| {
            r.render(&mut small, hw as usize);
        });
    }
    let mut full = vec![PremultipliedRgbaColor::default(); (W * H) as usize];
    let (ox, oy) = ((W - hw - 16) as usize, 16usize);
    for y in 0..hh as usize {
        for x in 0..hw as usize {
            full[(oy + y) * W as usize + ox + x] = small[y * hw as usize + x];
        }
    }
    save(&format!("{out}/hud.png"), &bg, &full);
}
