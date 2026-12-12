//! Missing components of Windows programs, fixed the way Windows users expect: double-click,
//! and when a program needs something FavorOS does not ship (.NET 5+ Desktop Runtime, the
//! Visual C++ runtime, …) a small window offers to install it — downloaded from Microsoft and
//! installed silently into the Windows layer — then the program starts. When there is no
//! automatic fix, the window says exactly what is missing and where to get it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use favor_config::tr;

/// Something a program needs, with how to install it.
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    /// Shown to the user: «.NET Desktop Runtime 8.0», «Microsoft Visual C++ 2015–2022».
    pub name: String,
    /// Official download (Microsoft).
    pub url: String,
    /// Silent install switches.
    pub args: Vec<String>,
}

fn arch_suffix(x86: bool) -> &'static str {
    if x86 { "x86" } else { "x64" }
}

/// .NET (Core / 5+) runtime: `name` is the shared framework name from runtimeconfig.json.
fn dotnet(name: &str, version: &str, x86: bool) -> Component {
    let (pretty, file) = match name {
        "Microsoft.WindowsDesktop.App" => (".NET Desktop Runtime", "windowsdesktop-runtime"),
        "Microsoft.AspNetCore.App" => ("ASP.NET Core Runtime", "aspnetcore-runtime"),
        _ => (".NET Runtime", "dotnet-runtime"),
    };
    Component {
        name: format!("{pretty} {version}"),
        url: format!("https://aka.ms/dotnet/{version}/{file}-win-{}.exe", arch_suffix(x86)),
        args: vec!["/install".into(), "/quiet".into(), "/norestart".into()],
    }
}

pub(crate) fn vcredist(year: u32, x86: bool) -> Component {
    let a = arch_suffix(x86);
    let (name, url, args): (&str, String, &[&str]) = match year {
        2008 => (
            "Microsoft Visual C++ 2008",
            if x86 {
                "https://download.microsoft.com/download/5/D/8/5D8C65CB-C849-4025-8E95-C3966CAFD8AE/vcredist_x86.exe".into()
            } else {
                "https://download.microsoft.com/download/5/D/8/5D8C65CB-C849-4025-8E95-C3966CAFD8AE/vcredist_x64.exe".into()
            },
            &["/q"],
        ),
        2010 => (
            "Microsoft Visual C++ 2010",
            if x86 {
                "https://download.microsoft.com/download/1/6/5/165255E7-1014-4D0A-B094-B6A430A6BFFC/vcredist_x86.exe".into()
            } else {
                "https://download.microsoft.com/download/1/6/5/165255E7-1014-4D0A-B094-B6A430A6BFFC/vcredist_x64.exe".into()
            },
            &["/q", "/norestart"],
        ),
        2012 => (
            "Microsoft Visual C++ 2012",
            if x86 {
                "https://download.microsoft.com/download/1/6/B/16B06F60-3B20-4FF2-B699-5E9B7962F9AE/VSU_4/vcredist_x86.exe".into()
            } else {
                "https://download.microsoft.com/download/1/6/B/16B06F60-3B20-4FF2-B699-5E9B7962F9AE/VSU_4/vcredist_x64.exe".into()
            },
            &["/install", "/quiet", "/norestart"],
        ),
        2013 => ("Microsoft Visual C++ 2013", format!("https://aka.ms/highdpimfc2013{a}enu"), &["/install", "/quiet", "/norestart"]),
        _ => ("Microsoft Visual C++ 2015–2022", format!("https://aka.ms/vs/17/release/vc_redist.{a}.exe"), &["/install", "/quiet", "/norestart"]),
    };
    Component { name: name.into(), url, args: args.iter().map(|s| s.to_string()).collect() }
}

pub(crate) fn webview2() -> Component {
    Component {
        name: "Microsoft Edge WebView2 Runtime".into(),
        url: "https://go.microsoft.com/fwlink/p/?LinkId=2124703".into(),
        args: vec!["/silent".into(), "/install".into()],
    }
}

pub(crate) fn directx_end_user() -> Component {
    Component {
        name: "DirectX End-User Runtime".into(),
        url: "https://download.microsoft.com/download/1/7/1/1718CCC4-6315-4D8E-9543-8E28A4E18C4C/dxwebsetup.exe".into(),
        args: vec!["/Q".into()],
    }
}

