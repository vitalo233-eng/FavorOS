//! Favor Trust never stands in the way: without a clear "blocked" the program starts.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use favor_fileops::trust::{self, About, Signature, Store, Subject, System};

struct Place {
    _t: tempfile::TempDir,
    dir: PathBuf,
    store: Store,
}

impl Place {
    fn new() -> Self {
        let t = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let dir = fs::canonicalize(t.path()).unwrap();
        for d in ["bin", "favor/system", ".local/share/applications"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        let store = Store { own: dir.join(".local/share/favoros"), admin: dir.join("favor/system/trust.json") };
        Self { store, dir, _t: t }
    }

    fn script(&self, name: &str, text: &str) -> PathBuf {
        let p = self.dir.join(name);
        fs::write(&p, format!("#!/bin/sh\n{text}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn run(&self, program: &Path, args: &[&str]) -> Option<i32> {
        Command::new(program)
            .args(args)
            .env("HOME", &self.dir)
            .env("FAVOR_ROOT", self.dir.join("favor"))
            .env("XDG_DATA_HOME", self.dir.join(".local/share"))
            .env("XDG_CONFIG_HOME", self.dir.join(".config"))
            .env("XDG_DATA_DIRS", self.dir.join("none"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.dir.join("bin").display()))
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .status()
            .unwrap()
            .code()
    }

    fn ran(&self) -> bool {
        // xdg-open starts in the background; where crashes are reported, each of two takes a second.
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if fs::remove_file(self.dir.join("ran")).is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn block(&self, subject: &Subject) {
        let about = About { name: "x".into(), system: System::Linux, from: None, publisher: String::new(), signature: Signature::None };
        trust::block(&self.store, subject, about, false).unwrap();
    }
}

fn favor_win() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_favor-win"))
}

/// The scripts of the image with every kind of favor-win.
#[test]
fn flatpak_and_links_start_without_an_answer() {
    let p = Place::new();
    let real = p.script("real-flatpak", &format!(": > {}", p.dir.join("ran").display()));
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../os-builder/config");
    let shim = fs::read_to_string(config.join("flatpak")).unwrap();
    assert!(shim.contains("real=/usr/libexec/favoros/flatpak"));
    let flatpak = p.dir.join("bin/flatpak");
    fs::write(&flatpak, shim.replace("/usr/libexec/favoros/flatpak", &real.to_string_lossy())).unwrap();
    fs::set_permissions(&flatpak, fs::Permissions::from_mode(0o755)).unwrap();
    let entry = "[Desktop Entry]\nType=Application\nName=X\nExec=flatpak run org.example.X %u\nMimeType=x-scheme-handler/xtest;\n";
    fs::write(p.dir.join(".local/share/applications/x.desktop"), entry).unwrap();
    let link = p.script("bin/xdg-open", "");
    fs::copy(config.join("xdg-open"), &link).unwrap();
    fs::set_permissions(&link, fs::Permissions::from_mode(0o755)).unwrap();

    let starts = |what: &str, expected: bool| {
        let code = p.run(&flatpak, &["run", "org.example.X"]);
        assert_eq!((p.ran(), code), (expected, Some(if expected { 0 } else { 126 })), "flatpak: {what}");
        p.run(&link, &["xtest://a"]);
        assert_eq!(p.ran(), expected, "xdg-open: {what}");
    };
    // Nothing is blocked: favor-win is not even asked.
    p.script("bin/favor-win", &format!(": > {}; exit 126", p.dir.join("asked").display()));
    starts("no block", true);
    assert!(!p.dir.join("asked").exists());

    p.block(&Subject::App(vec!["flatpak:org.example.X".into()]));
    starts("blocked", false);
    for (what, text) in [("an error", "exit 101"), ("a crash", "kill -SEGV $$"), ("ended by the alarm", "kill -ALRM $$"), ("cannot start", "exec /no/such/file")] {
        p.script("bin/favor-win", text);
        starts(what, true);
    }
    fs::remove_file(p.dir.join("bin/favor-win")).unwrap();
    starts("no favor-win", true);

    // The real one: this program is blocked, another is not, and unreadable decisions block nothing.
    std::os::unix::fs::symlink(favor_win(), p.dir.join("bin/favor-win")).unwrap();
    starts("the real check", false);
    assert_eq!(p.run(&flatpak, &["run", "org.example.Y"]), Some(0));
    assert!(p.ran());
    fs::write(p.store.own.join("trust/decisions.json"), "{ not json").unwrap();
    starts("unreadable decisions", true);
}

/// `favor-win` that hangs ends by itself, even when the caller blocked the signal.
#[test]
fn a_check_that_hangs_ends() {
    let p = Place::new();
    // Reading the settings waits for a writer that never comes.
    let settings = p.dir.join("favor/system/favor.toml");
    let c = std::ffi::CString::new(settings.to_string_lossy().as_bytes()).unwrap();
    // SAFETY: a path that ends with zero.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let start = Instant::now();
    let checks: Vec<_> = [vec!["may-run", "/bin/true"], vec!["may-start", "--", "/bin/true"]]
        .into_iter()
        .map(|args| {
            let mut c = Command::new(favor_win());
            c.args(args).env("HOME", &p.dir).env("FAVOR_ROOT", p.dir.join("favor"));
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                std::os::unix::process::CommandExt::pre_exec(&mut c, || {
                    let mut set: libc::sigset_t = std::mem::zeroed();
                    libc::sigfillset(&mut set);
                    libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                    Ok(())
                });
            }
            c.spawn().unwrap()
        })
        .collect();
    for mut c in checks {
        let end = c.wait().unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&end), Some(libc::SIGALRM), "{end}");
    }
    assert!((8..30).contains(&start.elapsed().as_secs()));
}
