//! Settings → Users → Face. The camera belongs to the program `favor-face`, which runs only while
//! the ring is on the screen; its pictures are shown and forgotten.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use favor_bio::face::{self, FaceError, FaceEvent, FaceHint, FaceSession, PARTS, VIEW};
use favor_bio::{policy::Face, Policy};
use favor_config::i18n::pick;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::fingerprint::{confirm, forget_confirmed, is_confirmed, is_locked, off_thread, person};
use crate::{account, FaceStep, FaceTask, FaceUi, SettingsWindow};

struct State {
    root: PathBuf,
    login: String,
    /// A face being added; dropped: given up, and the camera is off.
    session: Option<FaceSession>,
    id: u32,
    /// The dialog this answer of a thread belongs to.
    turn: u64,
    watch: slint::Timer,
}

thread_local! {
    static STATE: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
}

fn state() -> Rc<RefCell<State>> {
    STATE.with(|s| s.borrow().clone()).expect("wired")
}

fn face_name(n: usize) -> String {
    favor_config::tr!("Лицо {}", "Face {}", "Обличчя {}", n)
}

fn change(ui: &SettingsWindow, with: impl FnOnce(&mut Face)) {
    let st = state();
    let (root, login) = (st.borrow().root.clone(), st.borrow().login.clone());
    let mut p = Policy::load(&root);
    with(&mut p.users.entry(login).or_default().face);
    if let Err(e) = p.save(&root) {
        eprintln!("settings: faces: {e}");
    }
    show(ui);
}

fn show(ui: &SettingsWindow) {
    let st = state();
    let f = Policy::load(&st.borrow().root).person(&st.borrow().login).face;
    let g = ui.global::<FaceUi>();
    let names: Vec<SharedString> = f.looks.iter().map(|l| l.name.as_str().into()).collect();
    if g.get_looks().iter().collect::<Vec<_>>() != names {
        g.set_looks(ModelRc::new(VecModel::from(names)));
    }
    g.set_room(f.free_id().is_some());
    g.set_unlock(f.unlock);
}

fn look(ui: &SettingsWindow) {
    let st = state();
    let root = st.borrow().root.clone();
    st.borrow_mut().login = person(&root).0;
    let g = ui.global::<FaceUi>();
    g.set_has_password(!account::session_hash(&root).trim().is_empty());
    show(ui);
    // Asks which cameras there are; none is turned on.
    off_thread(ui, face::has_camera, |ui, has| ui.global::<FaceUi>().set_has_camera(has));
}

fn ask(ui: &SettingsWindow, task: FaceTask, target: i32) {
    let g = ui.global::<FaceUi>();
    // Less for a face to do needs no password.
    if task == FaceTask::Unlock && !g.get_unlock() {
        return change(ui, |f| f.unlock = false);
    }
    g.set_task(task);
    g.set_target(target);
    g.set_name(if task == FaceTask::Remove { g.get_looks().row_data(target as usize).unwrap_or_default() } else { "".into() });
    g.set_password("".into());
    g.set_wrong(false);
    g.set_busy(false);
    g.set_need_password(!is_confirmed());
    g.set_step(FaceStep::Ask);
    // Deleting is asked about in any case, and before the first face is said what it is worth.
    if is_confirmed() && (task == FaceTask::Unlock || task == FaceTask::Add && g.get_looks().row_count() > 0) {
        act(ui);
    }
}

fn close(ui: &SettingsWindow) {
    let st = state();
    {
        let mut s = st.borrow_mut();
        s.turn += 1;
        s.watch.stop();
        if s.session.take().is_some() && !Policy::load(&s.root).person(&s.login).face.looks.iter().any(|l| l.id == s.id) {
            // It may have been kept in the very moment it was given up.
            face::remove(&s.root, &s.login, s.id);
        }
    }
    let g = ui.global::<FaceUi>();
    g.set_step(FaceStep::Closed);
    g.set_password("".into());
    g.set_busy(false);
    g.set_view(Image::default());
    show(ui);
}

fn go(ui: &SettingsWindow) {
    let g = ui.global::<FaceUi>();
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
    confirm(ui, typed, move |ui, right| {
        if state().borrow().turn != turn {
            return;
        }
        let g = ui.global::<FaceUi>();
        g.set_busy(false);
        g.set_password("".into());
        g.set_wrong(!right);
        if right {
            act(ui);
        }
    });
}

