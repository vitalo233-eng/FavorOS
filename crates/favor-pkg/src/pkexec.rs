//! `pkexec` of FavorOS (there is no polkit). Programs made for other systems ask for
//! administrator rights through it, mostly to install a package they downloaded
//! (`pkexec apt-get install -y ./update.deb`, OVI Shell; `pkexec dpkg -i x.deb`; `pkexec rpm -U`).
//! Installing a package file opens the usual «Install a program» window, as a double click
//! does; any other command runs through `sudo` with the administrator's password (in the
//! terminal the program was started from, otherwise in a terminal window).

use std::io::IsTerminal;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A program waiting in `pkexec` for the installer: `<key>.wait` (pkexec), `<key>.started` and
/// `<key>.done` with the result (the installer, written as the person) in
/// `/run/user/<owner of the package file>/favor-pkg`.
pub struct Request {
    dir: PathBuf,
    key: String,
    uid: u32,
    gid: u32,
}

impl Request {
    pub fn for_file(file: &Path) -> Option<Request> {
        use std::hash::{Hash, Hasher};
        use std::os::unix::fs::MetadataExt;
        let file = std::fs::canonicalize(file).ok()?;
        let meta = std::fs::metadata(&file).ok()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        file.hash(&mut h);
        Some(Request {
            dir: PathBuf::from(format!("/run/user/{}/favor-pkg", meta.uid())),
            key: format!("{:016x}", h.finish()),
            uid: meta.uid(),
            gid: meta.gid(),
        })
    }

    fn path(&self, what: &str) -> PathBuf {
        self.dir.join(format!("{}.{what}", self.key))
    }

    /// The installer was opened by a program that waits for it.
    pub fn waited_for(&self) -> bool {
        self.path("wait").is_file()
    }

    /// Written as the person (the installer runs as root, the folder is theirs).
    pub fn mark(&self, what: &str, text: &str) {
        let _ = Command::new("/bin/sh")
            .uid(self.uid)
            .gid(self.gid)
            .args(["-c", "printf %s \"$1\" > \"$2\"", "sh", text])
            .arg(self.path(what))
            .status();
    }

    fn clear(&self) {
        for w in ["wait", "started", "done"] {
            let _ = std::fs::remove_file(self.path(w));
        }
    }
}

/// Opens the installer for `file` and waits for its result, as the program asking expects
/// (it restarts itself once pkexec returns).
fn install_and_wait(me: &Path, file: &Path) -> bool {
    let req = Request::for_file(file);
    if let Some(r) = &req {
        let _ = std::fs::create_dir_all(&r.dir);
        r.clear();
        let _ = std::fs::write(r.path("wait"), b"");
    }
    let opened = Command::new(me).arg0("favor-pkg").arg(file).status().is_ok_and(|s| s.success());
    let Some(r) = req else { return opened };
    let since = std::time::Instant::now();
    let ok = loop {
        if let Ok(code) = std::fs::read_to_string(r.path("done")) {
            break code.trim() == "0";
        }
        // The installer did not come up (no shell to open it): give up.
        if !r.path("started").exists() && since.elapsed() > std::time::Duration::from_secs(30) {
            break false;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    };
    r.clear();
    ok
}

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    Help,
    Version,
    Packages(Vec<PathBuf>),
    Run(Vec<String>),
}

const PACKAGE_MANAGERS: [&str; 10] = ["apt", "apt-get", "dpkg", "dnf", "yum", "rpm", "pacman", "zypper", "yay", "paru"];
const INSTALL_WORDS: [&str; 6] = ["install", "reinstall", "localinstall", "upgrade", "in", "--install"];

fn is_package_file(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    (l.ends_with(".deb") || l.ends_with(".rpm") || l.contains(".pkg.tar.")) && Path::new(p).is_file()
}

/// The package files a package-manager command installs, if that is all it does.
fn package_files(cmd: &[String], cwd: &Path) -> Option<Vec<PathBuf>> {
    let name = Path::new(cmd.first()?).file_name()?.to_string_lossy().into_owned();
    if !PACKAGE_MANAGERS.contains(&name.as_str()) {
        return None;
    }
    let mut install = false;
    let mut files = Vec::new();
    for a in &cmd[1..] {
        if INSTALL_WORDS.contains(&a.as_str())
            || a == "-i"
            || (name == "rpm" && (a.starts_with("-i") || a.starts_with("-U")))
            || (name == "pacman" && a.starts_with("-U"))
        {
            install = true;
        } else if a.starts_with('-') {
            // -y, --yes, -o Option=… values are words without a path: ignored below.
        } else if is_package_file(&cwd.join(a).to_string_lossy()) {
            files.push(cwd.join(a));
        } else if a.contains('=') || a.contains("::") {
            // The value of `-o APT::Status-Fd=1`.
        } else {
            // A package from the repositories: not a file the installer window opens.
            return None;
        }
    }
    (install && !files.is_empty()).then_some(files)
}

