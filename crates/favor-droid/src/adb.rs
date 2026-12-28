//! Localhost-only ADB bridge (`59.8`, `ANDROID-PLAN.md` §9).
//!
//! When ADB debugging is enabled in Settings, `adbd` inside the container is forwarded ONLY to
//! `127.0.0.1:5555` on the host so `adb` and Android Studio work with zero configuration while
//! never exposing the device on any LAN interface.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;

use favor_config::i18n::pick;

use crate::access;
use crate::config::UserPaths;
use crate::container;

pub const ADB_LOOPBACK_ADDR: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5555);

/// The public ADB key of the user; made on first use when `adb` is installed.
pub fn user_key(paths: &UserPaths) -> Result<String, String> {
    let private = paths.home.join(".android/adbkey");
    let public = paths.home.join(".android/adbkey.pub");
    let read = || {
        let mut key = String::new();
        let f = access::open_user_file(paths, &public).ok()?;
        f.take(16 * 1024).read_to_string(&mut key).ok()?;
        let line = key.lines().next()?.trim().to_string();
        let ok = line.len() > 100 && line.bytes().all(|b| (b' '..=b'~').contains(&b));
        ok.then_some(line)
    };
    if let Some(key) = read() {
        return Ok(key);
    }
    access::as_user(paths, || std::fs::create_dir_all(paths.home.join(".android")).ok());
    let _ = access::user_command(paths, "adb").arg("keygen").arg(&private).output();
    read().ok_or_else(|| {
        pick(
            "Нет ключа ADB. Установите adb, выполните «adb devices» и включите отладку снова.",
            "No ADB key. Install adb, run `adb devices`, then turn debugging on again.",
            "Немає ключа ADB. Встановіть adb, виконайте «adb devices» і ввімкніть налагодження знову.",
        )
        .to_string()
    })
}

/// Tells the running Android to accept that key and no other.
pub fn authorize(paths: &UserPaths, key: &str) -> Result<(), String> {
    const DIR: &str = "/data/misc/adb";
    const FILE: &str = "/data/misc/adb/adb_keys";
    let (read, mut write) = io::pipe().map_err(|e| e.to_string())?;
    writeln!(write, "{key}").map_err(|e| e.to_string())?;
    drop(write);
    container::exec_in_container(paths, &["/system/bin/mkdir", "-p", DIR])?;
    container::write_in_container(paths, FILE, read)?;
    container::exec_in_container(paths, &["/system/bin/chown", "system:shell", FILE])?;
    container::exec_in_container(paths, &["/system/bin/chmod", "0640", FILE]).map(|_| ())
}

/// Spawns `favor-droid adb-proxy <container_ip>` in the background, returning its PID.
pub fn start_proxy(_paths: &UserPaths, container_ip: &str) -> Result<u32, String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/favor-droid"));
    let child = Command::new(exe)
        .args(["adb-proxy", container_ip])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn adb-proxy: {e}"))?;
    Ok(child.id())
}

/// Runs a blocking TCP proxy strictly bound to `127.0.0.1:5555` -> `<container_ip>:5555`.
pub fn run_proxy_loop(container_ip: &str) -> Result<(), String> {
    let listener = TcpListener::bind(ADB_LOOPBACK_ADDR)
        .map_err(|e| format!("bind {ADB_LOOPBACK_ADDR}: {e}"))?;
    let target = format!("{container_ip}:5555");

    for incoming in listener.incoming() {
        let Ok(client) = incoming else { continue };
        let dst = target.clone();
        thread::spawn(move || {
            let Ok(upstream) = TcpStream::connect(&dst) else {
                return;
            };
            let _ = client.set_nodelay(true);
            let _ = upstream.set_nodelay(true);
            let (Ok(mut c_in), Ok(mut u_out)) = (client.try_clone(), upstream.try_clone()) else {
                return;
            };
            let t = thread::spawn(move || {
                let _ = io::copy(&mut c_in, &mut u_out);
                let _ = u_out.shutdown(std::net::Shutdown::Write);
            });
            let mut u_in = upstream;
            let mut c_out = client;
            let _ = io::copy(&mut u_in, &mut c_out);
            let _ = c_out.shutdown(std::net::Shutdown::Write);
            let _ = t.join();
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adb_binds_strictly_to_loopback() {
        assert_eq!(*ADB_LOOPBACK_ADDR.ip(), Ipv4Addr::new(127, 0, 0, 1));
        assert_eq!(ADB_LOOPBACK_ADDR.port(), 5555);
    }
}
