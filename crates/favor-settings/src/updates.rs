//! «Updates» page: GitHub release check, download + staging of the new system image
//! (applied by `favor-init` on the next boot), live progress (local or from the background
//! auto-update service via `/run/favor-update/status.json`), cancel and roll back.

use crate::SettingsWindow;
use favor_config::i18n::{pick_in, tr_in};
use favor_config::{Settings, Watcher};
use favor_sys::updater::{
    self, GithubRelease, UpdateCheckResult, UpdatePhase, UpdateProgress,
};
use favor_ui::clock;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

thread_local! {
    /// The release found by the last check (UI thread only).
    static RELEASE: RefCell<Option<GithubRelease>> = const { RefCell::new(None) };
    /// Shared settings handle (UI thread only, so `invoke_from_event_loop` can update `last_check`).
    static UI_SETTINGS: RefCell<Option<Rc<RefCell<Settings>>>> = const { RefCell::new(None) };
    /// Timer polling `/run/favor-update/status.json` ~2 times per second while the Updates page is open.
    static POLL: slint::Timer = slint::Timer::default();
}

const UPDATES_SECTION: i32 = 11;

pub const IDLE: i32 = 0;
pub const CHECKING: i32 = 1;
pub const UP_TO_DATE: i32 = 2;
pub const AVAILABLE: i32 = 3;
pub const DOWNLOADING: i32 = 4;
pub const VERIFYING: i32 = 5;
pub const PREPARING: i32 = 6;
pub const STAGED: i32 = 7;
pub const ERROR: i32 = 8;
pub const LIVE: i32 = 9;
pub const ANALYZING: i32 = 10;
pub const ASSEMBLING: i32 = 11;

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn decimal_sep(lang: &str) -> &'static str {
    if lang.starts_with("en") { "." } else { "," }
}

fn fmt_one_decimal(value: f64, lang: &str) -> String {
    let raw = format!("{value:.1}");
    if decimal_sep(lang) == "," {
        raw.replace('.', ",")
    } else {
        raw
    }
}

/// Formats a byte count cleanly in the active UI language (`812 МБ`, `1,9 ГБ`, `1.9 GB`).
pub fn format_size(bytes: u64, lang: &str) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        let unit = pick_in(lang, "ГБ", "GB", "ГБ");
        format!("{} {unit}", fmt_one_decimal(b / GIB, lang))
    } else if b >= MIB {
        let unit = pick_in(lang, "МБ", "MB", "МБ");
        let mib = b / MIB;
        if mib >= 100.0 {
            format!("{:.0} {unit}", mib.round())
        } else {
            format!("{} {unit}", fmt_one_decimal(mib, lang))
        }
    } else if b >= KIB {
        let unit = pick_in(lang, "КБ", "KB", "КБ");
        format!("{:.0} {unit}", (b / KIB).round())
    } else {
        let unit = pick_in(lang, "Б", "B", "Б");
        format!("{bytes} {unit}")
    }
}

/// Formats throughput in the active UI language (`12,4 МБ/с`, `12.4 MB/s`).
pub fn format_speed(bytes_per_sec: u64, lang: &str) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let bps = bytes_per_sec as f64;
    if bps >= MIB {
        let unit = pick_in(lang, "МБ/с", "MB/s", "МБ/с");
        format!("{} {unit}", fmt_one_decimal(bps / MIB, lang))
    } else if bps >= KIB {
        let unit = pick_in(lang, "КБ/с", "KB/s", "КБ/с");
        format!("{:.0} {unit}", (bps / KIB).round())
    } else {
        let unit = pick_in(lang, "Б/с", "B/s", "Б/с");
        format!("{bytes_per_sec} {unit}")
    }
}

/// Formats remaining time in the active UI language (`осталось ~1 мин`, `~1 min left`).
pub fn format_eta(secs: u64, lang: &str) -> String {
    if secs < 60 {
        let s = secs.max(1);
        tr_in(lang, "осталось ~{} с", "~{} s left", "залишилось ~{} с", &[&s])
    } else if secs < 3600 {
        let mins = ((secs + 30) / 60).max(1);
        tr_in(lang, "осталось ~{} мин", "~{} min left", "залишилось ~{} хв", &[&mins])
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m > 0 {
            tr_in(lang, "осталось ~{} ч {} мин", "~{} h {} min left", "залишилось ~{} год {} хв", &[&h, &m])
        } else {
            tr_in(lang, "осталось ~{} ч", "~{} h left", "залишилось ~{} год", &[&h])
        }
    }
}

