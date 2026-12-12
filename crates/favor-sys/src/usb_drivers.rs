//! Windows drivers for USB devices (task 58.4): which installed, standard or newly given INF
//! drivers fit a device, ranked the way Windows ranks them, and installing one from a file,
//! folder or archive into drive C:.
//!
//! Matching: the device's hardware IDs (`USB\VID_v&PID_p&REV_r`, `USB\VID_v&PID_p`,
//! `USB\VID_v&PID_p&MI_nn` per interface) come before its compatible IDs
//! (`USB\Class_cc&SubClass_ss&Prot_pp`, `USB\Class_cc&SubClass_ss`, `USB\Class_cc`); among equal
//! matches the newer `DriverVer` wins.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::usb::decode_inf_text;

/// Drivers that come with FavorOS (task 58.5).
pub const STANDARD_DIR: &str = "/usr/share/favor/windows-drivers";

/// Where a driver comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Put there by a Windows program (the manufacturer's installer).
    Installed,
    /// Installed from a file in Settings (`oemN.inf`): can be removed there.
    FromFile,
    /// Part of FavorOS.
    Standard,
}

/// A Windows driver that fits a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinDriver {
    pub inf: PathBuf,
    pub name: String,
    pub provider: String,
    pub version: String,
    /// `yyyy-mm-dd` (from `DriverVer`), empty when unknown.
    pub date: String,
    pub signed: bool,
    /// Matched one of the device's hardware IDs (not only its class).
    pub exact: bool,
    /// Lower is better (Windows' rank: hardware IDs first, most specific first).
    pub rank: u32,
    pub origin: Origin,
}

/// One parsed INF file.
#[derive(Debug, Clone, Default)]
pub struct Inf {
    pub provider: String,
    pub version: String,
    pub date: String,
    pub catalog: String,
    /// (description, hardware or compatible ID in lower case)
    pub models: Vec<(String, String)>,
    /// Files the package needs (`[SourceDisksFiles*]`): name and subdirectory.
    pub files: Vec<(String, String)>,
}

fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => return &line[..i],
            _ => {}
        }
    }
    line
}

/// INF sections: lower-case name → lines.
fn sections(text: &str) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let mut cur = String::new();
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            cur = name.trim().to_ascii_lowercase();
            out.entry(cur.clone()).or_default();
        } else if !cur.is_empty() {
            out.entry(cur.clone()).or_default().push(line.to_string());
        }
    }
    out
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_string()
}

fn key_value(line: &str) -> Option<(String, String)> {
    let (k, v) = line.split_once('=')?;
    Some((k.trim().to_string(), v.trim().to_string()))
}

/// Replaces `%token%` with its `[Strings]` value.
fn expand(s: &str, strings: &HashMap<String, String>) -> String {
    let t = s.trim();
    if let Some(key) = t.strip_prefix('%').and_then(|k| k.strip_suffix('%')) {
        if let Some(v) = strings.get(&key.to_ascii_lowercase()) {
            return v.clone();
        }
    }
    unquote(t)
}

/// `mm/dd/yyyy` → `yyyy-mm-dd`.
fn iso_date(s: &str) -> String {
    let p: Vec<&str> = s.trim().split('/').collect();
    match p.as_slice() {
        [m, d, y] if y.len() == 4 => format!("{y}-{:0>2}-{:0>2}", m, d),
        _ => String::new(),
    }
}

