//! Google Play with its services. FavorOS may not hand them out itself, so the computer of the user
//! downloads the MindTheGapps package from its authors and keeps only the store, the services and
//! their rights, as a layer over the system image: `/var/lib/favoros/android/overlay/gapps/<arch>/system/…`.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use favor_config::i18n::pick;

use crate::config::{host_arch, UserPaths};

/// A package checked with our Android. The sum makes sure that it is this very one.
struct Package {
    arch: &'static str,
    url: &'static str,
    size: u64,
    sha256: &'static str,
}

const PACKAGES: &[Package] = &[
    Package {
        arch: "x86_64",
        url: "https://github.com/BlissOS/vendor_gapps/releases/download/17.0.0/MindTheGapps-17.0.0-x86_64-20261128_194424.zip",
        size: 261_270_032,
        sha256: "89330f156abcb483472d0225e3bc9176a49444f405bad1f2a4e7f6322068c88c",
    },
    Package {
        arch: "arm64",
        url: "https://github.com/MindTheGapps/17.0.0-arm64/releases/download/MindTheGapps-17.0.0-arm64-20261127_104311/MindTheGapps-17.0.0-arm64-20261127_104311.zip",
        size: 544_284_491,
        sha256: "3e4cbb79d9b5caf74ebbbfaacf2097a59c48ad9432eaeff4c879842fda3bbd75",
    },
];

/// Folders taken, by the beginning of their names. Not the setup wizard, which would stand in the
/// way of the first start, nor programs that the store offers anyway.
const PROGRAMS: &[&str] = &[
    "system/product/priv-app/Phonesky",
    "system/product/priv-app/PrebuiltGmsCore",
    "system/product/priv-app/GmsCore",
    // The services of Android 17 for ARM: a module of the system, which Android mounts itself.
    "system/product/apex/com.google.android.gmssystem",
    "system/product/priv-app/GooglePartnerSetup",
    "system/product/app/GoogleCalendarSyncAdapter",
    "system/product/app/GoogleContactsSyncAdapter",
    "system/system_ext/priv-app/GoogleServicesFramework",
];
/// Rights and exceptions these programs need, and what of Android the services take over.
const FILES: &[&str] = &[
    "system/product/etc/default-permissions/default-permissions-google.xml",
    "system/product/etc/permissions/privapp-permissions-google-product.xml",
    "system/product/etc/security/fsverity/gms_fsverity_cert.der",
    "system/product/etc/sysconfig/allowed_apex_com.google.android.gmssystem.xml",
    "system/product/etc/sysconfig/google-hiddenapi-package-allowlist.xml",
    "system/product/etc/sysconfig/google.xml",
    "system/product/etc/sysconfig/sysconfig-mtg.xml",
    "system/product/overlay/GmsOverlay.apk",
    "system/product/overlay/GmsSettingsProviderOverlay.apk",
    "system/system_ext/etc/permissions/privapp-permissions-google-system_ext.xml",
];

fn wanted(name: &str) -> bool {
    let plain = !name.ends_with('/') && name.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
    plain && (FILES.contains(&name) || PROGRAMS.iter().any(|p| name.starts_with(p)))
}

pub fn play_installed(paths: &UserPaths) -> bool {
    paths.gapps_overlay_dir.join("system/product/priv-app/Phonesky").is_dir()
}

fn package() -> Option<&'static Package> {
    PACKAGES.iter().find(|p| p.arch == host_arch())
}

/// Bytes to be downloaded for Google Play on this computer.
pub fn download_size() -> Option<u64> {
    package().map(|p| p.size)
}

/// Downloads the package and puts it over Android. It works from the next start of Android.
pub fn install(paths: &UserPaths, local: Option<&Path>, mut emit: impl FnMut(&str, &str)) -> Result<(), String> {
    let package = package().ok_or(pick("Для этого процессора пакета нет.", "There is no package for this processor.", "Для цього процесора пакета немає."))?;
    let work = paths.system_root.join("google-play");
    fs::create_dir_all(&work).map_err(|e| format!("create {}: {e}", work.display()))?;
    // One at a time for the whole computer; the second one downloads nothing twice.
    let lock = File::create(paths.system_root.join("google-play.lock")).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| format!("lock: {e}"))?;

    let archive = match local {
        Some(p) => p.to_path_buf(),
        None => download(package, &work, &mut emit)?,
    };
    emit("STAGE", pick("Проверка загруженного…", "Checking the download…", "Перевірка завантаженого…"));
    emit("PROGRESS", "88");
    if let Err(e) = check(package, &archive) {
        if local.is_none() {
            let _ = fs::remove_file(&archive);
        }
        return Err(e);
    }
    emit("STAGE", pick("Распаковка…", "Unpacking…", "Розпакування…"));
    emit("PROGRESS", "91");
    let layer = work.join("layer");
    let _ = fs::remove_dir_all(&layer);
    let done = take_out(&archive, &layer).and_then(|()| put(paths, &layer, &paths.gapps_overlay_dir));
    let _ = fs::remove_dir_all(&layer);
    done?;
    // Only a download that did not finish stays, to go on from there.
    let _ = fs::remove_dir_all(&work);

    emit("PROGRESS", "100");
    Ok(())
}

