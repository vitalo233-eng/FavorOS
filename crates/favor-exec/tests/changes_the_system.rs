//! A program that wants to change the system does not start without an answer.

use std::fs;
use std::process::Command;

use favor_fileops::remember::{self, What};
use favor_fileops::trust::{self, About, FileId, Signature, Store, System};
use favor_pe::builder::PeBuilder;

#[test]
fn no_start_without_an_answer() {
    let t = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = fs::canonicalize(t.path()).unwrap();
    let root = home.join("favor");
    // A stand-in for Wine: says that it was started with the program.
    let wine = root.join("runtime/bin/wine");
    fs::create_dir_all(wine.parent().unwrap()).unwrap();
    fs::write(&wine, format!("#!/bin/sh\ncase \"$*\" in *tool*) : > {}/ran;; esac\n", home.display())).unwrap();
    fs::set_permissions(&wine, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let store = Store { own: home.join(".local/share/favoros"), admin: root.join("system/trust.json") };
    let start = |file: &std::path::Path, args: &[&str]| {
        let _ = fs::remove_file(home.join("ran"));
        let out = Command::new(env!("CARGO_BIN_EXE_favor-win"))
            .args(["run"])
            .args(args)
            .arg(file)
            .env("HOME", &home)
            .env("FAVOR_ROOT", &root)
            .env("LANG", "en_US.UTF-8")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .output()
            .unwrap();
        (home.join("ran").exists(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let put = |name: &str, level: &str| {
        let m = format!("<assembly><requestedExecutionLevel level=\"{level}\"/></assembly>");
        let p = home.join(name);
        fs::write(&p, PeBuilder::new_x64_gui().with_manifest(&m).build()).unwrap();
        p
    };
    // Its first start was allowed before.
    let known = |p: &std::path::Path| {
        let about = About { name: "x".into(), system: System::Windows, from: None, publisher: String::new(), signature: Signature::None };
        trust::allow(&store, p, &trust::hash(&fs::File::open(p).unwrap()).unwrap(), FileId::at(p).unwrap(), about).unwrap();
    };
    let plain = put("tool-plain.exe", "asInvoker");
    known(&plain);
    let (ran, err) = start(&plain, &[]);
    assert!(ran, "{err}");
    let admin = put("tool-admin.exe", "requireAdministrator");
    known(&admin);
    for args in [&[][..], &["--autostart"][..]] {
        let (ran, err) = start(&admin, args);
        assert!(!ran && err.contains("wants to change the system"), "{err}");
    }
    let hash = trust::hash(&fs::File::open(&admin).unwrap()).unwrap();
    remember::keep(&store, What::Admin, &admin, &hash, FileId::at(&admin).unwrap()).unwrap();
    let (ran, err) = start(&admin, &[]);
    assert!(ran, "{err}");
    // Other contents: another program.
    let mut other = fs::read(&admin).unwrap();
    other.push(0);
    fs::write(&admin, other).unwrap();
    known(&admin);
    assert!(!start(&admin, &[]).0);
    // Programs that cannot run say why.
    let old = home.join("tool-old.exe");
    fs::write(&old, "MZ").unwrap();
    let (ran, err) = start(&old, &[]);
    assert!(!ran && err.contains("DOS"), "{err}");
}
