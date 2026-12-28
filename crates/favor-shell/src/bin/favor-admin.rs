//! `favor-admin run -- <command…>`: starts a program as the administrator (root) for the person
//! at this desktop, after checking that they may and asking them to confirm (see
//! `favor_config::admin`). Called by the shell and Files, which run as root themselves; started
//! by anyone else it can only refuse.
//!
//! `favor-admin authorize` asks the person to confirm a weaker policy (exit code 0 = yes).
//! `favor-admin confirm-service <uid> <program> <verb> -- <services…>` asks whether a program may
//! manage services (favor-svc calls it) and prints «yes» when it may.
//! `favor-admin check` prints what would happen for the current person (allowed / denied / ask).

use std::cell::Cell;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::rc::Rc;

use favor_config::admin::{AdminPolicy, Decision};
use favor_config::i18n::pick;
use slint::ComponentHandle;

slint::slint! {
    export component AdminDialog inherits Window {
        in property <bool> dark: true;
        in property <bool> animations: true;
        in property <image> app-icon;
        in property <string> window-title;
        in property <string> heading;
        in property <string> program;
        in property <string> command;
        in property <string> body;
        in property <string> person;
        // 0 ask, 1 denied (message only)
        in property <int> mode;
        in property <bool> with-password;
        in property <string> password-hint;
        in property <string> error;
        in property <bool> busy;
        in property <string> run-text;
        in property <string> cancel-text;
        in property <string> close-text;
        in-out property <string> password;
        // A finger instead of the password: 0 no reader, 1 waiting, 2 reading, 3 wrong, 4 right.
        in property <int> finger;
        in property <string> finger-text;
        callback confirm();
        callback cancel();

        private property <bool> shown: !root.animations;
        private property <color> text: root.dark ? #F1F5F9 : #0F172A;
        private property <color> dim: root.dark ? #A9B4C7 : #475569;
        private property <color> accent: root.mode == 1 ? #F43F5E : #F59E0B;
        init => { root.shown = true; if !root.with-password { keys.focus(); } }

        title: root.window-title;
        no-frame: false;
        width: 480px;
        height: col.preferred-height;
        background: root.dark ? #0D1426F2 : #F7F9FDF2;

        // Soft light behind the glass, in the colour of the shield.
        Rectangle { x: -70px; y: -90px; width: 260px; height: 260px; border-radius: 130px; background: @radial-gradient(circle, root.accent.with-alpha(0.22) 0%, root.accent.with-alpha(0) 70%); }
        Rectangle { x: parent.width - 180px; y: parent.height - 160px; width: 240px; height: 240px; border-radius: 120px; background: @radial-gradient(circle, #38BDF82A 0%, #38BDF800 70%); }

        keys := FocusScope {
            key-pressed(e) => {
                if e.text == Key.Escape { root.cancel(); return accept; }
                if e.text == Key.Return { if root.mode == 0 { root.confirm(); } else { root.cancel(); } return accept; }
                reject
            }
        }

        col := VerticalLayout {
            padding: 26px;
            spacing: 18px;
            opacity: root.shown ? 1 : 0;
            animate opacity { duration: 220ms; easing: ease-out; }

            HorizontalLayout {
                spacing: 16px;
                // Shield.
                Rectangle {
                    width: 56px;
                    height: 56px;
                    border-radius: 18px;
                    background: @linear-gradient(135deg, root.accent.with-alpha(0.34) 0%, root.accent.with-alpha(0.14) 100%);
                    border-width: 1px;
                    border-color: root.accent.with-alpha(0.45);
                    y: root.shown ? 0px : 10px;
                    animate y { duration: 360ms; easing: cubic-bezier(0.2, 0.9, 0.25, 1.2); }
                    Path {
                        width: 28px;
                        height: 28px;
                        viewbox-width: 24;
                        viewbox-height: 24;
                        stroke: root.accent;
                        stroke-width: 1.9px;
                        fill: transparent;
                        commands: root.mode == 1
                            ? "M12 2.8 L19.2 5.6 V11.4 C19.2 16 16.2 19.6 12 21.2 C7.8 19.6 4.8 16 4.8 11.4 V5.6 Z M9.4 9.4 L14.6 14.6 M14.6 9.4 L9.4 14.6"
                            : "M12 2.8 L19.2 5.6 V11.4 C19.2 16 16.2 19.6 12 21.2 C7.8 19.6 4.8 16 4.8 11.4 V5.6 Z M8.9 12 L11.2 14.3 L15.3 9.8";
                    }
                }
                VerticalLayout {
                    spacing: 6px;
                    alignment: center;
                    Text { text: root.heading; font-size: 18px; font-weight: 700; wrap: word-wrap; color: root.text; }
                    Text { text: root.body; font-size: 13px; wrap: word-wrap; color: root.dim; }
                }
            }

            // The program that asks.
            if root.mode == 0 && root.program != "": Rectangle {
                height: prog.preferred-height;
                border-radius: 14px;
                background: root.dark ? #FFFFFF0D : #0F172A0A;
                border-width: 1px;
                border-color: root.dark ? #FFFFFF14 : #0F172A14;
                prog := HorizontalLayout {
                    padding: 12px;
                    spacing: 12px;
                    if root.app-icon.width > 0: VerticalLayout {
                        alignment: center;
                        Image { source: root.app-icon; width: 36px; height: 36px; image-fit: contain; }
                    }
                    VerticalLayout {
                        alignment: center;
                        spacing: 3px;
                        Text { text: root.program; font-size: 14px; font-weight: 650; color: root.text; overflow: elide; }
                        Text { text: root.command; font-size: 12px; color: root.dim; overflow: elide; }
                    }
                }
            }

            if root.mode == 0 && root.with-password: VerticalLayout {
                spacing: 7px;
                init => { pw.focus(); }
                Text { text: root.person; font-size: 12px; color: root.dim; }
                Rectangle {
                    height: 40px;
                    border-radius: 12px;
                    background: root.dark ? #00000040 : #FFFFFFD0;
                    border-width: pw.has-focus ? 2px : 1px;
                    border-color: root.error != "" ? #F43F5E : pw.has-focus ? #38BDF8 : (root.dark ? #FFFFFF26 : #0F172A26);
                    animate border-color { duration: 140ms; }
                    Text {
                        x: 14px;
                        visible: pw.text == "";
                        text: root.password-hint;
                        color: root.dim;
                        font-size: 14px;
                        vertical-alignment: center;
                    }
                    pw := TextInput {
                        x: 14px;
                        width: parent.width - 28px;
                        text <=> root.password;
                        input-type: InputType.password;
                        font-size: 14px;
                        color: root.text;
                        vertical-alignment: center;
                        single-line: true;
                        enabled: !root.busy;
                        accepted => { root.confirm(); }
                        key-pressed(e) => {
                            if e.text == Key.Escape { root.cancel(); return accept; }
                            reject
                        }
                    }
                }
                if root.error != "": Text { text: root.error; font-size: 12px; color: #F43F5E; wrap: word-wrap; }
            }

            if root.mode == 0 && root.with-password && root.finger > 0: HorizontalLayout {
                spacing: 12px;
                mark := Rectangle {
                    property <color> c: root.finger == 3 ? #F43F5E : root.finger == 4 ? #22C55E : root.finger == 2 ? #38BDF8 : root.dim;
                    property <float> kick: root.finger == 3 ? 1 : 0;
                    animate kick { duration: root.finger == 3 && root.animations ? 420ms : 0ms; }
                    animate c { duration: 160ms; }
                    width: 40px;
                    height: 40px;
                    Rectangle {
                        x: 5px * (1 - mark.kick) * sin(mark.kick * 1080deg);
                        border-radius: 20px;
                        background: mark.c.with-alpha(0.14);
                        border-width: 1px;
                        border-color: mark.c.with-alpha(0.4);
                        Path {
                            width: 24px;
                            height: 24px;
                            viewbox-width: 24;
                            viewbox-height: 24;
                            stroke: mark.c;
                            stroke-width: root.finger == 4 ? 2.2px : 1.6px;
                            fill: transparent;
                            commands: root.finger == 4 ? "M6 12.6 L10.2 16.8 L18 8.4"
                                : "M5.6 6.2A8.9 8.9 0 0 1 18.4 6.2 M3.6 13.2V12A8.4 8.4 0 0 1 20.4 12V13.6C20.4 15.2 20.2 16.7 19.8 18.1 M6.3 18.2C6.7 16.8 6.8 15.4 6.8 13.8V12A5.2 5.2 0 0 1 17.2 12V13.4C17.2 16.2 16.7 18.7 15.6 21 M9.2 20.6C10 18.6 10.4 16.4 10.4 14V12A1.6 1.6 0 0 1 13.6 12V13.6C13.6 16.5 13.1 19 12.1 21.6";
                        }
                    }
                }
                Text { text: root.finger-text; font-size: 13px; color: root.finger == 3 ? #F43F5E : root.dim; wrap: word-wrap; vertical-alignment: center; horizontal-stretch: 1; }
            }

            HorizontalLayout {
                alignment: end;
                spacing: 10px;
                if root.mode == 0: Rectangle {
                    width: cancel-t.preferred-width + 34px;
                    height: 36px;
                    border-radius: 11px;
                    background: cancel-ta.has-hover ? (root.dark ? #FFFFFF18 : #0F172A12) : transparent;
                    animate background { duration: 120ms; }
                    cancel-t := Text { text: root.cancel-text; color: root.text; font-size: 13px; }
                    cancel-ta := TouchArea { clicked => { root.cancel(); } }
                }
                Rectangle {
                    width: ok-t.preferred-width + 40px;
                    height: 36px;
                    border-radius: 11px;
                    opacity: root.busy ? 0.6 : 1;
                    background: root.mode == 1
                        ? (ok-ta.has-hover ? #7DD3FC : #38BDF8)
                        : (ok-ta.has-hover ? #FBBF24 : #F59E0B);
                    animate background { duration: 120ms; }
                    ok-t := Text { text: root.mode == 1 ? root.close-text : root.run-text; color: #1A1203; font-size: 13px; font-weight: 700; }
                    ok-ta := TouchArea {
                        enabled: !root.busy;
                        clicked => { if root.mode == 1 { root.cancel(); } else { root.confirm(); } }
                    }
                }
            }
        }
    }
}

/// Who sits at this desktop: (login, shown name, password hash, is administrator).
fn person(root: &Path) -> (String, String, Option<String>, bool) {
    let settings = favor_config::Settings::load(root);
    let (accounts, cur) = favor_shell::lock::lock_accounts(&settings, root);
    let primary = favor_config::users::primary_login(root);
    let me = accounts.get(cur).cloned();
    let login = me.as_ref().and_then(|a| a.login.clone()).unwrap_or_else(|| primary.clone());
    let name = me.as_ref().map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| login.clone());
    let hash = me.and_then(|a| a.hash);
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let group = std::fs::read_to_string("/etc/group").unwrap_or_default();
    let extras = favor_config::users::load(root);
    let is_admin = favor_config::users::users_from_system(&passwd, &group, &extras, &primary)
        .into_iter()
        .find(|u| u.login == login)
        .is_some_and(|u| u.admin);
    (login, name, hash, is_admin)
}

fn log(login: &str, verdict: &str, argv: &[String]) {
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open("/var/log/favor-admin.log") else { return };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let _ = writeln!(f, "{now} user={login} {verdict} cmd={argv:?}");
}

fn dialog(root: &Path) -> Option<AdminDialog> {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    let d = AdminDialog::new().ok()?;
    let _ = slint::set_xdg_app_id("favor-admin");
    d.set_window_title(pick("Права администратора", "Administrator rights", "Права адміністратора").into());
    let s = favor_config::Settings::load(root);
    d.set_dark(s.appearance.dark);
    d.set_animations(s.appearance.animations);
    d.set_run_text(pick("Запустить", "Run", "Запустити").into());
    d.set_cancel_text(pick("Отмена", "Cancel", "Скасувати").into());
    d.set_close_text(pick("Понятно", "OK", "Зрозуміло").into());
    d.set_password_hint(pick("Пароль", "Password", "Пароль").into());
    Some(d)
}

/// The message for a person who may not run programs as the administrator.
fn show_denied(root: &Path, name: &str) {
    let Some(d) = dialog(root) else { return };
    d.set_mode(1);
    d.set_heading(pick("Запуск от администратора недоступен", "Running as administrator is not available", "Запуск від адміністратора недоступний").into());
    d.set_body(
        favor_config::tr!(
            "Пользователь «{0}» не может запускать программы от имени администратора. Это право даёт администратор компьютера: Параметры → Пользователи.",
            "“{0}” may not run programs as the administrator. An administrator of this computer gives this right in Settings → Users.",
            "Користувач «{0}» не може запускати програми від імені адміністратора. Це право надає адміністратор комп’ютера: Параметри → Користувачі.",
            name
        )
        .into(),
    );
    let weak = d.as_weak();
    d.on_cancel(move || {
        if let Some(d) = weak.upgrade() {
            let _ = d.hide();
        }
    });
    let _ = d.run();
}

/// What a program wants to do with services, in words.
fn service_heading(verb: &str, services: &str) -> String {
    match verb {
        "start" => favor_config::tr!("Запустить службу «{0}»?", "Start the service “{0}”?", "Запустити службу «{0}»?", services),
        "stop" => favor_config::tr!("Остановить службу «{0}»?", "Stop the service “{0}”?", "Зупинити службу «{0}»?", services),
        "enable" => favor_config::tr!("Включить службу «{0}» при старте системы?", "Enable the service “{0}” at start-up?", "Увімкнути службу «{0}» під час старту системи?", services),
        "disable" => favor_config::tr!("Отключить службу «{0}» при старте системы?", "Disable the service “{0}” at start-up?", "Вимкнути службу «{0}» під час старту системи?", services),
        "reset-failed" => favor_config::tr!("Сбросить ошибку службы «{0}»?", "Clear the failure of the service “{0}”?", "Скинути помилку служби «{0}»?", services),
        _ => favor_config::tr!("Перезапустить службу «{0}»?", "Restart the service “{0}”?", "Перезапустити службу «{0}»?", services),
    }
}

/// Takes a finger of `login` instead of the password while the dialog is up.
fn listen_to_finger(root: &Path, login: &str, d: &AdminDialog, ok: &Rc<Cell<bool>>) -> Option<favor_bio::Session> {
    use favor_bio::Event;
    if !favor_bio::ready(root, login, favor_bio::Use::Admin) {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let session = favor_bio::verify(root, login, move |e| {
        let _ = tx.send(e);
    });
    let (weak, ok) = (d.as_weak(), ok.clone());
    let mut right = 0;
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(60), move || {
        let Some(d) = weak.upgrade() else { return };
        if right > 0 {
            // The tick has been seen.
            right += 1;
            if right > 4 {
                ok.set(true);
                let _ = d.hide();
            }
            return;
        }
        while let Ok(e) = rx.try_recv() {
            let touch = pick("Или коснитесь датчика отпечатков", "Or touch the fingerprint reader", "Або торкніться датчика відбитків");
            let (state, text) = match e {
                // What was wrong stays on the line until the next touch.
                Event::Waiting if d.get_finger() == 3 => {
                    d.set_finger(1);
                    continue;
                }
                Event::Waiting => (1, touch),
                Event::Reading => (2, touch),
                Event::Again(_) => (1, pick("Приложите палец ещё раз", "Place the finger again", "Прикладіть палець ще раз")),
                Event::Wrong => (3, pick("Отпечаток не распознан", "Fingerprint not recognised", "Відбиток не розпізнано")),
                Event::Right => {
                    right = 1;
                    (4, "".into())
                }
                _ => (0, "".into()),
            };
            d.set_finger(state);
            d.set_finger_text(text.into());
        }
    });
    // Ticks for as long as the program: it ends with the dialog.
    std::mem::forget(timer);
    Some(session)
}

/// Asks to confirm (and for the password, `finger`: or for a finger of this account). True = go ahead. An empty `argv` asks to confirm a
/// change of the policy itself instead of a launch; `service` is (verb, services) for a program
/// that manages services.
fn ask(root: &Path, name: &str, hash: Option<String>, with_password: bool, finger: Option<&str>, argv: &[String], service: Option<(&str, &str)>) -> bool {
    let Some(d) = dialog(root) else { return false };
    d.set_mode(0);
    d.set_with_password(with_password);
    if let Some((verb, services)) = service {
        d.set_run_text(pick("Разрешить", "Allow", "Дозволити").into());
        d.set_heading(service_heading(verb, services).into());
        d.set_body(
            pick(
                "Об этом просит программа ниже. Службы работают в фоне с полным доступом к системе. Разрешите, если это действие — ваше.",
                "The program below asks for it. Services run in the background with full access to the system. Allow it if this is what you are doing.",
                "Про це просить програма нижче. Служби працюють у фоні з повним доступом до системи. Дозвольте, якщо ця дія — ваша.",
            )
            .into(),
        );
    } else if argv.is_empty() {
        d.set_run_text(pick("Подтвердить", "Confirm", "Підтвердити").into());
        d.set_heading(pick("Ослабить защиту запуска от администратора?", "Weaken the protection of running as administrator?", "Послабити захист запуску від адміністратора?").into());
        d.set_body(
            pick(
                "После этого программы смогут получать полный доступ к системе с меньшим числом вопросов. Подтвердите, что это решение — ваше.",
                "After this, programs can get full access to the system with fewer questions asked. Confirm that this decision is yours.",
                "Після цього програми зможуть отримувати повний доступ до системи з меншою кількістю запитань. Підтвердьте, що це рішення — ваше.",
            )
            .into(),
        );
    } else {
        d.set_heading(pick("Запустить от имени администратора?", "Run as administrator?", "Запустити від імені адміністратора?").into());
        d.set_body(
            pick(
                "Программа получит полный доступ к системе и ко всем файлам. Запускайте так только то, чему доверяете.",
                "The program gets full access to the system and to every file. Run only what you trust this way.",
                "Програма отримає повний доступ до системи і до всіх файлів. Запускайте так лише те, чому довіряєте.",
            )
            .into(),
        );
    }
    // A script in the Terminal: the script is what the person knows.
    let shown = if argv.get(1).is_some_and(|a| a == "--script") { argv.get(2) } else { argv.first() };
    let prog = shown.map(|p| Path::new(p).file_name().unwrap_or_default().to_string_lossy().into_owned()).unwrap_or_default();
    d.set_program(prog.into());
    d.set_command(argv.join(" ").into());
    d.set_person(favor_config::tr!("Пароль пользователя «{0}»", "Password of “{0}”", "Пароль користувача «{0}»", name).into());
    let ok = Rc::new(Cell::new(false));
    let tries = Rc::new(Cell::new(0u32));
    {
        let weak = d.as_weak();
        d.on_cancel(move || {
            if let Some(d) = weak.upgrade() {
                let _ = d.hide();
            }
        });
    }
    {
        let (weak, ok, tries) = (d.as_weak(), ok.clone(), tries.clone());
        let typed_by = finger.map(|login| (root.to_path_buf(), login.to_string()));
        d.on_confirm(move || {
            let Some(d) = weak.upgrade() else { return };
            if with_password {
                let typed = d.get_password().to_string();
                let good = hash.as_deref().is_some_and(|h| !typed.is_empty() && favor_install::auth::verify_password(&typed, h));
                if !good {
                    tries.set(tries.get() + 1);
                    d.set_password("".into());
                    if tries.get() >= 5 {
                        let _ = d.hide();
                        return;
                    }
                    // Guessing is slowed down a little more each time.
                    std::thread::sleep(std::time::Duration::from_millis(400 * u64::from(tries.get())));
                    d.set_error(pick("Неверный пароль. Попробуйте ещё раз.", "Wrong password. Try again.", "Неправильний пароль. Спробуйте ще раз.").into());
                    return;
                }
                if let Some((root, login)) = &typed_by {
                    favor_bio::tries::password_typed(root, login);
                }
            }
            ok.set(true);
            let _ = d.hide();
        });
    }
    // Changing the policy itself takes the password only: `finger` is not given for it.
    let session = finger.filter(|_| with_password).and_then(|login| listen_to_finger(root, login, &d, &ok));
    let _ = d.run();
    drop(session);
    ok.get()
}

fn confirm_service(root: &Path, login: &str, name: &str, hash: Option<String>, decision: Decision, args: &[String]) -> ExitCode {
    // SAFETY: geteuid is always safe.
    let root_calls = unsafe { libc::geteuid() } == 0;
    let (Some(program), Some(verb), Some("--"), true) = (args.get(2), args.get(3), args.get(4).map(String::as_str), root_calls) else {
        return ExitCode::from(2);
    };
    let all = args[5..].join(", ");
    let mut services: String = all.chars().take(60).collect();
    if services.len() < all.len() {
        services.push('…');
    }
    let what = vec![program.clone(), verb.clone(), all];
    let yes = match decision {
        Decision::Denied => {
            show_denied(root, name);
            false
        }
        Decision::Run => true,
        Decision::Ask { password } => ask(root, name, hash, password, Some(login), std::slice::from_ref(program), Some((verb, &services))),
    };
    log(login, if yes { "service" } else { "service-refused" }, &what);
    if yes {
        println!("yes");
    }
    ExitCode::from(u8::from(!yes))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = favor_config::favor_root();
    let (login, name, hash, is_admin) = person(&root);
    let decision = AdminPolicy::load(&root).user(&login).decide(is_admin, hash.is_some());

    match args.first().map(String::as_str) {
        Some("check") => {
            println!(
                "{login}: {}",
                match decision {
                    Decision::Denied => "denied",
                    Decision::Run => "run",
                    Decision::Ask { password: true } => "ask password",
                    Decision::Ask { password: false } => "ask",
                }
            );
            return ExitCode::SUCCESS;
        }
        // Settings asks this before a person makes their own policy weaker.
        Some("authorize") => {
            // SAFETY: geteuid is always safe.
            if unsafe { libc::geteuid() } != 0 || decision == Decision::Denied {
                return ExitCode::from(1);
            }
            let yes = ask(&root, &name, hash.clone(), hash.is_some(), None, &[], None);
            log(&login, if yes { "policy-change" } else { "policy-change-cancelled" }, &[]);
            return if yes { ExitCode::SUCCESS } else { ExitCode::from(1) };
        }
        Some("confirm-service") => return confirm_service(&root, &login, &name, hash, decision, &args),
        Some("run") => {}
        _ => {
            eprintln!("usage: favor-admin run -- <command…> | favor-admin check");
            return ExitCode::from(2);
        }
    }
    let argv: Vec<String> = match args.iter().position(|a| a == "--") {
        Some(i) => args[i + 1..].to_vec(),
        None => args[1..].to_vec(),
    };
    if argv.is_empty() {
        eprintln!("favor-admin: no command");
        return ExitCode::from(2);
    }
    // Only root can hand out root; anyone else gets the refusal, not a broken launch.
    // SAFETY: geteuid is always safe.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("favor-admin: must be started by the shell (root)");
        return ExitCode::from(1);
    }
    favor_fileops::trust_apps::exec_instead(&argv);
    let go = match decision {
        Decision::Denied => {
            log(&login, "denied", &argv);
            show_denied(&root, &name);
            false
        }
        Decision::Run => true,
        Decision::Ask { password } => {
            let yes = ask(&root, &name, hash, password, Some(&login), &argv, None);
            if !yes {
                log(&login, "cancelled", &argv);
            }
            yes
        }
    };
    if !go {
        return ExitCode::from(1);
    }
    log(&login, "run", &argv);
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    if let Some(dir) = Path::new(&argv[0]).parent().filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    let err = cmd.exec();
    eprintln!("favor-admin: {}: {err}", argv[0]);
    ExitCode::from(127)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `FAVOR_PREVIEW_DIR=… cargo test … -- --ignored dialog_pictures`: to look at.
    #[test]
    #[ignore]
    fn dialog_pictures() {
        let dir = std::path::PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        std::env::set_var("SLINT_BACKEND", "headless");
        let _ = slint::platform::set_platform(Box::new(Soft));
        for dark in [true, false] {
            let d = AdminDialog::new().unwrap();
            d.set_dark(dark);
            d.set_animations(false);
            d.set_with_password(true);
            d.set_heading("Run as administrator?".into());
            d.set_body("The program gets full access to the system and to every file. Run only what you trust this way.".into());
            d.set_program("gparted".into());
            d.set_command("/usr/bin/gparted".into());
            d.set_person("Password of “Anna”".into());
            d.set_password_hint("Password".into());
            d.set_run_text("Run".into());
            d.set_cancel_text("Cancel".into());
            d.show().unwrap();
            for (state, text) in [(1, "Or touch the fingerprint reader"), (2, "Or touch the fingerprint reader"), (3, "Fingerprint not recognised"), (4, "")] {
                d.set_finger(state);
                d.set_finger_text(text.into());
                std::thread::sleep(std::time::Duration::from_millis(250));
                slint::platform::update_timers_and_animations();
                let b = d.window().take_snapshot().unwrap();
                image::save_buffer(dir.join(format!("admin-{}-{state}.png", if dark { "dark" } else { "light" })), b.as_bytes(), b.width(), b.height(), image::ColorType::Rgba8).unwrap();
            }
        }
    }

    struct Soft;
    impl slint::platform::Platform for Soft {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            let w = slint::platform::software_renderer::MinimalSoftwareWindow::new(Default::default());
            w.set_size(slint::PhysicalSize::new(480, 420));
            Ok(w)
        }
    }
}
