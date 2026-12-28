//! What a finger may do, per person: `<root>/system/biometrics.toml`, readable by root only.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where the service keeps the prints, under the FavorOS root (mounted at `/var/lib/fprint`).
pub const PRINTS: &str = "system/fprint";

/// The names fprintd has for fingers, in the order they are given out.
pub const SLOTS: [&str; 10] = [
    "right-index-finger",
    "left-index-finger",
    "right-thumb",
    "left-thumb",
    "right-middle-finger",
    "left-middle-finger",
    "right-ring-finger",
    "left-ring-finger",
    "right-little-finger",
    "left-little-finger",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Unlock,
    Admin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finger {
    /// One of [`SLOTS`].
    pub slot: String,
    /// The person's name for it.
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fingerprint {
    /// Unlock the screen.
    pub unlock: bool,
    /// Confirm as the administrator.
    pub admin: bool,
    pub fingers: Vec<Finger>,
}

/// So many appearances of a face at most: each gives strangers one more chance.
pub const LOOKS: usize = 3;

/// One appearance of a face: as usual, with glasses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaceLook {
    /// The name of its file, see [`crate::face`].
    pub id: u32,
    /// The person's name for it.
    pub name: String,
}

/// A face only unlocks the screen. It has no switch for anything else on purpose: a plain camera
/// can be deceived.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Face {
    pub unlock: bool,
    pub looks: Vec<FaceLook>,
}

/// One person. Other kinds of biometrics get a field of their own beside these.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Person {
    pub fingerprint: Fingerprint,
    pub face: Face,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    /// By Linux login.
    pub users: BTreeMap<String, Person>,
}

pub fn path(root: &Path) -> PathBuf {
    root.join("system").join("biometrics.toml")
}

/// A login that is safe as a file name.
pub(crate) fn is_plain(login: &str) -> bool {
    !login.is_empty() && !login.starts_with('.') && !login.contains(['/', '\0'])
}

/// Written whole, readable by root only.
pub(crate) fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    write_private_bytes(path, text.as_bytes())
}

pub(crate) fn write_private_bytes(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(&tmp, path)?;
    // The new name too outlives a loss of power.
    path.parent().map_or(Ok(()), |dir| fs::File::open(dir)?.sync_all())
}

impl Policy {
    /// A missing or damaged file gives nobody anything.
    pub fn load(root: &Path) -> Self {
        fs::read_to_string(path(root)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        write_private(&path(root), &toml::to_string_pretty(self).map_err(std::io::Error::other)?)
    }

    pub fn person(&self, login: &str) -> Person {
        self.users.get(login).cloned().unwrap_or_default()
    }

    pub fn allows(&self, login: &str, what: Use) -> bool {
        self.users.get(login).is_some_and(|p| {
            let f = &p.fingerprint;
            !f.fingers.is_empty()
                && match what {
                    Use::Unlock => f.unlock,
                    Use::Admin => f.admin,
                }
        })
    }
}

impl Fingerprint {
    /// A place for one more finger.
    pub fn free_slot(&self) -> Option<&'static str> {
        SLOTS.into_iter().find(|s| !self.fingers.iter().any(|f| f.slot == *s))
    }

    /// The first finger turns unlocking on. Confirming as the administrator stays the person's
    /// own decision.
    pub fn add(&mut self, slot: &str, name: &str) {
        if self.fingers.is_empty() {
            self.unlock = true;
        }
        self.fingers.retain(|f| f.slot != slot);
        self.fingers.push(Finger { slot: slot.into(), name: name.into() });
    }

    /// Without fingers the switches go back to the start.
    pub fn remove(&mut self, slot: &str) {
        self.fingers.retain(|f| f.slot != slot);
        if self.fingers.is_empty() {
            *self = Self::default();
        }
    }

    /// Takes over what the service really has. `name(n)` names a finger seen for the first time.
    /// Returns whether anything changed.
    pub fn follow(&mut self, slots: &[String], name: impl Fn(usize) -> String) -> bool {
        let before = self.clone();
        self.fingers.retain(|f| slots.contains(&f.slot));
        for s in slots {
            if !self.fingers.iter().any(|f| &f.slot == s) {
                let n = self.free_number(&name);
                self.fingers.push(Finger { slot: s.clone(), name: n });
            }
        }
        if self.fingers.is_empty() {
            *self = Self::default();
        }
        *self != before
    }

