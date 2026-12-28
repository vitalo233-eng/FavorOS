//! Settings → Users → Fingerprints. The reader works in threads of `favor-bio`; adding or
//! deleting a finger and giving it more to do takes the password of the account.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use favor_bio::{policy::Fingerprint, reader::Place, tries, BioError, Event, Hint, Policy, Session};
use favor_config::i18n::pick;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use crate::{account, FingerPlace, FingerStep, FingerTask, FingerprintUi, SettingsWindow};

/// The password is not asked for again for so long.
const CONFIRMED: Duration = Duration::from_secs(300);

struct State {
    root: PathBuf,
    /// Whose fingers are shown.
    login: String,
    confirmed: Option<(String, Instant)>,
    /// A finger being added; dropped: given up.
    session: Option<Session>,
    slot: &'static str,
    /// The dialog this answer of a thread belongs to.
    turn: u64,
    watch: slint::Timer,
}

type Shared = Rc<RefCell<State>>;

thread_local! {
    static STATE: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn state() -> Shared {
    STATE.with(|s| s.borrow().clone()).expect("wired")
}

fn finger_name(n: usize) -> String {
    favor_config::tr!("Палец {}", "Finger {}", "Палець {}", n)
}

pub(crate) fn person(root: &Path) -> (String, bool) {
    let (login, _, is_admin, _) = account::current_identity(root, &favor_config::Settings::load(root));
    (login, is_admin)
}

/// Runs `work` in a thread and `then` with its result in the window's own.
pub(crate) fn off_thread<T: Send + 'static>(ui: &SettingsWindow, work: impl FnOnce() -> T + Send + 'static, then: impl FnOnce(&SettingsWindow, T) + Send + 'static) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let got = work();
        let _ = weak.upgrade_in_event_loop(move |ui| then(&ui, got));
    });
}

/// Changes what is kept about this person, and shows it.
fn change(ui: &SettingsWindow, with: impl FnOnce(&mut Fingerprint)) {
    let st = state();
    let (root, login) = (st.borrow().root.clone(), st.borrow().login.clone());
    let mut p = Policy::load(&root);
    with(&mut p.users.entry(login).or_default().fingerprint);
    if let Err(e) = p.save(&root) {
        eprintln!("settings: fingerprints: {e}");
    }
    show(ui);
}

fn show(ui: &SettingsWindow) {
    let st = state();
    let f = Policy::load(&st.borrow().root).person(&st.borrow().login).fingerprint;
    let g = ui.global::<FingerprintUi>();
    let names: Vec<SharedString> = f.fingers.iter().map(|f| f.name.as_str().into()).collect();
    // Unchanged rows keep their elements.
    if g.get_fingers().iter().collect::<Vec<_>>() != names {
        g.set_fingers(ModelRc::new(VecModel::from(names)));
    }
    g.set_room(f.free_slot().is_some());
    g.set_unlock(f.unlock);
    g.set_admin(f.admin);
}

/// The page came up: whose it is, and what the reader has.
fn look(ui: &SettingsWindow) {
    let st = state();
    let root = st.borrow().root.clone();
    let (login, is_admin) = person(&root);
    st.borrow_mut().login = login.clone();
    let g = ui.global::<FingerprintUi>();
    g.set_has_password(!account::session_hash(&root).trim().is_empty());
    g.set_may_admin(is_admin);
    show(ui);
    let asked = login.clone();
    off_thread(
        ui,
        move || (favor_bio::reader(), favor_bio::reader::enrolled(&asked)),
        move |ui, (reader, enrolled)| {
            if state().borrow().login != login {
                return;
            }
            let g = ui.global::<FingerprintUi>();
            g.set_has_reader(reader.is_ok());
            g.set_place(match reader.as_ref().map(|r| r.place) {
                Ok(Place::Button) => FingerPlace::Button,
                Ok(Place::Screen) => FingerPlace::Screen,
                _ => FingerPlace::Pad,
            });
            g.set_swipe(reader.as_ref().is_ok_and(|r| r.swipe));
            if let (Ok(_), Ok(slots)) = (reader, enrolled) {
                let known = Policy::load(&state().borrow().root).person(&login).fingerprint;
                if known.clone().follow(&slots, finger_name) {
                    change(ui, |f| {
                        f.follow(&slots, finger_name);
                    });
                }
            }
        },
    );
}

