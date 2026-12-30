//! Programs built on Chromium (Electron programs, Chrome, Edge, Brave…) tell the shell where
//! their text cursor is only when started with two switches. Every launcher adds them, so the
//! keyboard layout indicator can sit above the cursor in those programs too.

use std::fs;
use std::path::{Path, PathBuf};

/// The switches: use the Wayland text-input protocol, version 3 (the one the shell speaks).
pub const FLAGS: [&str; 2] = ["--enable-wayland-ime", "--wayland-text-input-version=3"];

/// Flatpak programs that stay with X11: on native Wayland their push-to-talk never sees a key,
/// while favor-comp gives X11 programs every key and mouse button, also when they are minimised.
/// Only their windows are of X11. The session stays Wayland for them, so they take the picture of
/// the screen from the portal: X11 shows them the windows of X11 programs and black for the rest.
pub const X11_WINDOWS: [&str; 2] = ["com.discordapp.Discord", "com.discordapp.DiscordCanary"];
/// The switch for them. (Electron 38+ does not read ELECTRON_OZONE_PLATFORM_HINT.)
const X11_FLAG: &str = "--ozone-platform=x11";

/// A folder holding a Chromium build (its resource packs lie next to the program).
fn is_chromium_dir(dir: &Path) -> bool {
    dir.join("chrome_100_percent.pak").exists()
        || (dir.join("resources.pak").exists()
            && (dir.join("icudtl.dat").exists() || dir.join("v8_context_snapshot.bin").exists()))
}

/// `path` as seen inside `root` (a container's file system, or `/`).
fn inside(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

/// Follows symlinks without leaving `root`: an absolute link target is taken inside it.
/// Returns the path inside the root (starting with `/`).
fn resolve(root: &Path, start: &Path) -> PathBuf {
    let mut at = start.to_path_buf();
    for _ in 0..12 {
        let Ok(link) = fs::read_link(inside(root, &at)) else { break };
        at = if link.is_absolute() {
            link
        } else {
            at.parent().unwrap_or(Path::new("/")).join(link)
        };
    }
    at
}

fn find_program(root: &Path, prog: &str) -> Option<PathBuf> {
    if prog.contains('/') {
        return Path::new(prog).is_absolute().then(|| PathBuf::from(prog));
    }
    ["/usr/local/bin", "/usr/bin", "/bin", "/usr/games", "/opt/bin", "/snap/bin"]
        .iter()
        .map(|d| Path::new(d).join(prog))
        .find(|p| inside(root, p).exists())
}

fn chromium_file(root: &Path, file: &Path, depth: u8) -> bool {
    let file = resolve(root, file);
    let host = inside(root, &file);
    if host.is_dir() {
        return is_chromium_dir(&host);
    }
    if file.parent().is_some_and(|d| is_chromium_dir(&inside(root, d))) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    // A start script (`/usr/bin/code`, `/usr/bin/google-chrome`): the paths it names.
    let Ok(meta) = fs::metadata(&host) else { return false };
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return false;
    }
    let Ok(bytes) = fs::read(&host) else { return false };
    if !bytes.starts_with(b"#!") {
        return false;
    }
    let text = String::from_utf8_lossy(&bytes);
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '=' | ';' | '(' | ')' | '$' | '{' | '}'))
        .filter(|t| t.starts_with('/') && t.len() > 4 && !t.starts_with("/bin/") && !t.starts_with("/usr/bin/env"))
        .take(64)
        .any(|t| chromium_file(root, Path::new(t.trim_end_matches('/')), depth - 1))
}

/// `prog` (a name or a full path, as in a launcher's command) is a Chromium-based program in the
/// file system at `root`.
pub fn is_chromium_program(root: &Path, prog: &str) -> bool {
    find_program(root, prog).is_some_and(|p| chromium_file(root, &p, 2))
}

/// The program named in `flatpak run … ID …`.
fn flatpak_id(args: &[String]) -> Option<&str> {
    let run = args.iter().position(|a| a == "run")?;
    args[run + 1..].iter().find(|a| !a.starts_with('-')).map(String::as_str)
}