    /// The first «Finger N» nobody has.
    pub fn free_number(&self, name: impl Fn(usize) -> String) -> String {
        (1..).map(name).find(|n| !self.fingers.iter().any(|f| &f.name == n)).unwrap_or_default()
    }
}

impl Face {
    /// The number of one more appearance; `None`: there are enough.
    pub fn free_id(&self) -> Option<u32> {
        (self.looks.len() < LOOKS).then(|| (1..).find(|n| !self.looks.iter().any(|l| l.id == *n)).unwrap_or(1))
    }

    /// The first appearance turns unlocking on.
    pub fn add(&mut self, id: u32, name: &str) {
        if self.looks.is_empty() {
            self.unlock = true;
        }
        self.looks.retain(|l| l.id != id);
        self.looks.push(FaceLook { id, name: name.into() });
    }

    pub fn remove(&mut self, id: u32) {
        self.looks.retain(|l| l.id != id);
        if self.looks.is_empty() {
            *self = Self::default();
        }
    }

    /// The first «Face N» nobody has.
    pub fn free_number(&self, name: impl Fn(usize) -> String) -> String {
        (1..).map(name).find(|n| !self.looks.iter().any(|l| &l.name == n)).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_finger_belongs_to_one_person_and_one_use() {
        let t = tempfile::tempdir().unwrap();
        let mut p = Policy::load(t.path());
        assert!(!p.allows("anna", Use::Unlock));
        p.users.entry("anna".into()).or_default().fingerprint.add(SLOTS[0], "Finger 1");
        p.save(t.path()).unwrap();
        let back = Policy::load(t.path());
        assert_eq!(back, p);
        assert!(back.allows("anna", Use::Unlock));
        assert!(!back.allows("anna", Use::Admin), "root by a finger is asked for");
        assert!(!back.allows("ivan", Use::Unlock));
        assert_eq!(fs::metadata(path(t.path())).unwrap().permissions().mode() & 0o777, 0o600);
        fs::write(path(t.path()), "users = 3").unwrap();
        assert!(!Policy::load(t.path()).allows("anna", Use::Unlock));
    }

    #[test]
    fn switches_need_a_finger() {
        let mut f = Fingerprint::default();
        f.add(SLOTS[0], "a");
        f.unlock = false;
        f.admin = true;
        f.add(SLOTS[1], "b");
        assert!(!f.unlock, "a second finger does not turn unlocking back on");
        f.remove(SLOTS[0]);
        assert!(f.admin);
        f.remove(SLOTS[1]);
        assert_eq!(f, Fingerprint::default());
    }

    #[test]
    fn a_face_only_unlocks() {
        let mut p = Policy::default();
        p.users.entry("anna".into()).or_default().face.add(1, "Face 1");
        assert!(p.users["anna"].face.unlock);
        assert!(!p.allows("anna", Use::Unlock) && !p.allows("anna", Use::Admin), "that is about fingers");
        let f = &mut p.users.get_mut("anna").unwrap().face;
        assert_eq!(f.free_id(), Some(2));
        f.add(2, "Glasses");
        f.remove(1);
        assert_eq!(f.free_id(), Some(1));
        f.add(1, "a");
        f.add(3, "b");
        assert_eq!(f.free_id(), None);
        for i in 1..=3 {
            f.remove(i);
        }
        assert_eq!(*f, Face::default());
    }

    #[test]
    fn follows_the_service() {
        let name = |n| format!("Finger {n}");
        let mut f = Fingerprint::default();
        f.add(SLOTS[0], "Finger 1");
        f.add(SLOTS[1], "Thumb");
        let has: Vec<String> = [SLOTS[1], SLOTS[4]].iter().map(|s| s.to_string()).collect();
        assert!(f.follow(&has, name));
        assert_eq!(f.fingers.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Thumb", "Finger 1"]);
        assert!(!f.follow(&has, name));
        assert_eq!(f.free_slot(), Some(SLOTS[0]));
        assert!(f.follow(&[], name));
        assert!(!f.unlock);
    }
}
