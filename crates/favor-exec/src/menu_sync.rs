//! Exports Windows Start Menu shortcuts (`C:\ProgramData\...\Start Menu\Programs` and
//! `C:\Users\*\AppData\Roaming\...\Start Menu\Programs`) into standard freedesktop `.desktop`
//! entries (`~/.local/share/applications/favorwin-<slug>.desktop`) with extracted PE PNG icons
//! (`~/.local/share/icons/favorwin/<slug>.png`) and `StartupWMClass` for Wine window matching.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::jump_lists::{JumpItem, JumpLists};
use favor_pe::PeInfo;
use favor_sysroot::{parse_lnk, WinSysroot};

const FAVORWIN_PREFIX: &str = "favorwin-";

/// Summary of one Start Menu synchronization pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub exported: usize,
    pub removed_stale: usize,
    pub desktop_cleaned: usize,
    pub desktop_rewritten: usize,
}

/// Returns `true` for utility/non-app shortcuts that should not clutter the applications menu.
pub fn is_utility_shortcut(name: &str, target_path: Option<&Path>) -> bool {
    let lower = name.trim().to_lowercase();
    if lower.is_empty() {
        return true;
    }

    const BLOCKED_NAME_SUBSTRINGS: [&str; 29] = [
        "uninstall",
        "удалить",
        "удаление",
        "видалити",
        "видалення",
        "деинсталл",
        "deinstall",
        "readme",
        "read me",
        "прочти",
        "what's new",
        "whats new",
        "что нового",
        "website",
        "web site",
        "homepage",
        "home page",
        "online",
        "visit ",
        "reset settings",
        "сброс настроек",
        "diagnostic",
        "диагностика",
        "documentation",
        "changelog",
        "release notes",
        "license",
        "eula",
        "справка",
    ];
    if BLOCKED_NAME_SUBSTRINGS.iter().any(|s| lower.contains(s)) {
        return true;
    }

    // Word-level checks for short terms like "help" / "manual" / "support" so legitimate apps
    // containing those substrings as part of another word aren't falsely rejected.
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words
        .iter()
        .any(|w| matches!(*w, "help" | "manual" | "довідка" | "support" | "faq"))
    {
        return true;
    }

    if let Some(target) = target_path {
        if let Some(ext) = target.extension().and_then(|e| e.to_str()) {
            let ext_lc = ext.to_ascii_lowercase();
            if matches!(
                ext_lc.as_str(),
                "url" | "chm" | "hlp" | "html" | "htm" | "txt" | "pdf" | "rtf" | "md" | "doc" | "docx"
            ) {
                return true;
            }
        }
        if let Some(fname) = target.file_name().and_then(|n| n.to_str()) {
            let f_lc = fname.to_ascii_lowercase();
            if f_lc.starts_with("unins")
                || f_lc.starts_with("uninstall")
                || f_lc.contains("uninstall")
                || f_lc.starts_with("diagnostic")
                || f_lc == "hh.exe"
            {
                return true;
            }
        }
    }

    false
}

/// The jump list of a program as freedesktop actions of its entry: the end of a desktop file.
fn desktop_actions(items: &[JumpItem]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut out = String::from("Actions=");
    for i in 1..=items.len() {
        out.push_str(&format!("jump{i};"));
    }
    out.push('\n');
    for (i, item) in items.iter().enumerate() {
        let args: Vec<String> = item.args.iter().map(|a| escape_desktop_exec_arg(a)).collect();
        out.push_str(&format!(
            "\n[Desktop Action jump{}]\nName={}\nExec=favor-win {}\n",
            i + 1,
            sanitize_desktop_value(&item.title).replace('\\', "\\\\"),
            args.join(" ").replace('\\', "\\\\"),
        ));
        if item.starts_group {
            out.push_str("X-FavorOS-Separator=true\n");
        }
    }
    out
}

/// Converts a shortcut display name into a clean lowercase filename slug.
pub fn slugify(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut last_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if !trimmed.is_empty() {
        return trimmed;
    }
    // Fallback for purely non-ASCII names (e.g. Cyrillic): deterministic FNV-1a hex slug.
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in name.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("app-{h:012x}")
}