/// Builds a `<prefix>: <done> of <total> · <speed> · <eta>` progress string.
fn format_byte_stage_line(prefix: &str, p: &UpdateProgress, lang: &str) -> String {
    let done = format_size(p.done_bytes, lang);
    let mut parts = Vec::with_capacity(3);
    if p.total_bytes > 0 {
        let total = format_size(p.total_bytes, lang);
        parts.push(tr_in(lang, "{}: {} из {}", "{}: {} of {}", "{}: {} з {}", &[&prefix, &done, &total]));
    } else if p.done_bytes > 0 {
        parts.push(format!("{prefix}: {done}"));
    } else {
        parts.push(format!("{prefix}…"));
    }
    if p.bytes_per_sec > 0 {
        parts.push(format_speed(p.bytes_per_sec, lang));
    }
    if let Some(eta) = p.eta_secs.filter(|&s| s > 0) {
        parts.push(format_eta(eta, lang));
    }
    parts.join(" · ")
}

/// Builds the localized human-readable progress line for any [`UpdateProgress`] snapshot.
pub fn format_progress_line(p: &UpdateProgress, lang: &str) -> String {
    match &p.phase {
        UpdatePhase::Checking => pick_in(
            lang,
            "Проверка обновлений…",
            "Checking for updates…",
            "Перевірка оновлень…",
        )
        .to_string(),
        UpdatePhase::Analyzing => {
            let prefix = pick_in(
                lang,
                "Сравнение с текущей системой",
                "Comparing with installed system",
                "Порівняння з поточною системою",
            );
            format_byte_stage_line(prefix, p, lang)
        }
        UpdatePhase::Downloading => {
            let prefix = pick_in(
                lang,
                "Скачивание обновлений",
                "Downloading update",
                "Завантаження оновлення",
            );
            format_byte_stage_line(prefix, p, lang)
        }
        UpdatePhase::Assembling => {
            let prefix = pick_in(
                lang,
                "Сборка и проверка образа",
                "Assembling and verifying image",
                "Збірка та перевірка образу",
            );
            format_byte_stage_line(prefix, p, lang)
        }
        UpdatePhase::Verifying => {
            let base = pick_in(
                lang,
                "Проверка целостности…",
                "Verifying integrity…",
                "Перевірка цілісності…",
            );
            if p.total_bytes > 0 {
                format!("{base} {} %", p.percent_u8())
            } else {
                base.to_string()
            }
        }
        UpdatePhase::Preparing => pick_in(
            lang,
            "Подготовка к перезагрузке…",
            "Preparing for restart…",
            "Підготовка до перезавантаження…",
        )
        .to_string(),
        UpdatePhase::Ready => pick_in(
            lang,
            "Готово — перезагрузите компьютер",
            "Ready — restart your computer",
            "Готово — перезавантажте компʼютер",
        )
        .to_string(),
        UpdatePhase::Failed(err) => err.clone(),
    }
}

fn apply_stage_labels(ui: &SettingsWindow, lang: &str) {
    ui.set_update_analyze_label(pick_in(lang, "Анализ", "Analyze", "Аналіз").into());
    ui.set_update_assemble_label(pick_in(lang, "Сборка", "Assemble", "Збірка").into());
}