fn webview2_installed(drive_c: &Path) -> bool {
    let dir = drive_c.join("Program Files (x86)/Microsoft/EdgeWebView/Application");
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().any(|e| e.path().join("msedgewebview2.exe").is_file()))
        .unwrap_or(false)
}

fn exe_uses_webview2(exe: &Path) -> bool {
    if let Some(parent) = exe.parent() {
        let has_loader = std::fs::read_dir(parent)
            .map(|rd| {
                rd.flatten().any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case("WebView2Loader.dll")
                })
            })
            .unwrap_or(false);
        if has_loader {
            return true;
        }
    }
    favor_pe::PeInfo::from_file(exe)
        .map(|pe| pe.imported_dlls_lower().iter().any(|d| d == "webview2loader.dll"))
        .unwrap_or(false)
}

/// What a .NET 5+ program declares in `<program>.runtimeconfig.json` next to it:
/// `(framework name, "major.minor")` pairs.
pub fn runtimeconfig_frameworks(exe: &Path) -> Vec<(String, String)> {
    let cfg = exe.with_extension("runtimeconfig.json");
    let Ok(text) = std::fs::read_to_string(cfg) else { return Vec::new() };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let opts = &json["runtimeOptions"];
    let mut list: Vec<&serde_json::Value> = Vec::new();
    if let Some(f) = opts.get("framework") {
        list.push(f);
    }
    if let Some(arr) = opts.get("frameworks").and_then(|v| v.as_array()) {
        list.extend(arr.iter());
    }
    list.iter()
        .filter_map(|f| {
            let name = f.get("name")?.as_str()?.to_string();
            let ver = f.get("version")?.as_str()?;
            let mm: Vec<&str> = ver.split('.').take(2).collect();
            (mm.len() == 2).then(|| (name, mm.join(".")))
        })
        .collect()
}

/// Is that .NET shared framework (any patch of `major.minor`) installed in the Windows layer?
fn dotnet_installed(drive_c: &Path, name: &str, version: &str, x86: bool) -> bool {
    let pf = if x86 { "Program Files (x86)" } else { "Program Files" };
    let dir = drive_c.join(pf).join("dotnet/shared").join(name);
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().starts_with(&format!("{version}."))))
        .unwrap_or(false)
}

