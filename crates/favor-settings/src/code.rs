//! Settings → Users → Unlocking the screen: a PIN or a pattern in place of the password. Setting
//! one takes the password of the account; going back to the password does not.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use favor_bio::code::{self, Kind};
use favor_config::i18n::pick;
use slint::ComponentHandle;

use crate::fingerprint::{confirm, forget_confirmed, is_locked, must_confirm, off_thread, person};
use crate::{account, CodeStep, CodeUi, SettingsWindow};

/// How often it is looked whether the screen was locked.
const LOOK: Duration = Duration::from_millis(700);

#[derive(Default)]
struct State {
    root: PathBuf,
    typed: String,
    first: String,
    /// The dialog an answer of a thread belongs to.
    turn: u64,
    watch: slint::Timer,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn wanted(ui: &SettingsWindow) -> Kind {
    if ui.global::<CodeUi>().get_wanted() == 1 { Kind::Pin } else { Kind::Pattern }
}

fn look(ui: &SettingsWindow) {
    let root = with(|s| s.root.clone());
    let g = ui.global::<CodeUi>();
    g.set_has_password(!account::session_hash(&root).trim().is_empty());
    g.set_way(match code::of(&root, &person(&root).0).map(|c| c.kind) {
        None => 0,
        Some(Kind::Pin) => 1,
        Some(Kind::Pattern) => 2,
    });
}

fn wipe(ui: &SettingsWindow) {
    with(|s| s.typed.clear());
    let g = ui.global::<CodeUi>();
    g.set_count(0);
    g.set_cleared(g.get_cleared().wrapping_add(1));
}

fn close(ui: &SettingsWindow) {
    with(|s| {
        s.turn += 1;
        s.first.clear();
        s.watch.stop();
    });
    wipe(ui);
    let g = ui.global::<CodeUi>();
    g.set_step(CodeStep::Closed);
    g.set_password("".into());
    g.set_busy(false);
    look(ui);
}

fn choose(ui: &SettingsWindow, way: i32) {
    if way == 0 {
        let root = with(|s| s.root.clone());
        if let Err(e) = code::forget(&root, &person(&root).0) {
            eprintln!("settings: the code of the screen: {e}");
        }
        return look(ui);
    }
    let g = ui.global::<CodeUi>();
    g.set_wanted(way);
    g.set_password("".into());
    g.set_wrong(false);
    g.set_busy(false);
    g.set_error("".into());
    if must_confirm() {
        g.set_step(CodeStep::Ask);
    } else {
        begin(ui);
    }
}

fn begin(ui: &SettingsWindow) {
    wipe(ui);
    let g = ui.global::<CodeUi>();
    g.set_short(false);
    g.set_differs(false);
    g.set_step(CodeStep::First);
    // Whoever comes to the locked computer must not finish it with a code of their own.
    let weak = ui.as_weak();
    with(|s| {
        s.watch.start(slint::TimerMode::Repeated, LOOK, move || {
            if is_locked() {
                if let Some(ui) = weak.upgrade() {
                    forget_confirmed();
                    close(&ui);
                }
            }
        })
    });
}

fn go(ui: &SettingsWindow) {
    let g = ui.global::<CodeUi>();
    if g.get_busy() {
        return;
    }
    let turn = with(|s| s.turn);
    let typed = g.get_password().to_string();
    g.set_busy(true);
    g.set_wrong(false);
    confirm(ui, typed, move |ui, right| {
        if with(|s| s.turn) != turn {
            return;
        }
        let g = ui.global::<CodeUi>();
        g.set_busy(false);
        g.set_password("".into());
        g.set_wrong(!right);
        if right {
            begin(ui);
        }
    });
}

fn key(ui: &SettingsWindow, k: i32) {
    let g = ui.global::<CodeUi>();
    if g.get_busy() || !matches!(g.get_step(), CodeStep::First | CodeStep::Again) {
        return;
    }
    let ready = with(|s| {
        match k {
            0..=9 if s.typed.len() < code::LONGEST => s.typed.push((b'0' + k as u8) as char),
            10 => {
                s.typed.pop();
            }
            11 => s.typed.clear(),
            _ => {}
        }
        // The second time its last digit is enough, as it will be on the lock screen.
        (k == 12 && s.typed.len() >= code::SHORTEST) || (k <= 9 && s.typed.len() == s.first.len())
    });
    g.set_differs(false);
    g.set_count(with(|s| s.typed.len()) as i32);
    if ready {
        entered(ui, with(|s| s.typed.clone()));
    }
}

fn drawn(ui: &SettingsWindow, drawing: String) {
    let g = ui.global::<CodeUi>();
    if g.get_busy() || !matches!(g.get_step(), CodeStep::First | CodeStep::Again) {
        return;
    }
    let good = code::is_good(Kind::Pattern, &drawing);
    g.set_short(!good);
    g.set_differs(false);
    if good {
        entered(ui, drawing);
    } else {
        wipe(ui);
    }
}

fn entered(ui: &SettingsWindow, typed: String) {
    let g = ui.global::<CodeUi>();
    if g.get_step() == CodeStep::First {
        wipe(ui);
        with(|s| s.first = typed);
        g.set_step(CodeStep::Again);
        return;
    }
    if with(|s| std::mem::take(&mut s.first)) != typed {
        wipe(ui);
        g.set_differs(true);
        g.set_step(CodeStep::First);
        return;
    }
    let (root, turn) = with(|s| (s.root.clone(), s.turn));
    let (kind, login) = (wanted(ui), person(&root).0);
    g.set_busy(true);
    off_thread(
        ui,
        move || code::set(&root, &login, kind, &typed, favor_install::auth::hash_password),
        move |ui, kept| {
            if with(|s| s.turn) != turn {
                return look(ui);
            }
            wipe(ui);
            with(|s| s.watch.stop());
            let g = ui.global::<CodeUi>();
            g.set_busy(false);
            if let Err(e) = kept {
                eprintln!("settings: the code of the screen: {e}");
                g.set_error(pick("Не удалось сохранить. Попробуйте ещё раз.", "Could not save it. Try again.", "Не вдалося зберегти. Спробуйте ще раз.").into());
            }
            g.set_step(CodeStep::Done);
            look(ui);
        },
    );
}

pub fn wire(ui: &SettingsWindow, root: &Path) {
    with(|s| s.root = root.to_path_buf());
    let g = ui.global::<CodeUi>();
    let on = |f: fn(&SettingsWindow)| {
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                f(&ui);
            }
        }
    };
    g.on_look(on(look));
    g.on_go(on(go));
    g.on_cancel(on(close));
    let weak = ui.as_weak();
    g.on_choose(move |i| {
        if let Some(ui) = weak.upgrade() {
            choose(&ui, i);
        }
    });
    let weak = ui.as_weak();
    g.on_key(move |k| {
        if let Some(ui) = weak.upgrade() {
            key(&ui, k);
        }
    });
    let weak = ui.as_weak();
    g.on_drawn(move |d| {
        if let Some(ui) = weak.upgrade() {
            drawn(&ui, d.to_string());
        }
    });
}

pub const DEMO_STEPS: [&str; 5] = ["list", "ask", "pin", "pattern", "done"];

/// Samples for `--screenshots`.
pub fn demo_step(ui: &SettingsWindow, step: usize) {
    let g = ui.global::<CodeUi>();
    g.set_has_password(true);
    g.set_way(1);
    g.set_wanted(if step == 3 { 2 } else { 1 });
    g.set_count(if step == 2 { 4 } else { 0 });
    g.set_step([CodeStep::Closed, CodeStep::Ask, CodeStep::First, CodeStep::First, CodeStep::Done][step]);
}