pub fn play_apk(paths: &UserPaths) -> PathBuf {
    paths.gapps_overlay_dir.join("system/product/priv-app/Phonesky/Phonesky.apk")
}

pub fn remove_play(paths: &UserPaths) -> Result<(), String> {
    retire(paths, &paths.gapps_overlay_dir)
}

fn free_space(dir: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: a zeroed statvfs is a valid out-parameter, the path is a C string.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
}

fn size(f: &Path) -> u64 {
    fs::metadata(f).map(|m| m.len()).unwrap_or(0)
}

fn download(package: &Package, work: &Path, emit: &mut impl FnMut(&str, &str)) -> Result<PathBuf, String> {
    let label = pick("Загрузка Google Play…", "Downloading Google Play…", "Завантаження Google Play…");
    emit("STAGE", label);
    emit("PROGRESS", "1");
    let file = work.join(package.url.rsplit('/').next().unwrap_or("package.zip"));
    // Another version began earlier is of no use.
    for old in fs::read_dir(work).into_iter().flatten().flatten().filter(|e| e.path() != file) {
        let _ = if old.path().is_dir() { fs::remove_dir_all(old.path()) } else { fs::remove_file(old.path()) };
    }
    // The package, what is taken out of it, and some air.
    let needed = package.size * 3;
    if free_space(work).is_some_and(|f| f + size(&file) < needed) {
        return Err(format!(
            "{} {:.1} GB.",
            pick("Мало места: для установки нужно", "Not enough space: the installation needs", "Мало місця: для встановлення потрібно"),
            needed as f64 / 1e9
        ));
    }
    // One that is whole already gets checked next; a damaged one is deleted there.
    if size(&file) == package.size {
        return Ok(file);
    }
    if size(&file) > package.size {
        let _ = fs::remove_file(&file);
    }
    let mut child = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--retry", "5", "--connect-timeout", "20"])
        // A connection that stands still is a broken one.
        .args(["--speed-limit", "1024", "--speed-time", "60", "-C", "-", "--max-filesize", &package.size.to_string(), "-o"])
        .arg(&file)
        .arg(package.url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    let ok = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st.success();
        }
        let got = size(&file);
        emit("STAGE", &format!("{label} {} / {} MB", got / 1_000_000, package.size / 1_000_000));
        emit("PROGRESS", &format!("{:.1}", 1.0 + 86.0 * got as f64 / package.size as f64));
        std::thread::sleep(Duration::from_millis(500));
    };
    if !ok {
        return Err(pick(
            "Не удалось скачать с GitHub. Проверьте интернет.",
            "Could not download from GitHub. Check the internet connection.",
            "Не вдалося завантажити з GitHub. Перевірте інтернет.",
        )
        .into());
    }
    Ok(file)
}

fn check(package: &Package, file: &Path) -> Result<(), String> {
    let sum = Command::new("sha256sum").arg(file).output().map_err(|e| format!("sha256sum: {e}"))?;
    // A name with odd characters makes the line begin with a backslash.
    if String::from_utf8_lossy(&sum.stdout).trim_start_matches('\\').starts_with(package.sha256) {
        return Ok(());
    }
    Err(pick(
        "Загруженный файл повреждён. Попробуйте ещё раз.",
        "The downloaded file is damaged. Try again.",
        "Завантажений файл пошкоджено. Спробуйте ще раз.",
    )
    .into())
}

fn take_out(archive: &Path, layer: &Path) -> Result<(), String> {
    let zip = crate::apk::ZipArchive::map_file(archive)?;
    for name in zip.names().iter().filter(|n| wanted(n)) {
        let to = layer.join(name);
        fs::create_dir_all(to.parent().unwrap_or(layer)).map_err(|e| format!("create for {name}: {e}"))?;
        zip.extract_entry(name, &to)?;
    }
    // Without any one of them Android would not start or the store would not work.
    match missing(&layer.join("system")) {
        Some(m) => Err(format!("{m} was not found inside the package")),
        None => Ok(()),
    }
}

