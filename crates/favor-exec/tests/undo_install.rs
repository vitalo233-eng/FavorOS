//! An installer from start to end in a real Windows layer: recorded, undone, put back. Needs
//! FAVOR_TEST_RUNTIME=<folder with bin/wine>, FAVOR_TEST_SETUP=<favor-selftest-setup.exe> and
//! /usr/lib/favoros/favor-shellmenu.exe; without them nothing is tried.
//! With FAVOR_TEST_MSI=<folder> also `t.msi` there: `app.exe` and `settings.ini` into
//! `Program Files\Favor Msi`.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use favor_exec::installs;
use favor_fileops::remember::{self, What};
use favor_fileops::trust::{self, About, FileId, Signature, Store, System};
use favor_sysroot::WinSysroot;

#[test]
fn an_installation_is_undone() {
    let v = |n: &str| std::env::var_os(n).map(PathBuf::from);
    let (Some(runtime), Some(setup)) = (v("FAVOR_TEST_RUNTIME"), v("FAVOR_TEST_SETUP")) else { return };
    let t = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(t.path()).unwrap();
    let root = home.join("favor");
    fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(&runtime, root.join("runtime")).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("FAVOR_ROOT", &root);
    std::env::set_var("LANG", "C.UTF-8");
    std::env::set_var("WINEDLLOVERRIDES", "winedbg.exe=d");
    std::env::remove_var("WAYLAND_DISPLAY");
    std::env::remove_var("DISPLAY");
    let s = WinSysroot::new(&root, "User");
    s.initialize().unwrap();
    let prefix = s.ensure_wine_prefix().unwrap();
    let wine = |args: &[&str]| {
        let log = fs::File::create(home.join("wine.log")).unwrap();
        Command::new(runtime.join("bin/wine")).args(args).env("WINEPREFIX", &prefix).env("WINEDEBUG", "-all").stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log).status().unwrap();
        fs::read_to_string(home.join("wine.log")).unwrap_or_default()
    };
    wine(&["wineboot", "-u"]);
    let store = Store { own: home.join(".local/share/favoros"), admin: root.join("system/trust.json") };
    let file = s.drive_c().join("Users/User/setup.exe");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::copy(&setup, &file).unwrap();
    let install = |file: &std::path::Path| {
        let (hash, id) = (trust::hash(&fs::File::open(file).unwrap()).unwrap(), FileId::at(file).unwrap());
        let about = About { name: "x".into(), system: System::Windows, from: None, publisher: String::new(), signature: Signature::None };
        trust::allow(&store, file, &hash, id, about).unwrap();
        remember::keep(&store, What::Admin, file, &hash, id).unwrap();
        let ok = Command::new(env!("CARGO_BIN_EXE_favor-win")).arg("run").arg(file).stdin(Stdio::null()).status().unwrap();
        assert!(ok.success());
        let end = Instant::now() + Duration::from_secs(90);
        while installs::records(&store).is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    install(&file);
    let r = installs::records(&store).pop().expect("a record");
    // The second process, after the first had ended, made the entry and the shortcut.
    assert_eq!((r.title.as_str(), r.uninstall.as_deref(), r.mixed), ("Favor Selftest 1.0", Some("FavorSelftest"), false));
    let app = s.drive_c().join("Program Files/Favor Selftest");
    assert_eq!(r.folders.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), [app.clone()]);

    let own = "HKCU\\Software\\Favor Selftest [1]";
    let before = wine(&["reg", "query", own, "/s"]);
    assert!(before.contains("bytes"), "{before}");
    wine(&["reg", "add", "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Run", "/v", "Mine", "/d", "x.exe", "/f"]);
    fs::write(app.join("lib/my notes.txt"), "mine").unwrap();
    fs::write(app.join("settings.ini"), "changed by the person").unwrap();
    assert!(favor_exec::shell_menu::live_registry(&s).is_some());
    let p = installs::plan(&s, &store, &installs::Hives::now(&s).unwrap(), &r).unwrap();
    assert_eq!((p.files, p.links.len(), p.stays.len()), (2, 1, 2), "{p:?}");

    installs::undo(&s, &store, &r).unwrap();
    assert!(!app.join("app.exe").exists() && !app.join("lib/a.dll").exists() && !app.join("Пустая").exists());
    assert_eq!(fs::read_to_string(app.join("lib/my notes.txt")).unwrap(), "mine");
    assert_eq!(fs::read_to_string(app.join("settings.ini")).unwrap(), "changed by the person");
    assert!(!r_links(&s));
    let gone = wine(&["reg", "query", own, "/s"]);
    assert!(!gone.contains("bytes"), "{gone}");
    let run = wine(&["reg", "query", "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Run"]);
    assert!(run.contains("Mine") && !run.contains("FavorSelftest"), "{run}");
    for key in ["HKLM\\Software\\Classes\\CLSID\\{5A1F0E52-7C0B-4E1B-9B0E-FA70F05E57E2}\\InprocServer32", "HKLM\\Software\\Classes\\*\\shellex\\ContextMenuHandlers\\FavorSelftest", "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\FavorSelftest"] {
        let q = wine(&["reg", "query", key, "/s"]);
        assert!(!q.contains("REG_SZ"), "{q}");
    }
    assert!(installs::records(&store).is_empty());
    // The saved part puts the registry back as it was.
    let saved = s.linux_to_win(&installs::backup(&s, &r)).unwrap();
    wine(&["regedit", "/S", &saved]);
    assert_eq!(wine(&["reg", "query", own, "/s"]), before);

    if let Some(from) = v("FAVOR_TEST_MSI") {
        let at = s.drive_c().join("Users/User/msi");
        fs::create_dir_all(&at).unwrap();
        for f in ["t.msi", "app.exe", "settings.ini"] {
            fs::copy(from.join(f), at.join(f)).unwrap();
        }
        install(&at.join("t.msi"));
        let r = installs::records(&store).pop().expect("a record of the .msi");
        assert!(r.uninstall.as_deref().is_some_and(|u| u.starts_with('{')), "{r:?}");
        let app = s.drive_c().join("Program Files/Favor Msi");
        fs::write(app.join("my notes.txt"), "mine").unwrap();
        fs::write(app.join("settings.ini"), "changed by the person").unwrap();
        installs::undo(&s, &store, &r).unwrap();
        assert!(!app.join("app.exe").exists());
        assert_eq!(fs::read_to_string(app.join("my notes.txt")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(app.join("settings.ini")).unwrap(), "changed by the person");
        // Nothing is left aside, and the installer does not know the program any more.
        let mut names: Vec<_> = fs::read_dir(app.parent().unwrap()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("Favor")).collect();
        names.sort();
        assert_eq!(names, ["Favor Msi", "Favor Selftest"]);
        let (machine, _) = favor_exec::shell_menu::live_registry(&s).unwrap();
        assert!(!machine.contains("Favor Msi Selftest"));
    }
    Command::new(runtime.join("bin/wineserver")).arg("-k").env("WINEPREFIX", &prefix).status().unwrap();
}

fn r_links(s: &WinSysroot) -> bool {
    s.scan_start_menu().iter().any(|e| e.name.contains("Favor Selftest"))
}
