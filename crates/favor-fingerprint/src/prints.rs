//! Whose fingers the reader knows. The fingers themselves are kept by the secure world, here are
//! only names and numbers.

use std::io::{ErrorKind, Result, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Print {
    pub login: String,
    /// The number of the person in the secure world.
    pub person: u32,
    /// `right-index-finger`…
    pub slot: String,
    /// The number of the finger in the secure world.
    pub finger: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    /// The last number given to a person. Never used again for another one.
    #[serde(default)]
    last: u32,
    #[serde(default)]
    print: Vec<Print>,
}

pub struct Prints {
    path: PathBuf,
    data: Data,
}

impl Prints {
    /// A file that cannot be read is an error: writing over it would lose the fingers.
    pub fn load(path: &Path) -> Result<Self> {
        let data = match std::fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).map_err(std::io::Error::other)?,
            Err(e) if e.kind() == ErrorKind::NotFound => Data::default(),
            Err(e) => return Err(e),
        };
        Ok(Self { path: path.into(), data })
    }

    fn save(&self) -> Result<()> {
        let text = toml::to_string(&self.data).map_err(std::io::Error::other)?;
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let new = self.path.with_extension("new");
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&new, &self.path)
    }

    pub fn is_empty(&self) -> bool {
        self.data.print.is_empty()
    }

    pub fn of(&self, login: &str) -> Vec<Print> {
        self.data.print.iter().filter(|p| p.login == login).cloned().collect()
    }

    /// The number of the person, a new one for a new person.
    pub fn person(&mut self, login: &str) -> Result<u32> {
        if let Some(p) = self.data.print.iter().find(|p| p.login == login) {
            return Ok(p.person);
        }
        self.data.last += 1;
        self.save()?;
        Ok(self.data.last)
    }

    pub fn add(&mut self, print: Print) -> Result<()> {
        self.data.print.retain(|p| !(p.login == print.login && p.slot == print.slot));
        self.data.print.push(print);
        self.save()
    }

    pub fn remove(&mut self, print: &Print) -> Result<()> {
        self.data.print.retain(|p| p != print);
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn print(login: &str, person: u32, slot: &str, finger: u32) -> Print {
        Print { login: login.into(), person, slot: slot.into(), finger }
    }

    #[test]
    fn kept_between_starts() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("a/prints.toml");
        let mut p = Prints::load(&path).unwrap();
        assert_eq!((p.person("anna").unwrap(), p.is_empty()), (1, true));
        p.add(print("anna", 1, "left-thumb", 5)).unwrap();
        p.add(print("anna", 1, "left-thumb", 6)).unwrap();
        assert_eq!(p.person("anna").unwrap(), 1);
        let mut p = Prints::load(&path).unwrap();
        assert_eq!(p.of("anna"), [print("anna", 1, "left-thumb", 6)]);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        p.remove(&print("anna", 1, "left-thumb", 6)).unwrap();
        // The number of somebody who is gone is not given to another person.
        assert_eq!(Prints::load(&path).unwrap().person("bob").unwrap(), 2);
    }

    #[test]
    fn a_broken_file_is_not_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("prints.toml");
        std::fs::write(&path, "print = 5").unwrap();
        assert!(Prints::load(&path).is_err());
    }
}
