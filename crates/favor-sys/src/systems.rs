//! Which of several systems a tablet starts.
//!
//! The initial system inside the kernel of such a tablet finds roots by the names of their
//! partitions, or by the label of the file system where Android has a partition of that name too.
//! The first of them keeps the choice for all, in a folder:
//! `boot-default` holds the name of the partition to start, `boot-next` one for a single time.
//! Without a choice the first one starts, so FavorOS on a memory card beside a system in the
//! internal storage would come up only when picked by hand at every start.
//!
//! The files are those of <https://github.com/joonhoekim/tb323fu-linux> (MIT).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::board_kernel::{compatible, partitions, put, roots, with_root};

/// What the system knows about the choice, for Settings to read.
pub const KNOWN: &str = "/run/favor-systems.json";
/// The volume FavorOS runs from.
const VOLUME: &str = "/var/lib/favoros";

/// `systems.json` beside the kernel of the board.
#[derive(Debug, Clone, Deserialize)]
struct Board {
    compatible: String,
    /// The partitions a system may be on (`*` at the end: any name that starts so; `NAME:LABEL`:
    /// only with a file system of that label).
    partitions: Vec<String>,
    /// Where the choice is kept on the first of them.
    folder: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct System {
    pub partition: String,
    /// "FavorOS", "Ubuntu 26.10".
    pub name: String,
    pub card: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Systems {
    pub all: Vec<System>,
    /// The partition that starts by itself.
    pub first: String,
}

/// What is known about the choice; `None` where there is nothing to choose.
pub fn known() -> Option<Systems> {
    let s: Systems = serde_json::from_slice(&fs::read(KNOWN).ok()?).ok()?;
    (s.all.len() > 1).then_some(s)
}

fn board(boards: &Path, compatible: &[String]) -> Option<Board> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(boards).ok()?.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs.iter()
        .filter_map(|d| serde_json::from_slice::<Board>(&fs::read(d.join("systems.json")).ok()?).ok())
        .find(|b| compatible.contains(&b.compatible))
}

fn systems_of(board: &Board) -> Vec<(String, PathBuf)> {
    let mut all = roots(&board.partitions, &partitions());
    // Of two with one name the initial system takes one: nothing to choose between them.
    all.dedup_by(|a, b| a.0 == b.0);
    all
}

fn chosen(folder: &Path) -> String {
    fs::read_to_string(folder.join("boot-default")).unwrap_or_default().lines().next().unwrap_or_default().trim().to_string()
}

fn choose(folder: &Path, partition: &str) -> Result<(), String> {
    fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    put(&folder.join("boot-default"), format!("{partition}\n").as_bytes())
}

/// The one to choose when nobody has: the system that runs, if another would start instead.
fn wanted<'a>(chosen: &str, running: &'a str, first: &str) -> Option<&'a str> {
    (chosen.is_empty() && !running.is_empty() && running != first).then_some(running)
}

fn name_of(root: &Path) -> Option<String> {
    let text = ["usr/lib/os-release", "etc/os-release"].iter().find_map(|f| fs::read_to_string(root.join(f)).ok());
    let named = text.and_then(|t| t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches(['"', '\'']).to_string())));
    // The volume of FavorOS holds its system as one file.
    named.filter(|n| !n.is_empty()).or_else(|| (root.join("system").is_dir() && root.join("drive_c").is_dir()).then(|| "FavorOS".into()))
}

/// The partition the running system is on.
fn running() -> String {
    let info = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let number = info.lines().find_map(|l| {
        let f: Vec<&str> = l.split(' ').collect();
        (f.len() > 4 && f[3] == "/" && f[4] == VOLUME).then(|| f[2].to_string())
    });
    let about = number.and_then(|n| fs::read_to_string(format!("/sys/dev/block/{n}/uevent")).ok()).unwrap_or_default();
    about.lines().find_map(|l| l.strip_prefix("PARTNAME=")).unwrap_or_default().to_string()
}

fn on_card(dev: &Path) -> bool {
    let name = dev.file_name().unwrap_or_default();
    fs::read_to_string(Path::new("/sys/class/block").join(name).join("../device/type")).is_ok_and(|t| t.trim() == "SD")
}

