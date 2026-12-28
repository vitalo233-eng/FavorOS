//! The menu of a window: right click on its title bar, Alt+Space, or a program's own request
//! (`xdg_toplevel.show_window_menu`, `_GTK_SHOW_WINDOW_MENU`).

use favor_config::tr;
use favor_shell::ui::{Icons, MenuItem};
use smithay::utils::{Logical, Point};

use crate::{
    decorations::HEADER_BAR_HEIGHT,
    state::{Backend, FavorState},
    wm::{WindowLayer, WindowSnapState},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowCommand {
    Minimize,
    ToggleMaximize,
    Move,
    Resize,
    Above,
    Sticky,
    /// A small picture in a corner, or back.
    Picture,
    /// To the workspace on the left or right.
    Workspace(i32),
    /// To the monitor with this name.
    Monitor(String),
    Close,
}

/// What the menu says about a window.
#[derive(Debug, Default, Clone)]
pub struct WindowMenuState {
    pub maximized: bool,
    pub fullscreen: bool,
    pub fixed_size: bool,
    pub above: bool,
    pub sticky: bool,
    /// Shown as a small picture.
    pub picture: bool,
    /// It may become one.
    pub picture_allowed: bool,
    pub workspace: u32,
    pub workspaces: u32,
    /// The other monitors: name and what to call it.
    pub monitors: Vec<(String, String)>,
}

pub struct WindowMenuRow {
    pub command: WindowCommand,
    pub title: String,
    pub enabled: bool,
    pub checked: bool,
    pub separator: bool,
}

pub fn rows(s: &WindowMenuState) -> Vec<WindowMenuRow> {
    let row = |command, title: String| WindowMenuRow { command, title, enabled: true, checked: false, separator: false };
    let free = !s.fullscreen;
    let monitors = |first: bool| {
        s.monitors.iter().enumerate().map(move |(i, (name, title))| WindowMenuRow {
            separator: first && i == 0,
            ..row(WindowCommand::Monitor(name.clone()), tr!("На монитор «{0}»", "To the monitor “{0}”", "На монітор «{0}»", title))
        })
    };
    if s.picture {
        let mut out = vec![row(WindowCommand::Picture, tr!("Вернуть окно", "Return to window", "Повернути вікно"))];
        out.extend(monitors(true));
        out.push(WindowMenuRow { separator: true, ..row(WindowCommand::Close, tr!("Закрыть", "Close", "Закрити")) });
        return out;
    }
    let mut out = vec![
        row(WindowCommand::Minimize, tr!("Свернуть", "Minimize", "Згорнути")),
        WindowMenuRow {
            enabled: free && (s.maximized || !s.fixed_size),
            ..row(
                WindowCommand::ToggleMaximize,
                if s.maximized { tr!("Восстановить", "Restore", "Відновити") } else { tr!("Развернуть", "Maximize", "Розгорнути") },
            )
        },
        WindowMenuRow { enabled: free, ..row(WindowCommand::Move, tr!("Переместить", "Move", "Перемістити")) },
        WindowMenuRow {
            enabled: free && !s.fixed_size && !s.maximized,
            ..row(WindowCommand::Resize, tr!("Изменить размер", "Resize", "Змінити розмір"))
        },
        WindowMenuRow {
            checked: s.above,
            separator: true,
            ..row(WindowCommand::Above, tr!("Поверх остальных окон", "Always on top", "Поверх інших вікон"))
        },
        WindowMenuRow {
            checked: s.sticky,
            ..row(WindowCommand::Sticky, tr!("На всех рабочих столах", "On all workspaces", "На всіх робочих столах"))
        },
        WindowMenuRow {
            enabled: s.picture_allowed,
            ..row(WindowCommand::Picture, tr!("Картинка в картинке", "Picture in picture", "Картинка в картинці"))
        },
    ];
    let mut moves = Vec::new();
    if !s.sticky {
        if s.workspace > 1 {
            moves.push(row(
                WindowCommand::Workspace(-1),
                tr!("На рабочий стол слева", "To the workspace on the left", "На робочий стіл ліворуч"),
            ));
        }
        // Past the last one a new workspace appears.
        if s.workspace < s.workspaces.max(1) + 1 && s.workspace < 9 {
            moves.push(row(
                WindowCommand::Workspace(1),
                tr!("На рабочий стол справа", "To the workspace on the right", "На робочий стіл праворуч"),
            ));
        }
    }
    moves.extend(monitors(false));
    if let Some(first) = moves.first_mut() {
        first.separator = true;
    }
    out.extend(moves);
    out.push(WindowMenuRow { separator: true, ..row(WindowCommand::Close, tr!("Закрыть", "Close", "Закрити")) });
    out
}

fn put_icon(item: &mut MenuItem, icons: &Icons<'_>, command: &WindowCommand, maximized: bool) {
    item.icon = match command {
        WindowCommand::Minimize => icons.get_minimize(),
        WindowCommand::ToggleMaximize if maximized => icons.get_restore(),
        WindowCommand::ToggleMaximize => icons.get_maximize(),
        WindowCommand::Above => icons.get_pin(),
        WindowCommand::Sticky => icons.get_multitask(),
        WindowCommand::Picture => icons.get_pip(),
        WindowCommand::Workspace(d) if *d < 0 => icons.get_back(),
        WindowCommand::Workspace(_) => icons.get_forward(),
        WindowCommand::Monitor(_) => icons.get_monitor(),
        WindowCommand::Close => icons.get_close(),
        WindowCommand::Move | WindowCommand::Resize => return,
    };
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn window_menu_state(&self, id: u64) -> Option<WindowMenuState> {
        let w = self.wm.window_by_id(id)?;
        let here = self.wm_output_of_window(&w.window);
        let mut monitors: Vec<(String, String)> = self
            .space
            .outputs()
            .filter(|o| Some(*o) != here.as_ref())
            .map(|o| {
                let p = o.physical_properties();
                let known = !p.model.is_empty() && !p.model.eq_ignore_ascii_case("unknown");
                (o.name(), if known { p.model } else { o.name() })
            })
            .collect();
        // Two monitors of one model: told apart by their connector.
        let titles: Vec<String> = monitors.iter().map(|(_, t)| t.clone()).collect();
        for (name, title) in &mut monitors {
            if titles.iter().filter(|t| *t == title).count() > 1 {
                *title = format!("{title}, {name}");
            }
        }
        Some(WindowMenuState {
            maximized: w.snap_state == WindowSnapState::Maximized,
            fullscreen: w.fullscreen_on.is_some(),
            fixed_size: w.window.fixed_size(),
            above: w.layer == WindowLayer::Above,
            sticky: w.sticky,
            picture: w.pip.is_some(),
            picture_allowed: self.wm_pip_allowed(id),
            workspace: w.workspace,
            workspaces: self.wm.workspaces.count(),
            monitors,
        })
    }

    /// Opens the menu of window `id` at `at` (global), or under its title bar.
    pub fn open_window_menu(&mut self, id: u64, at: Option<Point<f64, Logical>>) {
        if self.is_session_locked() || self.is_installer_mode() {
            return;
        }
        let Some(rect) = self.wm.window_by_id(id).filter(|w| !w.minimized).map(|w| w.frame_rect()) else { return };
        let Some(state) = self.window_menu_state(id) else { return };
        if !state.picture {
            let _ = self.wm_focus_window(id);
        }
        let bar = HEADER_BAR_HEIGHT.min(rect.size.h);
        let at = at.unwrap_or_else(|| Point::from((rect.loc.x + 12, rect.loc.y + bar)).to_f64());
        let rows = rows(&state);
        let close = self.wm.shortcuts.get("close").map(|c| c.to_string()).unwrap_or_default();
        let maximized = state.maximized;
        self.open_shell_menu_at(at, move |icons| {
            let items = rows
                .iter()
                .map(|r| {
                    let mut item = MenuItem {
                        title: r.title.as_str().into(),
                        danger: r.command == WindowCommand::Close,
                        separator_before: r.separator,
                        enabled: r.enabled,
                        checked: r.checked,
                        ..Default::default()
                    };
                    if r.command == WindowCommand::Close {
                        item.shortcut = close.as_str().into();
                    }
                    put_icon(&mut item, icons, &r.command, maximized);
                    item
                })
                .collect();
            (items, crate::builtin_shell::ActiveContextMenu::Window { id, commands: rows.into_iter().map(|r| r.command).collect() })
        });
    }

    pub fn run_window_command(&mut self, id: u64, command: &WindowCommand) {
        match command {
            WindowCommand::Minimize => {
                let _ = self.wm_minimize_window(id);
            }
            WindowCommand::ToggleMaximize => {
                let _ = self.wm_toggle_maximize(id);
            }
            WindowCommand::Move => self.start_keyboard_drag(id, false),
            WindowCommand::Resize => self.start_keyboard_drag(id, true),
            WindowCommand::Above => {
                let above = self.wm.window_by_id(id).is_some_and(|w| w.layer == WindowLayer::Above);
                self.wm_set_layer(id, if above { WindowLayer::Normal } else { WindowLayer::Above });
            }
            WindowCommand::Sticky => {
                let sticky = self.wm.window_by_id(id).is_some_and(|w| w.sticky);
                self.wm_set_sticky(id, !sticky);
            }
            WindowCommand::Picture => {
                if self.wm_is_pip(id) {
                    let _ = self.wm_focus_window(id);
                } else {
                    self.wm_make_pip(id);
                }
            }
            WindowCommand::Workspace(delta) => {
                if let Some(ws) = self.wm.window_by_id(id).map(|w| w.workspace) {
                    let _ = self.wm_move_window_to_workspace(id, ws.saturating_add_signed(*delta), true);
                }
            }
            WindowCommand::Monitor(name) => {
                let output = self.space.outputs().find(|o| o.name() == *name).cloned();
                if let Some(output) = output {
                    self.wm_move_window_to_output(id, &output);
                }
            }
            WindowCommand::Close => {
                let _ = self.wm_close_window(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(s: &WindowMenuState) -> Vec<WindowCommand> {
        rows(s).into_iter().filter(|r| r.enabled).map(|r| r.command).collect()
    }

    #[test]
    fn a_window_that_cannot_change_size_is_not_offered_it() {
        let s = WindowMenuState { fixed_size: true, workspace: 1, workspaces: 1, ..Default::default() };
        let c = commands(&s);
        assert!(!c.contains(&WindowCommand::Resize) && !c.contains(&WindowCommand::ToggleMaximize));
        assert!(c.contains(&WindowCommand::Move) && c.contains(&WindowCommand::Close));
        assert!(!c.contains(&WindowCommand::Workspace(-1)));
    }

    #[test]
    fn a_window_on_all_workspaces_does_not_move_between_them() {
        let s = WindowMenuState { sticky: true, workspace: 2, workspaces: 3, monitors: vec![("DP-1".into(), "U27".into())], ..Default::default() };
        let c = commands(&s);
        assert!(!c.iter().any(|c| matches!(c, WindowCommand::Workspace(_))));
        assert!(c.contains(&WindowCommand::Monitor("DP-1".into())));
        assert_eq!(rows(&s).iter().filter(|r| r.separator).count(), 3);
    }
}