pub(crate) fn is_confirmed() -> bool {
    let st = state();
    let s = st.borrow();
    s.confirmed.as_ref().is_some_and(|(login, at)| *login == s.login && at.elapsed() < CONFIRMED)
}

/// The person has a password and has not typed it lately.
pub(crate) fn must_confirm() -> bool {
    let root = state().borrow().root.clone();
    !account::session_hash(&root).trim().is_empty() && !is_confirmed()
}

fn ask(ui: &SettingsWindow, task: FingerTask, target: i32) {
    let g = ui.global::<FingerprintUi>();
    let off = match task {
        FingerTask::Unlock => !g.get_unlock(),
        FingerTask::Admin => !g.get_admin(),
        _ => false,
    };
    // Less for a finger to do needs no password.
    if off {
        return change(ui, |f| match task {
            FingerTask::Unlock => f.unlock = false,
            _ => f.admin = false,
        });
    }
    g.set_task(task);
    g.set_target(target);
    g.set_name(if task == FingerTask::Remove { g.get_fingers().row_data(target as usize).unwrap_or_default() } else { "".into() });
    g.set_password("".into());
    g.set_wrong(false);
    g.set_busy(false);
    g.set_need_password(!is_confirmed());
    g.set_step(FingerStep::Ask);
    // Deleting is asked about in any case.
    if is_confirmed() && task != FingerTask::Remove {
        act(ui);
    }
}

fn close(ui: &SettingsWindow) {
    let st = state();
    let was = {
        let mut s = st.borrow_mut();
        s.turn += 1;
        s.watch.stop();
        s.session.take().is_some()
    };
    if was {
        spot(ui, false);
    }
    let g = ui.global::<FingerprintUi>();
    g.set_step(FingerStep::Closed);
    g.set_password("".into());
    g.set_busy(false);
    g.set_touched(false);
    show(ui);
}

/// The password was typed (or is not needed again).
fn go(ui: &SettingsWindow) {
    let g = ui.global::<FingerprintUi>();
    if g.get_busy() {
        return;
    }
    if is_confirmed() {
        return act(ui);
    }
    let turn = state().borrow().turn;
    let typed = g.get_password().to_string();
    g.set_busy(true);
    g.set_wrong(false);
    confirm(ui, typed, move |ui, right| answered(ui, turn, right));
}

/// The password of the dialog `turn` was checked.
fn answered(ui: &SettingsWindow, turn: u64, right: bool) {
    if state().borrow().turn != turn {
        return;
    }
    let g = ui.global::<FingerprintUi>();
    g.set_busy(false);
    g.set_password("".into());
    g.set_wrong(!right);
    if right {
        act(ui);
    }
}

/// The desktop shows where the reader under the screen is, and keeps touches there from the
/// programs. It forgets this by itself after two seconds.
fn spot(ui: &SettingsWindow, on: bool) {
    if ui.global::<FingerprintUi>().get_place() == FingerPlace::Screen {
        favor_config::finger_spot(on);
    }
}

/// Checks the password of the person shown; right, it holds for a while. Shared with faces.
pub(crate) fn confirm(ui: &SettingsWindow, typed: String, then: impl FnOnce(&SettingsWindow, bool) + Send + 'static) {
    let st = state();
    let (root, login) = (st.borrow().root.clone(), st.borrow().login.clone());
    let who = login.clone();
    off_thread(
        ui,
        move || {
            let hash = account::session_hash(&root);
            let right = !hash.trim().is_empty() && favor_install::auth::verify_password(&typed, &hash);
            if right {
                tries::password_typed(&root, &login);
                if favor_bio::reader::wants_password() {
                    if let Err(e) = favor_bio::reader::prove(&login, &typed) {
                        eprintln!("settings: the password for the fingerprint reader: {e}");
                    }
                }
            } else {
                // Guessing is slow.
                std::thread::sleep(Duration::from_millis(900));
            }
            right
        },
        move |ui, right| {
            let st = state();
            if st.borrow().login != who {
                return;
            }
            if right {
                st.borrow_mut().confirmed = Some((who, Instant::now()));
            }
            then(ui, right);
        },
    );
}