/// Looks at the systems of this device and tells everyone.
pub fn publish(boards: &Path) -> Result<(), String> {
    let Some(board) = board(boards, &compatible()) else { return Ok(()) };
    let roots = systems_of(&board);
    let Some((first, dev)) = roots.first() else { return Ok(()) };
    let picked = with_root(dev, false, |r| Ok(chosen(&r.join(&board.folder))))?;
    let all: Vec<System> = roots
        .iter()
        .map(|(partition, dev)| System {
            partition: partition.clone(),
            name: with_root(dev, false, |r| Ok(name_of(r))).ok().flatten().unwrap_or_else(|| partition.clone()),
            card: on_card(dev),
        })
        .collect();
    let first = if all.iter().any(|s| s.partition == picked) { picked } else { first.clone() };
    let text = serde_json::to_vec(&Systems { all, first }).map_err(|e| e.to_string())?;
    put(Path::new(KNOWN), &text)
}

/// Makes `partition` the one that starts by itself. Only a system this device has.
pub fn start_with(boards: &Path, partition: &str) -> Result<(), String> {
    let board = board(boards, &compatible()).ok_or("this device has no choice of systems")?;
    let roots = systems_of(&board);
    if !roots.iter().any(|(n, _)| n == partition) {
        return Err(format!("no system on {partition:?}"));
    }
    with_root(&roots[0].1, true, |r| choose(&r.join(&board.folder), partition))
}

/// Once for each installation: a system that has come up starts by itself from now on, unless
/// somebody has chosen already. `done` remembers that this was settled.
pub fn settle(boards: &Path, done: &Path) -> Result<bool, String> {
    if done.exists() {
        return Ok(false);
    }
    let Some(board) = board(boards, &compatible()) else { return Ok(false) };
    let roots = systems_of(&board);
    let Some((first, dev)) = roots.first() else { return Ok(false) };
    let running = running();
    let set = with_root(dev, true, |r| {
        let folder = r.join(&board.folder);
        let Some(w) = wanted(&chosen(&folder), &running, first) else { return Ok(false) };
        choose(&folder, w).map(|()| true)
    })?;
    put(done, b"")?;
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_that_runs_starts_by_itself_unless_somebody_chose() {
        assert_eq!(wanted("", "root-sd", "root"), Some("root-sd"));
        assert_eq!(wanted("root", "root-sd", "root"), None);
        // The only one, or the first anyway; or it is not known what runs.
        assert_eq!(wanted("", "root", "root"), None);
        assert_eq!(wanted("", "", "root"), None);
    }

    #[test]
    fn the_choice_is_one_line() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("etc/tab");
        assert_eq!(chosen(&folder), "");
        choose(&folder, "root-sd").unwrap();
        assert_eq!(fs::read_to_string(folder.join("boot-default")).unwrap(), "root-sd\n");
        fs::write(folder.join("boot-default"), " root \r\nmore").unwrap();
        assert_eq!(chosen(&folder), "root");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn systems_have_their_names() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(name_of(d.path()), None);
        for f in ["system", "drive_c", "etc"] {
            fs::create_dir(d.path().join(f)).unwrap();
        }
        assert_eq!(name_of(d.path()).as_deref(), Some("FavorOS"));
        fs::write(d.path().join("etc/os-release"), "ID=ubuntu\nPRETTY_NAME=\"Ubuntu 26.10\"\n").unwrap();
        assert_eq!(name_of(d.path()).as_deref(), Some("Ubuntu 26.10"));
    }

    #[test]
    fn the_boards_of_the_image_can_be_read() {
        let real = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../os-builder/arm64/devices");
        let b = board(&real, &["lenovo,baldur".into(), "qcom,kaanapali".into()]).unwrap();
        let all: Vec<_> = ["baldur-root-sd", "userdata"].map(|n| (n.to_string(), PathBuf::from("/nowhere").join(n))).into();
        assert_eq!(roots(&b.partitions, &all).iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["baldur-root-sd"]);
        assert!(!b.folder.starts_with('/'));
        assert!(board(&real, &["maker,other".into()]).is_none());
    }
}
