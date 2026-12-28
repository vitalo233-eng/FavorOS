//! systemd `.service` units: search path, drop-ins, templates (`name@inst`), specifiers and
//! the `ExecStart=` command-line syntax. Only what a service supervisor needs is kept.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Simple,
    Forking,
    Oneshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    No,
    Always,
    OnFailure,
}

/// One command of `ExecStart=` and friends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub argv: Vec<String>,
    /// `-` prefix: a non-zero exit is not a failure.
    pub ignore_failure: bool,
}

#[derive(Debug, Clone)]
pub struct Unit {
    /// Name without `.service` (`cups`, `getty@tty1`).
    pub name: String,
    pub path: PathBuf,
    pub description: String,
    pub kind: Kind,
    pub exec_start: Vec<Cmd>,
    pub exec_start_pre: Vec<Cmd>,
    pub exec_start_post: Vec<Cmd>,
    pub exec_stop: Vec<Cmd>,
    pub exec_reload: Vec<Cmd>,
    pub restart: Restart,
    pub restart_sec: f64,
    pub user: Option<String>,
    pub group: Option<String>,
    pub env: Vec<(String, String)>,
    pub env_files: Vec<(PathBuf, bool)>,
    pub workdir: Option<PathBuf>,
    pub pid_file: Option<PathBuf>,
    pub remain_after_exit: bool,
    /// RuntimeDirectory= / StateDirectory= / CacheDirectory= / LogsDirectory= as absolute paths.
    pub dirs: Vec<PathBuf>,
    pub wanted_by: Vec<String>,
    /// ConditionPathExists= (without negation): a device service waits for them.
    pub need_paths: Vec<PathBuf>,
    /// Started by favor-init itself; only the status is shown (process name to look for).
    pub builtin_proc: Option<String>,
    /// The unit comes from a package in a distro box (favor-box): it runs inside that box.
    pub box_name: Option<String>,
}

pub fn boxes_root() -> PathBuf {
    favor_config::favor_root().join("boxes")
}

/// Ready distro boxes: (name, root file system).
pub fn boxes() -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = fs::read_dir(boxes_root())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.path().join(".partial").exists() && e.path().join("rootfs/etc/os-release").exists())
        .map(|e| (e.file_name().to_string_lossy().to_string(), e.path().join("rootfs")))
        .collect();
    v.sort();
    v
}

/// Units a box shipped with (its own base system): never started on the host's behalf.
fn baseline(box_dir: &Path) -> Vec<String> {
    let f = box_dir.join(".baseline-units");
    if !f.exists() {
        // A box made before baselines existed: what it has now counts as its base system.
        let _ = fs::write(&f, wanted_in(&box_dir.join("rootfs")).join("\n"));
    }
    fs::read_to_string(f).unwrap_or_default().lines().map(String::from).collect()
}

/// Services enabled inside boxes by installed packages (`*.wants` links the distro's
/// scripts create), minus the box's base system.
pub fn box_wanted_units() -> Vec<String> {
    let mut out = vec![];
    for (_, root) in boxes() {
        let base = baseline(root.parent().unwrap_or(&root));
        out.extend(wanted_in(&root).into_iter().filter(|n| !base.contains(n) && !favor_config::services::never_from_box(n)));
    }
    out.sort();
    out.dedup();
    out
}