/// Escapes an argument for a freedesktop `.desktop` `Exec=` double-quoted value.
fn escape_desktop_exec_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '"' | '\\' | '$' | '`' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Extracts a PNG icon from an `.ico`, `.png`, or PE `.exe`/`.dll` file.
pub fn extract_icon_png_from_file(path: &Path, icon_index: usize) -> Option<Vec<u8>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => {
            let bytes = fs::read(path).ok()?;
            (bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n").then_some(bytes)
        }
        "ico" => {
            let bytes = fs::read(path).ok()?;
            favor_pe::ico_bytes_to_png(&bytes)
        }
        _ => PeInfo::from_file(path)
            .ok()
            .and_then(|pe| pe.extract_best_png_for_index(icon_index)),
    }
}

/// Synchronizes Windows Start Menu shortcuts into the desktop user's `~/.local/share/applications`
/// and `~/.local/share/icons/favorwin`, and cleans up Wine-generated `~/Desktop/*.desktop` entries.
pub fn sync_start_menu(sysroot: &WinSysroot) -> SyncReport {
    let data_dir = favor_config::user_data_dir();
    let apps_dir = data_dir.join("applications");
    let icons_dir = data_dir.join("icons").join("favorwin");

    let mut desktop_dirs = Vec::new();
    let home_desktop = favor_config::user_home().join("Desktop");
    desktop_dirs.push(home_desktop);
    let settings = favor_config::Settings::load(sysroot.root_dir());
    let user = settings.session.user_name.trim();
    if !user.is_empty() {
        let win_desktop = sysroot.drive_c().join(format!("Users/{user}/Desktop"));
        if !desktop_dirs.contains(&win_desktop) {
            desktop_dirs.push(win_desktop);
        }
    }
    let default_win_desktop = sysroot.drive_c().join("Users/User/Desktop");
    if !desktop_dirs.contains(&default_win_desktop) {
        desktop_dirs.push(default_win_desktop);
    }

    let mut jump_lists = JumpLists::read(sysroot, &recent_dir(), &data_dir.join("favoros/jumplists"));
    let report = sync_start_menu_to(sysroot, &apps_dir, &icons_dir, &desktop_dirs, Some(&mut jump_lists));
    jump_lists.finish();
    remove_wine_menu_entries(&data_dir, &favor_config::user_home().join(".config"));
    restore_xbox_icon(sysroot, &apps_dir, &icons_dir);
    let _ = crate::autorun_sync::sync_autorun(sysroot);
    report
}

/// `Recent` of the desktop user's profile, where programs keep their jump lists.
pub fn recent_dir() -> PathBuf {
    favor_config::user_home().join("AppData/Roaming/Microsoft/Windows/Recent")
}

