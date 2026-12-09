//! «Updates» page: GitHub release check, download + staging of the new system image
//! (applied by `favor-init` on the next boot), cancel and roll back.

use crate::SettingsWindow;
use slint::ComponentHandle;
use std::path::PathBuf;
use std::cell::RefCell;
use favor_sys::updater::{self, GithubRelease, UpdateCheckResult};

thread_local! {
    /// The release found by the last check (UI thread only).
    static RELEASE: RefCell<Option<GithubRelease>> = const { RefCell::new(None) };
}

const IDLE: i32 = 0;
const CHECKING: i32 = 1;
const UP_TO_DATE: i32 = 2;
const AVAILABLE: i32 = 3;
const DOWNLOADING: i32 = 4;
const STAGED: i32 = 5;
const ERROR: i32 = 6;
const LIVE: i32 = 7;

fn refresh_disk(ui: &SettingsWindow, root: &std::path::Path) {
    let st = updater::inspect_update_disk_state(root);
    ui.set_can_rollback(st.has_previous_slot);
    ui.set_rollback_queued(st.rollback_queued);
    if let Some(v) = st.pending_version {
        ui.set_update_version(v.into());
        ui.set_update_state(STAGED);
    } else if !st.is_installed_os && ui.get_update_state() == IDLE {
        ui.set_update_state(LIVE);
    }
}

/// First lines of the release notes, without Markdown headings.
fn short_notes(body: &str) -> String {
    body.lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .filter(|l| !l.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn wire(ui: &SettingsWindow, root: &std::path::Path) {
    let shown = match updater::read_release_name() {
        Some(name) => format!("{} {name}", updater::read_installed_version()),
        None => updater::read_installed_version(),
    };
    ui.set_os_version(shown.into());
    refresh_disk(ui, root);
    {
        let weak = ui.as_weak();
        ui.on_update_check(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_update_state(CHECKING);
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let r = updater::check_github_updates(&updater::read_update_repo(), &updater::read_installed_version());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    match r {
                        UpdateCheckResult::UpdateAvailable { release: rel, .. } => {
                            ui.set_update_version(rel.clean_version().into());
                            ui.set_update_notes(short_notes(&rel.body).into());
                            ui.set_update_state(AVAILABLE);
                            RELEASE.with(|r| *r.borrow_mut() = Some(rel));
                        }
                        UpdateCheckResult::UpToDate { .. } | UpdateCheckResult::NoReleasesYet { .. } => ui.set_update_state(UP_TO_DATE),
                        UpdateCheckResult::Error(e) => {
                            ui.set_update_detail(e.into());
                            ui.set_update_state(ERROR);
                        }
                    }
                });
            });
        });
    }
    {
        let weak = ui.as_weak();
        let root: PathBuf = root.to_path_buf();
        ui.on_update_download(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(rel) = RELEASE.with(|r| r.borrow().clone()) else { return };
            ui.set_update_state(DOWNLOADING);
            let weak = ui.as_weak();
            let root = root.clone();
            std::thread::spawn(move || {
                let r = updater::download_and_stage_update(&root, &rel);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    match r {
                        Ok(_) => ui.set_update_state(STAGED),
                        Err(e) => {
                            ui.set_update_detail(e.into());
                            ui.set_update_state(ERROR);
                        }
                    }
                });
            });
        });
    }
    {
        let weak = ui.as_weak();
        let root: PathBuf = root.to_path_buf();
        ui.on_update_cancel(move || {
            let Some(ui) = weak.upgrade() else { return };
            let _ = updater::cancel_pending_update(&root);
            ui.set_update_state(IDLE);
            refresh_disk(&ui, &root);
        });
    }
    {
        let weak = ui.as_weak();
        let root: PathBuf = root.to_path_buf();
        ui.on_update_rollback(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Err(e) = updater::stage_rollback_previous(&root) {
                ui.set_update_detail(e.into());
                ui.set_update_state(ERROR);
            }
            refresh_disk(&ui, &root);
        });
    }
    ui.on_update_restart(|| {
        // favor-init treats SIGTERM as «reboot».
        let _ = std::process::Command::new("kill").args(["-TERM", "1"]).status();
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.set_os_version("0.1.14".into());
    ui.set_update_version("0.1.15".into());
    ui.set_update_notes("Новая оболочка на GPU: панель, док, обзор окон\nПриложение «Брандмауэр»\nНовый установщик".into());
    ui.set_update_state(AVAILABLE);
    ui.set_can_rollback(true);
}

#[cfg(test)]
mod tests {
    #[test]
    fn notes_are_trimmed() {
        let n = super::short_notes("## What's new\n\n- Panel\n- Dock\n\n### Fixes\n- a\n- b\n- c\n- d");
        assert_eq!(n.lines().count(), 6);
        assert!(n.starts_with("What's new"));
    }
}