/// `*.wants/*.service` names in a root file system.
pub fn wanted_in(root: &Path) -> Vec<String> {
    let mut v = vec![];
    for e in fs::read_dir(root.join("etc/systemd/system")).into_iter().flatten().flatten() {
        if !e.file_name().to_string_lossy().ends_with(".wants") {
            continue;
        }
        for u in fs::read_dir(e.path()).into_iter().flatten().flatten() {
            let n = u.file_name().to_string_lossy().to_string();
            if let Some(s) = n.strip_suffix(".service") {
                if !s.ends_with('@') && !s.contains('@') {
                    v.push(s.to_string());
                }
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Where unit files are looked up, highest priority first (host, then the boxes).
pub fn search_dirs() -> Vec<PathBuf> {
    let mut v = host_dirs();
    for (_, root) in boxes() {
        for d in ["etc/systemd/system", "usr/lib/systemd/system", "lib/systemd/system"] {
            v.push(root.join(d));
        }
    }
    v
}

fn host_dirs() -> Vec<PathBuf> {
    vec![
        favor_config::favor_root().join("system").join("services"),
        PathBuf::from("/etc/systemd/system"),
        PathBuf::from("/run/systemd/system"),
        PathBuf::from("/usr/local/lib/systemd/system"),
        PathBuf::from("/usr/lib/systemd/system"),
        PathBuf::from("/lib/systemd/system"),
        PathBuf::from("/usr/lib/favoros/services"),
    ]
}

/// Services of the machine's own hardware (touch screen processing, charging, …): they come with
/// the image and start by themselves once everything they need (`ConditionPathExists=`) is there.
pub const DEVICE_TARGET: &str = "favor-device.target";

pub fn device_units() -> Vec<Unit> {
    device_units_in(Path::new("/usr/lib/favoros/services"))
}

fn device_units_in(dir: &Path) -> Vec<Unit> {
    let mut v: Vec<Unit> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".service").map(String::from))
        .filter_map(|n| load_from(&n, &[dir.to_path_buf()]))
        .filter(|u| u.wanted_by.iter().any(|w| w == DEVICE_TARGET))
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// Services favor-init starts on its own (shown by `systemctl status`, not controlled).
pub const BUILTIN: &[(&str, &str, &str)] = &[
    ("sshd", "Удалённый вход (SSH, dropbear)", "dropbear"),
    ("cups", "Печать (CUPS)", "cupsd"),
    ("avahi-daemon", "Обнаружение устройств в сети (Avahi)", "avahi-daemon"),
    ("dbus", "Системная шина D-Bus", "dbus-daemon"),
    ("bluetooth", "Bluetooth", "bluetoothd"),
    ("udev", "Менеджер устройств (udev)", "udevd"),
    ("pipewire", "Звук (PipeWire)", "pipewire"),
    ("wireplumber", "Звуковые устройства (WirePlumber)", "wireplumber"),
    ("pipewire-pulse", "Звук для PulseAudio-программ", "pipewire-pulse"),
    ("favor-comp", "Графическая оболочка FavorOS", "favor-comp"),
];

/// The description of a built-in service (`ru` from `BUILTIN`) in the current language.
fn builtin_description<'a>(name: &str, ru: &'a str) -> &'a str {
    use favor_config::i18n::pick;
    match name {
        "sshd" => pick("Удалённый вход (SSH, dropbear)", "Remote login (SSH, dropbear)", "Віддалений вхід (SSH, dropbear)"),
        "cups" => pick("Печать (CUPS)", "Printing (CUPS)", "Друк (CUPS)"),
        "avahi-daemon" => pick("Обнаружение устройств в сети (Avahi)", "Network device discovery (Avahi)", "Виявлення пристроїв у мережі (Avahi)"),
        "dbus" => pick("Системная шина D-Bus", "D-Bus system bus", "Системна шина D-Bus"),
        "udev" => pick("Менеджер устройств (udev)", "Device manager (udev)", "Менеджер пристроїв (udev)"),
        "pipewire" => pick("Звук (PipeWire)", "Sound (PipeWire)", "Звук (PipeWire)"),
        "wireplumber" => pick("Звуковые устройства (WirePlumber)", "Sound devices (WirePlumber)", "Звукові пристрої (WirePlumber)"),
        "pipewire-pulse" => pick("Звук для PulseAudio-программ", "Sound for PulseAudio programs", "Звук для PulseAudio-програм"),
        "favor-comp" => pick("Графическая оболочка FavorOS", "FavorOS graphical shell", "Графічна оболонка FavorOS"),
        _ => ru,
    }
}

/// Common other names for the built-in services.
pub fn alias(name: &str) -> &str {
    match name {
        "ssh" | "dropbear" | "openssh" | "openssh-server" => "sshd",
        "cupsd" | "cups-browsed" => "cups",
        "avahi" => "avahi-daemon",
        "dbus-daemon" | "messagebus" => "dbus",
        "bluetoothd" => "bluetooth",
        "systemd-udevd" | "udevd" => "udev",
        "display-manager" | "gdm" | "sddm" | "lightdm" => "favor-comp",
        _ => name,
    }
}

/// `foo.service` → `foo`; other unit types are kept with their suffix.
pub fn normalize(name: &str) -> String {
    let n = name.trim();
    let n = n.strip_suffix(".service").unwrap_or(n);
    alias(n).to_string()
}

/// Unit types we accept as no-ops (targets) or refuse (timers, sockets …).
pub fn other_type(name: &str) -> Option<&'static str> {
    for t in ["target", "timer", "socket", "mount", "path", "slice", "scope", "device", "swap", "automount"] {
        if name.ends_with(&format!(".{t}")) {
            return Some(match t {
                "target" => "target",
                "timer" => "timer",
                "socket" => "socket",
                _ => "other",
            });
        }
    }
    None
}

