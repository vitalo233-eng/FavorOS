//! The window of a new account: who sees it and what its choices do.
//!
//! Only who creates an account can know that it is new, so it leaves a mark; without the mark
//! nothing is shown. An account that existed before this program came never has one.

use std::path::{Path, PathBuf};

use favor_config::{users, Accent, LiveWallpaper, Settings};

pub const WALLPAPERS: [LiveWallpaper; 10] = [
    LiveWallpaper::Aurora,
    LiveWallpaper::Waves,
    LiveWallpaper::Particles,
    LiveWallpaper::Folds,
    LiveWallpaper::Hills,
    LiveWallpaper::Petals,
    LiveWallpaper::Prism,
    LiveWallpaper::Bloom,
    LiveWallpaper::Dunes,
    LiveWallpaper::Horizon,
];

/// `system/new-account` for the account of the installer (`login` is `None`),
/// `system/new-account-<login>` for one added in Settings.
pub fn mark_path(root: &Path, login: Option<&str>) -> PathBuf {
    let name = match login.map(users::safe_path_component).filter(|l| !l.is_empty()) {
        Some(l) => format!("new-account-{l}"),
        None => "new-account".into(),
    };
    root.join("system").join(name)
}

/// The mark of the person signed in now.
pub fn my_mark(root: &Path) -> PathBuf {
    mark_path(root, users::session_login(root).as_deref())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Accent(Accent),
    Wallpaper(LiveWallpaper),
    Language(String),
}

/// Takes effect at once: the desktop follows the file.
pub fn choose(root: &Path, choice: &Choice) -> std::io::Result<()> {
    let mut s = Settings::load(root);
    match choice {
        Choice::Accent(a) => s.appearance.accent = *a,
        Choice::Wallpaper(w) => {
            s.appearance.wallpaper = *w;
            // A picture would lie over it.
            s.appearance.wallpaper_image.clear();
        }
        Choice::Language(l) => s.locale.language = l.clone(),
    }
    s.save(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_stay_and_touch_nothing_else() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("system")).unwrap();
        let mut s = Settings::load(t.path());
        s.appearance.wallpaper_image = "/home/a/photo.jpg".into();
        s.appearance.dark = false;
        s.save(t.path()).unwrap();
        choose(t.path(), &Choice::Accent(Accent::Coral)).unwrap();
        assert_eq!(Settings::load(t.path()).appearance.wallpaper_image, "/home/a/photo.jpg");
        choose(t.path(), &Choice::Wallpaper(LiveWallpaper::Dunes)).unwrap();
        choose(t.path(), &Choice::Language("pl".into())).unwrap();
        let s = Settings::load(t.path());
        assert_eq!((s.appearance.accent, s.appearance.wallpaper, s.locale.language.as_str()), (Accent::Coral, LiveWallpaper::Dunes, "pl"));
        assert!(s.appearance.wallpaper_image.is_empty() && !s.appearance.dark);
    }

    #[test]
    fn every_account_has_its_own_mark() {
        let r = Path::new("/favor");
        assert_eq!(mark_path(r, None), Path::new("/favor/system/new-account"));
        assert_eq!(mark_path(r, Some("anna")), Path::new("/favor/system/new-account-anna"));
        // Never out of the folder.
        assert_eq!(mark_path(r, Some("../../etc")).parent(), Some(Path::new("/favor/system")));
    }

    #[test]
    fn all_wallpapers_are_offered() {
        let all: std::collections::HashSet<_> = WALLPAPERS.iter().map(|w| format!("{w:?}")).collect();
        assert_eq!(all.len(), 10);
    }
}
