//! The file chooser of FavorOS (`FilePicker`) in a window of ours. The window has the properties
//! `pk-…` and `picking`; the folders are read by a thread.

/// What the chooser is for.
#[derive(Clone, Copy)]
pub struct Want {
    /// Endings to show, empty for all.
    pub kinds: &'static [&'static str],
    /// A folder may be chosen as well.
    pub folders: bool,
    /// The folder shown is the choice when nothing in it is selected.
    pub here: bool,
}

/// `$want` tells it for the moment, `$chosen` gets the path.
macro_rules! wire_picker {
    ($ui:expr, $want:expr, $chosen:expr) => {{
        use slint::{ComponentHandle, Global, ModelRc, VecModel};
        type Shown = std::rc::Rc<std::cell::RefCell<(std::path::PathBuf, Vec<favor_ui::picker::Entry>)>>;
        let shown = Shown::default();
        let want = $want;
        let go = {
            let (weak, shown) = ($ui.as_weak(), shown.clone());
            std::rc::Rc::new(move |dir: std::path::PathBuf| {
                let Some(ui) = weak.upgrade() else { return };
                *shown.borrow_mut() = (dir.clone(), vec![]);
                ui.set_pk_current(dir.to_string_lossy().as_ref().into());
                ui.set_pk_can_up(dir.parent().is_some());
                ui.set_pk_selected(-1);
                ui.set_pk_entries(ModelRc::default());
                let (tx, rx) = std::sync::mpsc::channel();
                let (at, kinds) = (dir.clone(), want(&ui).kinds);
                std::thread::spawn(move || tx.send(favor_ui::picker::list(&at, kinds)));
                // Looked at from the window's own thread: the model cannot travel.
                let (weak, shown) = (ui.as_weak(), shown.clone());
                let timer = std::rc::Rc::new(slint::Timer::default());
                let held = timer.clone();
                timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(15), move || {
                    let list = match rx.try_recv() {
                        Ok(l) => l,
                        Err(std::sync::mpsc::TryRecvError::Empty) => return,
                        Err(_) => return held.stop(),
                    };
                    held.stop();
                    let Some(ui) = weak.upgrade() else { return };
                    if shown.borrow().0 != dir {
                        return;
                    }
                    let rows: Vec<PickerEntry> = list
                        .iter()
                        .map(|e| PickerEntry {
                            name: e.name.as_str().into(),
                            is_dir: e.is_dir,
                            detail: if e.is_dir { Default::default() } else { favor_ui::picker::human(e.size).into() },
                        })
                        .collect();
                    ui.set_pk_entries(ModelRc::new(VecModel::from(rows)));
                    shown.borrow_mut().1 = list;
                });
            })
        };
        let take = {
            let (weak, shown, go) = ($ui.as_weak(), shown.clone(), go.clone());
            let chosen = $chosen;
            std::rc::Rc::new(move |i: i32, by_button: bool| {
                let Some(ui) = weak.upgrade() else { return };
                let entry = usize::try_from(i).ok().and_then(|i| shown.borrow().1.get(i).cloned());
                match entry {
                    Some(e) if e.is_dir && !(by_button && want(&ui).folders) => go(e.path),
                    Some(e) => {
                        ui.set_picking(false);
                        chosen(&ui, e.path);
                    }
                    None if by_button && want(&ui).here => {
                        ui.set_picking(false);
                        let dir = shown.borrow().0.clone();
                        chosen(&ui, dir);
                    }
                    None => {}
                }
            })
        };
        {
            let go = go.clone();
            $ui.on_pk_go(move |p| go(std::path::PathBuf::from(p.as_str())));
        }
        {
            let (go, shown) = (go.clone(), shown.clone());
            $ui.on_pk_up(move || {
                let up = shown.borrow().0.parent().map(|p| p.to_path_buf());
                if let Some(up) = up {
                    go(up);
                }
            });
        }
        {
            let take = take.clone();
            $ui.on_pk_open(move |i| take(i, false));
        }
        {
            let (weak, take) = ($ui.as_weak(), take.clone());
            $ui.on_pk_accept(move || {
                if let Some(ui) = weak.upgrade() {
                    take(ui.get_pk_selected(), true);
                }
            });
        }
        {
            let weak = $ui.as_weak();
            $ui.on_pick(move || {
                let Some(ui) = weak.upgrade() else { return };
                let home = favor_config::user_home();
                let icons = Icons::get(&ui);
                let mut places: Vec<PickerPlace> = favor_ui::picker::places(&home)
                    .into_iter()
                    .map(|(key, path)| {
                        use favor_config::tr;
                        let (title, icon) = match key {
                            "desktop" => (tr!("Рабочий стол", "Desktop", "Робочий стіл"), icons.get_desktop_folder()),
                            "documents" => (tr!("Документы", "Documents", "Документи"), icons.get_documents()),
                            "downloads" => (tr!("Загрузки", "Downloads", "Завантаження"), icons.get_downloads()),
                            "pictures" => (tr!("Изображения", "Pictures", "Зображення"), icons.get_pictures()),
                            "music" => (tr!("Музыка", "Music", "Музика"), icons.get_music()),
                            "videos" => (tr!("Видео", "Videos", "Відео"), icons.get_videos()),
                            _ => (tr!("Домашняя папка", "Home folder", "Домашня тека"), icons.get_home()),
                        };
                        PickerPlace { title: title.into(), path: path.to_string_lossy().as_ref().into(), icon }
                    })
                    .collect();
                places.extend(favor_ui::picker::drives().into_iter().map(|(name, path)| PickerPlace {
                    title: name.into(),
                    path: path.to_string_lossy().as_ref().into(),
                    icon: icons.get_drive(),
                }));
                ui.set_pk_places(ModelRc::new(VecModel::from(places)));
                let start = shown.borrow().0.clone();
                go(if start.as_os_str().is_empty() { home } else { start });
                ui.set_picking(true);
            });
        }
    }};
}
pub(crate) use wire_picker;
