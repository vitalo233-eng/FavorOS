//! A program asks for something (camera, microphone, a picture of the screen): the window with
//! the question. `favor-ask --title T [--subtitle S] [--body B] [--icon NAME] [--deny L]
//! [--grant L] [--picture FILE] [--edit TEXT] [--pick ID INITIAL COUNT (OPTION NAME NOTE)*] [--choice ID LABEL INITIAL COUNT (OPTION NAME)*]…`; exit 0 when allowed, with
//! the choices as `id=option` lines, exit 1 when not.

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::Cell;
use std::rc::Rc;

slint::include_modules!();

#[derive(Debug, Default, PartialEq)]
struct Choice {
    id: String,
    label: String,
    initial: String,
    options: Vec<(String, String)>,
}

/// One of several, all of them in sight.
#[derive(Debug, Default, PartialEq)]
struct Pick {
    id: String,
    initial: String,
    /// Id, name, a line under it.
    options: Vec<(String, String, String)>,
}

#[derive(Debug, Default, PartialEq)]
struct Question {
    title: String,
    subtitle: String,
    body: String,
    icon: String,
    deny: String,
    grant: String,
    choices: Vec<Choice>,
    picture: String,
    /// A name the person may change; printed as `edit=…`.
    edit: Option<String>,
    pick: Option<Pick>,
}

fn parse(args: impl Iterator<Item = String>) -> Question {
    let mut q = Question::default();
    let mut it = args;
    while let Some(a) = it.next() {
        let mut next = || it.next().unwrap_or_default();
        match a.as_str() {
            "--title" => q.title = next(),
            "--subtitle" => q.subtitle = next(),
            "--body" => q.body = next(),
            "--icon" => q.icon = next(),
            "--deny" => q.deny = next(),
            "--grant" => q.grant = next(),
            "--picture" => q.picture = next(),
            "--edit" => q.edit = Some(next()),
            "--pick" => {
                let (id, initial) = (next(), next());
                let count: usize = next().parse().unwrap_or(0);
                q.pick = Some(Pick { id, initial, options: (0..count.min(12)).map(|_| (next(), next(), next())).collect() });
            }
            "--choice" => {
                let (id, label, initial) = (next(), next(), next());
                let count: usize = next().parse().unwrap_or(0);
                q.choices.push(Choice { id, label, initial, options: (0..count.min(64)).map(|_| (next(), next())).collect() });
            }
            _ => {}
        }
    }
    q
}

/// A picture from a file, however its name ends.
fn load(path: &str) -> Option<slint::Image> {
    if !path.starts_with('/') {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    if String::from_utf8_lossy(&data[..data.len().min(1024)]).contains("<svg") {
        return slint::Image::load_from_svg_data(&data).ok();
    }
    let img = image::load_from_memory(&data).ok()?.thumbnail(1000, 1000).into_rgba8();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height());
    Some(slint::Image::from_rgba8(buf))
}

/// The picture for a theme icon name (`camera-web-symbolic`).
fn mark(icons: &Icons, name: &str) -> slint::Image {
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if has(&["camera", "webcam"]) {
        icons.get_camera()
    } else if has(&["microphone", "audio-input"]) {
        icons.get_microphone()
    } else if has(&["screenshot", "screenshooter"]) {
        icons.get_screenshot()
    } else if has(&["audio", "speaker"]) {
        icons.get_volume()
    } else if has(&["location"]) {
        icons.get_globe()
    } else if has(&["wallpaper", "background"]) {
        icons.get_pictures()
    } else if has(&["usb"]) {
        icons.get_usb()
    } else if has(&["notification"]) {
        icons.get_bell()
    } else {
        icons.get_shield()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let q = parse(std::env::args().skip(1));
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = AskWindow::new()?;
    favor_ui::init_app("favor-ask", &settings.locale.language);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_dark(settings.appearance.dark);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    // A picture of the program itself, or one of our marks.
    match load(&q.icon) {
        Some(own) => ui.set_own_mark(own),
        None => ui.set_mark(mark(&ui.global::<Icons>(), &q.icon)),
    }
    if let Some(p) = load(&q.picture) {
        ui.set_picture(p);
    }
    ui.set_editable(q.edit.is_some());
    ui.set_edited(q.edit.as_deref().unwrap_or("").into());
    ui.set_heading(q.title.as_str().into());
    ui.set_subtitle(q.subtitle.as_str().into());
    ui.set_body(q.body.as_str().into());
    let or = |s: &str, d: SharedString| if s.is_empty() { d } else { s.into() };
    ui.set_deny_text(or(&q.deny, ui.get_t_deny()));
    ui.set_grant_text(or(&q.grant, ui.get_t_grant()));
    let rows: Vec<AskChoice> = q
        .choices
        .iter()
        .map(|c| AskChoice {
            label: c.label.as_str().into(),
            options: ModelRc::new(VecModel::from(c.options.iter().map(|(_, n)| n.as_str().into()).collect::<Vec<SharedString>>())),
            current: c.options.iter().position(|(id, _)| *id == c.initial).unwrap_or(0) as i32,
            on: c.initial == "true",
        })
        .collect();
    ui.set_choices(ModelRc::new(VecModel::from(rows)));
    if let Some(p) = &q.pick {
        let rows: Vec<PickItem> = p.options.iter().map(|(_, name, note)| PickItem { name: name.as_str().into(), note: note.as_str().into() }).collect();
        ui.set_picks(ModelRc::new(VecModel::from(rows)));
        ui.set_picked(p.options.iter().position(|(id, ..)| *id == p.initial).unwrap_or(0) as i32);
        // Nothing is given away here: Enter takes the marked one.
        ui.set_on_grant(true);
    }
    let granted = Rc::new(Cell::new(false));
    let (g, w) = (granted.clone(), ui.as_weak());
    ui.on_answer(move |yes| {
        g.set(yes);
        if let Some(ui) = w.upgrade() {
            let _ = ui.hide();
        }
    });
    ui.run()?;
    if !granted.get() {
        std::process::exit(1);
    }
    if q.edit.is_some() {
        println!("edit={}", ui.get_edited().replace(char::is_control, " "));
    }
    if let Some((p, (id, ..))) = q.pick.as_ref().and_then(|p| Some((p, p.options.get(ui.get_picked().max(0) as usize)?))) {
        println!("{}={id}", p.id);
    }
    for (c, row) in q.choices.iter().zip(ui.get_choices().iter()) {
        let value = match c.options.get(row.current.max(0) as usize) {
            Some((id, _)) => id.clone(),
            None => row.on.to_string(),
        };
        println!("{}={value}", c.id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_with_choices() {
        let args = ["--title", "Use the camera?", "--choice", "dev", "Camera", "b", "2", "a", "Front", "b", "Back", "--choice", "keep", "Remember", "true", "0", "--grant", "Yes"];
        let q = parse(args.iter().map(|s| s.to_string()));
        assert_eq!((q.title.as_str(), q.grant.as_str()), ("Use the camera?", "Yes"));
        assert_eq!(q.choices.len(), 2);
        assert_eq!(q.choices[0].options, [("a".into(), "Front".into()), ("b".into(), "Back".into())]);
        assert!(q.choices[1].options.is_empty() && q.choices[1].initial == "true");
        let args = ["--pick", "place", "b", "2", "a", "A", "one", "b", "B", "two", "--title", "Which?"];
        let q = parse(args.iter().map(|s| s.to_string()));
        assert_eq!(q.pick.unwrap().options[1], ("b".into(), "B".into(), "two".into()));
        assert_eq!(q.title, "Which?");
    }
}