/// Formats the "Last checked" caption displayed under the Updates header.
pub fn format_last_check(last_check: u64, now_unix: u64, lang: &str, h24: bool) -> String {
    let label = pick_in(
        lang,
        "Последняя проверка",
        "Last checked",
        "Остання перевірка",
    );
    if last_check == 0 {
        let never = pick_in(
            lang,
            "ещё не выполнялась",
            "never",
            "ще не виконувалась",
        );
        return format!("{label}: {never}");
    }
    let elapsed = now_unix.saturating_sub(last_check);
    if elapsed < 60 {
        let just_now = pick_in(lang, "только что", "just now", "щойно");
        return format!("{label}: {just_now}");
    }
    if elapsed < 3600 {
        let mins = elapsed / 60;
        let ago = tr_in(lang, "{} мин назад", "{} min ago", "{} хв тому", &[&mins]);
        return format!("{label}: {ago}");
    }
    let tm = clock::from_unix(last_check as libc::time_t);
    let now_tm = clock::from_unix(now_unix as libc::time_t);
    let time = clock::time_text(&tm, h24, false);
    if tm.year == now_tm.year && tm.month == now_tm.month && tm.day == now_tm.day {
        let today = pick_in(lang, "сегодня", "today", "сьогодні");
        format!("{label}: {today}, {time}")
    } else {
        let date = clock::short_date(&tm, lang);
        format!("{label}: {date}, {time}")
    }
}

fn apply_progress(ui: &SettingsWindow, p: &UpdateProgress, lang: &str) {
    apply_stage_labels(ui, lang);
    if !p.version.is_empty() {
        ui.set_update_version(p.version.as_str().into());
    }
    let ver = if !p.version.is_empty() {
        p.version.clone()
    } else {
        ui.get_update_version().to_string()
    };
    let line = format_progress_line(p, lang);
    ui.set_update_progress_text(line.into());
    match &p.phase {
        UpdatePhase::Checking => {
            ui.set_update_state(CHECKING);
            ui.set_update_progress(-1.0);
        }
        UpdatePhase::Analyzing => {
            let title = tr_in(lang, "Анализ изменений FavorOS {}…", "Analyzing FavorOS {} changes…", "Аналіз змін FavorOS {}…", &[&ver]);
            ui.set_update_stage_title(title.into());
            ui.set_update_state(ANALYZING);
            ui.set_update_progress(if p.total_bytes > 0 { p.percent() } else { -1.0 });
        }
        UpdatePhase::Downloading => {
            ui.set_update_state(DOWNLOADING);
            ui.set_update_progress(if p.total_bytes > 0 { p.percent() } else { -1.0 });
        }
        UpdatePhase::Assembling => {
            let title = tr_in(lang, "Сборка образа FavorOS {}…", "Assembling FavorOS {}…", "Збірка образу FavorOS {}…", &[&ver]);
            ui.set_update_stage_title(title.into());
            ui.set_update_state(ASSEMBLING);
            ui.set_update_progress(if p.total_bytes > 0 { p.percent() } else { -1.0 });
        }
        UpdatePhase::Verifying => {
            ui.set_update_state(VERIFYING);
            ui.set_update_progress(if p.total_bytes > 0 { p.percent() } else { -1.0 });
        }
        UpdatePhase::Preparing => {
            ui.set_update_state(PREPARING);
            ui.set_update_progress(-1.0);
        }
        UpdatePhase::Ready => {
            ui.set_update_state(STAGED);
            ui.set_update_progress(100.0);
        }
        UpdatePhase::Failed(err) => {
            ui.set_update_detail(err.as_str().into());
            ui.set_update_state(ERROR);
            ui.set_update_progress(0.0);
        }
    }
}

fn refresh_last_check(ui: &SettingsWindow, last_check: u64, lang: &str) {
    let text = format_last_check(last_check, unix_now_secs(), lang, ui.get_clock_24h());
    ui.set_update_last_check(text.into());
}

fn refresh_disk(ui: &SettingsWindow, root: &Path, lang: &str) {
    let st = updater::inspect_update_disk_state(root);
    ui.set_can_rollback(st.has_previous_slot);
    ui.set_update_failed_version(favor_sys::image_trial::came_back_from(root).unwrap_or_default().into());
    ui.set_rollback_queued(st.rollback_queued);
    if let Some(v) = st.pending_version {
        ui.set_update_version(v.into());
        ui.set_update_progress(100.0);
        ui.set_update_progress_text(
            format_progress_line(&UpdateProgress::ready("", st.pending_size_bytes), lang).into(),
        );
        ui.set_update_state(STAGED);
    } else if !st.is_installed_os && ui.get_update_state() == IDLE {
        ui.set_update_state(LIVE);
    }
}