pub fn parse_inf(text: &str) -> Inf {
    let secs = sections(text);
    let mut strings = HashMap::new();
    // English strings first, then the neutral ones win.
    for name in ["strings.0409", "strings"] {
        for l in secs.get(name).into_iter().flatten() {
            if let Some((k, v)) = key_value(l) {
                strings.insert(k.to_ascii_lowercase(), unquote(&v));
            }
        }
    }
    let mut inf = Inf::default();
    for l in secs.get("version").into_iter().flatten() {
        let Some((k, v)) = key_value(l) else { continue };
        match k.to_ascii_lowercase().as_str() {
            "provider" => inf.provider = expand(&v, &strings),
            "driverver" => {
                let mut parts = v.splitn(2, ',');
                inf.date = iso_date(parts.next().unwrap_or_default());
                inf.version = parts.next().map(unquote).unwrap_or_default();
            }
            "catalogfile.ntamd64" => inf.catalog = unquote(&v),
            "catalogfile" if inf.catalog.is_empty() => inf.catalog = unquote(&v),
            _ => {}
        }
    }
    // [Manufacturer]: %Mfg% = Section[, NTamd64[.x], ...] → [Section.NTamd64...] or [Section].
    for l in secs.get("manufacturer").into_iter().flatten() {
        let Some((_, v)) = key_value(l) else { continue };
        let mut parts = v.split(',').map(|p| p.trim().to_string());
        let Some(base) = parts.next().map(|b| unquote(&b)) else { continue };
        let decorations: Vec<String> = parts.filter(|p| !p.is_empty()).collect();
        let mut names: Vec<String> = decorations
            .iter()
            .filter(|d| d.to_ascii_lowercase().starts_with("ntamd64") || d.eq_ignore_ascii_case("nt"))
            .map(|d| format!("{base}.{d}").to_ascii_lowercase())
            .collect();
        if decorations.is_empty() {
            names.push(base.to_ascii_lowercase());
        }
        for name in names {
            for m in secs.get(&name).into_iter().flatten() {
                let Some((desc, rest)) = key_value(m) else { continue };
                let desc = expand(&desc, &strings);
                // install-section, hwid, compatible ids...
                for id in rest.split(',').skip(1) {
                    let id = unquote(id).to_ascii_lowercase();
                    if !id.is_empty() {
                        inf.models.push((desc.clone(), id));
                    }
                }
            }
        }
    }
    for name in ["sourcedisksfiles", "sourcedisksfiles.amd64"] {
        for l in secs.get(name).into_iter().flatten() {
            let (file, rest) = match key_value(l) {
                Some((f, r)) => (unquote(&f), r),
                None => (unquote(l), String::new()),
            };
            // disk-id[, subdir[, size]]
            let sub = rest.split(',').nth(1).map(unquote).unwrap_or_default();
            if !file.is_empty() && !inf.files.iter().any(|(f, _)| f.eq_ignore_ascii_case(&file)) {
                inf.files.push((file, sub));
            }
        }
    }
    inf
}

pub fn read_inf(path: &Path) -> Option<Inf> {
    fs::read(path).ok().map(|b| parse_inf(&decode_inf_text(&b)))
}

/// The IDs Windows would give a connected device: hardware IDs (most specific first), then
/// compatible IDs. All lower case.
pub fn device_ids(sys_root: &Path, sys_name: &str) -> (Vec<String>, Vec<String>) {
    let dir = sys_root.join(sys_name);
    let rd = |f: &str| fs::read_to_string(dir.join(f)).map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    let (vid, pid, rev) = (rd("idVendor"), rd("idProduct"), rd("bcdDevice"));
    let base = format!("usb\\vid_{vid}&pid_{pid}");
    let mut hw = vec![format!("{base}&rev_{rev}"), base.clone()];
    let mut compat = Vec::new();
    let mut ifaces = 0;
    if let Ok(entries) = fs::read_dir(sys_root) {
        let prefix = format!("{sys_name}:");
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with(&prefix))
            .collect();
        names.sort();
        for n in names {
            let i = sys_root.join(&n);
            let r = |f: &str| fs::read_to_string(i.join(f)).map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
            ifaces += 1;
            let num = r("bInterfaceNumber");
            hw.push(format!("{base}&mi_{num}"));
            let (c, s, p) = (r("bInterfaceClass"), r("bInterfaceSubClass"), r("bInterfaceProtocol"));
            for id in [
                format!("usb\\class_{c}&subclass_{s}&prot_{p}"),
                format!("usb\\class_{c}&subclass_{s}"),
                format!("usb\\class_{c}"),
            ] {
                if !compat.contains(&id) {
                    compat.push(id);
                }
            }
        }
    }
    // A composite device is the composite driver's (usbccgp); its interfaces' class drivers
    // load under it, one per function.
    if ifaces > 1 {
        compat.insert(0, "usb\\composite".into());
    }
    (hw, compat)
}

fn infs_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("inf")))
        .collect();
    v.sort();
    v
}