fn builtin(name: &str) -> Option<Unit> {
    let (n, d, p) = BUILTIN.iter().find(|(n, _, _)| *n == name)?;
    let mut u = Unit::empty(n, PathBuf::from(favor_config::i18n::pick("(встроенная служба FavorOS)", "(built-in FavorOS service)", "(вбудована служба FavorOS)")));
    u.description = builtin_description(n, d).to_string();
    u.builtin_proc = Some(p.to_string());
    Some(u)
}

impl Unit {
    fn empty(name: &str, path: PathBuf) -> Unit {
        Unit {
            name: name.to_string(),
            path,
            description: String::new(),
            kind: Kind::Simple,
            exec_start: vec![],
            exec_start_pre: vec![],
            exec_start_post: vec![],
            exec_stop: vec![],
            exec_reload: vec![],
            restart: Restart::No,
            restart_sec: 1.0,
            user: None,
            group: None,
            env: vec![],
            env_files: vec![],
            workdir: None,
            pid_file: None,
            remain_after_exit: false,
            dirs: vec![],
            wanted_by: vec![],
            need_paths: vec![],
            builtin_proc: None,
            box_name: None,
        }
    }

    pub fn is_builtin(&self) -> bool {
        self.builtin_proc.is_some()
    }
}

/// Finds and parses a unit by (normalized) name.
pub fn load(name: &str) -> Option<Unit> {
    load_from(name, &search_dirs())
}

pub fn load_from(name: &str, dirs: &[PathBuf]) -> Option<Unit> {
    // A name, never a way out of the unit folders to a file somebody else wrote.
    if name.is_empty() || name.contains(['/', '\n', '\0']) {
        return None;
    }
    let file = format!("{name}.service");
    // Template instance: foo@bar → foo@.service with %i = bar.
    let (template, instance) = match name.split_once('@') {
        Some((pre, inst)) if !inst.is_empty() => (Some(format!("{pre}@.service")), inst.to_string()),
        _ => (None, String::new()),
    };
    let path = dirs
        .iter()
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
        .or_else(|| template.as_ref().and_then(|t| dirs.iter().map(|d| d.join(t)).find(|p| p.is_file())));
    let Some(path) = path else { return builtin(name) };
    // A symlink to /dev/null is a masked unit.
    if fs::canonicalize(&path).is_ok_and(|p| p == Path::new("/dev/null")) {
        return None;
    }
    let mut text = fs::read_to_string(&path).ok()?;
    // Drop-ins: foo.service.d/*.conf (and the template's) in every search dir.
    let mut dropins: BTreeMap<String, PathBuf> = BTreeMap::new();
    for d in dirs.iter().rev() {
        for dd in [Some(format!("{file}.d")), template.as_ref().map(|t| format!("{t}.d"))].into_iter().flatten() {
            if let Ok(rd) = fs::read_dir(d.join(dd)) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().is_some_and(|x| x == "conf") {
                        dropins.insert(e.file_name().to_string_lossy().into(), p);
                    }
                }
            }
        }
    }
    for p in dropins.values() {
        text.push('\n');
        text.push_str(&fs::read_to_string(p).unwrap_or_default());
    }
    let mut u = parse(name, &instance, &text);
    // A unit from <boxes>/<box>/rootfs/… belongs to that box.
    if let Ok(rest) = path.strip_prefix(boxes_root()) {
        if let Some(b) = rest.components().next() {
            u.box_name = Some(b.as_os_str().to_string_lossy().to_string());
        }
    }
    u.path = path;
    Some(u)
}