/// The screen was locked: the password is asked for again.
pub(crate) fn forget_confirmed() {
    state().borrow_mut().confirmed = None;
}

pub(crate) fn is_locked() -> bool {
    std::fs::read_to_string(favor_vault::guard::SCREEN_LOCK).is_ok_and(|t| t.trim() == "1")
}

fn act(ui: &SettingsWindow) {
    let g = ui.global::<FingerprintUi>();
    match g.get_task() {
        FingerTask::Unlock => {
            change(ui, |f| f.unlock = true);
            close(ui);
        }
        FingerTask::Admin => {
            change(ui, |f| f.admin = true);
            close(ui);
        }
        FingerTask::Remove => remove(ui),
        FingerTask::Add => add(ui),
    }
}

fn remove(ui: &SettingsWindow) {
    let st = state();
    let (root, login, turn) = (st.borrow().root.clone(), st.borrow().login.clone(), st.borrow().turn);
    let g = ui.global::<FingerprintUi>();
    let finger = Policy::load(&root).person(&login).fingerprint.fingers.get(g.get_target() as usize).cloned();
    // The list may have changed under the question.
    let Some(finger) = finger.filter(|f| f.name == g.get_name().as_str()) else { return close(ui) };
    g.set_busy(true);
    let slot = finger.slot.clone();
    off_thread(
        ui,
        move || favor_bio::reader::remove(&login, &slot),
        move |ui, gone| {
            if gone.is_ok() {
                change(ui, |f| f.remove(&finger.slot));
            }
            if state().borrow().turn != turn {
                return;
            }
            match gone {
                Ok(()) => close(ui),
                Err(e) => fail(ui, &e),
            }
        },
    );
}

fn add(ui: &SettingsWindow) {
    let st = state();
    let (root, login) = (st.borrow().root.clone(), st.borrow().login.clone());
    let Some(slot) = Policy::load(&root).person(&login).fingerprint.free_slot() else { return close(ui) };
    let g = ui.global::<FingerprintUi>();
    g.set_readings(0);
    g.set_all(1);
    g.set_hint("".into());
    g.set_touched(false);
    g.set_step(FingerStep::Touch);
    let turn = {
        let mut s = st.borrow_mut();
        s.turn += 1;
        s.slot = slot;
        s.turn
    };
    let weak = ui.as_weak();
    let session = favor_bio::enroll(&login, slot, move |e| {
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if state().borrow().turn == turn {
                progress(&ui, e);
            }
        });
    });
    spot(ui, true);
    let weak: Weak<SettingsWindow> = ui.as_weak();
    let mut s = st.borrow_mut();
    s.session = Some(session);
    // Whoever comes to the locked computer must not finish it with a finger of their own.
    s.watch.start(slint::TimerMode::Repeated, Duration::from_millis(700), move || {
        let Some(ui) = weak.upgrade() else { return };
        if is_locked() {
            state().borrow_mut().confirmed = None;
            close(&ui);
        } else {
            spot(&ui, true);
        }
    });
}