fn match_inf(path: &Path, hw: &[String], compat: &[String], origin: Origin) -> Option<WinDriver> {
    let inf = read_inf(path)?;
    let mut best: Option<(u32, bool, String)> = None;
    for (desc, id) in &inf.models {
        let hit = hw
            .iter()
            .position(|h| h == id)
            .map(|i| (i as u32, true))
            .or_else(|| compat.iter().position(|c| c == id).map(|i| (100 + i as u32, false)));
        if let Some((rank, exact)) = hit {
            if best.as_ref().is_none_or(|b| rank < b.0) {
                best = Some((rank, exact, desc.clone()));
            }
        }
    }
    let (rank, exact, name) = best?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let signed = !inf.catalog.is_empty()
        && (dir.join(&inf.catalog).exists() || path.with_extension("cat").exists());
    Some(WinDriver {
        inf: path.to_path_buf(),
        name,
        provider: inf.provider,
        version: inf.version,
        date: inf.date,
        signed,
        exact,
        rank,
        origin,
    })
}

fn is_from_file(inf: &Path) -> bool {
    inf.with_extension("favor").exists()
}

/// Drivers in drive C: and in FavorOS that fit the device, best first.
pub fn candidates(drive_c: &Path, standard: &Path, hw: &[String], compat: &[String]) -> Vec<WinDriver> {
    let mut out: Vec<WinDriver> = Vec::new();
    let mut standard_matches: Vec<WinDriver> = Vec::new();
    for p in infs_in(standard) {
        standard_matches.extend(match_inf(&p, hw, compat, Origin::Standard));
    }
    for p in infs_in(&drive_c.join("windows/inf")) {
        let from_file = is_from_file(&p);
        let origin = if from_file { Origin::FromFile } else { Origin::Installed };
        if let Some(drv) = match_inf(&p, hw, compat, origin) {
            // Wine's SetupCopyOEMInfW copies standard FavorOS drivers into C:\windows\inf\oemN.inf
            // when PnP binds a device; don't list those copies alongside Origin::Standard.
            let dup_of_standard = !from_file
                && drv.provider.eq_ignore_ascii_case("FavorOS")
                && standard_matches.iter().any(|s| s.name == drv.name);
            if !dup_of_standard {
                out.push(drv);
            }
        }
    }
    out.extend(standard_matches);
    out.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| b.date.cmp(&a.date)).then_with(|| a.inf.cmp(&b.inf)));
    out
}

/// Every INF inside `path`: an `.inf`, a folder (searched through), or an archive / self-extracting
/// installer (`.zip`, `.cab`, `.7z`, `.exe`, `.msi`, unpacked with 7-Zip into `scratch`).
pub fn find_infs(path: &Path, scratch: &Path) -> Result<Vec<PathBuf>, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    let dir = if path.is_dir() {
        path.to_path_buf()
    } else if ext == "inf" {
        return Ok(vec![path.to_path_buf()]);
    } else {
        let _ = fs::remove_dir_all(scratch);
        fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
        let seven = ["/usr/bin/7z", "/usr/lib/7zip/7z", "/usr/bin/7za"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .ok_or("7-Zip is missing")?;
        let ok = Command::new(seven)
            .arg("x")
            .arg("-y")
            .arg(format!("-o{}", scratch.display()))
            .arg(path)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok {
            return Err("cannot unpack".into());
        }
        scratch.to_path_buf()
    };
    let mut found = Vec::new();
    walk(&dir, 0, &mut found);
    found.sort();
    Ok(found)
}

fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, depth + 1, out);
        } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("inf")) {
            out.push(p);
        }
    }
}

/// Finds `name` next to the INF (or in `sub`, or anywhere below it), any letter case.
fn source_file(dir: &Path, sub: &str, name: &str) -> Option<PathBuf> {
    let direct = |d: &Path| -> Option<PathBuf> {
        fs::read_dir(d).ok()?.flatten().map(|e| e.path()).find(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
    };
    if !sub.is_empty() {
        if let Some(p) = direct(&dir.join(sub.replace('\\', "/"))) {
            return Some(p);
        }
    }
    direct(dir).or_else(|| {
        let mut all = Vec::new();
        walk_files(dir, 0, &mut all);
        all.into_iter()
            .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name)))
    })
}

fn walk_files(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk_files(&p, depth + 1, out);
        } else {
            out.push(p);
        }
    }
}