/// All unit names available (host files, package services of the boxes, built-ins), sorted.
pub fn list_all() -> Vec<String> {
    let mut v: Vec<String> = BUILTIN.iter().map(|(n, _, _)| n.to_string()).collect();
    v.extend(box_wanted_units());
    for d in host_dirs() {
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if let Some(s) = n.strip_suffix(".service") {
                    if !s.ends_with('@') && e.path().is_file() {
                        v.push(s.to_string());
                    }
                }
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Services packages brought into the boxes, enabled or not, without the distribution's own base.
pub fn box_unit_files() -> Vec<String> {
    let mut v = vec![];
    for (_, root) in boxes() {
        let base = baseline(root.parent().unwrap_or(&root));
        for d in ["etc/systemd/system", "usr/lib/systemd/system", "lib/systemd/system"] {
            for e in fs::read_dir(root.join(d)).into_iter().flatten().flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                let Some(s) = n.strip_suffix(".service") else { continue };
                if !s.ends_with('@') && e.path().is_file() && !favor_config::services::never_from_box(s) && !base.iter().any(|b| b == s) {
                    v.push(s.to_string());
                }
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Specifiers: %n %N %p %i %I %t %S %C %L %h %u %%.
fn specifiers(s: &str, name: &str, instance: &str, user: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push_str(&format!("{name}.service")),
            Some('N') => out.push_str(name),
            Some('p') => out.push_str(name.split('@').next().unwrap_or(name)),
            Some('i') | Some('I') => out.push_str(instance),
            Some('t') => out.push_str("/run"),
            Some('S') => out.push_str("/var/lib"),
            Some('C') => out.push_str("/var/cache"),
            Some('L') => out.push_str("/var/log"),
            Some('h') => out.push_str(if user.is_empty() || user == "root" { "/root" } else { "/home" }),
            Some('u') => out.push_str(if user.is_empty() { "root" } else { user }),
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Splits a systemd command line into words (double/single quotes, backslash escapes).
pub fn split_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match (quote, c) {
            (None, ' ' | '\t') => {
                if has {
                    words.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                has = true;
            }
            (Some(q), _) if c == q => quote = None,
            (_, '\\') => {
                if let Some(n) = it.next() {
                    cur.push(match n {
                        'n' => '\n',
                        't' => '\t',
                        o => o,
                    });
                    has = true;
                }
            }
            _ => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        words.push(cur);
    }
    words
}

fn parse_cmd(v: &str) -> Option<Cmd> {
    let mut v = v.trim();
    let mut ignore_failure = false;
    // Prefixes: - (ignore failure), @ (argv0), + ! !! : (privileges / no env expansion).
    let mut argv0_override = false;
    while let Some(c) = v.chars().next() {
        match c {
            '-' => ignore_failure = true,
            '@' => argv0_override = true,
            '+' | '!' | ':' | '|' => {}
            _ => break,
        }
        v = &v[c.len_utf8()..];
    }
    let mut argv = split_words(v);
    if argv0_override && argv.len() >= 2 {
        argv.remove(1); // we cannot pass a different argv[0]; drop it
    }
    (!argv.is_empty()).then_some(Cmd { argv, ignore_failure })
}

fn yes(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "yes" | "true" | "1" | "on")
}

fn parse_secs(v: &str) -> f64 {
    let v = v.trim();
    let (num, mul) = if let Some(n) = v.strip_suffix("ms") {
        (n, 0.001)
    } else if let Some(n) = v.strip_suffix("min") {
        (n, 60.0)
    } else if let Some(n) = v.strip_suffix('s') {
        (n, 1.0)
    } else {
        (v, 1.0)
    };
    num.trim().parse::<f64>().map(|x| x * mul).unwrap_or(1.0)
}

/// Parses unit text (main file + drop-ins concatenated).
pub fn parse(name: &str, instance: &str, text: &str) -> Unit {
    let mut u = Unit::empty(name, PathBuf::new());
    // Join continuation lines.
    let mut lines: Vec<String> = Vec::new();
    let mut acc = String::new();
    for raw in text.lines() {
        let l = raw.trim_end();
        if let Some(stripped) = l.strip_suffix('\\') {
            acc.push_str(stripped);
            acc.push(' ');
            continue;
        }
        acc.push_str(l);
        lines.push(std::mem::take(&mut acc));
    }
    if !acc.is_empty() {
        lines.push(acc);
    }
    // First pass for User= (needed by %u / %h).
    let user_of = lines
        .iter()
        .filter_map(|l| l.trim().strip_prefix("User="))
        .last()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let mut section = String::new();
    let mut type_set = false;
    for l in lines {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if l.starts_with('[') && l.ends_with(']') {
            section = l[1..l.len() - 1].to_string();
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { continue };
        let k = k.trim();
        let v = specifiers(v.trim(), name, instance, &user_of);
        let list = |dst: &mut Vec<Cmd>, v: &str| {
            if v.is_empty() {
                dst.clear(); // empty assignment resets the list (drop-ins)
            } else if let Some(c) = parse_cmd(v) {
                dst.push(c);
            }
        };
        match (section.as_str(), k) {
            ("Unit", "Description") => u.description = v,
            ("Unit", "ConditionPathExists") if !v.starts_with('!') => u.need_paths.push(PathBuf::from(v.trim_start_matches('|'))),
            ("Service", "Type") => {
                type_set = true;
                u.kind = match v.as_str() {
                    "forking" => Kind::Forking,
                    "oneshot" => Kind::Oneshot,
                    _ => Kind::Simple, // simple, exec, notify, dbus, idle
                }
            }
            ("Service", "ExecStart") => list(&mut u.exec_start, &v),
            ("Service", "ExecStartPre") => list(&mut u.exec_start_pre, &v),
            ("Service", "ExecStartPost") => list(&mut u.exec_start_post, &v),
            ("Service", "ExecStop") => list(&mut u.exec_stop, &v),
            ("Service", "ExecReload") => list(&mut u.exec_reload, &v),
            ("Service", "Restart") => {
                u.restart = match v.as_str() {
                    "always" => Restart::Always,
                    "on-failure" | "on-abnormal" | "on-abort" | "on-watchdog" => Restart::OnFailure,
                    _ => Restart::No,
                }
            }
            ("Service", "RestartSec") => u.restart_sec = parse_secs(&v).max(0.1),
            ("Service", "User") => u.user = (!v.is_empty()).then_some(v),
            ("Service", "Group") => u.group = (!v.is_empty()).then_some(v),
            ("Service", "Environment") => {
                for w in split_words(&v) {
                    if let Some((a, b)) = w.split_once('=') {
                        u.env.push((a.to_string(), b.to_string()));
                    }
                }
            }
            ("Service", "EnvironmentFile") => {
                let (opt, p) = match v.strip_prefix('-') {
                    Some(p) => (true, p),
                    None => (false, v.as_str()),
                };
                u.env_files.push((PathBuf::from(p.trim()), opt));
            }
            ("Service", "WorkingDirectory") => {
                let p = v.trim_start_matches('-');
                u.workdir = Some(if p == "~" { PathBuf::from("/root") } else { PathBuf::from(p) });
            }
            ("Service", "PIDFile") => u.pid_file = Some(PathBuf::from(v)),
            ("Service", "RemainAfterExit") => u.remain_after_exit = yes(&v),
            ("Service", "RuntimeDirectory") => u.dirs.extend(v.split_whitespace().map(|d| Path::new("/run").join(d))),
            ("Service", "StateDirectory") => u.dirs.extend(v.split_whitespace().map(|d| Path::new("/var/lib").join(d))),
            ("Service", "CacheDirectory") => u.dirs.extend(v.split_whitespace().map(|d| Path::new("/var/cache").join(d))),
            ("Service", "LogsDirectory") => u.dirs.extend(v.split_whitespace().map(|d| Path::new("/var/log").join(d))),
            ("Install", "WantedBy") | ("Install", "RequiredBy") => u.wanted_by.extend(v.split_whitespace().map(String::from)),
            _ => {}
        }
    }
    // systemd: no Type= and no ExecStart= means oneshot.
    if !type_set && u.exec_start.is_empty() {
        u.kind = Kind::Oneshot;
    }
    if u.description.is_empty() {
        u.description = format!("{name}.service");
    }
    u
}

/// Reads `KEY=value` lines (with optional quotes) from an EnvironmentFile.
pub fn read_env_file(p: &Path) -> Option<Vec<(String, String)>> {
    let text = fs::read_to_string(p).ok()?;
    Some(
        text.lines()
            .filter_map(|l| {
                let l = l.trim();
                if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
                    return None;
                }
                let l = l.strip_prefix("export ").unwrap_or(l);
                let (k, v) = l.split_once('=')?;
                let v = v.trim();
                let v = v
                    .strip_prefix('"')
                    .and_then(|x| x.strip_suffix('"'))
                    .or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
                    .unwrap_or(v);
                Some((k.trim().to_string(), v.to_string()))
            })
            .collect(),
    )
}

/// `$VAR` / `${VAR}` in command arguments.
pub fn expand(argv: &[String], env: &[(String, String)]) -> Vec<String> {
    let get = |k: &str| env.iter().rev().find(|(a, _)| a == k).map(|(_, b)| b.clone()).unwrap_or_default();
    let mut out = Vec::new();
    for a in argv {
        // A lone "$VAR" splits into words; "${VAR}" stays one word.
        if let Some(k) = a.strip_prefix('$').filter(|k| !k.starts_with('{') && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
            out.extend(get(k).split_whitespace().map(String::from));
            continue;
        }
        let mut s = String::new();
        let mut rest = a.as_str();
        while let Some(i) = rest.find("${") {
            s.push_str(&rest[..i]);
            match rest[i + 2..].find('}') {
                Some(j) => {
                    s.push_str(&get(&rest[i + 2..i + 2 + j]));
                    rest = &rest[i + 3 + j..];
                }
                None => {
                    s.push_str(&rest[i..]);
                    rest = "";
                }
            }
        }
        s.push_str(rest);
        out.push(s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_services_wait_for_their_paths() {
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join("touch.service"),
            "[Unit]\nConditionPathExists=/dev/a\nConditionPathExists=!/dev/b\n[Service]\nExecStart=/bin/true\n[Install]\nWantedBy=favor-device.target\n",
        )
        .unwrap();
        fs::write(d.path().join("other.service"), "[Service]\nExecStart=/bin/true\n[Install]\nWantedBy=multi-user.target\n").unwrap();
        let v = device_units_in(d.path());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].name, "touch");
        assert_eq!(v[0].need_paths, [PathBuf::from("/dev/a")]);
    }

    #[test]
    fn parses_typical_unit() {
        let u = parse(
            "nginx",
            "",
            "[Unit]\nDescription=A high performance web server\n[Service]\nType=forking\nPIDFile=/run/nginx.pid\n\
             ExecStartPre=/usr/sbin/nginx -t -q -g 'daemon on; master_process on;'\nExecStart=/usr/sbin/nginx -g 'daemon on; master_process on;'\n\
             ExecReload=-/usr/sbin/nginx -s reload\nRestart=on-failure\nEnvironment=\"A=1\" B=2\n[Install]\nWantedBy=multi-user.target\n",
        );
        assert_eq!(u.kind, Kind::Forking);
        assert_eq!(u.exec_start[0].argv, vec!["/usr/sbin/nginx", "-g", "daemon on; master_process on;"]);
        assert!(u.exec_reload[0].ignore_failure);
        assert_eq!(u.restart, Restart::OnFailure);
        assert_eq!(u.env, vec![("A".into(), "1".into()), ("B".into(), "2".into())]);
        assert_eq!(u.wanted_by, vec!["multi-user.target"]);
        assert_eq!(u.pid_file.as_deref(), Some(Path::new("/run/nginx.pid")));
    }

    #[test]
    fn templates_dropins_and_specifiers() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("getty@.service"), "[Service]\nExecStart=/sbin/agetty %I 38400\nRuntimeDirectory=getty-%i\n").unwrap();
        fs::create_dir(d.path().join("getty@.service.d")).unwrap();
        fs::write(d.path().join("getty@.service.d/x.conf"), "[Service]\nExecStart=\nExecStart=/bin/echo %n\n").unwrap();
        let u = load_from("getty@tty2", &[d.path().to_path_buf()]).unwrap();
        assert_eq!(u.exec_start.len(), 1);
        assert_eq!(u.exec_start[0].argv, vec!["/bin/echo", "getty@tty2.service"]);
        assert_eq!(u.dirs, vec![PathBuf::from("/run/getty-tty2")]);
    }

    #[test]
    fn names_and_builtins() {
        assert_eq!(normalize("ssh.service"), "sshd");
        assert_eq!(normalize("nginx"), "nginx");
        assert_eq!(other_type("multi-user.target"), Some("target"));
        assert!(load_from("cups", &[]).unwrap().is_builtin());
        assert!(load_from("nope", &[]).is_none());
    }

    #[test]
    fn expands_variables() {
        let env = vec![("OPTS".to_string(), "-a -b".to_string()), ("P".to_string(), "x y".to_string())];
        let argv = vec!["prog".to_string(), "$OPTS".to_string(), "--p=${P}".to_string()];
        assert_eq!(expand(&argv, &env), vec!["prog", "-a", "-b", "--p=x y"]);
        let f = tempfile::NamedTempFile::new().unwrap();
        fs::write(f.path(), "# c\nexport A=\"1 2\"\nB='3'\nC=4\n").unwrap();
        assert_eq!(read_env_file(f.path()).unwrap().len(), 3);
    }

    #[test]
    fn oneshot_without_execstart() {
        let u = parse("x", "", "[Service]\nRemainAfterExit=yes\n");
        assert_eq!(u.kind, Kind::Oneshot);
        assert!(u.remain_after_exit);
    }
}

#[cfg(test)]
mod box_tests {
    use super::*;

    #[test]
    fn base_services_never_run_from_boxes() {
        assert!(favor_config::services::never_from_box("systemd-networkd"));
        assert!(favor_config::services::never_from_box("getty"));
        assert!(!favor_config::services::never_from_box("nginx"));
        assert!(favor_config::services::never_from_box("grub-initrd-fallback") && favor_config::services::never_from_box("nvmefc-boot-connections"));
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("etc/systemd/system/multi-user.target.wants");
        fs::create_dir_all(&w).unwrap();
        fs::write(w.join("nginx.service"), "").unwrap();
        fs::write(w.join("getty@tty1.service"), "").unwrap();
        assert_eq!(wanted_in(d.path()), vec!["nginx"]);
    }
}
