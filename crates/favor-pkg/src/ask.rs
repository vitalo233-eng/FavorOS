//! `favor-pkg --ask`: a question another part of the system asks in a window of the desktop.
//! Each line of standard input is a JSON description of the window (a later one changes the same
//! window), each answer a line `{"answer": KEY, "choice": KEY}`; an empty answer is a refusal.

use serde::Deserialize;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::cell::Cell;
use std::io::Write;
use std::rc::Rc;

use crate::{AskButton, AskChoice, AskTarget, AskWindow, Theme};

#[derive(Default, Deserialize)]
#[serde(default)]
struct Spec {
    title: String,
    /// PNG in base64.
    icon: String,
    glyph: String,
    message: String,
    detail: String,
    buttons: Vec<Button>,
    choices: Vec<Choice>,
    choice: String,
    targets: Vec<Target>,
    busy: bool,
    /// After an answer the window waits for the next description instead of closing.
    keep: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Button {
    key: String,
    label: String,
    primary: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Choice {
    key: String,
    label: String,
    detail: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Target {
    key: String,
    label: String,
    icon: String,
    glyph: String,
}

fn picture(base64: &str) -> Image {
    let decode = || {
        let png = favor_config::base64::decode(base64)?;
        let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
        let img = if img.width().max(img.height()) > 256 { img.thumbnail(256, 256) } else { img }.to_rgba8();
        Some(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&img, img.width(), img.height())))
    };
    decode().unwrap_or_default()
}

fn show(ui: &AskWindow, s: Spec) {
    if !s.title.is_empty() {
        ui.set_heading(s.title.into());
    }
    if !s.icon.is_empty() {
        ui.set_app_icon(picture(&s.icon));
    }
    ui.set_glyph(s.glyph.into());
    ui.set_message(s.message.into());
    ui.set_detail(s.detail.into());
    ui.set_choice(s.choice.into());
    let buttons: Vec<AskButton> =
        s.buttons.into_iter().map(|b| AskButton { key: b.key.into(), label: b.label.into(), primary: b.primary }).collect();
    ui.set_buttons(ModelRc::new(VecModel::from(buttons)));
    let choices: Vec<AskChoice> =
        s.choices.into_iter().map(|c| AskChoice { key: c.key.into(), label: c.label.into(), detail: c.detail.into() }).collect();
    ui.set_choices(ModelRc::new(VecModel::from(choices)));
    let targets: Vec<AskTarget> = s
        .targets
        .into_iter()
        .map(|t| AskTarget { icon: picture(&t.icon), key: t.key.into(), label: t.label.into(), glyph: t.glyph.into() })
        .collect();
    ui.set_targets(ModelRc::new(VecModel::from(targets)));
    ui.set_busy(s.busy);
}

fn reply(answer: &str, choice: &str) {
    let line = serde_json::json!({ "answer": answer, "choice": choice });
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut first = String::new();
    std::io::stdin().read_line(&mut first)?;
    let spec: Spec = serde_json::from_str(&first)?;

    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = AskWindow::new()?;
    favor_ui::init_app("favor-pkg", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);

    let keep = Rc::new(Cell::new(spec.keep));
    show(&ui, spec);
    {
        let (weak, keep) = (ui.as_weak(), keep.clone());
        ui.on_answer(move |key| {
            let Some(ui) = weak.upgrade() else { return };
            reply(&key, &ui.get_choice());
            if keep.get() && !key.is_empty() {
                ui.set_busy(true);
            } else {
                let _ = slint::quit_event_loop();
            }
        });
    }
    ui.window().on_close_requested(|| {
        reply("", "");
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    thread_local! {
        static KEEP: std::cell::RefCell<Option<Rc<Cell<bool>>>> = const { std::cell::RefCell::new(None) };
    }
    KEEP.with(|k| *k.borrow_mut() = Some(keep));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            let Ok(spec) = serde_json::from_str::<Spec>(&line) else { continue };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                KEEP.with(|k| k.borrow().iter().for_each(|k| k.set(spec.keep)));
                show(&ui, spec);
                // The new question is laid out first.
                let weak = ui.as_weak();
                slint::Timer::single_shot(std::time::Duration::from_millis(30), move || {
                    let Some(ui) = weak.upgrade() else { return };
                    if !ui.window().is_maximized() {
                        ui.window().set_size(slint::LogicalSize::new(ui.get_fit_width(), ui.get_fit_height()));
                    }
                });
            });
        }
        // Whoever asked is gone.
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    });
    ui.run()?;
    Ok(())
}
