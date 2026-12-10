//! Publishes a box's desktop entries in the FavorOS menu (`~/.local/share/applications`),
//! rewritten to start inside the box, with icons resolved to files in the box.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const PREFIX: &str = "favorbox-";

/// Desktop entries of the box that should be visible.
fn box_entries(root: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(root.join("usr/share/applications"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "desktop"))
        .collect();
    v.sort();
    v
}

fn hidden(text: &str) -> bool {
    let main = main_group(text);
    main.lines().any(|l| {
        let l = l.trim();
        // Console programs (Terminal=true) stay out of the menu: run them from the terminal.
        l == "NoDisplay=true" || l == "Hidden=true" || l == "Terminal=true"
    }) || !main.lines().any(|l| l.trim() == "Type=Application")
}

/// The `[Desktop Entry]` group only.
fn main_group(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            inside = t == "[Desktop Entry]";
            continue;
        }
        if inside {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// Finds an icon file for `name` inside the box (absolute host path).
pub fn resolve_icon(root: &Path, name: &str) -> Option<PathBuf> {
    if name.starts_with('/') {
        let p = root.join(name.trim_start_matches('/'));
        return p.is_file().then_some(p);
    }
    let sizes = ["scalable", "512x512", "256x256", "192x192", "128x128", "96x96", "64x64", "48x48", "32x32"];
    for theme in ["hicolor", "Adwaita", "breeze"] {
        for s in sizes {
            for ext in ["svg", "png"] {
                let p = root.join(format!("usr/share/icons/{theme}/{s}/apps/{name}.{ext}"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    for ext in ["png", "svg", "xpm"] {
        let p = root.join(format!("usr/share/pixmaps/{name}.{ext}"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Rewrites one desktop entry for the host.
/// `stem`: the original file name without `.desktop` — the Wayland app_id of most programs,
/// written as StartupWMClass so the dock shows the right icon for their windows.
pub fn rewrite_as(text: &str, box_name: &str, root: &Path, stem: &str) -> String {
    let has_wm_class = main_group(text).lines().any(|l| l.trim_start().starts_with("StartupWMClass="));
    let mut out = String::new();
    for l in text.lines() {
        let t = l.trim_start();
        if t.starts_with('[') {
            out.push_str(l);
            out.push('\n');
            if t.trim() == "[Desktop Entry]" {
                out.push_str(&format!("X-FavorBox={box_name}\n"));
                if !has_wm_class && !stem.is_empty() {
                    out.push_str(&format!("StartupWMClass={stem}\n"));
                }
            }
            continue;
        }
        if let Some(cmd) = t.strip_prefix("Exec=") {
            out.push_str(&format!("Exec=favor-box run {box_name} --as-user -- {cmd}\n"));
            continue;
        }
        if t.starts_with("TryExec=") || t.starts_with("DBusActivatable=") {
            continue;
        }
        if let Some(icon) = t.strip_prefix("Icon=") {
            match resolve_icon(root, icon.trim()) {
                Some(p) => out.push_str(&format!("Icon={}\n", p.display())),
                None => out.push_str(&format!("{l}\n")),
            }
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

pub fn apps_dir() -> PathBuf {
    // As root (installs from Files, the Store, the package window) the entries belong to the
    // person's menu, not to whatever HOME the installer process had (it was /root at times: the
    // program installed but never showed up, and the next install «found» old ones as new).
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        if let Some((_, _, _, home)) = favor_config::session_account() {
            return PathBuf::from(home).join(".local/share/applications");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    PathBuf::from(home).join(".local/share/applications")
}

/// A program that just appeared in the menu.
#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    pub name: String,
    pub icon: String,
    pub desktop: PathBuf,
}

/// Brings the exported entries of one box up to date. Returns the new apps.
pub fn sync(box_name: &str, root: &Path, dest: &Path, allowed: Option<&std::collections::HashSet<String>>) -> Vec<Added> {
    let _ = fs::create_dir_all(dest);
    let mine = format!("{PREFIX}{box_name}-");
    let mut keep = vec![];
    let mut added = vec![];
    let mut aliases = vec![];
    for src in box_entries(root) {
        let Ok(text) = fs::read_to_string(&src) else { continue };
        let original = src.file_name().unwrap_or_default().to_string_lossy().to_string();
        if allowed.is_some_and(|a| !a.contains(&original)) {
            continue;
        }
        // Under its own name too (hidden): URL handlers the program registers
        // (`x-scheme-handler/claude=com.anthropic.Claude.desktop`, the return from «Sign in with
        // Google») must find it; the menu shows only the prefixed entry.
        if handles_schemes(&text) {
            let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let alias = alias_entry(&rewrite_as(&text, box_name, root, &stem), box_name);
            let at = dest.join(&original);
            let ours = fs::read_to_string(&at).map(|t| t.contains(&alias_marker(box_name))).unwrap_or(true);
            if ours {
                if fs::read_to_string(&at).ok().as_deref() != Some(alias.as_str()) {
                    let _ = fs::write(&at, &alias);
                }
                aliases.push(original.clone());
            }
        }
        if hidden(&text) {
            continue;
        }
        let file = format!("{mine}{original}");
        let dst = dest.join(&file);
        let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let new = rewrite_as(&text, box_name, root, &stem);
        if fs::read_to_string(&dst).ok().as_deref() != Some(new.as_str()) {
            if !dst.exists() {
                let key = |k: &str| main_group(&new).lines().find_map(|l| l.trim().strip_prefix(k).map(String::from));
                added.push(Added {
                    name: key("Name=").unwrap_or_else(|| file.clone()),
                    icon: key("Icon=").unwrap_or_default(),
                    desktop: dst.clone(),
                });
            }
            let _ = fs::write(&dst, new);
        }
        keep.push(file);
    }
    // Entries whose program was removed from the box.
    for e in fs::read_dir(dest).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with(&mine) && !keep.contains(&n) {
            let _ = fs::remove_file(e.path());
        } else if !aliases.contains(&n)
            && n.ends_with(".desktop")
            && fs::read_to_string(e.path()).is_ok_and(|t| t.contains(&alias_marker(box_name)))
        {
            let _ = fs::remove_file(e.path());
        }
    }
    added
}

fn alias_marker(box_name: &str) -> String {
    format!("X-FavorBox-Alias={box_name}\n")
}

/// The entry declares URL schemes (`x-scheme-handler/…`).
fn handles_schemes(text: &str) -> bool {
    main_group(text).lines().any(|l| l.trim().starts_with("MimeType=") && l.contains("x-scheme-handler/"))
}

/// A hidden copy of an exported entry under the program's own file name.
fn alias_entry(entry: &str, box_name: &str) -> String {
    let mut out = String::new();
    let mut in_main = false;
    for line in entry.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_main = t == "[Desktop Entry]";
            out.push_str(line);
            out.push('\n');
            if in_main {
                out.push_str("NoDisplay=true\n");
                out.push_str(&alias_marker(box_name));
            }
            continue;
        }
        if in_main && (t.starts_with("NoDisplay=") || t.starts_with("X-FavorBox-Alias=")) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Removes every exported entry of a box (and its hidden aliases).
pub fn remove_all(box_name: &str, dest: &Path) {
    let mine = format!("{PREFIX}{box_name}-");
    for e in fs::read_dir(dest).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(&mine)
            || fs::read_to_string(e.path()).is_ok_and(|t| t.contains(&alias_marker(box_name)))
        {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_handlers_get_hidden_alias() {
        let e = "[Desktop Entry]\nName=Claude\nExec=claude %u\nMimeType=x-scheme-handler/claude;\n";
        assert!(handles_schemes(e));
        let a = alias_entry(e, "ubuntu");
        assert!(a.contains("NoDisplay=true\nX-FavorBox-Alias=ubuntu\n"));
        assert!(a.contains("MimeType=x-scheme-handler/claude;"));
        assert!(!handles_schemes("[Desktop Entry]\nMimeType=text/plain;\n"));
    }

    #[test]
    fn dependency_entries_stay_out_of_the_menu() {
        let root = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let apps = root.path().join("usr/share/applications");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("steam.desktop"), "[Desktop Entry]\nType=Application\nName=Steam\nExec=steam\n").unwrap();
        fs::write(apps.join("xterm.desktop"), "[Desktop Entry]\nType=Application\nName=XTerm\nExec=xterm\n").unwrap();
        // Exported earlier, before filtering.
        assert_eq!(sync("ubuntu", root.path(), dest.path(), None).len(), 2);
        let allowed: std::collections::HashSet<String> = ["steam.desktop".to_string()].into();
        sync("ubuntu", root.path(), dest.path(), Some(&allowed));
        assert!(dest.path().join("favorbox-ubuntu-steam.desktop").exists());
        assert!(!dest.path().join("favorbox-ubuntu-xterm.desktop").exists());
    }

    #[test]
    fn exports_and_prunes() {
        let root = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let apps = root.path().join("usr/share/applications");
        fs::create_dir_all(&apps).unwrap();
        fs::create_dir_all(root.path().join("usr/share/icons/hicolor/48x48/apps")).unwrap();
        fs::write(root.path().join("usr/share/icons/hicolor/48x48/apps/gimp.png"), b"x").unwrap();
        fs::write(
            apps.join("gimp.desktop"),
            "[Desktop Entry]\nType=Application\nName=GIMP\nComment=Edit images\nExec=gimp-2.10 %U\nTryExec=gimp\nIcon=gimp\n\n[Desktop Action new]\nExec=gimp --new\n",
        )
        .unwrap();
        fs::write(apps.join("hidden.desktop"), "[Desktop Entry]\nType=Application\nName=H\nNoDisplay=true\nExec=h\n").unwrap();
        let added = sync("ubuntu", root.path(), dest.path(), None);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].name, "GIMP");
        assert!(added[0].icon.ends_with("hicolor/48x48/apps/gimp.png"));
        let out = fs::read_to_string(dest.path().join("favorbox-ubuntu-gimp.desktop")).unwrap();
        assert!(out.contains("Exec=favor-box run ubuntu --as-user -- gimp-2.10 %U"));
        assert!(out.contains("Exec=favor-box run ubuntu --as-user -- gimp --new"));
        assert!(out.contains("Comment=Edit images\n"));
        assert!(out.contains("hicolor/48x48/apps/gimp.png"));
        assert!(!out.contains("TryExec"));
        assert!(out.contains("StartupWMClass=gimp\n"));
        assert!(!dest.path().join("favorbox-ubuntu-hidden.desktop").exists());
        fs::remove_file(apps.join("gimp.desktop")).unwrap();
        assert!(sync("ubuntu", root.path(), dest.path(), None).is_empty());
        assert!(!dest.path().join("favorbox-ubuntu-gimp.desktop").exists());
    }
}

/// Folder of host commands that run a box's console programs (`mc`, `htop`, `git` …), on PATH
/// after FavorOS's own folders.
pub fn bin_dir() -> PathBuf {
    favor_config::favor_root().join("boxes/bin")
}

const BIN_DIRS: [&str; 7] = [
    "usr/bin",
    "usr/sbin",
    "usr/games",
    "usr/local/bin",
    "usr/local/sbin",
    "bin",
    "sbin",
];

const USER_BINS_CACHE: &str = ".user-bins";

fn valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c))
}

/// Returns the command name if `path` is a direct entry in one of `BIN_DIRS`.
pub fn bin_command_name(path: &str) -> Option<&str> {
    let rel = path.trim_start_matches('/');
    for dir in BIN_DIRS {
        if let Some(name) = rel.strip_prefix(dir).and_then(|rest| rest.strip_prefix('/')) {
            if !name.contains('/') && valid_command_name(name) {
                return Some(name);
            }
        }
    }
    None
}

/// Checks whether `rel_path` inside box `root` resolves (following symlinks inside `root`)
/// to an executable regular file.
fn is_box_executable(root: &Path, rel_path: &str) -> bool {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;

    let push_rel = |queue: &mut VecDeque<OsString>, p: &Path| {
        let mut segs = Vec::new();
        for c in p.components() {
            match c {
                Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
                Component::ParentDir => segs.push(OsString::from("..")),
                Component::Normal(s) => segs.push(s.to_os_string()),
            }
        }
        for s in segs.into_iter().rev() {
            queue.push_front(s);
        }
    };

    let mut resolved: Vec<OsString> = Vec::new();
    let mut queue: VecDeque<OsString> = VecDeque::new();
    push_rel(&mut queue, Path::new(rel_path));

    let mut hops = 0;
    while let Some(seg) = queue.pop_front() {
        if seg == ".." {
            resolved.pop();
            continue;
        }
        resolved.push(seg);
        let mut cur = root.to_path_buf();
        for s in &resolved {
            cur.push(s);
        }
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            hops += 1;
            if hops > 32 {
                return false;
            }
            let Ok(target) = fs::read_link(&cur) else {
                return false;
            };
            if target.is_absolute() {
                resolved.clear();
            } else {
                resolved.pop();
            }
            push_rel(&mut queue, &target);
        }
    }
    if resolved.is_empty() {
        return false;
    }
    let mut final_path = root.to_path_buf();
    for s in &resolved {
        final_path.push(s);
    }
    fs::symlink_metadata(&final_path)
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Pure selection of host commands to export: takes explicitly installed packages, the box's
/// base packages (`.baseline-pkgs`), each package's file paths, and a predicate reporting
/// whether a command already exists on the host.
pub fn commands_to_export<F>(
    user_pkgs: &BTreeSet<String>,
    baseline_pkgs: &BTreeSet<String>,
    pkg_files: &BTreeMap<String, Vec<String>>,
    host_has: F,
) -> BTreeSet<String>
where
    F: Fn(&str) -> bool,
{
    let mut out = BTreeSet::new();
    for pkg in user_pkgs.difference(baseline_pkgs) {
        if let Some(files) = pkg_files.get(pkg) {
            for path in files {
                if let Some(name) = bin_command_name(path) {
                    if !host_has(name) {
                        out.insert(name.to_string());
                    }
                }
            }
        }
    }
    out
}

fn read_user_bins_cache(path: &Path) -> Option<BTreeMap<String, Vec<String>>> {
    let text = fs::read_to_string(path).ok()?;
    let mut map = BTreeMap::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let (pkg, files) = line.split_once('\t')?;
        if pkg.is_empty() {
            return None;
        }
        let list: Vec<String> = files.split_whitespace().map(str::to_string).collect();
        map.insert(pkg.to_string(), list);
    }
    Some(map)
}

fn write_user_bins_cache(path: &Path, map: &BTreeMap<String, Vec<String>>) {
    let mut out = String::new();
    for (pkg, files) in map {
        out.push_str(pkg);
        out.push('\t');
        out.push_str(&files.join(" "));
        out.push('\n');
    }
    let _ = fs::write(path, out);
}

fn host_has_command(name: &str) -> bool {
    ["/usr/bin", "/usr/sbin", "/bin", "/sbin", "/usr/local/bin", "/opt/favoros/runtime/bin"]
        .iter()
        .any(|d| Path::new(d).join(name).exists())
}

fn apply_bin_exports(box_name: &str, commands: &BTreeSet<String>, dest: &Path) {
    let _ = fs::create_dir_all(dest);
    let marker = format!("# favor-box: {box_name}\n");
    let mut wanted = BTreeSet::new();
    for name in commands {
        let path = dest.join(name);
        let ours = fs::read_to_string(&path).map(|t| t.contains(&marker)).unwrap_or(true);
        if !ours {
            continue; // another box exported it first
        }
        let text = format!("#!/bin/sh\n{marker}exec /usr/bin/favor-box exec {box_name} {name} \"$@\"\n");
        if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            let _ = fs::write(&path, &text);
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
        }
        wanted.insert(name.clone());
    }
    // Commands this box no longer has.
    for e in fs::read_dir(dest).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let is_ours = fs::read_to_string(e.path()).is_ok_and(|t| t.contains(&marker));
        if is_ours && !wanted.contains(&name) {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Executable names in the box's program folders.
pub fn box_commands(root: &Path) -> BTreeSet<String> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = BTreeSet::new();
    for d in BIN_DIRS {
        for e in fs::read_dir(root.join(d)).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let exec = fs::metadata(e.path()).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
            if exec && valid_command_name(&name) {
                out.insert(name);
            }
        }
    }
    out
}

/// Exports commands of packages explicitly installed by the user (not in `.baseline-pkgs`)
/// that FavorOS does not have itself. Package -> executable paths are cached in `.user-bins`
/// and recomputed only when the set of user-installed packages changes.
/// Falls back to `sync_bins` on older boxes without `.baseline-pkgs`.
pub fn sync_user_bins<F>(
    box_name: &str,
    root: &Path,
    box_dir: &Path,
    dest: &Path,
    user_pkgs: &BTreeSet<String>,
    pkg_files: F,
) where
    F: FnMut(&str) -> Vec<String>,
{
    sync_user_bins_with_host(box_name, root, box_dir, dest, user_pkgs, pkg_files, host_has_command);
}

fn sync_user_bins_with_host<F, H>(
    box_name: &str,
    root: &Path,
    box_dir: &Path,
    dest: &Path,
    user_pkgs: &BTreeSet<String>,
    mut pkg_files: F,
    host_has: H,
) where
    F: FnMut(&str) -> Vec<String>,
    H: Fn(&str) -> bool,
{
    let baseline_file = box_dir.join(".baseline-pkgs");
    let Ok(base_text) = fs::read_to_string(&baseline_file) else {
        // Older boxes without `.baseline-pkgs`: keep legacy bin-diff behavior.
        sync_bins(box_name, root, box_dir, dest);
        return;
    };
    let baseline_pkgs: BTreeSet<String> = base_text
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let extra_pkgs: BTreeSet<String> = user_pkgs.difference(&baseline_pkgs).cloned().collect();

    let cache_file = box_dir.join(USER_BINS_CACHE);
    let cache = match read_user_bins_cache(&cache_file) {
        Some(map) if map.keys().eq(extra_pkgs.iter()) => map,
        prev => {
            let mut prev = prev.unwrap_or_default();
            let mut next = BTreeMap::new();
            for pkg in &extra_pkgs {
                let files = match prev.remove(pkg) {
                    Some(existing) => existing,
                    None => {
                        let mut bins: Vec<String> = pkg_files(pkg)
                            .into_iter()
                            .filter(|p| {
                                bin_command_name(p).is_some()
                                    && is_box_executable(root, p.trim_start_matches('/'))
                            })
                            .collect();
                        bins.sort();
                        bins.dedup();
                        bins
                    }
                };
                next.insert(pkg.clone(), files);
            }
            write_user_bins_cache(&cache_file, &next);
            next
        }
    };

    let wanted = commands_to_export(user_pkgs, &baseline_pkgs, &cache, host_has);
    apply_bin_exports(box_name, &wanted, dest);
}

/// Exports the commands installed into box `box_name` after it was set up (those in its
/// `.baseline-bins` are the distro's own base system and stay inside) and that FavorOS does not
/// have itself. Commands of another box keep their export. Removed commands lose theirs.
pub fn sync_bins(box_name: &str, root: &Path, box_dir: &Path, dest: &Path) {
    let baseline_file = box_dir.join(".baseline-bins");
    let now = box_commands(root);
    let baseline: BTreeSet<String> = match fs::read_to_string(&baseline_file) {
        Ok(t) => t.lines().map(str::to_string).collect(),
        // Older boxes: what is there now counts as the base.
        Err(_) => {
            let _ = fs::write(&baseline_file, now.iter().cloned().collect::<Vec<_>>().join("\n"));
            now.clone()
        }
    };
    let wanted: BTreeSet<String> = now
        .difference(&baseline)
        .filter(|name| !host_has_command(name))
        .cloned()
        .collect();
    apply_bin_exports(box_name, &wanted, dest);
}

/// Records the box's base commands right after it is set up (nothing of them is exported).
pub fn write_baseline_bins(root: &Path, box_dir: &Path) {
    let now = box_commands(root);
    let _ = fs::write(box_dir.join(".baseline-bins"), now.into_iter().collect::<Vec<_>>().join("\n"));
}

#[cfg(test)]
mod bin_tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn make_exec(path: &Path) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn commands_to_export_filters_baseline_deps_host_and_paths() {
        let user_pkgs = set(&["base", "bash", "lact", "mc", "nano"]);
        let baseline_pkgs = set(&["base", "bash"]);
        let mut pkg_files = BTreeMap::new();
        pkg_files.insert("bash".into(), vec!["/usr/bin/bash".into()]);
        pkg_files.insert(
            "gtk4".into(), // dependency, not in user_pkgs
            vec!["/usr/bin/gtk4-demo".into(), "/usr/bin/gtk4-widget-factory".into()],
        );
        pkg_files.insert(
            "avahi".into(), // dependency, not in user_pkgs
            vec!["/usr/bin/avahi-browse".into()],
        );
        pkg_files.insert(
            "lact".into(),
            vec![
                "/usr/".into(),
                "/usr/bin/".into(),
                "/usr/bin/lact".into(),
                "/usr/bin/amdgpu_stress".into(),
                "/usr/lib/systemd/system/lactd.service".into(),
                "/usr/share/applications/io.github.ilya_zlobintsev.LACT.desktop".into(),
            ],
        );
        pkg_files.insert(
            "mc".into(),
            vec![
                "/usr/bin/mc".into(),
                "/usr/bin/mcedit".into(),
                "/usr/bin/mcview".into(),
                "/usr/bin/mcdiff".into(),
                "/usr/bin/.hidden".into(),
                "/usr/bin/sub/helper".into(),
                "/usr/binary/fake".into(),
                "/usr/lib/mc/ext.sh".into(),
            ],
        );
        pkg_files.insert(
            "nano".into(),
            vec!["/bin/nano".into(), "/usr/games/sl".into(), "/usr/local/sbin/myctl".into()],
        );

        let got = commands_to_export(&user_pkgs, &baseline_pkgs, &pkg_files, |cmd| cmd == "mcview" || cmd == "nano");
        assert_eq!(got, set(&["amdgpu_stress", "lact", "mc", "mcdiff", "mcedit", "myctl", "sl"]));
    }

    #[test]
    fn sync_user_bins_caches_symlinks_prunes_and_preserves_other_boxes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("rootfs");
        let box_dir = tmp.path().join("box");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&box_dir).unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(box_dir.join(".baseline-pkgs"), "base\n").unwrap();

        // Executables, non-executable, relative & absolute symlinks, broken link, loop.
        make_exec(&root.join("usr/bin/lact"));
        fs::write(root.join("usr/bin/lact-readme"), b"doc").unwrap();
        fs::set_permissions(root.join("usr/bin/lact-readme"), fs::Permissions::from_mode(0o644)).unwrap();
        make_exec(&root.join("usr/bin/mc"));
        symlink("mc", root.join("usr/bin/mcedit")).unwrap();
        make_exec(&root.join("opt/tool/run"));
        symlink("/opt/tool/run", root.join("usr/bin/tool")).unwrap();
        symlink("/nonexistent/bin", root.join("usr/bin/broken")).unwrap();
        symlink("loop_b", root.join("usr/bin/loop_a")).unwrap();
        symlink("loop_a", root.join("usr/bin/loop_b")).unwrap();
        make_exec(&root.join("usr/bin/avahi-browse"));

        // Pre-existing stale wrapper from arch (old dependency export) and wrapper from ubuntu.
        fs::write(dest.join("avahi-browse"), "#!/bin/sh\n# favor-box: arch\nexec /usr/bin/favor-box exec arch avahi-browse \"$@\"\n").unwrap();
        fs::write(dest.join("mc"), "#!/bin/sh\n# favor-box: ubuntu\nexec /usr/bin/favor-box exec ubuntu mc \"$@\"\n").unwrap();

        let files_of = |pkg: &str| -> Vec<String> {
            match pkg {
                "lact" => vec![
                    "/usr/bin/lact".into(),
                    "/usr/bin/lact-readme".into(),
                    "/usr/share/doc/lact/README".into(),
                ],
                "noto-fonts" => vec!["/usr/share/fonts/noto.ttf".into()],
                "mc" => vec!["/usr/bin/mc".into(), "/usr/bin/mcedit".into()],
                "toolpkg" => vec![
                    "/usr/bin/tool".into(),
                    "/usr/bin/broken".into(),
                    "/usr/bin/loop_a".into(),
                ],
                _ => vec![],
            }
        };

        // 1. First sync: queries lact and noto-fonts, prunes stale avahi-browse.
        let mut queried = Vec::new();
        let pkgs1 = set(&["base", "lact", "noto-fonts"]);
        sync_user_bins_with_host("arch", &root, &box_dir, &dest, &pkgs1, |p| {
            queried.push(p.to_string());
            files_of(p)
        }, |_| false);
        assert_eq!(queried, vec!["lact", "noto-fonts"]);
        assert!(dest.join("lact").exists());
        assert!(!dest.join("lact-readme").exists());
        assert!(!dest.join("avahi-browse").exists());
        assert!(box_dir.join(USER_BINS_CACHE).exists());

        // 2. Second sync with identical packages: cache hit, zero queries.
        queried.clear();
        sync_user_bins_with_host("arch", &root, &box_dir, &dest, &pkgs1, |p| {
            queried.push(p.to_string());
            files_of(p)
        }, |_| false);
        assert!(queried.is_empty());
        assert!(dest.join("lact").exists());

        // 3. Add mc and toolpkg: queries only new packages, keeps ubuntu's mc untouched.
        queried.clear();
        let pkgs2 = set(&["base", "lact", "noto-fonts", "mc", "toolpkg"]);
        sync_user_bins_with_host("arch", &root, &box_dir, &dest, &pkgs2, |p| {
            queried.push(p.to_string());
            files_of(p)
        }, |_| false);
        assert_eq!(queried, vec!["mc", "toolpkg"]);
        assert!(dest.join("mcedit").exists());
        assert!(dest.join("tool").exists());
        assert!(!dest.join("broken").exists());
        assert!(!dest.join("loop_a").exists());
        assert!(fs::read_to_string(dest.join("mc")).unwrap().contains("# favor-box: ubuntu\n"));

        // 4. Remove lact and mc: zero queries, removes arch's wrappers, keeps ubuntu's mc and arch's tool.
        queried.clear();
        let pkgs3 = set(&["base", "noto-fonts", "toolpkg"]);
        sync_user_bins_with_host("arch", &root, &box_dir, &dest, &pkgs3, |p| {
            queried.push(p.to_string());
            files_of(p)
        }, |_| false);
        assert!(queried.is_empty());
        assert!(!dest.join("lact").exists());
        assert!(!dest.join("mcedit").exists());
        assert!(dest.join("tool").exists());
        assert!(fs::read_to_string(dest.join("mc")).unwrap().contains("# favor-box: ubuntu\n"));
    }

    #[test]
    fn sync_user_bins_recovers_from_corrupt_cache_and_falls_back_without_baseline() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("rootfs");
        let box_dir = tmp.path().join("box");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&box_dir).unwrap();
        make_exec(&root.join("usr/bin/custom_cli_xyz"));

        // Without `.baseline-pkgs`: falls back to legacy `.baseline-bins` without creating `.baseline-pkgs`.
        fs::write(box_dir.join(".baseline-bins"), "").unwrap();
        let mut calls = 0;
        sync_user_bins_with_host("arch", &root, &box_dir, &dest, &set(&["custom"]), |_| {
            calls += 1;
            vec!["/usr/bin/custom_cli_xyz".into()]
        }, |_| false);
        assert_eq!(calls, 0);
        assert!(!box_dir.join(".baseline-pkgs").exists());
        assert!(dest.join("custom_cli_xyz").exists());

        // With `.baseline-pkgs` and corrupt `.user-bins`: rebuilds cache cleanly.
        fs::write(box_dir.join(".baseline-pkgs"), "base\n").unwrap();
        fs::write(box_dir.join(USER_BINS_CACHE), "corrupt-line-without-tab\n").unwrap();
        sync_user_bins_with_host("arch", &root, &box_dir, &dest, &set(&["base", "custom"]), |_| {
            calls += 1;
            vec!["/usr/bin/custom_cli_xyz".into()]
        }, |_| false);
        assert_eq!(calls, 1);
        assert!(dest.join("custom_cli_xyz").exists());
    }
}
