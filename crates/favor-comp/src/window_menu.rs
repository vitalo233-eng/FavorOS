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
    /// The page of its program in Settings.
    Info,
    Minimize,
    ToggleMaximize,
    Move,
    Resize,
    Above,
    Sticky,
    /// A small picture in a corner, or back.
    Picture,
    /// A circle at the edge, or back.
    Bubble,
    /// To the workspace on the left or right.
    Workspace(i32),
    /// To the monitor with this name.
    Monitor(String),
    Close,
    /// Tablet mode: the upper or left half of the screen.
    Split,
    /// It stays in view until it is unpinned.
    Pin,
    /// A picture of the window is saved.
    Shot,
    /// The card of the recent windows flies off and its window closes.
    Dismiss,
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
    pub bubble_allowed: bool,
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
        WindowMenuRow {
            enabled: s.bubble_allowed,
            ..row(WindowCommand::Bubble, bubble_title())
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

pub(crate) fn bubble_title() -> String {
    tr!("Открыть в кружке", "Open app as a bubble", "Відкрити в кружечку")
}

/// The menu of a card of the recent windows (`TaskShortcutFactory` of Android 17).
pub fn card_rows(known: bool, split: bool, pin: bool, picture: bool, bubble: bool) -> Vec<WindowMenuRow> {
    let row = |command, title: String| WindowMenuRow { command, title, enabled: true, checked: false, separator: false };
    let mut out = Vec::new();
    if known {
        out.push(row(WindowCommand::Info, tr!("О приложении", "App info", "Про додаток")));
    }
    if split {
        out.push(row(WindowCommand::Split, tr!("Разделить экран", "Split the screen", "Розділити екран")));
    }
    if pin {
        out.push(row(WindowCommand::Pin, tr!("Закрепить", "Pin", "Закріпити")));
    }
    if picture {
        out.push(row(WindowCommand::Picture, tr!("Картинка в картинке", "Picture in picture", "Картинка в картинці")));
    }
    if bubble {
        out.push(row(WindowCommand::Bubble, bubble_title()));
    }
    out.push(row(WindowCommand::Shot, tr!("Снимок окна", "Window screenshot", "Знімок вікна")));
    out.push(WindowMenuRow { separator: true, ..row(WindowCommand::Dismiss, tr!("Закрыть", "Close", "Закрити")) });
    out
}

fn put_icon(item: &mut MenuItem, icons: &Icons<'_>, command: &WindowCommand, maximized: bool) {
    item.icon = match command {
        WindowCommand::Minimize => icons.get_minimize(),
        WindowCommand::ToggleMaximize if maximized => icons.get_restore(),
        WindowCommand::ToggleMaximize => icons.get_maximize(),
        WindowCommand::Above | WindowCommand::Pin => icons.get_pin(),
        WindowCommand::Sticky => icons.get_multitask(),
        WindowCommand::Picture => icons.get_pip(),
        WindowCommand::Bubble => icons.get_bubble(),
        WindowCommand::Workspace(d) if *d < 0 => icons.get_back(),
        WindowCommand::Workspace(_) => icons.get_forward(),
        WindowCommand::Monitor(_) => icons.get_monitor(),
        WindowCommand::Close | WindowCommand::Dismiss => icons.get_close(),
        WindowCommand::Split => icons.get_split(),
        WindowCommand::Info => icons.get_info(),
        WindowCommand::Shot => icons.get_screenshot(),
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
            bubble_allowed: self.bubble_allowed(id),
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

    /// Opens the menu of a card at a place of its monitor.
    /// The program of the menu this window belongs to, and what the window calls itself.
    fn app_of_window(&self, id: u64) -> Option<(String, String)> {
        let (name, _) = self.wm.window_by_id(id)?.window.app_id_and_title();
        Some((self.builtin_shell.overview()?.app_of(&name)?, name))
    }

    /// The page of a program in Settings (`AppInfo` of Android's `SystemShortcut`).
    pub(crate) fn open_app_info(&mut self, app: String, windows: Option<String>) {
        self.nav_dock_away();
        self.close_overview(false);
        let mut argv = vec!["favor-settings".to_string(), "--app".to_string(), app];
        argv.extend(windows);
        self.spawn_shell_command(&argv);
    }

    /// The menu of a circle (`BubbleManageMenu`).
    pub(crate) fn open_bubble_menu(&mut self, id: u64, at: Point<f64, Logical>) {
        let row = |command, title: String| WindowMenuRow { command, title, enabled: true, checked: false, separator: false };
        let mut rows = vec![row(WindowCommand::Bubble, tr!("На весь экран", "Move to fullscreen", "На весь екран"))];
        if self.app_of_window(id).is_some() {
            rows.push(row(WindowCommand::Info, tr!("О приложении", "App info", "Про додаток")));
        }
        rows.push(WindowMenuRow { separator: true, ..row(WindowCommand::Close, tr!("Закрыть", "Close", "Закрити")) });
        self.open_shell_menu_at(at, move |icons| {
            let items = rows
                .iter()
                .map(|r| {
                    let mut item = MenuItem {
                        title: r.title.as_str().into(),
                        danger: r.command == WindowCommand::Close,
                        separator_before: r.separator,
                        enabled: true,
                        ..Default::default()
                    };
                    put_icon(&mut item, icons, &r.command, false);
                    if r.command == WindowCommand::Bubble {
                        item.icon = icons.get_maximize();
                    }
                    item
                })
                .collect();
            (items, crate::builtin_shell::ActiveContextMenu::Window { id, commands: rows.into_iter().map(|r| r.command).collect() })
        });
    }

    pub(crate) fn open_card_menu(&mut self, id: u64, x: f32, y: f32) {
        if self.is_session_locked() || self.wm.window_by_id(id).is_none() {
            return;
        }
        let paired = self.tablet_mode.split.is_some_and(|s| s.partner(id).is_some());
        let rows = card_rows(self.app_of_window(id).is_some(), self.tablet_mode.holds(id) && !paired, self.pin_allowed(id), self.wm_pip_allowed(id), self.bubble_allowed(id));
        let at = self.builtin_shell.last_output_geo.loc.to_f64() + Point::from((f64::from(x), f64::from(y)));
        self.open_shell_menu_at(at, move |icons| {
            let items = rows
                .iter()
                .map(|r| {
                    let mut item = MenuItem {
                        title: r.title.as_str().into(),
                        danger: r.command == WindowCommand::Dismiss,
                        separator_before: r.separator,
                        enabled: true,
                        ..Default::default()
                    };
                    put_icon(&mut item, icons, &r.command, false);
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
            WindowCommand::Split => {
                self.tablet_stage(id);
            }
            WindowCommand::Pin => self.pin_ask(id),
            WindowCommand::Info => {
                if let Some((app, windows)) = self.app_of_window(id) {
                    self.open_app_info(app, Some(windows));
                }
            }
            WindowCommand::Shot => self.trigger_screenshot_window(id),
            WindowCommand::Dismiss => {
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.dismiss_card(id);
                }
                self.mark_dirty();
            }
            WindowCommand::Bubble => {
                self.close_overview(false);
                if self.wm.bubbles.has(id) {
                    self.wm_bubble_return(id);
                } else {
                    self.wm_make_bubble(id);
                }
            }
            WindowCommand::Picture => {
                self.close_overview(false);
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

    #[test]
    fn a_card_has_its_own_menu() {
        let of = |s, p| card_rows(s, s, s, p, false).into_iter().map(|r| r.command).collect::<Vec<_>>();
        assert_eq!(of(true, true), [WindowCommand::Info, WindowCommand::Split, WindowCommand::Pin, WindowCommand::Picture, WindowCommand::Shot, WindowCommand::Dismiss]);
        assert_eq!(of(false, false), [WindowCommand::Shot, WindowCommand::Dismiss]);
    }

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
