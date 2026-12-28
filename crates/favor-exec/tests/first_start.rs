//! Linux programs from elsewhere: nothing runs and the bit to run is not set before the answer.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use favor_fileops::trust;

fn open(home: &Path, file: &Path) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_favor-win"))
        .args(["open-file", "--choice=", "--"])
        .arg(file)
        .env("HOME", home)
        .env("FAVOR_ROOT", home.join("favor"))
        .env("LANG", "en_US.UTF-8")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()
        .unwrap();
    (out.status.code().unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn not_runnable_before_the_answer() {
    let t = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = fs::canonicalize(t.path()).unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let put = |name: &str, mode: u32| {
        let p = home.join(name);
        fs::copy("/bin/true", &p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        p
    };
    for name in ["Tool.AppImage", "tool"] {
        // With the mark of a download, and of unknown origin: no window here, so no start.
        for marked in [true, false] {
            let p = put(&format!("{marked}-{name}"), 0o644);
            if marked {
                let c = CString::new(p.as_os_str().as_bytes()).unwrap();
                let v = b"https://example.com/a";
                // SAFETY: both strings end with zero and the length is the one of the value.
                let r = unsafe { libc::setxattr(c.as_ptr(), c"user.xdg.origin.url".as_ptr(), v.as_ptr().cast(), v.len(), 0) };
                assert_eq!(r, 0);
            }
            let (code, err) = open(&home, &p);
            assert_eq!((code, mode(&p)), (1, 0o644), "{name} {marked}: {err}");
        }
        // Built here: no question.
        let own = put(&format!("own-{name}"), 0o755);
        let (code, err) = open(&home, &own);
        assert_eq!(code, 0, "{err}");
    }
    // Allowed before: starts, and only now gets the bit.
    let p = home.join("true-tool");
    let store = trust::Store { own: home.join(".local/share/favoros"), admin: home.join("favor/system/trust.json") };
    let id = trust::FileId::at(&p).unwrap();
    let about = trust::About { name: "tool".into(), system: trust::System::Linux, from: None, publisher: String::new(), signature: trust::Signature::None };
    trust::allow(&store, &p, &trust::hash(&fs::File::open(&p).unwrap()).unwrap(), id, about).unwrap();
    let (code, err) = open(&home, &p);
    assert_eq!((code, mode(&p) & 0o100), (0, 0o100), "{err}");
}