fn sync_from_shared_status(
    ui: &SettingsWindow,
    root: &Path,
    lang: &str,
    min_error_ts: u64,
) {
    let Some(rec) = updater::read_shared_status() else {
        return;
    };
    let now = unix_now_secs();
    let age = now.saturating_sub(rec.updated_at);
    match &rec.progress.phase {
        UpdatePhase::Analyzing
        | UpdatePhase::Downloading
        | UpdatePhase::Assembling
        | UpdatePhase::Verifying
        | UpdatePhase::Preparing => {
            // Active phases from either the background daemon or this app (ignore ancient orphans > 10 min).
            if age < 600 {
                apply_progress(ui, &rec.progress, lang);
            }
        }
        UpdatePhase::Checking => {
            if age < 45 && matches!(ui.get_update_state(), IDLE | UP_TO_DATE | CHECKING) {
                apply_progress(ui, &rec.progress, lang);
            }
        }
        UpdatePhase::Ready => {
            // Confirm pending image is still staged on disk before transitioning to Ready.
            let disk = updater::inspect_update_disk_state(root);
            if disk.pending_version.is_some() {
                apply_progress(ui, &rec.progress, lang);
                ui.set_can_rollback(disk.has_previous_slot);
                ui.set_rollback_queued(disk.rollback_queued);
            }
        }
        UpdatePhase::Failed(_) => {
            // Only surface failures emitted while we were watching or recently triggered.
            if rec.updated_at > min_error_ts
                && matches!(
                    ui.get_update_state(),
                    ANALYZING | DOWNLOADING | ASSEMBLING | VERIFYING | PREPARING | CHECKING
                )
            {
                apply_progress(ui, &rec.progress, lang);
            }
        }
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

/// Updates localized Rust-generated strings on the Updates page after a language change.
pub fn relabel(ui: &SettingsWindow, settings: &Settings, lang: &str) {
    apply_stage_labels(ui, lang);
    refresh_last_check(ui, settings.updates.last_check, lang);
    if ui.get_update_state() == STAGED {
        ui.set_update_progress_text(
            format_progress_line(&UpdateProgress::ready("", 0), lang).into(),
        );
    } else if let Some(rec) = updater::read_shared_status() {
        if rec.progress.phase.is_active() {
            apply_progress(ui, &rec.progress, lang);
        }
    }
}

pub fn wire(ui: &SettingsWindow, root: &Path, settings: Rc<RefCell<Settings>>) {
    UI_SETTINGS.with(|slot| *slot.borrow_mut() = Some(settings.clone()));
    let shown = match updater::read_release_name() {
        Some(name) => format!("{} {name}", updater::read_installed_version()),
        None => updater::read_installed_version(),
    };
    ui.set_os_version(shown.into());

    let init_lang = settings.borrow().locale.language.clone();
    apply_stage_labels(ui, &init_lang);
    refresh_last_check(ui, settings.borrow().updates.last_check, &init_lang);
    refresh_disk(ui, root, &init_lang);
    let opened_at = unix_now_secs();
    sync_from_shared_status(ui, root, &init_lang, opened_at);

    // Poll /run/favor-update/status.json ~2 times/sec only while the Updates page is active.
    {
        let weak = ui.as_weak();
        let root = root.to_path_buf();
        let settings = settings.clone();
        let watcher = Rc::new(RefCell::new(Watcher::new(&root)));
        POLL.with(|t| {
            t.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
                let Some(ui) = weak.upgrade() else { return };
                if ui.get_section() != UPDATES_SECTION {
                    return;
                }
                if watcher.borrow_mut().changed() {
                    let fresh = Settings::load(&root);
                    settings.borrow_mut().updates.last_check = fresh.updates.last_check;
                }
                let (lang, last_check) = {
                    let s = settings.borrow();
                    (s.locale.language.clone(), s.updates.last_check)
                };
                refresh_last_check(&ui, last_check, &lang);
                sync_from_shared_status(&ui, &root, &lang, opened_at);
            });
        });
    }

    {
        let weak = ui.as_weak();
        let root = root.to_path_buf();
        let settings = settings.clone();
        ui.on_update_check(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_update_state(CHECKING);
            ui.set_update_progress(-1.0);
            let lang = settings.borrow().locale.language.clone();
            ui.set_update_progress_text(
                format_progress_line(&UpdateProgress::checking(""), &lang).into(),
            );
            let weak = ui.as_weak();
            let root = root.clone();
            std::thread::spawn(move || {
                let r = updater::check_github_updates(
                    &updater::read_update_repo(),
                    &updater::read_installed_version(),
                );
                let checked_at = unix_now_secs();
                let should_record = !matches!(r, UpdateCheckResult::Error(_));
                if should_record {
                    let mut disk_cfg = Settings::load(&root);
                    disk_cfg.updates.last_check = checked_at;
                    let _ = disk_cfg.save(&root);
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    if should_record {
                        let cur_lang = UI_SETTINGS.with(|slot| {
                            if let Some(s) = slot.borrow().as_ref() {
                                let mut s_mut = s.borrow_mut();
                                s_mut.updates.last_check = checked_at;
                                s_mut.locale.language.clone()
                            } else {
                                lang.clone()
                            }
                        });
                        refresh_last_check(&ui, checked_at, &cur_lang);
                    }
                    match r {
                        UpdateCheckResult::UpdateAvailable { release: rel, .. } => {
                            ui.set_update_version(rel.clean_version().into());
                            ui.set_update_notes(short_notes(&rel.body).into());
                            ui.set_update_state(AVAILABLE);
                            RELEASE.with(|r| *r.borrow_mut() = Some(rel));
                        }
                        UpdateCheckResult::UpToDate { .. }
                        | UpdateCheckResult::NoReleasesYet { .. } => {
                            ui.set_update_state(UP_TO_DATE);
                        }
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
        let root = root.to_path_buf();
        let settings = settings.clone();
        ui.on_update_download(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(rel) = RELEASE.with(|r| r.borrow().clone()) else {
                return;
            };
            let lang = settings.borrow().locale.language.clone();
            if rel.chunk_index_asset().is_some() {
                apply_progress(&ui, &UpdateProgress::analyzing(rel.clean_version()), &lang);
            } else {
                apply_progress(
                    &ui,
                    &UpdateProgress {
                        phase: UpdatePhase::Downloading,
                        done_bytes: 0,
                        total_bytes: rel.rootfs_asset().map(|a| a.size_bytes).unwrap_or(0),
                        bytes_per_sec: 0,
                        eta_secs: None,
                        version: rel.clean_version().to_string(),
                    },
                    &lang,
                );
            }
            let weak = ui.as_weak();
            let root = root.clone();
            std::thread::spawn(move || {
                let weak_cb = weak.clone();
                let lang_cb = lang.clone();
                let r = updater::download_and_stage_update_with_progress(&root, &rel, move |p| {
                    let snap = p.clone();
                    let w = weak_cb.clone();
                    let l = lang_cb.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            apply_progress(&ui, &snap, &l);
                        }
                    });
                });
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    match r {
                        Ok(_) => {
                            refresh_disk(&ui, &root, &lang);
                            ui.set_update_state(STAGED);
                        }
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
        let root = root.to_path_buf();
        let settings = settings.clone();
        ui.on_update_cancel(move || {
            let Some(ui) = weak.upgrade() else { return };
            let _ = updater::cancel_pending_update(&root);
            ui.set_update_state(IDLE);
            ui.set_update_progress(0.0);
            ui.set_update_progress_text(SharedString::new());
            let lang = settings.borrow().locale.language.clone();
            refresh_disk(&ui, &root, &lang);
        });
    }

    {
        let weak = ui.as_weak();
        let root = root.to_path_buf();
        let settings = settings.clone();
        ui.on_update_rollback(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Err(e) = updater::stage_rollback_previous(&root) {
                ui.set_update_detail(e.into());
                ui.set_update_state(ERROR);
            }
            let lang = settings.borrow().locale.language.clone();
            refresh_disk(&ui, &root, &lang);
        });
    }

    ui.on_update_restart(|| {
        // Unprivileged desktop sessions cannot signal PID 1 directly (EPERM); write to the
        // root:sudo dropbox watched by favor-init, falling back to direct SIGTERM / reboot.
        if std::fs::write("/run/favor-power/request", "reboot\n").is_ok() {
            return;
        }
        let ok = std::process::Command::new("kill")
            .args(["-TERM", "1"])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            let _ = std::process::Command::new("sudo")
                .args(["-n", "reboot"])
                .status();
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.set_os_version("0.6.0 Uno".into());
    ui.set_update_version("0.7.0".into());
    ui.set_update_notes(
        "Автоматическая проверка и фоновая подготовка обновлений\nПрогресс загрузки и проверки целостности SHA-256\nУлучшения производительности композитора"
            .into(),
    );
    ui.set_update_last_check("Последняя проверка: 12 мин назад".into());
    ui.set_update_auto_check(true);
    ui.set_update_auto_install(true);
    ui.set_update_state(AVAILABLE);
    ui.set_can_rollback(true);
}

/// Populates the Updates page with the "Downloading 40%" state for acceptance screenshots.
pub fn demo_downloading(ui: &SettingsWindow, lang: &str) {
    ui.set_os_version("0.6.0 Uno".into());
    ui.set_update_auto_check(true);
    ui.set_update_auto_install(true);
    ui.set_can_rollback(true);
    ui.set_update_last_check(format_last_check(10_000, 10_720, lang, true).into());
    let prog = UpdateProgress {
        phase: UpdatePhase::Downloading,
        done_bytes: 851_443_712,        // 812 MiB
        total_bytes: 2_040_109_465,     // 1.9 GiB (~41.7%, set exact 40% for bar preview)
        bytes_per_sec: 13_002_342,      // 12.4 MiB/s
        eta_secs: Some(68),             // ~1 min
        version: "0.7.0".to_string(),
    };
    apply_progress(ui, &prog, lang);
    ui.set_update_progress(40.0);
}

/// Populates the Updates page with the "Verifying integrity 64%" state for acceptance screenshots.
pub fn demo_verifying(ui: &SettingsWindow, lang: &str) {
    ui.set_os_version("0.6.0 Uno".into());
    ui.set_update_auto_check(true);
    ui.set_update_auto_install(true);
    ui.set_can_rollback(true);
    ui.set_update_last_check(format_last_check(10_000, 10_720, lang, true).into());
    let prog = UpdateProgress {
        phase: UpdatePhase::Verifying,
        done_bytes: 640_000_000,
        total_bytes: 1_000_000_000,
        bytes_per_sec: 280_000_000,
        eta_secs: Some(2),
        version: "0.7.0".to_string(),
    };
    apply_progress(ui, &prog, lang);
}

/// Populates the Updates page with the "Ready — restart your computer" state for acceptance screenshots.
pub fn demo_ready(ui: &SettingsWindow, lang: &str) {
    ui.set_os_version("0.6.0 Uno".into());
    ui.set_update_auto_check(true);
    ui.set_update_auto_install(true);
    ui.set_can_rollback(true);
    ui.set_update_last_check(format_last_check(10_000, 10_030, lang, true).into());
    let prog = UpdateProgress::ready("0.7.0", 2_040_109_465);
    apply_progress(ui, &prog, lang);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_trimmed() {
        let n = short_notes("## What's new\n\n- Panel\n- Dock\n\n### Fixes\n- a\n- b\n- c\n- d");
        assert_eq!(n.lines().count(), 6);
        assert!(n.starts_with("What's new"));
    }

    #[test]
    fn other_languages_never_show_russian() {
        let cyr = |t: &str| t.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c));
        for lang in ["de", "fr", "ja", "ar"] {
            let mut texts = vec![
                format_eta(30, lang),
                format_eta(600, lang),
                format_eta(7500, lang),
                format_eta(7200, lang),
                format_last_check(1, 1_000_000, lang, true),
                format_last_check(1_000_000 - 300, 1_000_000, lang, true),
            ];
            for phase in [UpdatePhase::Checking, UpdatePhase::Analyzing, UpdatePhase::Downloading, UpdatePhase::Assembling, UpdatePhase::Verifying, UpdatePhase::Preparing, UpdatePhase::Ready] {
                let p = UpdateProgress { phase, total_bytes: 1000, done_bytes: 500, bytes_per_sec: 100, eta_secs: Some(5), ..UpdateProgress::ready("", 0) };
                texts.push(format_progress_line(&p, lang));
            }
            for t in texts {
                assert!(!cyr(&t), "{lang}: {t}");
            }
        }
    }

    #[test]
    fn formats_progress_lines_in_ru_en_uk() {
        let dl = UpdateProgress {
            phase: UpdatePhase::Downloading,
            done_bytes: 851_443_712,
            total_bytes: 2_040_109_465,
            bytes_per_sec: 13_002_342,
            eta_secs: Some(68),
            version: "0.7.0".to_string(),
        };
        let ru = format_progress_line(&dl, "ru");
        assert_eq!(ru, "Скачивание обновлений: 812 МБ из 1,9 ГБ · 12,4 МБ/с · осталось ~1 мин");

        let en = format_progress_line(&dl, "en");
        assert_eq!(en, "Downloading update: 812 MB of 1.9 GB · 12.4 MB/s · ~1 min left");

        let uk = format_progress_line(&dl, "uk");
        assert_eq!(uk, "Завантаження оновлення: 812 МБ з 1,9 ГБ · 12,4 МБ/с · залишилось ~1 хв");

        let an = UpdateProgress {
            phase: UpdatePhase::Analyzing,
            done_bytes: 1_073_741_824,
            total_bytes: 4_294_967_296,
            bytes_per_sec: 419_430_400,
            eta_secs: Some(8),
            version: "0.7.0".to_string(),
        };
        assert!(format_progress_line(&an, "ru").starts_with("Сравнение с текущей системой: 1,0 ГБ из 4,0 ГБ"));
        assert!(format_progress_line(&an, "en").starts_with("Comparing with installed system: 1.0 GB of 4.0 GB"));

        let asm = UpdateProgress {
            phase: UpdatePhase::Assembling,
            done_bytes: 2_147_483_648,
            total_bytes: 4_294_967_296,
            bytes_per_sec: 0,
            eta_secs: None,
            version: "0.7.0".to_string(),
        };
        assert_eq!(format_progress_line(&asm, "ru"), "Сборка и проверка образа: 2,0 ГБ из 4,0 ГБ");

        let ver = UpdateProgress {
            phase: UpdatePhase::Verifying,
            done_bytes: 64,
            total_bytes: 100,
            bytes_per_sec: 0,
            eta_secs: None,
            version: "0.7.0".to_string(),
        };
        assert_eq!(format_progress_line(&ver, "ru"), "Проверка целостности… 64 %");
        assert_eq!(format_progress_line(&ver, "en"), "Verifying integrity… 64 %");

        let prep = UpdateProgress {
            phase: UpdatePhase::Preparing,
            done_bytes: 100,
            total_bytes: 100,
            bytes_per_sec: 0,
            eta_secs: None,
            version: "0.7.0".to_string(),
        };
        assert_eq!(format_progress_line(&prep, "ru"), "Подготовка к перезагрузке…");

        let ready = UpdateProgress::ready("0.7.0", 100);
        assert_eq!(format_progress_line(&ready, "ru"), "Готово — перезагрузите компьютер");
    }

    #[test]
    fn formats_last_check_relative_and_never() {
        assert_eq!(format_last_check(0, 10_000, "ru", true), "Последняя проверка: ещё не выполнялась");
        assert_eq!(format_last_check(0, 10_000, "en", true), "Last checked: never");
        assert_eq!(format_last_check(9_970, 10_000, "ru", true), "Последняя проверка: только что");
        assert_eq!(format_last_check(9_400, 10_000, "ru", true), "Последняя проверка: 10 мин назад");
        assert_eq!(format_last_check(9_400, 10_000, "en", true), "Last checked: 10 min ago");
    }

    /// Renders the 6 Updates page screenshots (dark + light × downloading 40%, verifying, ready)
    /// into `/tmp/favor-updates-shots` for visual inspection.
    #[test]
    #[ignore]
    fn render_updates_screenshots() {
        let out = Path::new("/tmp/favor-updates-shots");
        crate::shots::render_updates_states(out).expect("render updates screenshots");
    }
}
