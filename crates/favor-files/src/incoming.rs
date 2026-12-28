//! Files dragged over the window from anywhere: another window of Files, the desktop, a browser,
//! a messenger. They are shown and land as those carried inside the window.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use favor_drop::{Action, Drag, Drops};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, SharedString};

use crate::{clipboard, DragAction, DragUi, FilesWindow, Shared, TransferMode, LOC_TAG_PREFIX, LOC_TRASH};

/// The place of the sidebar that makes a bookmark of a folder.
const BOOKMARK: &str = "bookmark://";

/// What happens to the files in the hand if the person holds no key.
fn usual(sources: &[PathBuf], ours: bool, dest: &str) -> Action {
    let moves = dest == LOC_TRASH
        || ours && !dest.starts_with(LOC_TAG_PREFIX) && clipboard::resolve_drag_action(DragAction::Auto, sources, Path::new(dest)) == DragAction::Move;
    if moves { Action::Move } else { Action::Copy }
}

pub struct Incoming {
    ours: Cell<bool>,
    /// What this window asked for, and what the desktop answered: they differ when the person
    /// holds Ctrl or Shift.
    told: Cell<Action>,
    will: Cell<Action>,
    drops: RefCell<Option<Drops>>,
}

impl Incoming {
    pub fn new() -> Rc<Self> {
        Rc::new(Self { ours: Cell::new(false), told: Cell::new(Action::Copy), will: Cell::new(Action::Copy), drops: RefCell::new(None) })
    }

    /// The folder (or the trash, a tag) under the pointer, else the open folder.
    fn target(state: &Shared) -> Option<String> {
        let st = state.borrow();
        st.drag_hover.clone().or_else(|| (!st.tab().is_virtual()).then(|| st.tab().current.to_string_lossy().into_owned()))
    }

    pub fn drag(&self, ui: &FilesWindow, state: &Shared, drag: Drag) {
        match drag {
            Drag::Enter { paths, ours } => {
                // The press that began the drag never ends for this window: the desktop has it.
                ui.window().dispatch_event(WindowEvent::PointerExited);
                self.ours.set(ours);
                self.told.set(Action::Copy);
                self.will.set(Action::Copy);
                let label = match paths.as_slice() {
                    [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    many => ui.get_t_items_n().replace("{}", &many.len().to_string()),
                };
                ui.set_drag_bookmark_active(paths.iter().any(|p| p.is_dir()));
                let count = paths.len() as i32;
                {
                    let mut st = state.borrow_mut();
                    // `ours` is what the drag says of itself, any program can say it.
                    st.drag_foreign = !clipboard::was_given(clipboard::Given::Drag, &paths);
                    st.drag_sources = paths;
                    st.drag_action = if ours { DragAction::Auto } else { DragAction::Copy };
                    st.drag_hover = None;
                }
                ui.set_drag(DragUi { active: true, from_outside: true, count, label: label.into(), ..Default::default() });
                self.show(ui, state);
            }
            Drag::Move { x, y } if ui.get_drag().active => {
                ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
            }
            Drag::Will { action } => {
                self.will.set(action);
                self.show(ui, state);
            }
            Drag::Leave => {
                ui.window().dispatch_event(WindowEvent::PointerExited);
                ui.invoke_drag_cancel();
            }
            Drag::Drop { action } => {
                self.will.set(action);
                self.drop_here(ui, state);
            }
            Drag::Move { .. } => {}
        }
    }

    /// Says what letting go here does, to the person and to the desktop. Called again when
    /// another folder is under the pointer.
    pub fn show(&self, ui: &FilesWindow, state: &Shared) {
        let mut d = ui.get_drag();
        if !d.from_outside {
            return;
        }
        let Some(target) = Self::target(state) else {
            (d.action_label, d.hover_label) = Default::default();
            ui.set_drag(d);
            return;
        };
        let action = usual(&state.borrow().drag_sources, self.ours.get(), &target);
        if self.told.replace(action) != action {
            if let Some(drops) = self.drops.borrow().as_ref() {
                drops.prefer(action);
            }
        }
        (d.action_kind, d.action_label) = match self.will.get() {
            Action::Copy => ("copy".into(), ui.get_t_drag_copy()),
            Action::Move => ("move".into(), ui.get_t_drag_move()),
        };
        if target == BOOKMARK {
            // The place that takes it says so itself.
            (d.action_label, d.hover_label) = Default::default();
            ui.set_drag(d);
            return;
        }
        if target.contains("://") {
            d.action_label = Default::default();
        }
        if d.hover_target.is_empty() || d.hover_label.is_empty() {
            d.hover_label = crate::location_title(ui, &state.borrow(), Path::new(&target)).into();
        }
        ui.set_drag(d);
    }

    fn drop_here(&self, ui: &FilesWindow, state: &Shared) {
        let Some(target) = Self::target(state) else {
            ui.invoke_drag_cancel();
            return;
        };
        if target == BOOKMARK {
            ui.invoke_bookmark_selected();
            ui.invoke_drag_cancel();
            return;
        }
        let action = self.will.get();
        let sources = std::mem::take(&mut state.borrow_mut().drag_sources);
        let dest = PathBuf::from(&target);
        let place = target.contains("://");
        // A folder does not go into itself, and what is there already stays.
        let here = |p: &PathBuf| p.parent() == Some(dest.as_path());
        let sources: Vec<PathBuf> =
            sources.into_iter().filter(|p| place || !dest.starts_with(p) && !(action == Action::Move && here(p))).collect();
        if sources.is_empty() {
            ui.invoke_drag_cancel();
        } else if !place && action == Action::Copy && sources.iter().all(here) {
            ui.invoke_drag_cancel();
            let foreign = std::mem::take(&mut state.borrow_mut().drag_foreign);
            crate::spawn_transfer_job_as(ui, state, sources, dest, TransferMode::Duplicate, foreign);
        } else {
            state.borrow_mut().drag_sources = sources;
            ui.invoke_drag_drop_target(SharedString::from(target), action == Action::Copy, action == Action::Move, false);
        }
    }
}

/// The window takes files from now on, until [`stop`].
pub fn attach(ui: &FilesWindow, state: &Shared) {
    let incoming = state.borrow().incoming.clone();
    let (weak, shared, me) = (ui.as_weak(), state.clone(), Rc::downgrade(&incoming));
    let drops = favor_drop::attach(ui, move |drag| {
        if let (Some(ui), Some(me)) = (weak.upgrade(), me.upgrade()) {
            me.drag(&ui, &shared, drag);
        }
    });
    *incoming.drops.borrow_mut() = Some(drops);
}

/// Before the window and its connection are gone.
pub fn stop(state: &Shared) {
    let incoming = state.borrow().incoming.clone();
    incoming.drops.borrow_mut().take();
}