fn act(ui: &SettingsWindow) {
    let g = ui.global::<FaceUi>();
    match g.get_task() {
        FaceTask::Unlock => {
            change(ui, |f| f.unlock = true);
            close(ui);
        }
        FaceTask::Remove => {
            let st = state();
            let (root, login) = (st.borrow().root.clone(), st.borrow().login.clone());
            let one = Policy::load(&root).person(&login).face.looks.get(g.get_target() as usize).cloned();
            // The list may have changed under the question.
            if let Some(l) = one.filter(|l| l.name == g.get_name().as_str()) {
                face::remove(&root, &login, l.id);
                change(ui, |f| f.remove(l.id));
            }
            close(ui);
        }
        FaceTask::Add => add(ui),
    }
}

fn add(ui: &SettingsWindow) {
    let st = state();
    let (root, login) = (st.borrow().root.clone(), st.borrow().login.clone());
    let Some(id) = Policy::load(&root).person(&login).face.free_id() else { return close(ui) };
    let g = ui.global::<FaceUi>();
    ring(ui, [false; PARTS]);
    g.set_round(false);
    g.set_hint("".into());
    g.set_view(Image::default());
    g.set_step(FaceStep::Look);
    let turn = {
        let mut s = st.borrow_mut();
        s.turn += 1;
        s.id = id;
        s.turn
    };
    let weak = ui.as_weak();
    let session = face::learn(&root, &login, id, move |e| {
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if state().borrow().turn == turn {
                progress(&ui, e);
            }
        });
    });
    let weak = ui.as_weak();
    let mut s = st.borrow_mut();
    s.session = Some(session);
    // Whoever comes to the locked computer must not finish it with a face of their own.
    s.watch.start(slint::TimerMode::Repeated, Duration::from_millis(700), move || {
        if is_locked() {
            if let Some(ui) = weak.upgrade() {
                forget_confirmed();
                close(&ui);
            }
        }
    });
}

fn ring(ui: &SettingsWindow, parts: [bool; PARTS]) {
    let g = ui.global::<FaceUi>();
    let old = g.get_parts();
    if old.row_count() == PARTS {
        // The parts keep their elements, and with them their animations.
        parts.iter().enumerate().for_each(|(i, p)| old.set_row_data(i, *p));
    } else {
        g.set_parts(ModelRc::new(VecModel::from(parts.to_vec())));
    }
}

/// The square picture as a round one: not every renderer can cut a circle.
fn round(rgb: &[u8]) -> Image {
    let mut b = SharedPixelBuffer::<Rgba8Pixel>::new(VIEW as u32, VIEW as u32);
    let r = VIEW as f32 / 2.0;
    for (i, (p, c)) in b.make_mut_slice().iter_mut().zip(rgb.chunks_exact(3)).enumerate() {
        let (x, y) = ((i % VIEW) as f32 + 0.5 - r, (i / VIEW) as f32 + 0.5 - r);
        let a = (r - x.hypot(y)).clamp(0.0, 1.0);
        let m = |c: u8| (c as f32 * a) as u8;
        *p = Rgba8Pixel { r: m(c[0]), g: m(c[1]), b: m(c[2]), a: (a * 255.0) as u8 };
    }
    Image::from_rgba8_premultiplied(b)
}

fn progress(ui: &SettingsWindow, e: FaceEvent) {
    let g = ui.global::<FaceUi>();
    match e {
        FaceEvent::View(v) => g.set_view(round(&v)),
        FaceEvent::Open => {}
        FaceEvent::Nobody => g.set_hint(pick("Лица не видно", "No face in sight", "Обличчя не видно").into()),
        FaceEvent::Seen(h) => g.set_hint(h.map_or("", hint).into()),
        FaceEvent::Round(p) => {
            g.set_round(true);
            g.set_hint("".into());
            ring(ui, p);
        }
        FaceEvent::Another => {
            g.set_round(false);
            ring(ui, [false; PARTS]);
            g.set_hint(pick("Это другое лицо. Начинаем сначала.", "This is another face. Starting again.", "Це інше обличчя. Починаємо спочатку.").into());
        }
        FaceEvent::Added => {
            let st = state();
            let id = st.borrow().id;
            let mut name = String::new();
            change(ui, |f| {
                name = f.free_number(face_name);
                f.add(id, &name);
            });
            {
                let mut s = st.borrow_mut();
                s.session = None;
                s.watch.stop();
            }
            g.set_view(Image::default());
            g.set_hint("".into());
            g.set_name(name.into());
            g.set_target(g.get_looks().row_count() as i32 - 1);
            g.set_step(FaceStep::Done);
        }
        FaceEvent::Ended(e) => fail(ui, e),
        FaceEvent::Right | FaceEvent::Wrong | FaceEvent::Nothing | FaceEvent::Picture => {}
    }
}