/// The Flatpak program is Chromium-based.
fn flatpak_is_chromium(args: &[String]) -> bool {
    let Some(id) = flatpak_id(args) else { return false };
    let mut installs = vec![PathBuf::from("/var/lib/flatpak/app")];
    if let Some(home) = std::env::var_os("HOME") {
        installs.push(Path::new(&home).join(".local/share/flatpak/app"));
    }
    installs.iter().any(|base| {
        let files = base.join(id).join("current/active/files");
        has_chromium_dir(&files, 3)
    })
}

fn has_chromium_dir(dir: &Path, depth: u8) -> bool {
    if is_chromium_dir(dir) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else { return false };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .take(200)
        .any(|e| has_chromium_dir(&e.path(), depth - 1))
}

/// Adds the switches to the command of a Chromium-based program found in `root`. Programs of
/// any other kind, and commands that already carry the switch, are left as they are.
pub fn add_flags(root: &Path, prog: &str, args: &mut Vec<String>) {
    if args.iter().any(|a| a == FLAGS[0] || a.starts_with("--wayland-text-input-version")) {
        return;
    }
    let name = prog.rsplit('/').next().unwrap_or(prog);
    if name == "flatpak" && flatpak_id(args).is_some_and(|id| X11_WINDOWS.contains(&id)) {
        // Somebody who chose the platform in the menu entry keeps it.
        if !args.iter().any(|a| a.starts_with("--ozone-platform")) {
            args.push(X11_FLAG.to_string());
        }
        return;
    }
    let chromium = if name == "flatpak" { flatpak_is_chromium(args) } else { is_chromium_program(root, prog) };
    if chromium {
        args.extend(FLAGS.iter().map(|f| f.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn touch(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"").unwrap();
    }

    #[test]
    fn chromium_programs_get_the_switches_and_others_do_not() {
        let root = std::env::temp_dir().join(format!("favor-text-cursor-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // An Electron program reached by a symlink that is absolute inside the container.
        touch(&root.join("usr/lib/claude-desktop/claude-desktop"));
        touch(&root.join("usr/lib/claude-desktop/chrome_100_percent.pak"));
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        symlink("/usr/lib/claude-desktop/claude-desktop", root.join("usr/bin/claude-desktop")).unwrap();
        // A program started by a script.
        touch(&root.join("usr/share/code/resources.pak"));
        touch(&root.join("usr/share/code/icudtl.dat"));
        fs::write(root.join("usr/bin/code"), "#!/bin/sh\nELECTRON=\"/usr/share/code/code\"\nexec \"$ELECTRON\" \"$@\"\n").unwrap();
        // An ordinary program and an ordinary script.
        touch(&root.join("usr/bin/gedit"));
        fs::write(root.join("usr/bin/tool"), "#!/bin/sh\nexec /usr/bin/gedit \"$@\"\n").unwrap();

        let run = |prog: &str, args: &[&str]| {
            let mut a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            add_flags(&root, prog, &mut a);
            a
        };
        assert_eq!(run("claude-desktop", &["claude://x"]), vec!["claude://x", FLAGS[0], FLAGS[1]]);
        assert_eq!(run("/usr/bin/code", &[]), vec![FLAGS[0], FLAGS[1]]);
        assert!(run("gedit", &["a.txt"]) == vec!["a.txt"]);
        assert!(run("tool", &[]).is_empty());
        assert!(run("missing", &[]).is_empty());
        // Discord keeps the windows of X11, and is told so once.
        let discord = ["run", "--branch=stable", "com.discordapp.Discord", "@@u", "@@"];
        let mut once = run("/usr/bin/flatpak", &discord);
        assert_eq!(once[..5], discord);
        assert_eq!(once[5..], [X11_FLAG]);
        add_flags(&root, "/usr/bin/flatpak", &mut once);
        assert_eq!(once.len(), 6);
        assert_eq!(run("flatpak", &["run", "com.discordapp.Discord", "--ozone-platform=wayland"]).len(), 3);
        // Not twice.
        assert_eq!(run("claude-desktop", &[FLAGS[0]]), vec![FLAGS[0]]);
        let _ = fs::remove_dir_all(&root);
    }
}
