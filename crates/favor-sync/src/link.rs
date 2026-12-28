//! Sending the file through Device Link: the service that connects the person's devices.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A paired device that is connected now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub fingerprint: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sending {
    /// The other device asks its person.
    Asks,
    Goes,
    Arrived,
    Failed,
}

/// The service runs as the person, its socket is in their runtime folder.
pub fn socket() -> PathBuf {
    if let Some(p) = std::env::var_os("FAVOR_LINK_SOCK").filter(|p| !p.is_empty()) {
        return p.into();
    }
    // SAFETY: always safe.
    let me = unsafe { libc::geteuid() };
    let uid = if me == 0 { favor_config::session_account().map_or(me, |a| a.1) } else { me };
    PathBuf::from(format!("/run/user/{uid}/favor-link.sock"))
}

fn call(socket: &Path, cmd: &str, args: Value) -> Result<Value, String> {
    let io = |e: std::io::Error| e.to_string();
    let mut s = UnixStream::connect(socket).map_err(io)?;
    s.set_read_timeout(Some(Duration::from_secs(10))).map_err(io)?;
    s.set_write_timeout(Some(Duration::from_secs(5))).map_err(io)?;
    let mut line = json!({ "cmd": cmd, "args": args }).to_string();
    line.push('\n');
    s.write_all(line.as_bytes()).map_err(io)?;
    let mut answer = String::new();
    BufReader::new(s.take(4 << 20)).read_line(&mut answer).map_err(io)?;
    let mut v: Value = serde_json::from_str(&answer).map_err(|e| e.to_string())?;
    if v["ok"].as_bool() == Some(true) {
        Ok(v["data"].take())
    } else {
        Err(v["error"].as_str().unwrap_or("?").to_string())
    }
}

pub fn devices(socket: &Path) -> Vec<Device> {
    let v = call(socket, "devices", json!({})).unwrap_or(Value::Null);
    v["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["paired"].as_bool() == Some(true) && d["connected"].as_bool() == Some(true))
        .filter_map(|d| Some(Device { fingerprint: d["fingerprint"].as_str()?.into(), name: d["name"].as_str()?.chars().filter(|c| !c.is_control()).take(60).collect() }))
        .collect()
}

/// Begins sending; the answer is the number to ask [`state`] about.
pub fn send(socket: &Path, to: &Device, file: &Path) -> Result<String, String> {
    let path = file.to_str().ok_or("path")?;
    let v = call(socket, "send_files", json!({ "peer": to.fingerprint, "paths": [path] }))?;
    v["transfer_id"].as_str().map(str::to_string).ok_or_else(|| "?".into())
}

pub fn state(socket: &Path, id: &str) -> Result<Sending, String> {
    let v = call(socket, "transfers", json!({}))?;
    let t = v["transfers"].as_array().into_iter().flatten().find(|t| t["transfer_id"].as_str() == Some(id));
    Ok(match t.and_then(|t| t["state"].as_str()) {
        Some("pending_accept") => Sending::Asks,
        Some("completed") => Sending::Arrived,
        Some("waiting" | "running") => Sending::Goes,
        _ => Sending::Failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn talks_with_the_service() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sock");
        assert!(devices(&p).is_empty());
        let l = UnixListener::bind(&p).unwrap();
        let t = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for answer in [
                r#"{"ok":true,"data":{"devices":[{"fingerprint":"aa","name":"Tab \"let\"","paired":true,"connected":true},{"fingerprint":"bb","name":"Phone","paired":true,"connected":false},{"fingerprint":"cc","name":"Stranger","paired":false,"connected":true}]}}"#,
                r#"{"ok":true,"data":{"transfer_id":"t1"}}"#,
                r#"{"ok":true,"data":{"transfers":[{"transfer_id":"t0","state":"failed"},{"transfer_id":"t1","state":"pending_accept"}]}}"#,
                r#"{"ok":false,"error":"not_connected"}"#,
            ] {
                let (s, _) = l.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&s).read_line(&mut line).unwrap();
                asked.push(serde_json::from_str::<Value>(&line).unwrap());
                (&s).write_all(format!("{answer}\n").as_bytes()).unwrap();
            }
            asked
        });
        let list = devices(&p);
        assert_eq!(list, [Device { fingerprint: "aa".into(), name: "Tab \"let\"".into() }]);
        assert_eq!(send(&p, &list[0], Path::new("/tmp/a \"b\".favorsync")).unwrap(), "t1");
        assert_eq!(state(&p, "t1").unwrap(), Sending::Asks);
        assert_eq!(state(&p, "t1").unwrap_err(), "not_connected");
        let asked = t.join().unwrap();
        assert_eq!(asked[1]["args"]["paths"][0], "/tmp/a \"b\".favorsync");
        assert_eq!(asked[1]["args"]["peer"], "aa");
    }
}