fn missing(system: &Path) -> Option<&'static str> {
    let program = |dir: &str, names: &[&str]| {
        entries(&system.join(dir))
            .iter()
            .filter(|n| names.iter().any(|b| n.starts_with(b)))
            .any(|n| entries(&system.join(dir).join(n)).iter().any(|f| f.ends_with(".apk")))
    };
    if !program("product/priv-app", &["Phonesky"]) {
        return Some("Google Play");
    }
    let module = entries(&system.join("product/apex")).iter().any(|n| n.starts_with("com.google.android.gmssystem") && n.ends_with("apex"));
    if !module && !program("product/priv-app", &["PrebuiltGmsCore", "GmsCore"]) {
        return Some("Google Play services");
    }
    if !program("system_ext/priv-app", &["GoogleServicesFramework"]) {
        return Some("Google Services Framework");
    }
    // Android refuses to start with a privileged program whose rights are not listed.
    let listed = system.join("product/etc/permissions/privapp-permissions-google-product.xml").is_file()
        && system.join("system_ext/etc/permissions/privapp-permissions-google-system_ext.xml").is_file();
    (!listed).then_some("the list of rights")
}

/// Puts a finished layer in its place. Android that runs now goes on with the old one.
pub fn put(paths: &UserPaths, layer: &Path, place: &Path) -> Result<(), String> {
    retire(paths, place)?;
    if let Some(p) = place.parent() {
        fs::create_dir_all(p).map_err(|e| format!("create {}: {e}", p.display()))?;
    }
    fs::rename(layer, place).map_err(|e| format!("put {}: {e}", place.display()))
}

fn retired_dir(paths: &UserPaths) -> PathBuf {
    paths.system_root.join("overlay/retired")
}

/// Takes a layer away. Its files stay until no Android runs that may have them open.
pub fn retire(paths: &UserPaths, place: &Path) -> Result<(), String> {
    if !place.exists() {
        return Ok(());
    }
    let bin = retired_dir(paths);
    fs::create_dir_all(&bin).map_err(|e| format!("create {}: {e}", bin.display()))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    fs::rename(place, bin.join(stamp.to_string())).map_err(|e| format!("remove {}: {e}", place.display()))?;
    sweep(paths);
    Ok(())
}

/// Deletes the layers taken away, when no user's Android runs.
pub fn sweep(paths: &UserPaths) {
    // Layers of the translators from before Android had its own, and a download from Google's server.
    for old in ["overlay/native-bridge", "google-image"].map(|d| paths.system_root.join(d)) {
        if old.is_dir() && !crate::state::anyone_running() {
            let _ = fs::remove_dir_all(old);
        }
    }
    if retired_dir(paths).is_dir() && !crate::state::anyone_running() {
        let _ = fs::remove_dir_all(retired_dir(paths));
    }
}

/// Names in a folder; none when there is no folder.
fn entries(dir: &Path) -> Vec<String> {
    fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_processor_has_a_package() {
        for arch in ["x86_64", "arm64"] {
            let p = PACKAGES.iter().find(|p| p.arch == arch).unwrap();
            assert!(p.url.starts_with("https://github.com/") && p.url.ends_with(".zip") && p.url.contains(arch));
            assert!(p.sha256.len() == 64 && p.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        }
    }

    #[test]
    fn takes_only_google_play() {
        assert!(wanted("system/product/priv-app/Phonesky/Phonesky.apk"));
        assert!(wanted("system/product/etc/sysconfig/google.xml"));
        assert!(wanted("system/product/apex/com.google.android.gmssystem.prodvic.apex"));
        for other in [
            "system/product/priv-app/SetupWizardPrebuilt/SetupWizardPrebuilt.apk",
            "system/product/priv-app/Velvet/Velvet.apk",
            "system/product/priv-app/Phonesky/",
            "system/product/priv-app/Phonesky/../../../../etc/passwd",
            "META-INF/com/google/android/update-binary",
            "toybox",
        ] {
            assert!(!wanted(other), "{other}");
        }
    }

    #[test]
    fn notices_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path();
        let steps = [
            ("product/priv-app/Phonesky/Phonesky.apk", "Google Play"),
            ("product/priv-app/PrebuiltGmsCore/PrebuiltGmsCore.apk", "Google Play services"),
            ("system_ext/priv-app/GoogleServicesFramework/GoogleServicesFramework.apk", "Google Services Framework"),
            ("product/etc/permissions/privapp-permissions-google-product.xml", "the list of rights"),
            ("system_ext/etc/permissions/privapp-permissions-google-system_ext.xml", "the list of rights"),
        ];
        for (file, name) in steps {
            assert_eq!(missing(system), Some(name));
            if name == "Google Play services" {
                // The other way they come.
                let module = system.join("product/apex/com.google.android.gmssystem.prodvic.apex");
                fs::create_dir_all(module.parent().unwrap()).unwrap();
                fs::write(&module, "").unwrap();
                assert_eq!(missing(system), Some("Google Services Framework"));
                fs::remove_file(module).unwrap();
            }
            fs::create_dir_all(system.join(file).parent().unwrap()).unwrap();
            fs::write(system.join(file), "").unwrap();
        }
        assert_eq!(missing(system), None);
    }
}