/// Components the program declares but the Windows layer lacks (checked before it starts).
pub fn missing_before_launch(exe: &Path, drive_c: &Path, x86: bool) -> Vec<Component> {
    let mut out = Vec::new();
    for (name, ver) in runtimeconfig_frameworks(exe) {
        if !dotnet_installed(drive_c, &name, &ver, x86) {
            let c = dotnet(&name, &ver, x86);
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    if exe_uses_webview2(exe) && !webview2_installed(drive_c) {
        let c = webview2();
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// After a failed start: the DLLs Wine could not find, from its log
/// (`err:module:import_dll Library MSVCP140.dll (which is needed by …) not found`).
pub fn missing_dlls(stderr: &str) -> Vec<String> {
    let mut v: Vec<String> = stderr
        .lines()
        .filter_map(|l| {
            let i = l.find("import_dll Library ")?;
            l[i + "import_dll Library ".len()..].split_whitespace().next().map(|d| d.to_ascii_lowercase())
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The component that provides a missing DLL, when one is known.
pub fn component_for_dll(dll: &str, x86: bool) -> Option<Component> {
    let d = dll.trim_end_matches(".dll");
    let vc = |p: &str| d.starts_with(p);
    if vc("msvcp140") || vc("vcruntime140") || vc("concrt140") || vc("vcomp140") || vc("mfc140") || vc("vccorlib140") {
        Some(vcredist(2015, x86))
    } else if vc("msvcr120") || vc("msvcp120") || vc("mfc120") || vc("vcomp120") {
        Some(vcredist(2013, x86))
    } else if vc("msvcr110") || vc("msvcp110") || vc("mfc110") || vc("vcomp110") {
        Some(vcredist(2012, x86))
    } else if vc("msvcr100") || vc("msvcp100") || vc("mfc100") {
        Some(vcredist(2010, x86))
    } else if vc("msvcr90") || vc("msvcp90") || vc("mfc90") {
        Some(vcredist(2008, x86))
    } else if vc("d3dx9_") || vc("d3dx10_") || vc("d3dx11_") || vc("d3dcompiler_") || vc("xaudio2_") || vc("xinput1_") || vc("xapofx") {
        Some(directx_end_user())
    } else if d == "webview2loader" || d == "embeddedbrowserwebview" {
        Some(webview2())
    } else if d == "hostfxr" {
        Some(dotnet("Microsoft.WindowsDesktop.App", "8.0", x86))
    } else {
        None
    }
}

/// Downloads `c` to `cache` and installs it silently with `wine` (`run` builds the command in
/// the program's environment and as its user). `progress` gets short status lines.
pub fn install(c: &Component, cache: &Path, run: &dyn Fn(&[String]) -> Command, progress: &dyn Fn(&str)) -> Result<(), String> {
    let _ = std::fs::create_dir_all(cache);
    let raw_name = c.url.rsplit('/').next().unwrap_or("setup.exe");
    let clean_name: String = raw_name
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') { ch } else { '_' })
        .collect();
    let file: PathBuf = cache.join(if clean_name.ends_with(".exe") {
        clean_name
    } else {
        format!("{clean_name}.exe")
    });
    progress(&tr!("Скачивание: {0}…", "Downloading {0}…", "Завантаження: {0}…", c.name));
    let ok = Command::new("curl")
        .args(["-fL", "--retry", "3", "--connect-timeout", "20", "-o"])
        .arg(&file)
        .arg(&c.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return Err(tr!(
            "Не удалось скачать {0}. Проверьте подключение к интернету.",
            "Could not download {0}. Check the internet connection.",
            "Не вдалося завантажити {0}. Перевірте підключення до інтернету.",
            c.name
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644));
        let _ = std::fs::set_permissions(cache, std::fs::Permissions::from_mode(0o777));
    }
    progress(&tr!("Установка: {0}…", "Installing {0}…", "Встановлення: {0}…", c.name));
    let mut argv = vec![file.to_string_lossy().into_owned()];
    argv.extend(c.args.iter().cloned());
    let status = run(&argv).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let _ = std::fs::remove_file(&file);
    match status {
        // 3010 = installed, a restart of Windows would be needed (not here).
        Ok(s) if s.success() || s.code() == Some(3010) || s.code() == Some(1638) => Ok(()),
        Ok(s) => Err(tr!("Установка {0} завершилась с кодом {1}.", "Installing {0} ended with code {1}.", "Встановлення {0} завершилося з кодом {1}.", c.name, s.code().unwrap_or(-1))),
        Err(e) => Err(e.to_string()),
    }
}

slint::slint! {
    export component FixDialog inherits Window {
        in property <bool> dark: true;
        in property <string> heading;
        in property <string> body;
        in property <string> status;
        // 0 ask, 1 working, 2 message only (no automatic fix / error)
        in property <int> mode;
        in property <string> install-text;
        in property <string> cancel-text;
        in property <string> close-text;
        callback install();
        callback cancel();
        title: root.heading;
        width: 460px;
        height: col.preferred-height;
        background: root.dark ? #0D1426F2 : #F7F9FDF2;
        // Soft bokeh of light behind the glass.
        Rectangle { x: -60px; y: -80px; width: 240px; height: 240px; border-radius: 120px; background: @radial-gradient(circle, #38BDF83A 0%, #38BDF800 70%); }
        Rectangle { x: parent.width - 170px; y: parent.height - 150px; width: 220px; height: 220px; border-radius: 110px; background: @radial-gradient(circle, #A78BFA30 0%, #A78BFA00 70%); }
        col := VerticalLayout {
            padding: 24px;
            spacing: 14px;
            HorizontalLayout {
                spacing: 14px;
                Rectangle {
                    width: 44px;
                    height: 44px;
                    border-radius: 14px;
                    background: root.mode == 2 ? #FBBF2433 : #38BDF833;
                    Text { text: root.mode == 2 ? "!" : "+"; font-size: 24px; font-weight: 800; color: root.mode == 2 ? #F59E0B : #38BDF8; }
                }
                VerticalLayout {
                    spacing: 6px;
                    Text { text: root.heading; font-size: 17px; font-weight: 700; wrap: word-wrap; color: root.dark ? #F1F5F9 : #0F172A; }
                    Text { text: root.body; font-size: 13px; wrap: word-wrap; color: root.dark ? #A9B4C7 : #475569; }
                }
            }
            if root.mode == 1: VerticalLayout {
                spacing: 8px;
                Rectangle {
                    height: 6px;
                    border-radius: 3px;
                    background: root.dark ? #FFFFFF14 : #0F172A14;
                    clip: true;
                    Rectangle {
                        width: parent.width * 0.32;
                        x: (parent.width - self.width) * (0.5 + 0.5 * sin(animation-tick() * 360deg / 1.6s));
                        border-radius: 3px;
                        background: #38BDF8;
                    }
                }
                Text { text: root.status; font-size: 12px; color: root.dark ? #A9B4C7 : #475569; }
            }
            HorizontalLayout {
                alignment: end;
                spacing: 10px;
                if root.mode == 0: Rectangle {
                    width: cancel-t.preferred-width + 32px;
                    height: 34px;
                    border-radius: 10px;
                    background: cancel-ta.has-hover ? (root.dark ? #FFFFFF18 : #0F172A12) : transparent;
                    cancel-t := Text { text: root.cancel-text; color: root.dark ? #F1F5F9 : #0F172A; font-size: 13px; }
                    cancel-ta := TouchArea { clicked => { root.cancel(); } }
                }
                if root.mode == 0: Rectangle {
                    width: install-t.preferred-width + 36px;
                    height: 34px;
                    border-radius: 10px;
                    background: install-ta.has-hover ? #7DD3FC : #38BDF8;
                    install-t := Text { text: root.install-text; color: #04111F; font-size: 13px; font-weight: 700; }
                    install-ta := TouchArea { clicked => { root.install(); } }
                }
                if root.mode == 2: Rectangle {
                    width: close-t.preferred-width + 36px;
                    height: 34px;
                    border-radius: 10px;
                    background: close-ta.has-hover ? #7DD3FC : #38BDF8;
                    close-t := Text { text: root.close-text; color: #04111F; font-size: 13px; font-weight: 700; }
                    close-ta := TouchArea { clicked => { root.cancel(); } }
                }
            }
        }
    }
}

fn dialog() -> Option<FixDialog> {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    let d = FixDialog::new().ok()?;
    d.set_dark(favor_config::Settings::load(&favor_config::favor_root()).appearance.dark);
    d.set_install_text(favor_config::i18n::pick("Установить", "Install", "Встановити").into());
    d.set_cancel_text(favor_config::i18n::pick("Не сейчас", "Not now", "Не зараз").into());
    d.set_close_text(favor_config::i18n::pick("Понятно", "OK", "Зрозуміло").into());
    Some(d)
}

/// Asks to install `comps` for `app` and installs them; true when they are in place.
pub fn offer(app: &str, comps: &[Component], cache: &Path, run: std::sync::Arc<dyn Fn(&[String]) -> Command + Send + Sync>) -> bool {
    use slint::ComponentHandle;
    if comps.is_empty() {
        return true;
    }
    let Some(d) = dialog() else { return false };
    let names: Vec<String> = comps.iter().map(|c| c.name.clone()).collect();
    d.set_heading(tr!("Программе «{0}» нужен компонент", "«{0}» needs a component", "Програмі «{0}» потрібен компонент", app).into());
    d.set_body(
        tr!(
            "Не хватает: {0}. FavorOS может скачать его с сайта Microsoft и установить сам — это займёт пару минут.",
            "Missing: {0}. FavorOS can download it from Microsoft and install it for you — it takes a couple of minutes.",
            "Бракує: {0}. FavorOS може завантажити його із сайту Microsoft і встановити сам — це займе кілька хвилин.",
            names.join(", ")
        )
        .into(),
    );
    d.set_mode(0);
    let result = std::rc::Rc::new(std::cell::Cell::new(false));
    {
        let weak = d.as_weak();
        d.on_cancel(move || {
            if let Some(d) = weak.upgrade() {
                let _ = d.hide();
            }
        });
    }
    {
        let weak = d.as_weak();
        let comps = comps.to_vec();
        let cache = cache.to_path_buf();
        let result = result.clone();
        d.on_install(move || {
            let Some(d) = weak.upgrade() else { return };
            d.set_mode(1);
            let weak = d.as_weak();
            let comps = comps.clone();
            let cache = cache.clone();
            let run = run.clone();
            let result_tx = {
                let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
                let result = result.clone();
                let weak2 = weak.clone();
                // Poll the worker from the UI thread.
                let timer = slint::Timer::default();
                timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(200), move || {
                    if let Ok(r) = rx.try_recv() {
                        if let Some(d) = weak2.upgrade() {
                            match r {
                                Ok(()) => {
                                    result.set(true);
                                    let _ = d.hide();
                                }
                                Err(e) => {
                                    d.set_mode(2);
                                    d.set_heading(favor_config::i18n::pick("Не получилось установить", "Could not install", "Не вдалося встановити").into());
                                    d.set_body(e.into());
                                }
                            }
                        }
                    }
                });
                std::mem::forget(timer);
                tx
            };
            std::thread::spawn(move || {
                let say = |s: &str| {
                    let s = s.to_string();
                    let w = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(d) = w.upgrade() {
                            d.set_status(s.into());
                        }
                    });
                };
                let mut r = Ok(());
                for c in &comps {
                    r = install(c, &cache, &*run, &say);
                    if r.is_err() {
                        break;
                    }
                }
                let _ = result_tx.send(r);
            });
        });
    }
    let _ = d.run();
    result.get()
}

/// Tells the user what is missing when FavorOS cannot fix it.
pub fn tell(app: &str, dlls: &[String]) {
    use slint::ComponentHandle;
    let Some(d) = dialog() else { return };
    d.set_mode(2);
    d.set_heading(tr!("«{0}» не запускается", "«{0}» does not start", "«{0}» не запускається", app).into());
    d.set_body(
        tr!(
            "Программе не хватает файлов: {0}. Автоматически их не поставить — обычно они идут с установщиком программы или с сайта её разработчика. Скачайте и установите их, затем запустите программу снова.",
            "The program is missing files: {0}. They cannot be added automatically — they usually come with the program's installer or from its developer's website. Download and install them, then start the program again.",
            "Програмі бракує файлів: {0}. Автоматично їх не додати — зазвичай вони йдуть з інсталятором програми або із сайту її розробника. Завантажте й встановіть їх, потім запустіть програму знову.",
            dlls.join(", ")
        )
        .into(),
    );
    {
        let weak = d.as_weak();
        d.on_cancel(move || {
            if let Some(d) = weak.upgrade() {
                let _ = d.hide();
            }
        });
    }
    let _ = d.run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dlls_and_components() {
        let log = "0024:err:module:import_dll Library MSVCP140.dll (which is needed by L\"C:\\\\a.exe\") not found\n\
                   0024:err:module:import_dll Library VCRUNTIME140_1.dll (which is needed by L\"C:\\\\a.exe\") not found\n\
                   0024:err:module:import_dll Library foo.dll (which is needed by L\"C:\\\\a.exe\") not found";
        let d = missing_dlls(log);
        assert_eq!(d, vec!["foo.dll", "msvcp140.dll", "vcruntime140_1.dll"]);
        assert_eq!(component_for_dll("msvcp140.dll", false).unwrap().name, "Microsoft Visual C++ 2015–2022");
        assert_eq!(component_for_dll("msvcr110.dll", false).unwrap().name, "Microsoft Visual C++ 2012");
        assert_eq!(component_for_dll("msvcr90.dll", true).unwrap().name, "Microsoft Visual C++ 2008");
        assert_eq!(component_for_dll("d3dx9_43.dll", false).unwrap().name, "DirectX End-User Runtime");
        assert_eq!(component_for_dll("xaudio2_7.dll", false).unwrap().name, "DirectX End-User Runtime");
        assert_eq!(component_for_dll("WebView2Loader.dll".to_ascii_lowercase().as_str(), false).unwrap().name, "Microsoft Edge WebView2 Runtime");
        assert!(component_for_dll("foo.dll", false).is_none());
        assert!(component_for_dll("msvcr120.dll", true).unwrap().url.contains("x86"));
    }

    #[test]
    fn webview2_proactive_detection() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("EdgeApp.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        std::fs::write(dir.path().join("WebView2Loader.dll"), b"MZ").unwrap();
        let miss = missing_before_launch(&exe, dir.path(), false);
        assert_eq!(miss.len(), 1);
        assert_eq!(miss[0].name, "Microsoft Edge WebView2 Runtime");
    }

    #[test]
    fn runtimeconfig() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("App.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        std::fs::write(
            dir.path().join("App.runtimeconfig.json"),
            r#"{"runtimeOptions":{"tfm":"net8.0","frameworks":[{"name":"Microsoft.NETCore.App","version":"8.0.0"},{"name":"Microsoft.WindowsDesktop.App","version":"8.0.0"}]}}"#,
        )
        .unwrap();
        let f = runtimeconfig_frameworks(&exe);
        assert_eq!(f.len(), 2);
        let miss = missing_before_launch(&exe, dir.path(), false);
        assert_eq!(miss.len(), 2);
        assert!(miss[1].url.ends_with("/8.0/windowsdesktop-runtime-win-x64.exe"));
    }
}