/// Testable core synchronization routine operating on explicit directories.
pub fn sync_start_menu_to(
    sysroot: &WinSysroot,
    apps_dir: &Path,
    icons_dir: &Path,
    desktop_dirs: &[PathBuf],
    mut jump_lists: Option<&mut JumpLists>,
) -> SyncReport {
    let mut report = SyncReport::default();
    let _ = favor_config::create_user_dir(apps_dir);
    let _ = favor_config::create_user_dir(icons_dir);
    chown_if_root(apps_dir);
    chown_if_root(icons_dir);

    let entries = sysroot.scan_start_menu_programs();
    let exe_mimes = crate::autorun_sync::extract_exe_mime_types(&sysroot.wine_prefix());
    let mut keep_desktops: HashSet<String> = HashSet::new();
    let mut entries_changed = false;
    let mut keep_icons: HashSet<String> = HashSet::new();
    let mut used_slugs: HashSet<String> = HashSet::new();
    let mut seen_name_target: HashSet<(String, Option<PathBuf>)> = HashSet::new();
    // Lookup tables for reconciling Wine's ~/Desktop/*.desktop files.
    let mut exported_names: HashSet<String> = HashSet::new();
    let mut exported_targets: HashSet<String> = HashSet::new();

    for entry in &entries {
        let lnk_info = if entry.is_shortcut {
            fs::read(&entry.path).ok().and_then(|b| parse_lnk(&b))
        } else {
            None
        };

        let target_exe: Option<PathBuf> = if let Some(ref lnk) = lnk_info {
            sysroot.resolve_lnk_target(&entry.path, lnk)
        } else if !entry.is_shortcut {
            Some(entry.path.clone())
        } else {
            None
        };

        if is_utility_shortcut(&entry.name, target_exe.as_deref()) {
            continue;
        }
        // Skip broken .lnk shortcuts whose target does not exist anywhere on C:\ (when a hint was present).
        if entry.is_shortcut && entry.target_hint.is_some() && target_exe.is_none() {
            // Still check whether the target hint itself looks like a utility (.url / uninstall).
            if let Some(ref hint) = entry.target_hint {
                if is_utility_shortcut(&entry.name, Some(Path::new(hint))) {
                    continue;
                }
            }
        }

        let norm_target = target_exe
            .as_ref()
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()));
        let dedup_key = (entry.name.to_ascii_lowercase(), norm_target.clone());
        if !seen_name_target.insert(dedup_key) {
            continue;
        }

        let base_slug = slugify(&entry.name);
        let mut slug = base_slug.clone();
        let mut suffix = 2usize;
        while !used_slugs.insert(slug.clone()) {
            slug = format!("{base_slug}-{suffix}");
            suffix += 1;
        }

        // Extract icon PNG from `.lnk` IconLocation or target `.exe`.
        let icon_file_name = format!("{slug}.png");
        let icon_out = icons_dir.join(&icon_file_name);
        let icon_png = extract_entry_icon(sysroot, &entry.path, lnk_info.as_ref(), target_exe.as_deref());
        let icon_field = if let Some(png_bytes) = icon_png {
            if write_if_changed(&icon_out, &png_bytes) {
                chown_if_root(&icon_out);
            }
            keep_icons.insert(icon_file_name);
            icon_out.to_string_lossy().into_owned()
        } else if icon_out.is_file() {
            keep_icons.insert(icon_file_name);
            icon_out.to_string_lossy().into_owned()
        } else {
            "application-x-ms-dos-executable".to_string()
        };

        let wm_class = target_exe
            .as_deref()
            .or_else(|| {
                entry
                    .target_hint
                    .as_deref()
                    .and_then(|h| h.rsplit(['\\', '/']).next())
                    .map(Path::new)
            })
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .filter(|n| n.to_ascii_lowercase().ends_with(".exe"))
            .map(|n| n.to_ascii_lowercase())
            .unwrap_or_default();

        let exec_target = entry.path.to_string_lossy();
        let mimes = exe_mimes.get(&wm_class);
        let has_mimes = mimes.is_some_and(|m| !m.is_empty());
        let has_url_scheme = mimes.is_some_and(|m| m.iter().any(|x| x.starts_with("x-scheme-handler/")));
        let exec_line = if has_url_scheme {
            format!("favor-win {} %u", escape_desktop_exec_arg(&exec_target))
        } else if has_mimes {
            format!("favor-win {} %f", escape_desktop_exec_arg(&exec_target))
        } else {
            format!("favor-win {}", escape_desktop_exec_arg(&exec_target))
        };
        let mut desktop_body = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name={}\n\
             Exec={}\n\
             Icon={}\n\
             Categories=Windows;\n",
            sanitize_desktop_value(&entry.name),
            exec_line,
            sanitize_desktop_value(&icon_field),
        );
        if let Some(mset) = mimes.filter(|m| !m.is_empty()) {
            let joined: Vec<&str> = mset.iter().map(String::as_str).collect();
            desktop_body.push_str(&format!("MimeType={};\n", joined.join(";")));
        }
        if !wm_class.is_empty() {
            desktop_body.push_str(&format!("StartupWMClass={wm_class}\n"));
        }
        desktop_body.push_str(&format!(
            "X-FavorOS-Source={}\n",
            sanitize_desktop_value(&exec_target)
        ));
        if let Some(lists) = jump_lists.as_deref_mut() {
            let app_id = lnk_info.as_ref().and_then(|l| l.app_id.as_deref());
            desktop_body.push_str(&desktop_actions(&lists.items(sysroot, &slug, app_id, target_exe.as_deref())));
        }

        let desktop_file_name = format!("{FAVORWIN_PREFIX}{slug}.desktop");
        let desktop_path = apps_dir.join(&desktop_file_name);
        if write_if_changed(&desktop_path, desktop_body.as_bytes()) {
            entries_changed = true;
            chown_if_root(&desktop_path);
        }
        keep_desktops.insert(desktop_file_name);
        exported_names.insert(entry.name.to_ascii_lowercase());
        if !wm_class.is_empty() {
            exported_targets.insert(wm_class);
        }
        report.exported += 1;
    }

    // Export hidden NoDisplay `.desktop` entries for Windows `URL Protocol` handlers whose
    // `.exe` has no Start Menu shortcut (e.g. RobloxPlayerLauncher, OAuth login helpers).
    for proto in crate::autorun_sync::extract_url_protocols(&sysroot.wine_prefix()) {
        if exported_targets.contains(&proto.exe_basename) {
            continue;
        }
        let mut exec_parts = vec![
            "favor-win".to_string(),
            escape_desktop_exec_arg(&proto.exe_win_path),
        ];
        for arg in &proto.extra_args {
            exec_parts.push(escape_desktop_exec_arg(arg));
        }
        exec_parts.push("%u".to_string());
        let body = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name={} Handler\n\
             NoDisplay=true\n\
             Exec={}\n\
             MimeType=x-scheme-handler/{};\n",
            sanitize_desktop_value(&proto.scheme),
            exec_parts.join(" "),
            sanitize_desktop_value(&proto.scheme),
        );
        let file_name = format!("{FAVORWIN_PREFIX}scheme-{}.desktop", slugify(&proto.scheme));
        let path = apps_dir.join(&file_name);
        if write_if_changed(&path, body.as_bytes()) {
            entries_changed = true;
            chown_if_root(&path);
        }
        keep_desktops.insert(file_name);
    }

    // Remove stale `favorwin-*.desktop` files whose Start Menu shortcut or URL handler disappeared.
    if let Ok(rd) = fs::read_dir(apps_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(FAVORWIN_PREFIX)
                && name.ends_with(".desktop")
                && !keep_desktops.contains(&name)
            {
                if fs::remove_file(e.path()).is_ok() {
                    entries_changed = true;
                    report.removed_stale += 1;
                }
            }
        }
    }

    // Refresh mimeinfo.cache so browsers (Firefox) and xdg-open pick up newly synced URI handlers.
    // Only when there is something new: every write there has the whole menu read again.
    if (entries_changed || cache_is_behind(apps_dir)) && std::path::Path::new("/usr/bin/update-desktop-database").exists() {
        let _ = std::process::Command::new("/usr/bin/update-desktop-database")
            .arg(apps_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    // Remove orphaned icon PNGs in `~/.local/share/icons/favorwin`.
    if let Ok(rd) = fs::read_dir(icons_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            // `favor-win-*.png` belong to programs the Store installed (Xbox).
            if name.ends_with(".png") && !name.starts_with("favor-win-") && !keep_icons.contains(&name) {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    // Reconcile Wine-generated `~/Desktop/*.desktop` shortcuts.
    reconcile_wine_desktop_shortcuts(
        sysroot,
        desktop_dirs,
        icons_dir,
        &exported_names,
        &exported_targets,
        &mut report,
    );

    report
}

/// Wine's menu builder (now off in the prefix) wrote its own entry for every Start Menu
/// shortcut and a "Wine" handler for some file types: each program was listed twice (Settings,
/// launcher) and .crt/.reg/.chm files could open in Wine. The FavorOS entries cover them.
fn remove_wine_menu_entries(data_dir: &Path, config_dir: &Path) {
    let apps = data_dir.join("applications");
    let _ = fs::remove_dir_all(apps.join("wine"));
    let starts = |dir: &Path, prefix: &str, ext: &str| -> Vec<PathBuf> {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(prefix) && n.ends_with(ext))
            })
            .collect()
    };
    let mut gone = starts(&apps, "wine-extension-", ".desktop");
    gone.extend(starts(&data_dir.join("desktop-directories"), "wine-", ".directory"));
    gone.extend(starts(&config_dir.join("menus/applications-merged"), "wine-", ".menu"));
    let mime_packages = data_dir.join("mime/packages");
    let wine_mime = starts(&mime_packages, "x-wine-", ".xml");
    gone.extend(wine_mime.iter().cloned());
    for p in &gone {
        let _ = fs::remove_file(p);
    }
    if !wine_mime.is_empty() && Path::new("/usr/bin/update-mime-database").exists() {
        let _ = std::process::Command::new("/usr/bin/update-mime-database")
            .arg(data_dir.join("mime"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Earlier versions deleted the icon of the Xbox app: takes it from the app again.
fn restore_xbox_icon(sysroot: &WinSysroot, apps_dir: &Path, icons_dir: &Path) {
    let icon = icons_dir.join("favor-win-xbox.png");
    if icon.is_file() || !apps_dir.join("favor-win-xbox.desktop").is_file() {
        return;
    }
    let Ok(rd) = fs::read_dir(sysroot.drive_c().join("Program Files/WindowsApps")) else { return };
    let found = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("Microsoft.GamingApp_"))
        .map(|e| e.path().join("Assets/Xbox_AppList.targetsize-256.png"))
        .find(|p| p.is_file());
    if let Some(png) = found.and_then(|p| fs::read(p).ok()) {
        if write_if_changed(&icon, &png) {
            chown_if_root(&icon);
        }
    }
}

fn extract_entry_icon(
    sysroot: &WinSysroot,
    entry_path: &Path,
    lnk_info: Option<&favor_sysroot::LnkInfo>,
    target_exe: Option<&Path>,
) -> Option<Vec<u8>> {
    if let Some(lnk) = lnk_info {
        if let Some((icon_src, idx)) = sysroot.resolve_lnk_icon(entry_path, lnk) {
            if let Some(png) = extract_icon_png_from_file(&icon_src, idx) {
                return Some(png);
            }
        }
    }
    if let Some(exe) = target_exe {
        if let Some(png) = extract_icon_png_from_file(exe, 0) {
            return Some(png);
        }
    }
    None
}

fn reconcile_wine_desktop_shortcuts(
    sysroot: &WinSysroot,
    desktop_dirs: &[PathBuf],
    icons_dir: &Path,
    exported_names: &HashSet<String>,
    exported_targets: &HashSet<String>,
    report: &mut SyncReport,
) {
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    for dir in desktop_dirs {
        let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if !seen_dirs.insert(canon) {
            continue;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let fields = parse_simple_desktop(&text);
            let exec = fields.get("Exec").map(String::as_str).unwrap_or("");
            if !is_wine_generated_exec(exec) {
                continue;
            }
            let name = fields
                .get("Name")
                .cloned()
                .unwrap_or_else(|| {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("App")
                        .to_string()
                });
            let name_lc = name.to_ascii_lowercase();
            let linked_lnk = extract_lnk_path_from_wine_exec(exec);
            let resolved_target = linked_lnk
                .as_deref()
                .and_then(|lnk_p| {
                    fs::read(lnk_p)
                        .ok()
                        .and_then(|b| parse_lnk(&b))
                        .and_then(|info| sysroot.resolve_lnk_target(lnk_p, &info))
                });
            let target_wm = resolved_target
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase())
                .unwrap_or_default();

            // If this shortcut is already in the Start Menu export, remove the Wine Desktop clutter.
            if exported_names.contains(&name_lc)
                || (!target_wm.is_empty() && exported_targets.contains(&target_wm))
            {
                if fs::remove_file(&path).is_ok() {
                    report.desktop_cleaned += 1;
                }
                continue;
            }

            // Otherwise rewrite the Wine desktop entry to launch via `favor-win` with a real PNG icon.
            let Some(lnk_path) = linked_lnk.filter(|p| p.is_file()) else {
                continue;
            };
            let lnk_info = fs::read(&lnk_path).ok().and_then(|b| parse_lnk(&b));
            let slug = format!("desktop-{}", slugify(&name));
            let icon_out = icons_dir.join(format!("{slug}.png"));
            let icon_field = if let Some(png) = extract_entry_icon(
                sysroot,
                &lnk_path,
                lnk_info.as_ref(),
                resolved_target.as_deref(),
            ) {
                if write_if_changed(&icon_out, &png) {
                    chown_if_root(&icon_out);
                }
                icon_out.to_string_lossy().into_owned()
            } else {
                "application-x-ms-dos-executable".to_string()
            };

            let mut rewritten = format!(
                "[Desktop Entry]\n\
                 Type=Application\n\
                 Name={}\n\
                 Exec=favor-win {}\n\
                 Icon={}\n\
                 X-FavorOS-Trusted=true\n",
                sanitize_desktop_value(&name),
                escape_desktop_exec_arg(&lnk_path.to_string_lossy()),
                sanitize_desktop_value(&icon_field),
            );
            if !target_wm.is_empty() {
                rewritten.push_str(&format!("StartupWMClass={target_wm}\n"));
            }
            if write_if_changed(&path, rewritten.as_bytes()) {
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
                chown_if_root(&path);
                report.desktop_rewritten += 1;
            }
        }
    }
}

fn is_wine_generated_exec(exec: &str) -> bool {
    let lower = exec.to_ascii_lowercase();
    lower.contains("wineprefix=") && (lower.contains(" wine ") || lower.contains("/wine "))
}

fn extract_lnk_path_from_wine_exec(exec: &str) -> Option<PathBuf> {
    // Wine desktop entries typically end with:
    //   env "WINEPREFIX=..." wine C:\\windows\\command\\start.exe /Unix /path/to/App.lnk
    // or with backslash-escaped spaces like `/path/to/FL\ Studio\ 2026.lnk`.
    let idx = exec.to_ascii_lowercase().find(".lnk")?;
    let end = idx + 4;
    let prefix = &exec[..end];
    // Find the start of the path token (looking backwards for an unescaped space before `/`).
    let bytes = prefix.as_bytes();
    let mut start = 0usize;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        if bytes[i] == b'"' {
            start = i + 1;
            break;
        }
        if bytes[i] == b' ' && (i == 0 || bytes[i - 1] != b'\\') {
            start = i + 1;
            break;
        }
    }
    let raw = prefix[start..].trim().trim_matches('"');
    let unescaped = raw.replace("\\ ", " ").replace("\\\\", "\\");
    if unescaped.starts_with('/') {
        Some(PathBuf::from(unescaped))
    } else {
        None
    }
}

fn parse_simple_desktop(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut in_entry = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_entry = l == "[Desktop Entry]";
            continue;
        }
        if !in_entry || l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

fn sanitize_desktop_value(v: &str) -> String {
    v.replace(['\r', '\n'], " ").trim().to_string()
}

/// Whether `mimeinfo.cache` is missing or older than an entry next to it.
fn cache_is_behind(apps_dir: &Path) -> bool {
    let when = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(cache) = when(&apps_dir.join("mimeinfo.cache")) else { return true };
    let Ok(rd) = fs::read_dir(apps_dir) else { return false };
    rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "desktop")).any(|p| when(&p).is_some_and(|t| t > cache))
}

