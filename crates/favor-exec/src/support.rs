//! What will not work and why, told before the start instead of a silent failure: programs for
//! another processor, 16-bit ones, drivers, and online games whose developer did not switch the
//! anti-cheat on for Linux. Only what the files themselves show; nothing is worked around.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use favor_pe::{ExecutionLevel, PeArch, PeInfo, PeSubsystem};

use crate::planner::TargetKind;

/// Does the program ask for the rights of a Windows administrator? As Windows decides it: by what
/// the program says of itself, and an installer that says nothing counts as one.
pub fn changes_the_system(kind: TargetKind, pe: Option<&PeInfo>) -> bool {
    match kind {
        TargetKind::MsiInstaller => true,
        TargetKind::Executable => pe.is_some_and(|pe| match pe.manifest.as_ref().and_then(|m| m.execution_level) {
            Some(l) => matches!(l, ExecutionLevel::RequireAdministrator | ExecutionLevel::HighestAvailable),
            None => pe.installer_kind.is_some(),
        }),
        _ => false,
    }
}

/// Is this an installer that is about to add a program, not to remove one?
pub fn installs(kind: TargetKind, pe: Option<&PeInfo>, exe: &Path, args: &[String]) -> bool {
    let name = exe.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    if name.starts_with("unins") || name.starts_with("uninst") || args.iter().any(|a| matches!(a.trim_start_matches(['/', '-']).to_lowercase().as_str(), "x" | "uninstall")) {
        return false;
    }
    kind == TargetKind::MsiInstaller || (kind == TargetKind::Executable && pe.is_some_and(|pe| pe.installer_kind.is_some()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// For DOS.
    Dos,
    /// For Windows 3.x.
    Bits16,
    /// For another processor: its name.
    Processor(&'static str),
    /// A driver (`.sys`), not a program.
    Driver,
    /// A library.
    Library,
    /// Not a Windows program, or a damaged one.
    Damaged,
    /// Easy Anti-Cheat without its Linux module beside the game.
    EacWithoutLinux,
    /// An anti-cheat that is a driver of the Windows kernel; there is none for Linux.
    KernelAntiCheat(&'static str),
    /// The game may be allowed on Linux, but the free module of its anti-cheat for Linux is not
    /// on this computer: the anti-cheat, the name of the module in Steam.
    NoModule(&'static str, &'static str),
}

/// Which modules of anti-cheats for Linux are on this computer, see `detect_anticheat_runtimes`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Modules {
    pub eac: bool,
    pub battleye: bool,
}

impl Trouble {
    /// The program cannot start at all, as opposed to a part of it that does not work.
    pub fn is_final(self) -> bool {
        !matches!(self, Self::EacWithoutLinux | Self::KernelAntiCheat(_) | Self::NoModule(..))
    }
}

/// Looks at the file `exe`; `drive_c` ends the search for the folder of a game.
pub fn trouble(exe: &Path, drive_c: &Path, modules: Modules) -> Option<Trouble> {
    trouble_on(exe, drive_c, std::env::consts::ARCH, modules)
}

fn trouble_on(exe: &Path, drive_c: &Path, machine: &str, modules: Modules) -> Option<Trouble> {
    let mut head = Vec::new();
    // What cannot be read is told by the start itself.
    fs::File::open(exe).ok()?.take(1 << 20).read_to_end(&mut head).ok()?;
    if let Some(t) = by_header(&head, exe, machine) {
        return Some(t);
    }
    game_folder(exe, drive_c).and_then(|dir| anti_cheat(&dir, modules))
}

fn by_header(head: &[u8], exe: &Path, machine: &str) -> Option<Trouble> {
    let u16_at = |at: usize| head.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let com = exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("com"));
    if u16_at(0) != Some(0x5A4D) {
        return Some(if com && !head.is_empty() { Trouble::Dos } else { Trouble::Damaged });
    }
    let at = head.get(0x3C..0x40).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    // Programs for DOS have the table of their relocations before this field.
    let new_header = u16_at(0x18).is_some_and(|r| r >= 0x40);
    match head.get(at..at + 4) {
        Some(b"PE\0\0") => {}
        Some([b'N', b'E', ..]) if new_header => return Some(Trouble::Bits16),
        Some([b'L', b'E' | b'X', ..]) if new_header => return Some(Trouble::Dos),
        // A header beyond what was read is odd, but the start will say.
        None if at > head.len() && new_header && head.len() >= 1 << 20 => return None,
        _ if new_header && at != 0 => return Some(Trouble::Damaged),
        _ => return Some(Trouble::Dos),
    }
    let (subsystem, flags) = (u16_at(at + 24 + 68)?, u16_at(at + 22)?);
    if flags & 0x2000 != 0 {
        return Some(if subsystem == 1 { Trouble::Driver } else { Trouble::Library });
    }
    if subsystem == 1 && exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("sys")) {
        return Some(Trouble::Driver);
    }
    // A PC runs the programs of PCs, a tablet those too, through translation.
    match u16_at(at + 4)? {
        0x014C | 0x8664 => None,
        0xAA64 if machine == "aarch64" => None,
        0xAA64 => Some(Trouble::Processor("ARM64")),
        0x01C0 | 0x01C2 | 0x01C4 => Some(Trouble::Processor("ARM")),
        0x0200 => Some(Trouble::Processor("Itanium")),
        0x0166 | 0x0169 | 0x0266 | 0x0366 | 0x0466 => Some(Trouble::Processor("MIPS")),
        0x0184 | 0x0284 => Some(Trouble::Processor("Alpha")),
        0x01F0 | 0x01F1 | 0x01F2 => Some(Trouble::Processor("PowerPC")),
        0x01A2 | 0x01A3 | 0x01A6 => Some(Trouble::Processor("SuperH")),
        _ => Some(Trouble::Damaged),
    }
}

/// Is this the launcher of an anti-cheat, by the name of its product? Wine treats these on its
/// own, but only when another program starts them, not when they are the first.
pub fn is_anticheat_launcher(pe: &PeInfo) -> bool {
    matches!(pe.product.as_deref(), Some("EasyAntiCheat Launcher" | "BattlEye Launcher"))
}

/// Folders that hold many programs: the search never looks at one as a whole.
fn holds_many(dir: &Path, drive_c: &Path) -> bool {
    let name = dir.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    dir == drive_c
        || dir.parent().is_none()
        || matches!(
            name.as_str(),
            "program files" | "program files (x86)" | "common" | "steamapps" | "users" | "windows" | "games" | "epic games" | "gog games" | "xboxgames" | "downloads" | "desktop" | "documents" | "home" | "local" | "roaming" | "programs"
        )
        || favor_config::user_home() == dir
}

/// The folder of the game `exe` belongs to: the highest one, at most four up, below a folder of
/// many programs. `None` when the file lies among other things.
fn game_folder(exe: &Path, drive_c: &Path) -> Option<PathBuf> {
    let mut best = None;
    for dir in exe.ancestors().skip(1).take(5) {
        if holds_many(dir, drive_c) {
            return best;
        }
        best = Some(dir.to_path_buf());
    }
    // No such folder above: only the one of the file is surely its own.
    exe.parent().map(Path::to_path_buf)
}

/// Files looked at in one game; the modules of an anti-cheat lie near the top.
const MOST: usize = 20_000;
const DEEPEST: usize = 6;

fn anti_cheat(dir: &Path, modules: Modules) -> Option<Trouble> {
    let (mut eac, mut eac_linux, mut battleye, mut kernel) = (false, false, false, None);
    let mut left = MOST;
    let mut level = vec![dir.to_path_buf()];
    for _ in 0..DEEPEST {
        let mut next = Vec::new();
        for d in &level {
            for e in fs::read_dir(d).into_iter().flatten().flatten() {
                left -= 1;
                if left == 0 {
                    // Not all was seen: a missing module cannot be told from an unseen one.
                    return kernel;
                }
                let name = e.file_name().to_string_lossy().to_lowercase();
                match name.as_str() {
                    "easyanticheat_x64.so" | "easyanticheat_x86.so" | "libeasyanticheat.so" => eac_linux = true,
                    "easyanticheat_setup.exe" | "easyanticheat_eos_setup.exe" | "start_protected_game.exe" => eac = true,
                    "belauncher.ini" | "beclient_x64.dll" | "beclient.dll" => battleye = true,
                    "eaanticheat.gameservicelauncher.exe" | "eaanticheat.installer.exe" => kernel = Some(Trouble::KernelAntiCheat("EA anticheat")),
                    _ => {}
                }
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    next.push(e.path());
                }
            }
        }
        level = next;
    }
    if kernel.is_some() {
        kernel
    } else if eac && !eac_linux {
        Some(Trouble::EacWithoutLinux)
    } else if eac && !modules.eac {
        Some(Trouble::NoModule("Easy Anti-Cheat", "Proton EasyAntiCheat Runtime"))
    } else if battleye && !modules.battleye {
        Some(Trouble::NoModule("BattlEye", "Proton BattlEye Runtime"))
    } else {
        None
    }
}

