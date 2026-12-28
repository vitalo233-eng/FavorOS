//! `favor-vault --screenshots DIR`: the window drawn off-screen with made-up entries.

use crate::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use std::rc::Rc;

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn entry(kind: EntryKind, title: &str, user: &str, url: &str) -> VaultEntry {
    let mut e = VaultEntry::new(kind);
    e.title = title.into();
    e.username = user.into();
    e.url = url.into();
    e.secret = "k7Rw-example-2pTz".into();
    e.changed = 1_796_000_000;
    e
}

fn demo() -> VaultData {
    let mut data = VaultData::default();
    let mut mail = entry(EntryKind::Login, "Mail", "alex@example.org", "https://mail.example.org");
    mail.totp_secret = "JBSWY3DPEHPK3PXP".into();
    mail.notes = "The recovery codes are in the safe.".into();
    let mut key = entry(EntryKind::SshKey, "Home server", "", "");
    if let Ok((private, public)) = ssh::generate("home server") {
        key.secret = private;
        key.public_key = public;
    }
    let mut note = entry(EntryKind::SecureNote, "Wi-Fi at the cottage", "", "");
    note.secret.clear();
    note.notes = "Network: Lakeside\nThe router is behind the bookshelf.".into();
    data.entries = vec![
        mail,
        key,
        note,
        entry(EntryKind::Login, "Bank", "alex", "https://bank.example.com"),
        entry(EntryKind::Login, "Forum", "alex_77", "https://forum.example.net"),
        entry(EntryKind::Login, "Photos", "alex@example.org", "https://photos.example.org"),
        entry(EntryKind::Login, "Tickets", "alex@example.org", "https://tickets.example.org"),
    ];
    data.sort();
    data
}

fn named(app: &App, title: &str) -> VaultEntry {
    app.data.entries.iter().find(|e| e.title == title).cloned().unwrap_or_default()
}

type Step = (&'static str, fn(&mut App, &VaultWindow));

const STEPS: [Step; 10] = [
    ("create", |_, ui| {
        ui.set_screen("create".into());
        ui.set_master("tram lemon quiet".into());
    }),
    ("locked", |_, ui| {
        ui.set_master("".into());
        ui.set_screen("locked".into());
        ui.set_error(VaultError::WrongPassword.message().into());
    }),
    ("damaged", |_, ui| {
        ui.set_error("".into());
        ui.set_has_previous(true);
        ui.set_screen("damaged".into());
    }),
    ("empty", |app, ui| app.opened(ui, VaultData::default())),
    ("login", |app, ui| {
        app.opened(ui, demo());
        let e = named(app, "Mail");
        app.select(ui, &e.id);
        ui.set_toast(tr!("Скопировано.", "Copied.", "Скопійовано.").into());
    }),
    ("key", |app, ui| {
        ui.set_toast("".into());
        let e = named(app, "Home server");
        app.select(ui, &e.id);
    }),
    ("edit", |app, ui| {
        let e = named(app, "Bank");
        app.begin_edit(ui, &e, false);
        ui.set_form_generator(true);
        ui.set_form_reveal(true);
    }),
    ("delete", |app, ui| {
        app.end_edit(ui);
        ui.set_dialog("delete".into());
    }),
    ("options", |_, ui| ui.set_dialog("options".into())),
    ("password", |_, ui| ui.set_dialog("password".into())),
];

pub fn render(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = VaultWindow::new()?;
    favor_ui::apply_language(&std::env::var("FAVOR_LANG").unwrap_or_else(|_| "en".into()));
    let theme = ui.global::<Theme>();
    theme.set_animations(false);
    if std::env::var_os("FAVOR_TOUCH").is_some() {
        theme.set_touch(true);
        theme.set_finger(1.0);
    }
    let (w, h) = favor_ui::shot_size(900, 600);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;
    let (app, _worker) = App::new(&ui, dir.join("none.fvault"));
    APP.with(|a| *a.borrow_mut() = Some(app));
    wire(&ui);
    for (name, step) in STEPS {
        with(|app, ui| step(app, ui));
        for dark in [true, false] {
            theme.set_dark(dark);
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, w as usize);
            });
            let mut img = image::RgbaImage::new(w, h);
            for (px, c) in img.pixels_mut().zip(&buf) {
                *px = image::Rgba([c.red, c.green, c.blue, 255]);
            }
            img.save(dir.join(format!("vault-{name}-{}.png", if dark { "dark" } else { "light" })))?;
        }
    }
    Ok(())
}