pub(crate) fn write_if_changed(path: &Path, content: &[u8]) -> bool {
    if let Ok(existing) = fs::read(path) {
        if existing == content {
            return false;
        }
    }
    fs::write(path, content).is_ok()
}

pub(crate) fn chown_if_root(path: &Path) {
    // SAFETY: getuid() has no preconditions.
    if unsafe { libc::getuid() } != 0 {
        return;
    }
    if let Some((_, uid, gid, _)) = favor_config::session_account() {
        let _ = std::os::unix::fs::chown(path, Some(uid), Some(gid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_pe::builder::PeBuilder;

    #[test]
    fn the_list_of_file_types_is_made_anew_only_after_a_change() {
        let dir = std::env::temp_dir().join(format!("favor-mime-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, ago: u64| {
            let f = fs::File::create(dir.join(name)).unwrap();
            f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(ago)).unwrap();
        };
        put("a.desktop", 50);
        assert!(cache_is_behind(&dir));
        put("mimeinfo.cache", 20);
        assert!(!cache_is_behind(&dir));
        put("b.desktop", 5);
        assert!(cache_is_behind(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    fn build_lnk(target_win_path: &str) -> Vec<u8> {
        let mut lnk = vec![0u8; 76];
        lnk[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        let flags: u32 = (1 << 1) | (1 << 7); // HasLinkInfo | IsUnicode
        lnk[20..24].copy_from_slice(&flags.to_le_bytes());
        let target_w: Vec<u16> = target_win_path
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let li_hdr_size: u32 = 0x24;
        let li_size: u32 = li_hdr_size + (target_w.len() * 2) as u32;
        lnk.extend_from_slice(&li_size.to_le_bytes());
        lnk.extend_from_slice(&li_hdr_size.to_le_bytes());
        lnk.extend_from_slice(&1u32.to_le_bytes());
        lnk.extend_from_slice(&0u32.to_le_bytes());
        lnk.extend_from_slice(&0u32.to_le_bytes());
        lnk.extend_from_slice(&0u32.to_le_bytes());
        lnk.extend_from_slice(&0u32.to_le_bytes());
        lnk.extend_from_slice(&li_hdr_size.to_le_bytes());
        lnk.extend_from_slice(&0u32.to_le_bytes());
        for u in &target_w {
            lnk.extend_from_slice(&u.to_le_bytes());
        }
        lnk
    }

    #[test]
    fn wine_menu_entries_are_removed_and_favoros_entries_kept() {
        let tmp = std::env::temp_dir().join(format!("favor-wine-menu-{}", std::process::id()));
        let data = tmp.join("share");
        let config = tmp.join("config");
        let apps = data.join("applications");
        fs::create_dir_all(apps.join("wine/Programs")).unwrap();
        fs::create_dir_all(data.join("desktop-directories")).unwrap();
        fs::create_dir_all(config.join("menus/applications-merged")).unwrap();
        fs::write(apps.join("wine/Programs/App.desktop"), "x").unwrap();
        fs::write(apps.join("wine-extension-crt.desktop"), "x").unwrap();
        fs::write(apps.join("favorwin-app.desktop"), "x").unwrap();
        fs::write(apps.join("steam.desktop"), "x").unwrap();
        fs::write(data.join("desktop-directories/wine-Programs.directory"), "x").unwrap();
        fs::write(config.join("menus/applications-merged/wine-Programs-App.menu"), "x").unwrap();
        remove_wine_menu_entries(&data, &config);
        assert!(!apps.join("wine").exists());
        assert!(!apps.join("wine-extension-crt.desktop").exists());
        assert!(!data.join("desktop-directories/wine-Programs.directory").exists());
        assert!(!config.join("menus/applications-merged/wine-Programs-App.menu").exists());
        assert!(apps.join("favorwin-app.desktop").exists());
        assert!(apps.join("steam.desktop").exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn utility_filter_blocks_uninstall_help_readme_and_urls() {
        assert!(is_utility_shortcut("Uninstall FL Studio 2026", None));
        assert!(is_utility_shortcut("Удалить программу", None));
        assert!(is_utility_shortcut("FL Studio Help", None));
        assert!(is_utility_shortcut("Readme", None));
        assert!(is_utility_shortcut("What's new in 2026", None));
        assert!(is_utility_shortcut("Image-Line Website", None));
        assert!(is_utility_shortcut("Reset settings", None));
        assert!(is_utility_shortcut("Diagnostic Tool", None));
        assert!(is_utility_shortcut("Visit Online", Some(Path::new("x.url"))));
        assert!(is_utility_shortcut("App", Some(Path::new("unins000.exe"))));

        assert!(!is_utility_shortcut("FL Studio 2026", Some(Path::new("FL64.exe"))));
        assert!(!is_utility_shortcut("WinBox", Some(Path::new("winbox.exe"))));
    }

    #[test]
    fn exports_fl_studio_2026_cleans_stale_and_reconciles_wine_desktop() {
        let tmp = std::env::temp_dir().join(format!("favor-menu-sync-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.join("favoros");
        let apps_dir = tmp.join("applications");
        let icons_dir = tmp.join("icons/favorwin");
        let desktop_dir = tmp.join("Desktop");
        fs::create_dir_all(&desktop_dir).unwrap();

        let sys = WinSysroot::new(&root, "User");
        sys.initialize().unwrap();

        // Build FL64.exe with a real embedded PNG icon.
        let fl_png = favor_pe::encode_rgba_png(32, 32, &vec![0xCCu8; 32 * 32 * 4]).unwrap();
        let fl_exe_bytes = PeBuilder::new_x64_gui()
            .with_icon(1, 32, 32, fl_png.clone())
            .build();
        let fl_exe = sys
            .drive_c()
            .join("Program Files/Image-Line/FL Studio 2026/FL64.exe");
        fs::create_dir_all(fl_exe.parent().unwrap()).unwrap();
        fs::write(&fl_exe, &fl_exe_bytes).unwrap();

        // Start Menu: FL Studio 2026.lnk + Uninstall FL Studio.lnk + Readme.lnk
        let sm_dir = sys
            .drive_c()
            .join("ProgramData/Microsoft/Windows/Start Menu/Programs/Image-Line");
        fs::create_dir_all(&sm_dir).unwrap();
        let fl_lnk = sm_dir.join("FL Studio 2026.lnk");
        fs::write(&fl_lnk, build_lnk(r"C:\Program Files\Image-Line\FL Studio 2026\FL64.exe")).unwrap();
        fs::write(sm_dir.join("Uninstall FL Studio.lnk"), build_lnk(r"C:\Program Files\Image-Line\FL Studio 2026\uninstall.exe")).unwrap();
        fs::write(sm_dir.join("What's new.lnk"), build_lnk(r"C:\Program Files\Image-Line\FL Studio 2026\whatsnew.rtf")).unwrap();

        // Pre-existing stale favorwin entry + orphaned icon.
        fs::create_dir_all(&apps_dir).unwrap();
        fs::create_dir_all(&icons_dir).unwrap();
        fs::write(apps_dir.join("favorwin-old-app.desktop"), "[Desktop Entry]\nName=Old\n").unwrap();
        fs::write(icons_dir.join("old-app.png"), b"stale").unwrap();

        // Wine-generated ~/Desktop/FL Studio 2026.desktop (duplicates menu -> should be removed).
        let wine_dup = desktop_dir.join("FL Studio 2026.desktop");
        fs::write(
            &wine_dup,
            format!(
                "[Desktop Entry]\nName=FL Studio 2026\nExec=env \"WINEPREFIX=/var/lib/favoros/prefix\" wine C:\\\\windows\\\\command\\\\start.exe /Unix {}\nType=Application\n",
                fl_lnk.display().to_string().replace(' ', "\\ ")
            ),
        )
        .unwrap();

        // Wine-generated desktop shortcut for a standalone app NOT in Start Menu -> should be rewritten.
        let extra_lnk = tmp.join("Standalone.lnk");
        fs::write(&extra_lnk, build_lnk(r"C:\Program Files\Image-Line\FL Studio 2026\FL64.exe")).unwrap();
        let wine_extra = desktop_dir.join("Standalone.desktop");
        // Use a distinct exe so it isn't deduplicated by wm_class against FL64.exe.
        let winbox_exe = sys.drive_c().join("Program Files/WinBox/winbox.exe");
        fs::create_dir_all(winbox_exe.parent().unwrap()).unwrap();
        fs::write(&winbox_exe, &fl_exe_bytes).unwrap();
        fs::write(&extra_lnk, build_lnk(r"C:\Program Files\WinBox\winbox.exe")).unwrap();
        fs::write(
            &wine_extra,
            format!(
                "[Desktop Entry]\nName=WinBox\nExec=env \"WINEPREFIX=/var/lib/favoros/prefix\" wine start /Unix {}\nType=Application\n",
                extra_lnk.display()
            ),
        )
        .unwrap();

        let rep = sync_start_menu_to(&sys, &apps_dir, &icons_dir, &[desktop_dir.clone()], None);
        assert_eq!(rep.exported, 1);
        assert_eq!(rep.removed_stale, 1);
        assert_eq!(rep.desktop_cleaned, 1);
        assert_eq!(rep.desktop_rewritten, 1);

        let exported = apps_dir.join("favorwin-fl-studio-2026.desktop");
        let content = fs::read_to_string(&exported).expect("exported desktop file");
        assert!(content.contains("Name=FL Studio 2026"));
        assert!(content.contains(&format!("Exec=favor-win \"{}\"", fl_lnk.display())));
        assert!(content.contains("StartupWMClass=fl64.exe"));
        let icon_path = icons_dir.join("fl-studio-2026.png");
        assert!(content.contains(&format!("Icon={}", icon_path.display())));
        assert_eq!(fs::read(&icon_path).unwrap(), fl_png);

        assert!(!apps_dir.join("favorwin-old-app.desktop").exists());
        assert!(!icons_dir.join("old-app.png").exists());
        assert!(!wine_dup.exists(), "duplicate Wine desktop entry should be removed");

        let rewritten = fs::read_to_string(&wine_extra).unwrap();
        assert!(rewritten.contains(&format!("Exec=favor-win \"{}\"", extra_lnk.display())));
        assert!(rewritten.contains("StartupWMClass=winbox.exe"));
        assert!(rewritten.contains("desktop-winbox.png"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