fn fail(ui: &SettingsWindow, e: FaceError) {
    close(ui);
    let g = ui.global::<FaceUi>();
    g.set_error(
        match e {
            FaceError::Busy => pick("Камера занята другой программой", "Another program is using the camera", "Камера зайнята іншою програмою"),
            FaceError::Off => pick("Камера отключена в разделе «Приватность»", "The camera is turned off in “Privacy”", "Камеру вимкнено в розділі «Приватність»"),
            FaceError::Idle => pick("Лицо не удалось рассмотреть", "The face could not be seen well enough", "Обличчя не вдалося розгледіти"),
            FaceError::NotLive => pick(
                "Похоже на снимок лица или плохое освещение. Попробуйте при ровном свете спереди.",
                "This looks like a picture of a face, or the light is poor. Try with even light from the front.",
                "Схоже на знімок обличчя або погане освітлення. Спробуйте за рівного світла спереду.",
            ),
            _ => pick("Камера не отвечает", "The camera does not respond", "Камера не відповідає"),
        }
        .into(),
    );
    g.set_step(FaceStep::Failed);
}

/// The same words as on the lock screen.
fn hint(h: FaceHint) -> &'static str {
    match h {
        FaceHint::Closer => pick("Подойдите ближе", "Come closer", "Підійдіть ближче"),
        FaceHint::Back => pick("Немного отодвиньтесь", "Move back a little", "Трохи відсуньтеся"),
        FaceHint::Straight => pick("Смотрите прямо на экран", "Look straight at the screen", "Дивіться прямо на екран"),
        FaceHint::Dark => pick("Слишком темно, лица не видно", "Too dark to see the face", "Надто темно, обличчя не видно"),
        FaceHint::Unclear => pick("Лицо видно нечётко", "The face is not clear", "Обличчя видно нечітко"),
        FaceHint::Eyes => pick("Откройте глаза", "Open your eyes", "Розплющіть очі"),
    }
}

fn save_name(ui: &SettingsWindow) {
    let g = ui.global::<FaceUi>();
    let (at, name) = (g.get_target() as usize, g.get_name().trim().chars().take(40).collect::<String>());
    if !name.is_empty() {
        change(ui, |f| {
            if let Some(l) = f.looks.get_mut(at) {
                l.name = name;
            }
        });
    }
    close(ui);
}

pub fn wire(ui: &SettingsWindow, root: &Path) {
    let shared = State { root: root.to_path_buf(), login: String::new(), session: None, id: 0, turn: 0, watch: slint::Timer::default() };
    STATE.with(|s| *s.borrow_mut() = Some(Rc::new(RefCell::new(shared))));
    let g = ui.global::<FaceUi>();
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

/// Sample faces for `--screenshots`.
pub fn demo_data(ui: &SettingsWindow) {
    let g = ui.global::<FaceUi>();
    g.set_has_camera(true);
    g.set_has_password(true);
    g.set_looks(ModelRc::new(VecModel::from(vec![face_name(1).into()])));
    g.set_unlock(true);
}

pub const DEMO_STEPS: [&str; 7] = ["list", "ask", "look", "round", "hint", "done", "failed"];

pub fn demo_step(ui: &SettingsWindow, step: usize) {
    let g = ui.global::<FaceUi>();
    g.set_task(FaceTask::Add);
    g.set_need_password(true);
    // A drawn head: no picture of anybody is needed.
    let mut rgb = Vec::with_capacity(VIEW * VIEW * 3);
    for i in 0..VIEW * VIEW {
        let (x, y) = ((i % VIEW) as f32 / VIEW as f32 - 0.5, (i / VIEW) as f32 / VIEW as f32 - 0.5);
        let head = (x / 0.21).hypot((y + 0.06) / 0.28) < 1.0;
        let body = (x / 0.42).hypot((y - 0.52) / 0.26) < 1.0;
        let l = 1.0 - (y + 0.5) * 0.35;
        rgb.extend(if head { [214.0 * l, 170.0 * l, 142.0 * l] } else if body { [70.0 * l, 96.0 * l, 150.0 * l] } else { [150.0 * l, 160.0 * l, 172.0 * l] }.map(|c| c as u8));
    }
    g.set_view(round(&rgb));
    g.set_round(step == 3);
    ring(ui, std::array::from_fn(|i| step == 3 && [0, 1, 2, 7].contains(&i)));
    g.set_hint(if step == 4 { hint(FaceHint::Closer).into() } else { "".into() });
    g.set_name(face_name(2).into());
    if step == 6 {
        g.set_error(pick("Камера занята другой программой", "Another program is using the camera", "Камера зайнята іншою програмою").into());
    }
    g.set_step([FaceStep::Closed, FaceStep::Ask, FaceStep::Look, FaceStep::Look, FaceStep::Look, FaceStep::Done, FaceStep::Failed][step]);
}
