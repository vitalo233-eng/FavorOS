//! `org.freedesktop.systemd1` on the system bus: programs that manage their services from their
//! own window (LACT, Cockpit, VPN clients …) talk to systemd this way, not through `systemctl`.
//! The calls end in the same `daemon::handle`, with the same rights (`auth.rs`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::Duration;

use zbus::blocking::{fdo::DBusProxy, Connection, MessageIterator};
use zbus::message::{Header, Type};
use zbus::names::BusName;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};
use zbus::Message;

use crate::auth;
use crate::daemon::{self, Shared};
use crate::unit::{self, Kind, Restart};

const NAME: &str = "org.freedesktop.systemd1";
const ROOT: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const PROPS: &str = "org.freedesktop.DBus.Properties";

static CHANGES: Mutex<Option<Sender<String>>> = Mutex::new(None);
static JOBS: AtomicU32 = AtomicU32::new(0);

type Props = HashMap<&'static str, Value<'static>>;
/// Error name and text.
type Refusal = (&'static str, String);

/// A service changed its state. Called with the manager locked, so it only leaves a note.
pub fn changed(name: &str) {
    if let Ok(g) = CHANGES.lock() {
        if let Some(tx) = g.as_ref() {
            let _ = tx.send(name.to_string());
        }
    }
}

/// Serves the bus for as long as the manager runs; the bus may come later or start anew.
pub fn serve(sh: Shared) {
    std::thread::spawn(move || {
        let mut said = false;
        loop {
            if let Err(e) = session(&sh) {
                if !said {
                    eprintln!("[favor-svc] {NAME}: {e}");
                }
                said = true;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn session(sh: &Shared) -> zbus::Result<()> {
    let conn = Connection::system()?;
    // Listens before the name is taken, so no call gets lost.
    let calls = MessageIterator::from(&conn);
    conn.request_name(NAME)?;
    println!("[favor-svc] {NAME} на системной шине");
    let (tx, rx) = channel::<String>();
    if let Ok(mut g) = CHANGES.lock() {
        *g = Some(tx);
    }
    let (c2, sh2) = (conn.clone(), sh.clone());
    std::thread::spawn(move || {
        for n in rx {
            let i = info(&sh2, &n);
            let (path, none) = (unit_path(&i.id), Vec::<&str>::new());
            let mut p = unit_props(&i);
            p.retain(|k, _| matches!(*k, "ActiveState" | "SubState" | "StateChangeTimestamp"));
            let _ = c2.emit_signal(None::<BusName>, &path, PROPS, "PropertiesChanged", &(UNIT, p, &none));
            let mut p = service_props(&i);
            p.retain(|k, _| matches!(*k, "MainPID" | "Result"));
            let _ = c2.emit_signal(None::<BusName>, &path, PROPS, "PropertiesChanged", &(SERVICE, p, &none));
        }
    });
    for m in calls {
        let m = m?;
        if m.message_type() != Type::MethodCall {
            continue;
        }
        let (c, sh) = (conn.clone(), sh.clone());
        // An answer may wait for the person at the prompt; the others do not wait with it.
        std::thread::spawn(move || {
            let h = m.header();
            if let Err((name, text)) = answer(&c, &sh, &m, &h) {
                let _ = c.reply_error(&h, name, &text);
            }
        });
    }
    Ok(())
}

// ---------------------------------------------------------------- names

fn escape(id: &str) -> String {
    let mut o = String::new();
    for (i, b) in id.bytes().enumerate() {
        if b.is_ascii_alphabetic() || (b.is_ascii_digit() && i > 0) {
            o.push(b as char);
        } else {
            o.push_str(&format!("_{b:02x}"));
        }
    }
    o
}

fn unescape(s: &str) -> Option<String> {
    let (b, mut o, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        if b[i] == b'_' {
            o.push(u8::from_str_radix(std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?, 16).ok()?);
            i += 3;
        } else {
            o.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(o).ok()
}

/// `foo` → `foo.service`; names with another type stay.
fn full(name: &str) -> String {
    if name.ends_with(".service") || unit::other_type(name).is_some() {
        name.to_string()
    } else {
        format!("{name}.service")
    }
}

fn unit_path(id: &str) -> OwnedObjectPath {
    ObjectPath::try_from(format!("{ROOT}/unit/{}", escape(id))).map(Into::into).unwrap_or_default()
}

fn no_path() -> OwnedObjectPath {
    ObjectPath::from_static_str_unchecked("/").into()
}

/// `*` and `?`, as in `systemctl list-units 'ssh*'`.
fn matches(pat: &[u8], s: &[u8]) -> bool {
    match (pat.first(), s.first()) {
        (None, None) => true,
        (Some(b'*'), _) => matches(&pat[1..], s) || (!s.is_empty() && matches(pat, &s[1..])),
        (Some(b'?'), Some(_)) => matches(&pat[1..], &s[1..]),
        (Some(a), Some(b)) if a == b => matches(&pat[1..], &s[1..]),
        _ => false,
    }
}

fn any_match(pats: &[String], s: &str) -> bool {
    // A pattern from another program: long ones would take for ever to match.
    pats.is_empty() || pats.iter().any(|p| p.len() < 128 && p.matches('*').count() < 6 && matches(p.as_bytes(), s.as_bytes()))
}

// ---------------------------------------------------------------- what is known of a unit

struct Info {
    id: String,
    unit: Option<unit::Unit>,
    load: &'static str,
    active: &'static str,
    sub: &'static str,
    file_state: &'static str,
    pid: u32,
    since: u64,
    result: String,
}

fn info(sh: &Shared, name: &str) -> Info {
    let short = unit::normalize(name);
    let mut i = Info {
        id: full(&short),
        unit: None,
        load: "not-found",
        active: "inactive",
        sub: "dead",
        file_state: "",
        pid: 0,
        since: 0,
        result: "success".into(),
    };
    if unit::other_type(&short) == Some("target") {
        (i.load, i.active, i.sub, i.file_state) = ("loaded", "active", "active", "static");
        return i;
    }
    if let Some((u, st, sub)) = daemon::state_of(sh, &short) {
        (i.load, i.active, i.sub, i.file_state) = ("loaded", st.word(), sub, daemon::enable_state(&u));
        let (pid, since, result) = daemon::runtime(sh, &short);
        i.pid = pid;
        i.since = since;
        if !result.is_empty() {
            i.result = result;
        }
        i.unit = Some(u);
    }
    i
}

fn unit_props(i: &Info) -> Props {
    let u = i.unit.as_ref();
    let none = || Value::from(Vec::<String>::new());
    let mut p: Props = HashMap::from([
        ("Id", Value::from(i.id.clone())),
        ("Names", Value::from(vec![i.id.clone()])),
        ("Description", Value::from(u.map_or_else(|| i.id.clone(), |u| u.description.clone()))),
        ("LoadState", Value::from(i.load)),
        ("ActiveState", Value::from(i.active)),
        ("SubState", Value::from(i.sub)),
        ("FragmentPath", Value::from(u.filter(|u| !u.is_builtin()).map_or_else(String::new, |u| u.path.display().to_string()))),
        ("UnitFileState", Value::from(i.file_state)),
        ("UnitFilePreset", Value::from("disabled")),
        ("Following", Value::from("")),
        ("SourcePath", Value::from("")),
        ("CanStart", Value::from(u.is_some_and(|u| !u.is_builtin()))),
        ("CanStop", Value::from(u.is_some_and(|u| !u.is_builtin()))),
        ("CanReload", Value::from(u.is_some_and(|u| !u.exec_reload.is_empty()))),
        ("CanIsolate", Value::from(false)),
        ("NeedDaemonReload", Value::from(false)),
        ("Transient", Value::from(false)),
        ("Job", Value::from((0u32, no_path()))),
        ("StateChangeTimestamp", Value::from(i.since)),
        ("ActiveEnterTimestamp", Value::from(if i.active == "active" { i.since } else { 0 })),
        ("InactiveEnterTimestamp", Value::from(if i.active == "active" { 0 } else { i.since })),
        ("WantedBy", Value::from(u.map(|u| u.wanted_by.clone()).unwrap_or_default())),
    ]);
    for k in ["Documentation", "Requires", "Wants", "After", "Before", "Conflicts", "PartOf", "BindsTo", "RequiredBy", "TriggeredBy", "Triggers", "DropInPaths"] {
        p.insert(k, none());
    }
    p
}

fn service_props(i: &Info) -> Props {
    let u = i.unit.as_ref();
    HashMap::from([
        (
            "Type",
            Value::from(match u.map(|u| u.kind) {
                Some(Kind::Forking) => "forking",
                Some(Kind::Oneshot) => "oneshot",
                _ => "simple",
            }),
        ),
        (
            "Restart",
            Value::from(match u.map(|u| u.restart) {
                Some(Restart::Always) => "always",
                Some(Restart::OnFailure) => "on-failure",
                _ => "no",
            }),
        ),
        ("MainPID", Value::from(i.pid)),
        ("ExecMainPID", Value::from(i.pid)),
        ("ControlPID", Value::from(0u32)),
        ("ExecMainStartTimestamp", Value::from(i.since)),
        ("Result", Value::from(i.result.clone())),
        ("StatusText", Value::from("")),
        ("RemainAfterExit", Value::from(u.is_some_and(|u| u.remain_after_exit))),
        ("User", Value::from(u.and_then(|u| u.user.clone()).unwrap_or_default())),
        ("Group", Value::from(u.and_then(|u| u.group.clone()).unwrap_or_default())),
        ("ControlGroup", Value::from(if i.pid > 0 { format!("/services/{}", i.id) } else { String::new() })),
        ("NRestarts", Value::from(0u32)),
        // «Not known», as systemd says it.
        ("MemoryCurrent", Value::from(u64::MAX)),
        ("CPUUsageNSec", Value::from(u64::MAX)),
    ])
}

fn manager_props() -> Props {
    HashMap::from([
        ("Version", Value::from("257")),
        ("Features", Value::from("")),
        ("Architecture", Value::from(if cfg!(target_arch = "aarch64") { "arm64" } else { "x86-64" })),
        ("Virtualization", Value::from("")),
        ("SystemState", Value::from("running")),
        ("Progress", Value::from(1.0f64)),
        ("Environment", Value::from(Vec::<String>::new())),
        ("UnitPath", Value::from(unit::search_dirs().iter().map(|d| d.display().to_string()).collect::<Vec<_>>())),
        ("DefaultTarget", Value::from("graphical.target")),
        ("NFailedUnits", Value::from(0u32)),
        ("NJobs", Value::from(0u32)),
    ])
}

// ---------------------------------------------------------------- calls

fn bad(e: impl std::fmt::Display) -> Refusal {
    ("org.freedesktop.DBus.Error.InvalidArgs", e.to_string())
}

fn unknown(what: &str) -> Refusal {
    ("org.freedesktop.DBus.Error.UnknownMethod", format!("Not supported by the FavorOS service manager: {what}"))
}

fn no_unit(id: &str) -> Refusal {
    ("org.freedesktop.systemd1.NoSuchUnit", format!("Unit {id} not found."))
}

fn caller(c: &Connection, h: &Header) -> Option<auth::Caller> {
    let who = BusName::from(h.sender()?.to_owned());
    let cred = DBusProxy::new(c).ok()?.get_connection_credentials(who).ok()?;
    Some(auth::Caller { uid: cred.unix_user_id()?, pid: cred.process_id()? })
}

/// Runs a verb of `systemctl` if the caller may.
fn run(c: &Connection, sh: &Shared, h: &Header, flags: &str, verb: &str, names: &[String]) -> Result<(), Refusal> {
    may(c, h, verb, names)?;
    perform(sh, flags, verb, names)
}

fn may(c: &Connection, h: &Header, verb: &str, names: &[String]) -> Result<(), Refusal> {
    let names: Vec<String> = names.iter().map(|n| unit::normalize(n)).collect();
    if caller(c, h).is_some_and(|w| auth::allowed(w, verb, &names, true)) {
        return Ok(());
    }
    Err(("org.freedesktop.DBus.Error.AccessDenied", daemon::denied().to_string()))
}

fn perform(sh: &Shared, flags: &str, verb: &str, names: &[String]) -> Result<(), Refusal> {
    match daemon::call(sh, flags, verb, names) {
        (_, 0) => Ok(()),
        (out, _) => Err(("org.freedesktop.DBus.Error.Failed", out.trim().to_string())),
    }
}

/// Start, stop … as systemd answers them: at once with a job, whose end comes as a signal.
fn job(c: &Connection, sh: &Shared, h: &Header, verb: &str, name: &str) -> Result<(), Refusal> {
    let i = info(sh, name);
    if i.load == "not-found" {
        return Err(no_unit(&i.id));
    }
    let target = i.unit.is_none();
    let names = [i.id.clone()];
    if !target {
        may(c, h, verb, &names)?;
    }
    let id = JOBS.fetch_add(1, Ordering::Relaxed) + 1;
    let path: OwnedObjectPath = ObjectPath::try_from(format!("{ROOT}/job/{id}")).map(Into::into).map_err(bad)?;
    let _ = c.emit_signal(None::<BusName>, ROOT, MANAGER, "JobNew", &(id, &path, &i.id));
    c.reply(h, &path).map_err(bad)?;
    let ok = target || perform(sh, "", verb, &names).is_ok();
    let end = if ok { "done" } else { "failed" };
    let _ = c.emit_signal(None::<BusName>, ROOT, MANAGER, "JobRemoved", &(id, &path, &i.id, end));
    Ok(())
}

type Change = (String, String, String);

/// Turns the services on or off at start-up; the changes as systemd reports them.
fn enable(c: &Connection, sh: &Shared, h: &Header, on: bool, files: &[String]) -> Result<Vec<Change>, Refusal> {
    for f in files {
        // A unit somebody keeps elsewhere is not taken over: only its name, from the known folders.
        if info(sh, f).load == "not-found" {
            return Err(("org.freedesktop.DBus.Error.FileNotFound", format!("Unit file {} does not exist.", full(f))));
        }
    }
    let services: Vec<String> = files.iter().filter(|f| unit::other_type(f).is_none()).cloned().collect();
    if !services.is_empty() {
        run(c, sh, h, "", if on { "enable" } else { "disable" }, &services)?;
        let _ = c.emit_signal(None::<BusName>, ROOT, MANAGER, "UnitFilesChanged", &());
    }
    Ok(services
        .iter()
        .map(|f| {
            let i = info(sh, f);
            let link = format!("/etc/systemd/system/multi-user.target.wants/{}", i.id);
            let file = i.unit.map(|u| u.path.display().to_string()).unwrap_or_default();
            if on { ("symlink".to_string(), link, file) } else { ("unlink".to_string(), link, String::new()) }
        })
        .collect())
}

type Row = (String, String, String, String, String, String, OwnedObjectPath, u32, String, OwnedObjectPath);

fn row(i: &Info) -> Row {
    let d = i.unit.as_ref().map_or_else(|| i.id.clone(), |u| u.description.clone());
    let s = |x: &str| x.to_string();
    (i.id.clone(), d, s(i.load), s(i.active), s(i.sub), String::new(), unit_path(&i.id), 0, String::new(), no_path())
}

fn rows(sh: &Shared, states: &[String], pats: &[String]) -> Vec<Row> {
    let all = daemon::unit_files();
    all.iter()
        .map(|n| info(sh, n))
        .filter(|i| states.is_empty() || states.iter().any(|s| s == i.active || s == i.sub || s == i.load))
        .filter(|i| any_match(pats, &i.id))
        .map(|i| row(&i))
        .collect()
}

fn files(sh: &Shared, states: &[String], pats: &[String]) -> Vec<(String, String)> {
    daemon::unit_files()
        .iter()
        .map(|n| info(sh, n))
        .filter(|i| states.is_empty() || states.iter().any(|s| s == i.file_state))
        .filter(|i| any_match(pats, &i.id))
        .map(|i| (i.unit.as_ref().map_or_else(|| i.id.clone(), |u| u.path.display().to_string()), i.file_state.to_string()))
        .collect()
}

fn answer(c: &Connection, sh: &Shared, m: &Message, h: &Header) -> Result<(), Refusal> {
    let path = h.path().map(|p| p.to_string()).unwrap_or_default();
    let iface = h.interface().map(|i| i.to_string()).unwrap_or_default();
    let member = h.member().map(|i| i.to_string()).unwrap_or_default();
    let at = path.strip_prefix(&format!("{ROOT}/unit/")).map(|e| unescape(e).ok_or_else(|| no_unit(e))).transpose()?;
    if at.is_none() && path != ROOT && iface != "org.freedesktop.DBus.Introspectable" && iface != "org.freedesktop.DBus.Peer" {
        return Err(("org.freedesktop.DBus.Error.UnknownObject", format!("Unknown object '{path}'.")));
    }
    let body = m.body();
    macro_rules! args {
        ($t:ty) => {
            body.deserialize::<$t>().map_err(bad)?
        };
    }
    macro_rules! reply {
        ($v:expr) => {
            c.reply(h, &$v).map_err(bad)
        };
    }
    match (iface.as_str(), at) {
        ("org.freedesktop.DBus.Peer", _) => match member.as_str() {
            "Ping" => reply!(()),
            "GetMachineId" => reply!(std::fs::read_to_string("/etc/machine-id").unwrap_or_default().trim()),
            _ => Err(unknown(&member)),
        },
        ("org.freedesktop.DBus.Introspectable", at) if member == "Introspect" => reply!(introspect(&path, at.is_some())),
        (PROPS, at) => {
            let i = at.map(|id| info(sh, &id));
            let of = |iface: &str| -> Option<Props> {
                match (iface, &i) {
                    (MANAGER, None) => Some(manager_props()),
                    (UNIT, Some(i)) => Some(unit_props(i)),
                    (SERVICE, Some(i)) => Some(service_props(i)),
                    ("", None) => Some(manager_props()),
                    ("", Some(i)) => {
                        let mut p = unit_props(i);
                        p.extend(service_props(i));
                        Some(p)
                    }
                    _ => None,
                }
            };
            let wrong = |w: &str| ("org.freedesktop.DBus.Error.UnknownInterface", format!("Unknown interface {w}."));
            match member.as_str() {
                "Get" => {
                    let (w, key) = args!((String, String));
                    let v = of(&w).ok_or_else(|| wrong(&w))?.remove(key.as_str());
                    reply!(v.ok_or_else(|| ("org.freedesktop.DBus.Error.UnknownProperty", format!("Unknown property {key}.")))?)
                }
                "GetAll" => {
                    let w = args!(String);
                    reply!(of(&w).ok_or_else(|| wrong(&w))?)
                }
                _ => Err(("org.freedesktop.DBus.Error.PropertyReadOnly", "Read only.".into())),
            }
        }
        (UNIT | "", Some(id)) => match verb_of(&member) {
            Some(v) => job(c, sh, h, v, &id),
            None if member == "ResetFailed" => {
                run(c, sh, h, "", "reset-failed", &[id])?;
                reply!(())
            }
            None => Err(unknown(&member)),
        },
        (MANAGER | "", None) => {
            if let Some(v) = member.strip_suffix("Unit").and_then(verb_of) {
                let (name, _mode) = args!((String, String));
                return job(c, sh, h, v, &name);
            }
            match member.as_str() {
                "GetUnit" => {
                    let i = info(sh, &args!(String));
                    if i.load == "not-found" {
                        return Err(no_unit(&i.id));
                    }
                    reply!(unit_path(&i.id))
                }
                "LoadUnit" => reply!(unit_path(&info(sh, &args!(String)).id)),
                "GetUnitByPID" => {
                    let pid = args!(u32);
                    let all = daemon::unit_files();
                    let i = all.iter().map(|n| info(sh, n)).find(|i| i.pid != 0 && i.pid == pid);
                    reply!(unit_path(&i.ok_or_else(|| ("org.freedesktop.systemd1.NoUnitForPID", format!("PID {pid} does not belong to any loaded unit.")))?.id))
                }
                "GetUnitFileState" => {
                    let i = info(sh, &args!(String));
                    if i.load == "not-found" {
                        return Err(("org.freedesktop.DBus.Error.FileNotFound", format!("Unit file {} does not exist.", i.id)));
                    }
                    reply!(i.file_state)
                }
                "ListUnits" => reply!(rows(sh, &[], &[])),
                "ListUnitsFiltered" => reply!(rows(sh, &args!(Vec<String>), &[])),
                "ListUnitsByPatterns" => {
                    let (s, p) = args!((Vec<String>, Vec<String>));
                    reply!(rows(sh, &s, &p))
                }
                "ListUnitsByNames" => reply!(args!(Vec<String>).iter().map(|n| row(&info(sh, n))).collect::<Vec<_>>()),
                "ListUnitFiles" => reply!(files(sh, &[], &[])),
                "ListUnitFilesByPatterns" => {
                    let (s, p) = args!((Vec<String>, Vec<String>));
                    reply!(files(sh, &s, &p))
                }
                "ListJobs" => reply!(Vec::<(u32, String, String, String, OwnedObjectPath, OwnedObjectPath)>::new()),
                "EnableUnitFiles" | "ReenableUnitFiles" => {
                    let (f, _runtime, _force) = args!((Vec<String>, bool, bool));
                    reply!((true, enable(c, sh, h, true, &f)?))
                }
                "DisableUnitFiles" => {
                    let (f, _runtime) = args!((Vec<String>, bool));
                    reply!(enable(c, sh, h, false, &f)?)
                }
                "EnableUnitFilesWithFlags" => {
                    let (f, _flags) = args!((Vec<String>, u64));
                    reply!((true, enable(c, sh, h, true, &f)?))
                }
                "DisableUnitFilesWithFlags" => {
                    let (f, _flags) = args!((Vec<String>, u64));
                    reply!(enable(c, sh, h, false, &f)?)
                }
                // systemctl of systemd 254 and later; the flag tells whether there is an [Install].
                "DisableUnitFilesWithFlagsAndInstallInfo" => {
                    let (f, _flags) = args!((Vec<String>, u64));
                    reply!((true, enable(c, sh, h, false, &f)?))
                }
                "Reload" | "Reexecute" => {
                    run(c, sh, h, "", "daemon-reload", &[])?;
                    reply!(())
                }
                "ResetFailedUnit" => {
                    run(c, sh, h, "", "reset-failed", &[args!(String)])?;
                    reply!(())
                }
                "ResetFailed" => {
                    run(c, sh, h, "", "reset-failed", &[])?;
                    reply!(())
                }
                "Subscribe" | "Unsubscribe" => reply!(()),
                "GetDefaultTarget" => reply!("graphical.target"),
                _ => Err(unknown(&member)),
            }
        }
        _ => Err(unknown(&format!("{iface}.{member}"))),
    }
}

fn verb_of(member: &str) -> Option<&'static str> {
    Some(match member {
        "Start" => "start",
        "Stop" => "stop",
        "Restart" => "restart",
        "TryRestart" => "try-restart",
        "Reload" => "reload",
        "ReloadOrRestart" | "ReloadOrTryRestart" => "reload-or-restart",
        _ => return None,
    })
}

fn introspect(path: &str, is_unit: bool) -> String {
    let mut o = String::from(
        "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>\n",
    );
    // method name, in, out
    let iface = |o: &mut String, name: &str, methods: &[(&str, &[&str], &[&str])], signals: &[(&str, &[&str])], props: &Props| {
        *o += &format!(" <interface name=\"{name}\">\n");
        let arg = |t: &str, d: &str| format!("   <arg type=\"{t}\"{d}/>\n");
        for (m, i, r) in methods {
            *o += &format!("  <method name=\"{m}\">\n");
            *o += &i.iter().map(|t| arg(t, " direction=\"in\"")).collect::<String>();
            *o += &r.iter().map(|t| arg(t, " direction=\"out\"")).collect::<String>();
            *o += "  </method>\n";
        }
        for (s, a) in signals {
            *o += &format!("  <signal name=\"{s}\">\n{}  </signal>\n", a.iter().map(|t| arg(t, "")).collect::<String>());
        }
        let mut p: Vec<_> = props.iter().map(|(k, v)| (*k, v.value_signature().to_string())).collect();
        p.sort();
        for (k, t) in p {
            *o += &format!("  <property name=\"{k}\" type=\"{t}\" access=\"read\"/>\n");
        }
        *o += " </interface>\n";
    };
    let none = Props::new();
    if is_unit || path == ROOT {
        iface(&mut o, PROPS, &[("Get", &["s", "s"], &["v"]), ("GetAll", &["s"], &["a{sv}"])], &[("PropertiesChanged", &["s", "a{sv}", "as"])], &none);
        iface(&mut o, "org.freedesktop.DBus.Introspectable", &[("Introspect", &[], &["s"])], &[], &none);
    }
    if is_unit {
        let i = Info { id: "x.service".into(), unit: None, load: "", active: "", sub: "", file_state: "", pid: 0, since: 0, result: String::new() };
        let j: (&[&str], &[&str]) = (&["s"], &["o"]);
        let m = ["Start", "Stop", "Reload", "Restart", "TryRestart", "ReloadOrRestart", "ReloadOrTryRestart"].map(|n| (n, j.0, j.1));
        iface(&mut o, UNIT, &m, &[], &unit_props(&i));
        iface(&mut o, SERVICE, &[], &[], &service_props(&i));
    } else if path == ROOT {
        const JOB: (&[&str], &[&str]) = (&["s", "s"], &["o"]);
        const ROWS: &[&str] = &["a(ssssssouso)"];
        const CH: &str = "a(sss)";
        let mut m: Vec<(&str, &[&str], &[&str])> = ["StartUnit", "StopUnit", "ReloadUnit", "RestartUnit", "TryRestartUnit", "ReloadOrRestartUnit", "ReloadOrTryRestartUnit"]
            .map(|n| (n, JOB.0, JOB.1))
            .to_vec();
        m.extend_from_slice(&[
            ("GetUnit", &["s"], &["o"]),
            ("LoadUnit", &["s"], &["o"]),
            ("GetUnitByPID", &["u"], &["o"]),
            ("GetUnitFileState", &["s"], &["s"]),
            ("ListUnits", &[], ROWS),
            ("ListUnitsFiltered", &["as"], ROWS),
            ("ListUnitsByPatterns", &["as", "as"], ROWS),
            ("ListUnitsByNames", &["as"], ROWS),
            ("ListUnitFiles", &[], &["a(ss)"]),
            ("ListUnitFilesByPatterns", &["as", "as"], &["a(ss)"]),
            ("ListJobs", &[], &["a(usssoo)"]),
            ("EnableUnitFiles", &["as", "b", "b"], &["b", CH]),
            ("ReenableUnitFiles", &["as", "b", "b"], &["b", CH]),
            ("DisableUnitFiles", &["as", "b"], &[CH]),
            ("EnableUnitFilesWithFlags", &["as", "t"], &["b", CH]),
            ("DisableUnitFilesWithFlags", &["as", "t"], &[CH]),
            ("DisableUnitFilesWithFlagsAndInstallInfo", &["as", "t"], &["b", CH]),
            ("Reload", &[], &[]),
            ("Reexecute", &[], &[]),
            ("ResetFailed", &[], &[]),
            ("ResetFailedUnit", &["s"], &[]),
            ("Subscribe", &[], &[]),
            ("Unsubscribe", &[], &[]),
            ("GetDefaultTarget", &[], &["s"]),
        ]);
        let s: &[(&str, &[&str])] = &[("JobNew", &["u", "o", "s"]), ("JobRemoved", &["u", "o", "s", "s"]), ("UnitFilesChanged", &[])];
        iface(&mut o, MANAGER, &m, s, &manager_props());
        o += " <node name=\"unit\"/>\n";
    } else if let Some(next) = ROOT.strip_prefix(path.trim_end_matches('/')).and_then(|r| r.strip_prefix('/')) {
        o += &format!(" <node name=\"{}\"/>\n", next.split('/').next().unwrap_or_default());
    } else if path == format!("{ROOT}/unit") {
        for n in daemon::unit_files() {
            o += &format!(" <node name=\"{}\"/>\n", escape(&full(&n)));
        }
    }
    o + "</node>\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_names_survive_the_object_path() {
        assert_eq!(escape("lactd.service"), "lactd_2eservice");
        assert_eq!(escape("7zip@a-b.service"), "_37zip_40a_2db_2eservice");
        for n in ["lactd.service", "7zip@a-b.service", "день.service"] {
            assert_eq!(unescape(&escape(n)).as_deref(), Some(n));
        }
        assert_eq!(unescape("a_2"), None);
        assert_eq!(unescape("a_é"), None);
        assert_eq!(full("lactd"), "lactd.service");
        assert_eq!(full("x.target"), "x.target");
    }

    #[test]
    fn patterns() {
        assert!(any_match(&[], "a") && any_match(&["la*.ser?ice".into()], "lactd.service"));
        assert!(!any_match(&["la*".into()], "cups.service"));
    }

    #[test]
    fn states_are_systemds_words() {
        assert_eq!(daemon::State::Deactivating.word(), "deactivating");
        let x = introspect(ROOT, false);
        assert!(x.contains("\"StartUnit\"") && x.contains("<property name=\"Version\" type=\"s\""));
        assert!(introspect("/org", false).contains("<node name=\"freedesktop\"/>"));
    }
}
