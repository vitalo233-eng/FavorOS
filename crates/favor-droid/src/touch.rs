//! Layouts of keys as fingers, one for each game (`favor_config::touch`). They are kept with the
//! user's Android settings; Android's window service reads its own form of them in
//! `/run/favor-host/touch` and notices every change.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use favor_config::touch::Layout;

use crate::config::UserPaths;

pub fn kept(paths: &UserPaths) -> PathBuf {
    paths.user_dir.join("touch")
}

fn shared(paths: &UserPaths) -> PathBuf {
    paths.share_dir.join("touch")
}

/// Whole or not at all: the window service reads the file the moment it appears.
fn write(dir: &Path, name: &str, text: &str) -> Result<(), String> {
    let tmp = dir.join(format!(".{name}"));
    fs::write(&tmp, text)
        .and_then(|()| fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)))
        .and_then(|()| fs::rename(&tmp, dir.join(name)))
        .map_err(|e| format!("{}: {e}", dir.join(name).display()))
}

fn folder(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir)
        .and_then(|()| fs::set_permissions(dir, fs::Permissions::from_mode(0o755)))
        .map_err(|e| format!("{}: {e}", dir.display()))
}

pub fn load(paths: &UserPaths, package: &str) -> Layout {
    let text = fs::read_to_string(kept(paths).join(format!("{package}.toml"))).unwrap_or_default();
    toml::from_str::<Layout>(&text).unwrap_or_default().checked()
}

pub fn save(paths: &UserPaths, package: &str, layout: Layout) -> Result<(), String> {
    let layout = layout.checked();
    let dir = kept(paths);
    folder(&dir)?;
    write(&dir, &format!("{package}.toml"), &toml::to_string(&layout).map_err(|e| e.to_string())?)?;
    // Android is off: it gets them all when it starts.
    if shared(paths).is_dir() {
        write(&shared(paths), package, &layout.compile())?;
    }
    Ok(())
}

pub fn forget(paths: &UserPaths, package: &str) {
    let _ = fs::remove_file(kept(paths).join(format!("{package}.toml")));
    let _ = fs::remove_file(shared(paths).join(package));
}

/// Before Android starts.
pub fn hand_over(paths: &UserPaths) -> Result<(), String> {
    let dir = shared(paths);
    folder(&dir)?;
    for old in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let _ = fs::remove_file(old.path());
    }
    for e in fs::read_dir(kept(paths)).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(package) = name.strip_suffix(".toml").filter(|p| crate::access::check_package(p).is_ok()) {
            write(&dir, package, &load(paths, package).compile())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_config::touch::Preset;

    #[test]
    fn a_layout_is_kept_and_handed_over() {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = UserPaths::for_user("u", 1000, 1000, tmp.path().into());
        paths.user_dir = tmp.path().join("user");
        paths.share_dir = tmp.path().join("host");
        let layout = Layout { enabled: true, controls: Preset::Shooter.controls(), ..Default::default() };
        save(&paths, "org.game", layout.clone()).unwrap();
        assert_eq!(load(&paths, "org.game"), layout.clone().checked());
        assert!(!shared(&paths).exists());
        hand_over(&paths).unwrap();
        assert_eq!(fs::read_to_string(shared(&paths).join("org.game")).unwrap(), layout.compile());
        save(&paths, "org.game", Layout::default()).unwrap();
        assert_eq!(fs::read_to_string(shared(&paths).join("org.game")).unwrap(), "");
        forget(&paths, "org.game");
        assert_eq!(load(&paths, "org.game"), Layout::default());
        assert_eq!(fs::read_dir(shared(&paths)).unwrap().count(), 0);
    }
}