/// After a program ended with an error: a driver of its own beside it (`.sys`), which Windows
/// would have loaded into its kernel. Linux has no place for one.
pub fn own_driver(exe: &Path) -> Option<String> {
    let dir = exe.parent()?;
    let mut found: Vec<String> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .take(2000)
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("sys")))
        .filter(|e| PeInfo::from_file(e.path()).is_ok_and(|pe| pe.subsystem == PeSubsystem::Native && matches!(pe.arch, PeArch::X64 | PeArch::X86 | PeArch::Arm64)))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_pe::builder::PeBuilder;

    fn put(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let p = dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        p
    }

    fn old(sign: &[u8]) -> Vec<u8> {
        let mut v = vec![0u8; 0x200];
        v[..2].copy_from_slice(b"MZ");
        v[0x18] = 0x40;
        v[0x3C] = 0x80;
        v[0x80..0x80 + sign.len()].copy_from_slice(sign);
        v
    }

    #[test]
    fn knows_the_launchers_of_anti_cheats() {
        let mut pe = PeInfo::parse(&PeBuilder::new_x64_gui().build()).unwrap();
        assert!(!is_anticheat_launcher(&pe));
        for (name, launcher) in [("BattlEye Launcher", true), ("EasyAntiCheat Launcher", true), ("My EasyAntiCheat Launcher", false)] {
            pe.product = Some(name.into());
            assert_eq!(is_anticheat_launcher(&pe), launcher, "{name}");
        }
    }

    /// A program with another machine, subsystem or flags in its header.
    fn patched(machine: Option<u16>, subsystem: Option<u16>, flags: u16) -> Vec<u8> {
        let mut v = PeBuilder::new_x64_gui().build();
        let at = u32::from_le_bytes(v[0x3C..0x40].try_into().unwrap()) as usize;
        if let Some(m) = machine {
            v[at + 4..at + 6].copy_from_slice(&m.to_le_bytes());
        }
        if let Some(s) = subsystem {
            v[at + 92..at + 94].copy_from_slice(&s.to_le_bytes());
        }
        let old = u16::from_le_bytes(v[at + 22..at + 24].try_into().unwrap());
        v[at + 22..at + 24].copy_from_slice(&(old | flags).to_le_bytes());
        v
    }

    #[test]
    fn told_by_the_header() {
        let d = tempfile::tempdir().unwrap();
        let c = d.path().join("drive_c");
        let see = |name: &str, data: &[u8], machine| trouble_on(&put(&c, &format!("App/{name}"), data), &c, machine, Modules::default());
        let good = patched(None, None, 0);
        for m in ["x86_64", "aarch64"] {
            assert_eq!(see("a.exe", &good, m), None);
            assert_eq!(see("a.exe", &patched(Some(0x014C), None, 0), m), None);
            assert_eq!(see("a.exe", &patched(Some(0x01C4), None, 0), m), Some(Trouble::Processor("ARM")));
        }
        assert_eq!(see("a.exe", &patched(Some(0xAA64), None, 0), "x86_64"), Some(Trouble::Processor("ARM64")));
        assert_eq!(see("a.exe", &patched(Some(0xAA64), None, 0), "aarch64"), None);
        assert_eq!(see("a.exe", &old(b"NE"), "x86_64"), Some(Trouble::Bits16));
        let mut dos = old(b"");
        (dos[0x18], dos[0x3C]) = (0x1C, 0);
        assert_eq!(see("a.exe", &dos, "x86_64"), Some(Trouble::Dos));
        assert_eq!(see("a.com", b"\xB4\x09\xCD\x21", "x86_64"), Some(Trouble::Dos));
        assert_eq!(see("a.exe", b"<html>", "x86_64"), Some(Trouble::Damaged));
        assert_eq!(see("a.exe", b"", "x86_64"), Some(Trouble::Damaged));
        assert_eq!(see("a.sys", &patched(None, Some(1), 0), "x86_64"), Some(Trouble::Driver));
        assert_eq!(see("a.dll", &patched(None, None, 0x2000), "x86_64"), Some(Trouble::Library));
    }

    #[test]
    fn anti_cheat_without_linux() {
        let d = tempfile::tempdir().unwrap();
        let c = d.path().join("drive_c");
        let pe = patched(None, None, 0);
        let games = c.join("Program Files (x86)/Steam/steamapps/common");
        let with = |p: &str, eac, battleye| trouble_on(&games.join(p), &c, "x86_64", Modules { eac, battleye });
        let see = |p: &str| with(p, true, true);
        for g in ["Off", "On", "None", "Ea", "Be"] {
            put(&games, &format!("{g}/Bin/Win64/game.exe"), &pe);
        }
        put(&games, "Off/EasyAntiCheat/EasyAntiCheat_EOS_Setup.exe", &pe);
        put(&games, "On/EasyAntiCheat/EasyAntiCheat_Setup.exe", &pe);
        put(&games, "On/Game_Data/Plugins/x86_64/easyanticheat_x64.so", b"\x7fELF");
        put(&games, "Ea/EAAntiCheat.GameServiceLauncher.exe", &pe);
        assert_eq!(see("Off/Bin/Win64/game.exe"), Some(Trouble::EacWithoutLinux));
        assert_eq!(see("On/Bin/Win64/game.exe"), None);
        assert_eq!(with("Off/Bin/Win64/game.exe", false, false), Some(Trouble::EacWithoutLinux));
        assert!(matches!(with("On/Bin/Win64/game.exe", false, true), Some(Trouble::NoModule("Easy Anti-Cheat", _))));
        put(&games, "Be/BattlEye/BELauncher.ini", b"[Launcher]");
        assert_eq!(see("Be/Bin/Win64/game.exe"), None);
        assert!(matches!(with("Be/Bin/Win64/game.exe", true, false), Some(Trouble::NoModule("BattlEye", _))));
        // The game beside it does not count.
        assert_eq!(see("None/Bin/Win64/game.exe"), None);
        assert_eq!(see("Ea/Bin/Win64/game.exe"), Some(Trouble::KernelAntiCheat("EA anticheat")));
        assert!(!Trouble::EacWithoutLinux.is_final() && Trouble::Bits16.is_final());
        // A program among downloads is alone.
        put(&c, "Users/User/Downloads/EasyAntiCheat_Setup.exe", &pe);
        let one = put(&c, "Users/User/Downloads/tool.exe", &pe);
        assert_eq!(trouble_on(&one, &c, "x86_64", Modules::default()), None);
    }

    #[test]
    fn a_driver_beside_the_program() {
        let d = tempfile::tempdir().unwrap();
        let exe = put(d.path(), "a.exe", &patched(None, None, 0));
        put(d.path(), "notes.sys", b"text");
        assert_eq!(own_driver(&exe), None);
        put(d.path(), "Low.sys", &patched(None, Some(1), 0));
        assert_eq!(own_driver(&exe).as_deref(), Some("Low.sys"));
    }

    #[test]
    fn who_wants_to_change_the_system() {
        let with = |level: &str| {
            let m = format!("<assembly><requestedExecutionLevel level=\"{level}\"/></assembly>");
            PeInfo::parse(&PeBuilder::new_x64_gui().with_manifest(&m).build()).unwrap()
        };
        let asks = |pe: &PeInfo| changes_the_system(TargetKind::Executable, Some(pe));
        assert!(asks(&with("requireAdministrator")) && asks(&with("highestAvailable")));
        let mut own = with("asInvoker");
        own.installer_kind = Some(favor_pe::InstallerKind::Nsis);
        assert!(!asks(&own));
        own.manifest = None;
        assert!(asks(&own));
        assert!(!asks(&PeInfo::parse(&patched(None, None, 0)).unwrap()));
        let adds = |n: &str, a: &[&str]| installs(TargetKind::Executable, Some(&own), Path::new(n), &a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(adds("/a/Setup.exe", &["/S"]) && !adds("/a/unins000.exe", &[]) && !adds("/a/Setup.exe", &["/uninstall"]));
        assert!(changes_the_system(TargetKind::MsiInstaller, None) && !changes_the_system(TargetKind::BatchScript, None));
    }
}