/// `cat FILE`: a background service that wants a look at a file (xodus-service reads the PC's serial
/// number at every sign-in) gets it with the user's own rights or not at all, never through a
/// password window nobody asked for.
fn only_reads(cmd: &[String]) -> bool {
    matches!(cmd[0].as_str(), "cat" | "/bin/cat" | "/usr/bin/cat")
}

fn plan(args: &[String], cwd: &Path) -> Plan {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => return Plan::Help,
            "--version" => return Plan::Version,
            "--user" | "-u" => i += 2,
            "--disable-internal-agent" | "--keep-cwd" => i += 1,
            "--" => {
                i += 1;
                break;
            }
            _ => break,
        }
    }
    let cmd: Vec<String> = args.get(i..).unwrap_or_default().to_vec();
    if cmd.is_empty() {
        return Plan::Help;
    }
    match package_files(&cmd, cwd) {
        Some(files) => Plan::Packages(files),
        None => Plan::Run(cmd),
    }
}

pub fn run(args: &[String]) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    match plan(args, &cwd) {
        Plan::Help => {
            eprintln!("pkexec [--user USER] PROGRAM [ARGUMENTS...]");
            127
        }
        Plan::Version => {
            println!("pkexec version 126 (FavorOS)");
            0
        }
        Plan::Packages(files) => {
            let me = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/favor-pkg"));
            let mut code = 0;
            for f in files {
                // A plain start of the installer: the shell opens it with the system's rights.
                if !install_and_wait(&me, &f) {
                    code = 1;
                }
            }
            code
        }
        Plan::Run(cmd) => {
            // SAFETY: geteuid has no preconditions.
            if unsafe { libc::geteuid() } == 0 {
                let e = Command::new(&cmd[0]).args(&cmd[1..]).exec();
                eprintln!("pkexec: {}: {e}", cmd[0]);
                return 127;
            }
            if std::io::stdin().is_terminal() {
                let e = Command::new("sudo").arg("--").args(&cmd).exec();
                eprintln!("pkexec: sudo: {e}");
                return 127;
            }
            if only_reads(&cmd) {
                let e = Command::new(&cmd[0]).args(&cmd[1..]).exec();
                eprintln!("pkexec: {}: {e}", cmd[0]);
                return 127;
            }
            match Command::new("favor-terminal").arg("-e").arg("sudo").arg("--").args(&cmd).status() {
                Ok(s) => s.code().unwrap_or(1),
                Err(e) => {
                    eprintln!("pkexec: {e}");
                    127
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reading_a_file_opens_no_password_window() {
        assert!(only_reads(&a(&["cat", "/sys/firmware/dmi/entries/1-0/raw"])));
        assert!(!only_reads(&a(&["tee", "/etc/hosts"])));
        assert!(!only_reads(&a(&["sh", "-c", "cat /etc/shadow"])));
    }

    #[test]
    fn a_downloaded_package_opens_the_installer() {
        let t = std::env::temp_dir().join(format!("pkexec-test-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        let deb = t.join("ovi-shell_0.1.19_amd64.deb");
        std::fs::write(&deb, b"x").unwrap();
        let d = deb.to_string_lossy().into_owned();
        assert_eq!(plan(&a(&["apt-get", "install", "-y", &d]), &t), Plan::Packages(vec![deb.clone()]));
        assert_eq!(plan(&a(&["--disable-internal-agent", "/usr/bin/dpkg", "-i", &d]), &t), Plan::Packages(vec![deb.clone()]));
        assert_eq!(
            plan(&a(&["apt-get", "install", "-y", "-o", "APT::Status-Fd=1", "./ovi-shell_0.1.19_amd64.deb"]), &t),
            Plan::Packages(vec![t.join("./ovi-shell_0.1.19_amd64.deb")])
        );
        // Packages from the repositories, other commands: sudo.
        assert_eq!(plan(&a(&["apt-get", "install", "-y", "steam-libs-amd64"]), &t), Plan::Run(a(&["apt-get", "install", "-y", "steam-libs-amd64"])));
        assert_eq!(plan(&a(&["apt-get", "remove", &d]), &t), Plan::Run(a(&["apt-get", "remove", &d])));
        assert_eq!(plan(&a(&["--user", "root", "systemctl", "restart", "x"]), &t), Plan::Run(a(&["systemctl", "restart", "x"])));
        assert_eq!(plan(&a(&[]), &t), Plan::Help);
        std::fs::remove_dir_all(&t).unwrap();
    }
}