fn progress(ui: &SettingsWindow, e: Event) {
    let g = ui.global::<FingerprintUi>();
    g.set_touched(e == Event::Reading);
    match e {
        Event::Waiting => {}
        Event::Reading => g.set_hint("".into()),
        Event::Stage { done, of } => {
            g.set_all(of as i32);
            g.set_readings(done as i32);
            g.set_hint("".into());
        }
        Event::Again(h) => g.set_hint(hint(h, g.get_swipe()).into()),
        Event::Added => {
            let st = state();
            {
                let mut s = st.borrow_mut();
                s.session = None;
                s.watch.stop();
            }
            spot(ui, false);
            let slot = st.borrow().slot;
            let mut name = String::new();
            change(ui, |f| {
                name = f.free_number(finger_name);
                f.add(slot, &name);
            });
            g.set_name(name.into());
            g.set_target(g.get_fingers().row_count() as i32 - 1);
            g.set_step(FingerStep::Done);
            favor_config::sound::play(favor_config::sound::event::COMPLETE);
        }
        Event::Ended(e) => {
            // The reader may have forgotten the password: the next try asks for it again.
            if e == BioError::Denied {
                state().borrow_mut().confirmed = None;
            }
            fail(ui, &e);
        }
        Event::Away | Event::Wrong | Event::Right => {}
    }
}

fn fail(ui: &SettingsWindow, e: &BioError) {
    close(ui);
    let g = ui.global::<FingerprintUi>();
    g.set_error(
        match e {
            BioError::Known => pick("Этот палец уже добавлен", "This finger is added already", "Цей палець уже додано"),
            BioError::Full => pick(
                "В памяти датчика больше нет места. Удалите ненужный отпечаток.",
                "The reader has no room left. Delete a fingerprint you do not need.",
                "У пам’яті датчика більше немає місця. Видаліть непотрібний відбиток.",
            ),
            BioError::Idle => pick("Палец не приложили", "No finger was placed on the reader", "Палець не приклали"),
            BioError::Busy => pick("Датчик занят другой программой", "Another program is using the reader", "Датчик зайнятий іншою програмою"),
            BioError::Denied => pick(
                "Датчик не получил пароль. Попробуйте ещё раз и введите его снова.",
                "The reader did not get the password. Try again and enter it once more.",
                "Датчик не отримав пароль. Спробуйте ще раз і введіть його знову.",
            ),
            _ => pick("Датчик отпечатков не отвечает", "The fingerprint reader does not respond", "Датчик відбитків не відповідає"),
        }
        .into(),
    );
    g.set_step(FingerStep::Failed);
}

/// The same words as on the lock screen.
fn hint(h: Hint, swipe: bool) -> &'static str {
    match h {
        Hint::TooShort if !swipe => pick("Слишком быстро: подержите палец около секунды", "Too short: keep the finger there for about a second", "Зашвидко: потримайте палець близько секунди"),
        Hint::Again => pick("Приложите палец ещё раз", "Place the finger again", "Прикладіть палець ще раз"),
        Hint::Lift => pick("Поднимите палец и приложите снова, чуть сдвинув", "Lift the finger and place it again, a little to the side", "Підніміть палець і прикладіть знову, трохи зсунувши"),
        Hint::Centre => pick("Приложите палец к середине датчика", "Place the finger in the middle of the reader", "Прикладіть палець до середини датчика"),
        Hint::TooShort => pick("Слишком коротко. Проведите всем пальцем.", "Too short. Swipe the whole finger.", "Закоротко. Проведіть усім пальцем."),
        Hint::TooFast => pick("Слишком быстро. Ведите палец медленнее.", "Too fast. Move the finger more slowly.", "Зашвидко. Ведіть палець повільніше."),
    }
}

fn save_name(ui: &SettingsWindow) {
    let g = ui.global::<FingerprintUi>();
    let (at, name) = (g.get_target() as usize, g.get_name().trim().chars().take(40).collect::<String>());
    if !name.is_empty() {
        change(ui, |f| {
            if let Some(f) = f.fingers.get_mut(at) {
                f.name = name;
            }
        });
    }
    close(ui);
}

