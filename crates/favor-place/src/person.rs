//! Whose things these are, and where they are kept.

use std::fs;
use std::path::{Path, PathBuf};

use favor_config::{away::FOLDER, tr};
use serde::{Deserialize, Serialize};

use crate::disk::Disk;
use crate::moving::Fail;

/// The folders of the system and of the person.
#[derive(Debug, Clone)]
pub struct Place {
    /// `/var/lib/favoros`.
    pub root: PathBuf,
    pub home: PathBuf,
    pub login: String,
    /// Owner of what is made on other disks; None: whoever runs this.
    pub owner: Option<(u32, u32)>,
}

/// Notes about moves of the person's things, in the home folder.
pub(crate) const NOTES: &str = ".local/state/favor-place";

fn is_root() -> bool {
    // SAFETY: no preconditions.
    unsafe { libc::geteuid() == 0 }
}

impl Place {
    pub fn here() -> Self {
        let account = favor_config::session_account();
        let home = favor_config::user_home();
        let login = account.as_ref().map(|a| a.0.clone()).or_else(|| home.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
        Place { root: favor_config::favor_root(), home, login, owner: account.filter(|_| is_root()).map(|a| (a.1, a.2)) }
    }

    pub fn drive_c(&self) -> PathBuf {
        self.root.join("drive_c")
    }

    /// Notes about moves of the person's things; those of the system are root's own.
    pub fn notes(&self, system: bool) -> PathBuf {
        if system { self.root.join("system/favor-place") } else { self.home.join(NOTES) }
    }

    fn settings_file(&self) -> PathBuf {
        self.home.join(favor_config::away::CHOICE)
    }

    pub fn settings(&self) -> Chosen {
        fs::read_to_string(self.settings_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, c: &Chosen) -> std::io::Result<()> {
        let to = self.settings_file();
        if let Some(dir) = to.parent() {
            favor_config::create_user_dir(dir)?;
        }
        let new = to.with_extension("new");
        fs::write(&new, serde_json::to_string_pretty(c)?)?;
        if let Some((u, g)) = self.owner {
            // Root's thread may have the person's rights already; then the file is theirs.
            let _ = std::os::unix::fs::lchown(&new, Some(u), Some(g));
        }
        fs::rename(new, to)
    }

    /// The folder on a disk for things of `class`, made when it is missing. Needs the rights of
    /// whoever owns the disk: root, before it takes those of the person.
    pub fn folder_on(&self, disk: &Path, class: &str) -> Result<PathBuf, Fail> {
        let top = disk.join(FOLDER);
        let own = if class == SYSTEM { top.join(SYSTEM) } else { top.join(&self.login) };
        for (dir, person) in [(&top, false), (&own, class != SYSTEM)] {
            match fs::symlink_metadata(dir) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err(Fail::Refused(tr!("На диске уже есть {}", "The disk already has {}", "На диску вже є {}", dir.display()))),
                Err(_) => {
                    fs::create_dir(dir)?;
                    if let Some((u, g)) = self.owner.filter(|_| person && is_root()) {
                        std::os::unix::fs::lchown(dir, Some(u), Some(g))?;
                    }
                }
            }
        }
        if class == SYSTEM {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&own, fs::Permissions::from_mode(0o711))?;
            return Ok(own);
        }
        Ok(own.join(class))
    }
}

pub const PROGRAMS: &str = "Programs";
pub const GAMES: &str = "Games";
pub const FOLDERS: &str = "Folders";
pub const SYSTEM: &str = "System";

/// The disk chosen for new programs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chosen {
    pub programs: Option<Target>,
    /// Programs there were already when it was chosen: they stay where they are.
    pub known: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub uuid: String,
    pub mount: PathBuf,
}

impl Target {
    pub fn of(d: &Disk) -> Self {
        Target { uuid: d.uuid.clone(), mount: d.mount.clone() }
    }

    pub fn find<'a>(&self, disks: &'a [Disk]) -> Option<&'a Disk> {
        disks.iter().find(|d| !d.system && if self.uuid.is_empty() { d.mount == self.mount } else { d.uuid == self.uuid })
    }

    pub fn name(&self) -> String {
        self.mount.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}
