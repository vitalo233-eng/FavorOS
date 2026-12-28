//! `favor-notresponding <app id> <title>`: the small window the compositor opens over a program
//! that stopped answering. Exit code 0 = end the program, anything else = wait.

use std::cell::Cell;
use std::process::ExitCode;
use std::rc::Rc;

use favor_config::i18n::pick;
use slint::ComponentHandle;

slint::slint! {
    component Choice inherits Rectangle {
        in property <string> text;
        in property <bool> danger;
        in property <bool> dark;
        in property <bool> focused;
        callback clicked();
        height: 40px;
        min-width: label.preferred-width + 36px;
        horizontal-stretch: 1;
        border-radius: 12px;
        background: root.danger
            ? (ta.pressed ? #BE123C : ta.has-hover ? #FB5C75 : #F43F5E)
            : root.dark ? (ta.pressed ? #FFFFFF2E : ta.has-hover ? #FFFFFF24 : #FFFFFF14) : (ta.pressed ? #0F172A26 : ta.has-hover ? #0F172A1C : #0F172A10);
        border-width: root.focused ? 2px : 0px;
        border-color: root.danger ? #FFFFFFB0 : #38BDF8;
        animate background { duration: 120ms; }
        label := Text { text: root.text; font-size: 14px; font-weight: 650; color: root.danger ? #FFFFFF : root.dark ? #F1F5F9 : #0F172A; }
        ta := TouchArea { clicked => { root.clicked(); } }
    }

    export component NotResponding inherits Window {
        in property <bool> dark: true;
        in property <bool> animations: true;
        in property <image> app-icon;
        in property <string> heading;
        in property <string> body;
        in property <string> quit-text;
        in property <string> wait-text;
        callback quit();
        callback wait();

        private property <bool> shown: !root.animations;
        private property <bool> on-quit;
        private property <color> text: root.dark ? #F1F5F9 : #0F172A;
        private property <color> dim: root.dark ? #A9B4C7 : #475569;
        init => { root.shown = true; keys.focus(); }

        title: root.heading;
        no-frame: true;
        width: 400px;
        height: col.preferred-height;
        background: root.dark ? #0D1426F2 : #F7F9FDF2;

        Rectangle { x: (parent.width - self.width) / 2; y: -130px; width: 300px; height: 300px; border-radius: 150px; background: @radial-gradient(circle, #F59E0B3A 0%, #F59E0B00 70%); }
        Rectangle { x: parent.width - 150px; y: parent.height - 120px; width: 220px; height: 220px; border-radius: 110px; background: @radial-gradient(circle, #F43F5E24 0%, #F43F5E00 70%); }

        // Enter and Escape wait: ending a program is never the accidental answer.
        keys := FocusScope {
            key-pressed(e) => {
                if e.text == Key.Escape { root.wait(); return accept; }
                if e.text == Key.Return || e.text == Key.Space { if root.on-quit { root.quit(); } else { root.wait(); } return accept; }
                if e.text == Key.Tab || e.text == Key.Backtab || e.text == Key.LeftArrow || e.text == Key.RightArrow { root.on-quit = !root.on-quit; return accept; }
                reject
            }
        }

        col := VerticalLayout {
            padding: 24px;
            spacing: 18px;
            opacity: root.shown ? 1 : 0;
            animate opacity { duration: 200ms; easing: ease-out; }

            HorizontalLayout {
                alignment: center;
                Rectangle {
                    width: 72px;
                    height: 72px;
                    y: root.shown ? 0px : 12px;
                    animate y { duration: 380ms; easing: cubic-bezier(0.2, 0.9, 0.25, 1.25); }
                    if root.app-icon.width > 0: Image { source: root.app-icon; width: 64px; height: 64px; image-fit: contain; opacity: 0.75; }
                    // Hourglass mark on the program's icon (alone when there is no icon).
                    Rectangle {
                        x: root.app-icon.width > 0 ? parent.width - self.width : (parent.width - self.width) / 2;
                        y: root.app-icon.width > 0 ? parent.height - self.height : (parent.height - self.height) / 2;
                        width: root.app-icon.width > 0 ? 30px : 60px;
                        height: self.width;
                        border-radius: self.width / 2;
                        background: #F59E0B;
                        border-width: 2px;
                        border-color: root.dark ? #0D1426 : #F7F9FD;
                        Path {
                            width: parent.width * 0.5;
                            height: self.width;
                            viewbox-width: 24;
                            viewbox-height: 24;
                            stroke: #1A1203;
                            stroke-width: parent.width * 0.06;
                            fill: transparent;
                            commands: "M6 3 H18 M6 21 H18 M7 3 V6.5 C7 9.5 12 10.5 12 12 C12 13.5 7 14.5 7 17.5 V21 M17 3 V6.5 C17 9.5 12 10.5 12 12 C12 13.5 17 14.5 17 17.5 V21";
                        }
                    }
                }
            }
            VerticalLayout {
                spacing: 8px;
                Text { text: root.heading; font-size: 18px; font-weight: 700; wrap: word-wrap; horizontal-alignment: center; color: root.text; }
                Text { text: root.body; font-size: 13px; wrap: word-wrap; horizontal-alignment: center; color: root.dim; }
            }
            HorizontalLayout {
                spacing: 10px;
                Choice { text: root.wait-text; dark: root.dark; focused: !root.on-quit; clicked => { root.wait(); } }
                Choice { text: root.quit-text; dark: root.dark; danger: true; focused: root.on-quit; clicked => { root.quit(); } }
            }
        }
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let app_id = args.next().unwrap_or_default();
    let title = args.next().unwrap_or_default();
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    favor_config::i18n::set_lang(&settings.locale.language);
    let wait = ExitCode::from(1);
    let d = match NotResponding::new() {
        Ok(d) => d,
        Err(err) => {
            eprintln!("favor-notresponding: {err}");
            return wait;
        }
    };
    let dirs = favor_shell::apps::data_dirs(&root.join("flatpak"));
    let apps = favor_shell::apps::scan(&dirs, &settings.locale.language);
    let app = (!app_id.is_empty()).then(|| favor_shell::apps::for_window(&apps, &app_id)).flatten();
    let name = app
        .map(|a| a.name.clone())
        .or_else(|| Some(title).filter(|t| !t.is_empty()))
        .or_else(|| Some(app_id.clone()).filter(|t| !t.is_empty()))
        .unwrap_or_else(|| pick("Программа", "The program", "Програма").to_string());
    let icon = app
        .and_then(|a| favor_shell::apps::find_icon(&dirs, &a.icon))
        .or_else(|| (!app_id.is_empty()).then(|| favor_shell::apps::find_icon(&dirs, &app_id)).flatten());
    if let Some(img) = icon.and_then(|p| slint::Image::load_from_path(&p).ok()) {
        d.set_app_icon(img);
    }
    d.set_dark(settings.appearance.dark);
    d.set_animations(settings.appearance.animations);
    d.set_heading(
        favor_config::tr!("«{0}» не отвечает", "“{0}” is not responding", "«{0}» не відповідає", name).into(),
    );
    d.set_body(
        pick(
            "Можно немного подождать: иногда программа занята и скоро ответит. Если завершить её, несохранённые данные пропадут.",
            "You can wait a little: the program may be busy and answer soon. If you end it, unsaved data will be lost.",
            "Можна трохи зачекати: іноді програма зайнята і скоро відповість. Якщо завершити її, незбережені дані зникнуть.",
        )
        .into(),
    );
    d.set_wait_text(pick("Подождать", "Wait", "Зачекати").into());
    d.set_quit_text(pick("Завершить", "Force quit", "Завершити").into());

    let quit = Rc::new(Cell::new(false));
    let (weak, answer) = (d.as_weak(), quit.clone());
    d.on_quit(move || {
        answer.set(true);
        if let Some(d) = weak.upgrade() {
            let _ = d.hide();
        }
    });
    let weak = d.as_weak();
    d.on_wait(move || {
        if let Some(d) = weak.upgrade() {
            let _ = d.hide();
        }
    });
    if d.run().is_err() || !quit.get() {
        return wait;
    }
    ExitCode::SUCCESS
}