pub fn wire(ui: &SettingsWindow, root: &Path) {
    let shared = Rc::new(RefCell::new(State {
        root: root.to_path_buf(),
        login: String::new(),
        confirmed: None,
        session: None,
        slot: "",
        turn: 0,
        watch: slint::Timer::default(),
    }));
    STATE.with(|s| *s.borrow_mut() = Some(shared));
    let g = ui.global::<FingerprintUi>();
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
    g.on_save_name(on(save_name));
    let weak = ui.as_weak();
    g.on_ask(move |task, target| {
        if let Some(ui) = weak.upgrade() {
            ask(&ui, task, target);
        }
    });
}

/// Sample fingers for `--screenshots`.
pub fn demo_data(ui: &SettingsWindow) {
    let g = ui.global::<FingerprintUi>();
    g.set_has_reader(true);
    g.set_has_password(true);
    g.set_may_admin(true);
    g.set_fingers(ModelRc::new(VecModel::from(vec![finger_name(1).into(), finger_name(2).into()])));
    g.set_unlock(true);
}

pub const DEMO_STEPS: [&str; 9] = ["list", "ask", "show-button", "show-screen", "show-pad", "touch", "hint", "done", "failed"];

pub fn demo_step(ui: &SettingsWindow, step: usize) {
    let g = ui.global::<FingerprintUi>();
    let slug = DEMO_STEPS[step];
    g.set_task(FingerTask::Add);
    g.set_all(20);
    g.set_place(match slug {
        "show-pad" => FingerPlace::Pad,
        "show-screen" => FingerPlace::Screen,
        _ => FingerPlace::Button,
    });
    g.set_readings(match slug {
        "touch" => 9,
        "hint" => 15,
        "done" => 20,
        _ => 0,
    });
    g.set_touched(slug == "touch");
    g.set_hint(if slug == "hint" { hint(Hint::TooShort, false).into() } else { "".into() });
    g.set_name(finger_name(3).into());
    if slug == "failed" {
        g.set_error(pick("Этот палец уже добавлен", "This finger is added already", "Цей палець уже додано").into());
    }
    g.set_step(match slug {
        "list" => FingerStep::Closed,
        "ask" => FingerStep::Ask,
        "done" => FingerStep::Done,
        "failed" => FingerStep::Failed,
        _ => FingerStep::Touch,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_password_and_giving_up() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("system")).unwrap();
        let hash = favor_install::auth::hash_password("right");
        std::fs::write(d.path().join("system/favor-install.toml"), format!("user = \"anna\"\npassword_hash = \"{hash}\"\n")).unwrap();
        let ui = crate::shots::offscreen_window();
        wire(&ui, d.path());
        let login = person(d.path()).0;
        state().borrow_mut().login = login.clone();
        let g = ui.global::<FingerprintUi>();
        let turn = || state().borrow().turn;

        ask(&ui, FingerTask::Add, 0);
        assert!(g.get_step() == FingerStep::Ask && g.get_need_password());
        g.set_password("wrong".into());
        g.set_busy(true);
        answered(&ui, turn(), false);
        assert!(g.get_step() == FingerStep::Ask && g.get_wrong() && !g.get_busy());
        assert!(g.get_password().is_empty() && !is_confirmed() && state().borrow().session.is_none());

        // Closed while the password is still being checked: the answer opens nothing.
        let before = turn();
        g.set_busy(true);
        close(&ui);
        answered(&ui, before, true);
        assert!(g.get_step() == FingerStep::Closed && !g.get_busy() && state().borrow().session.is_none());

        // The reader lost the password: it is asked for again.
        state().borrow_mut().confirmed = Some((login, Instant::now()));
        assert!(is_confirmed());
        g.set_task(FingerTask::Add);
        progress(&ui, Event::Ended(BioError::Denied));
        assert!(g.get_step() == FingerStep::Failed && !g.get_error().is_empty() && !is_confirmed());
        ask(&ui, FingerTask::Add, 0);
        assert!(g.get_step() == FingerStep::Ask && g.get_need_password() && !g.get_wrong());
        close(&ui);
        assert!(Policy::load(d.path()).person(&person(d.path()).0).fingerprint.fingers.is_empty());
    }
}