/// Installs the driver package of `inf` into drive C: the way `pnputil /add-driver` does: the
/// whole package goes to `DriverStore\FileRepository`, the INF to `windows\inf\oemN.inf` (with
/// its catalog), and the driver files to `system32\drivers` (`.sys`) or `system32`.
/// Returns the new `oemN.inf`.
pub fn install(inf_path: &Path, drive_c: &Path) -> Result<PathBuf, String> {
    let inf = read_inf(inf_path).ok_or("cannot read the INF file")?;
    if inf.models.is_empty() {
        return Err("the INF file has no 64-bit (NTamd64) devices".into());
    }
    let src_dir = inf_path.parent().unwrap_or(Path::new("."));
    let mut missing = Vec::new();
    let mut files = Vec::new();
    for (name, sub) in &inf.files {
        match source_file(src_dir, sub, name) {
            Some(p) => files.push((name.clone(), p)),
            None => missing.push(name.clone()),
        }
    }
    if !missing.is_empty() {
        return Err(format!("files missing next to the INF: {}", missing.join(", ")));
    }
    let win = drive_c.join("windows");
    let inf_dir = win.join("inf");
    fs::create_dir_all(&inf_dir).map_err(|e| e.to_string())?;
    let stem = inf_path.file_stem().and_then(|s| s.to_str()).unwrap_or("driver").to_ascii_lowercase();
    let store = win.join("system32/DriverStore/FileRepository").join(format!("{stem}.inf_amd64_favor"));
    let _ = fs::remove_dir_all(&store);
    fs::create_dir_all(&store).map_err(|e| e.to_string())?;
    copy_tree(src_dir, &store)?;

    let n = (1..10000).find(|n| !inf_dir.join(format!("oem{n}.inf")).exists()).ok_or("too many drivers")?;
    let oem = inf_dir.join(format!("oem{n}.inf"));
    fs::copy(inf_path, &oem).map_err(|e| e.to_string())?;
    if !inf.catalog.is_empty() {
        if let Some(cat) = source_file(src_dir, "", &inf.catalog) {
            let _ = fs::copy(cat, oem.with_extension("cat"));
        }
    }
    let sys32 = win.join("system32");
    for (name, src) in files {
        let lower = name.to_ascii_lowercase();
        let dest = if lower.ends_with(".sys") {
            sys32.join("drivers")
        } else if lower.ends_with(".inf") || lower.ends_with(".cat") {
            continue;
        } else {
            sys32.clone()
        };
        fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        fs::copy(&src, dest.join(&lower)).map_err(|e| format!("{name}: {e}"))?;
    }
    // Marks it as installed from Settings (removable there) and where it came from.
    let _ = fs::write(
        oem.with_extension("favor"),
        format!("source={}\nstore={}\n", inf_path.display(), store.display()),
    );
    Ok(oem)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    for e in fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
        let p = e.path();
        let dest = to.join(e.file_name());
        if p.is_dir() {
            fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            copy_tree(&p, &dest)?;
        } else {
            fs::copy(&p, &dest).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Removes a driver installed from a file in Settings (its `oemN.inf`, catalog and package).
pub fn remove(oem: &Path) -> Result<(), String> {
    let marker = oem.with_extension("favor");
    let info = fs::read_to_string(&marker).map_err(|_| "this driver was not installed from Settings".to_string())?;
    if let Some(store) = info.lines().find_map(|l| l.strip_prefix("store=")) {
        let store = PathBuf::from(store);
        if store.to_string_lossy().contains("DriverStore") {
            let _ = fs::remove_dir_all(store);
        }
    }
    let _ = fs::remove_file(oem.with_extension("cat"));
    let _ = fs::remove_file(oem.with_extension("PNF"));
    let _ = fs::remove_file(&marker);
    fs::remove_file(oem).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const INF: &str = r#"
[Version]
Signature="$WINDOWS NT$"
Provider=%Mfg%
CatalogFile.NTamd64=razer.cat
DriverVer=03/07/2024,6.2.9200.17   ; build

[Manufacturer]
%Mfg%=Razer,NTx86,NTamd64

[Razer.NTx86]
%Old%=Old_Install, USB\VID_1532&PID_0084

[Razer.NTamd64]
%Mouse%=Mouse_Install, USB\VID_1532&PID_0084&MI_00, USB\Class_03
%Any%=Any_Install, USB\Class_03&SubClass_01

[SourceDisksFiles]
rzmouse.sys = 1,,
rzhelper.dll = 1,bin

[Strings]
Mfg="Razer Inc"
Mouse="Razer DeathAdder"
Any="Razer HID"
Old="Old"
"#;

    #[test]
    fn parses_amd64_models_strings_and_version() {
        let inf = parse_inf(INF);
        assert_eq!(inf.provider, "Razer Inc");
        assert_eq!(inf.date, "2024-03-07");
        assert_eq!(inf.version, "6.2.9200.17");
        assert_eq!(inf.catalog, "razer.cat");
        assert!(inf.models.contains(&("Razer DeathAdder".into(), "usb\\vid_1532&pid_0084&mi_00".into())));
        assert!(inf.models.contains(&("Razer DeathAdder".into(), "usb\\class_03".into())));
        assert!(!inf.models.iter().any(|(d, _)| d == "Old"));
        assert_eq!(inf.files, vec![("rzmouse.sys".into(), String::new()), ("rzhelper.dll".into(), "bin".into())]);
    }

    #[test]
    fn ranks_hardware_ids_before_compatible_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let c = tmp.path().join("drive_c");
        fs::create_dir_all(c.join("windows/inf")).unwrap();
        fs::write(c.join("windows/inf/oem1.inf"), INF).unwrap();
        fs::write(c.join("windows/inf/oem1.favor"), "").unwrap();
        let std_dir = tmp.path().join("std");
        fs::create_dir_all(&std_dir).unwrap();
        fs::write(
            std_dir.join("hid.inf"),
            "[Manufacturer]\n%M%=Std\n[Std]\n%H%=Hid, USB\\Class_03&SubClass_01&Prot_02\n[Strings]\nM=FavorOS\nH=HID device\n",
        )
        .unwrap();
        let hw = vec![
            "usb\\vid_1532&pid_0084&rev_0200".to_string(),
            "usb\\vid_1532&pid_0084".to_string(),
            "usb\\vid_1532&pid_0084&mi_00".to_string(),
        ];
        let compat = vec!["usb\\class_03&subclass_01&prot_02".to_string(), "usb\\class_03".to_string()];
        let found = candidates(&c, &std_dir, &hw, &compat);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "Razer DeathAdder");
        assert!(found[0].exact);
        assert_eq!(found[0].origin, Origin::FromFile);
        assert_eq!(found[1].name, "HID device");
        assert!(!found[1].exact);
        assert_eq!(found[1].origin, Origin::Standard);
    }

    #[test]
    fn installs_package_and_removes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("pkg");
        fs::create_dir_all(pkg.join("bin")).unwrap();
        fs::write(pkg.join("razer.inf"), INF).unwrap();
        fs::write(pkg.join("razer.cat"), "cat").unwrap();
        fs::write(pkg.join("RZMOUSE.SYS"), "sys").unwrap();
        fs::write(pkg.join("bin/rzhelper.dll"), "dll").unwrap();
        let c = tmp.path().join("drive_c");
        let oem = install(&pkg.join("razer.inf"), &c).unwrap();
        assert_eq!(oem, c.join("windows/inf/oem1.inf"));
        assert!(c.join("windows/inf/oem1.cat").exists());
        assert!(c.join("windows/system32/drivers/rzmouse.sys").exists());
        assert!(c.join("windows/system32/rzhelper.dll").exists());
        remove(&oem).unwrap();
        assert!(!oem.exists());
        assert!(!c.join("windows/system32/DriverStore/FileRepository/razer.inf_amd64_favor").exists());

        fs::remove_file(pkg.join("RZMOUSE.SYS")).unwrap();
        assert!(install(&pkg.join("razer.inf"), &c).unwrap_err().contains("rzmouse.sys"));
    }

    #[test]
    fn standard_set_fits_hid_composite_and_vendor_devices() {
        let std_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../os-builder/windows-drivers");
        let none = Path::new("/nonexistent");
        let hw = vec!["usb\\vid_1532&pid_0084".to_string()];
        let pick = |compat: &[&str]| {
            let c: Vec<String> = compat.iter().map(|s| s.to_string()).collect();
            candidates(none, &std_dir, &hw, &c).into_iter().map(|d| d.name).collect::<Vec<_>>()
        };
        assert_eq!(pick(&["usb\\class_03&subclass_01&prot_02", "usb\\class_03"]), ["USB Input Device"]);
        assert_eq!(pick(&["usb\\class_ff"]), ["WinUSB (generic driver for vendor-specific devices)"]);
        let both = pick(&["usb\\composite", "usb\\class_03"]);
        assert_eq!(both, ["USB Composite Device", "USB Input Device"]);
        let inf = read_inf(&std_dir.join("winusb.inf")).unwrap();
        assert_eq!(inf.files, vec![("winusb.sys".to_string(), String::new())]);
        assert_eq!(inf.provider, "FavorOS");
    }
}
