//! Interactive handlers for Windows auxiliary files:
//! - `.reg` registry files (confirmation dialog with key preview -> `regedit /s`)
//! - `.inf` driver setup files (confirmation dialog with provider/class -> driver store + `DefaultInstall`)

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use favor_config::i18n::pick;
use favor_config::tr;

pub type WineCommand = Arc<dyn Fn(&[String]) -> Command + Send + Sync>;

/// Decodes UTF-8 or UTF-16LE/BE (common for Windows `regedit` exports and `.inf` files).
pub fn read_windows_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(decode_windows_text(&bytes))
}

pub fn decode_windows_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Extracts up to `limit` `[HKEY_...]` section headers from a `.reg` file for user preview.
pub fn parse_reg_preview(text: &str, limit: usize) -> Vec<String> {
    let mut keys = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') && t.len() > 2 {
            let inner = &t[1..t.len() - 1];
            let trimmed = inner.strip_prefix('-').unwrap_or(inner);
            if trimmed.to_ascii_uppercase().starts_with("HKEY_") {
                keys.push(inner.to_string());
                if keys.len() >= limit {
                    break;
                }
            }
        }
    }
    keys
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InfSummary {
    pub class: Option<String>,
    pub provider: Option<String>,
    pub driver_ver: Option<String>,
    pub has_default_install: bool,
    pub has_hardware_models: bool,
}

/// Parses basic metadata from a Windows `.inf` driver file.
pub fn parse_inf_summary(text: &str) -> InfSummary {
    let mut out = InfSummary::default();
    let mut strings: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut section = String::new();

    // First pass: collect [Strings] for `%Token%` expansion.
    for raw in text.lines() {
        let line = raw.split(';').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        if section == "strings" {
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().trim_matches('"').to_string();
                strings.insert(key, val);
            }
        }
    }

    let expand = |raw: &str| -> String {
        let t = raw.trim().trim_matches('"');
        if t.starts_with('%') && t.ends_with('%') && t.len() > 2 {
            let k = t[1..t.len() - 1].to_ascii_lowercase();
            if let Some(v) = strings.get(&k) {
                return v.clone();
            }
        }
        t.to_string()
    };

    section.clear();
    for raw in text.lines() {
        let line = raw.split(';').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            if section == "defaultinstall"
                || section.starts_with("defaultinstall.")
            {
                out.has_default_install = true;
            }
            continue;
        }
        if section == "version" {
            if let Some((k, v)) = line.split_once('=') {
                match k.trim().to_ascii_lowercase().as_str() {
                    "class" => out.class = Some(expand(v)),
                    "provider" => out.provider = Some(expand(v)),
                    "driverver" => out.driver_ver = Some(expand(v)),
                    _ => {}
                }
            }
        } else if section == "manufacturer" {
            out.has_hardware_models = true;
        }
    }
    out
}

/// Interactive confirmation + import of a Windows `.reg` file into the Wine registry.
pub fn import_reg_interactive(path: &Path, win_path: &str, wine: &WineCommand) -> bool {
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "registry.reg".into());
    let keys = read_windows_text(path)
        .map(|t| parse_reg_preview(&t, 6))
        .unwrap_or_default();
    let preview = if keys.is_empty() {
        pick(
            "Файл реестра будет добавлен в слой Windows.",
            "This registry file will be merged into the Windows layer.",
            "Файл реєстру буде додано до шару Windows.",
        )
        .to_string()
    } else {
        keys.join("\n")
    };
    let heading = tr!(
        "Импорт реестра: {0}",
        "Import registry: {0}",
        "Імпорт реєстру: {0}",
        fname
    );
    let body = pick(
        "Добавить параметры из этого .reg-файла в реестр Windows?",
        "Merge the entries from this .reg file into the Windows registry?",
        "Додати параметри з цього .reg-файлу до реєстру Windows?",
    )
    .to_string();
    let confirm_label = pick("Импортировать", "Import", "Імпортувати").to_string();
    let win_arg = win_path.to_string();
    let wine = wine.clone();

    run_confirm_dialog(
        &heading,
        &body,
        &preview,
        &confirm_label,
        move || {
            let argv = vec!["regedit".into(), "/s".into(), win_arg.clone()];
            let status = wine(&argv)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                Ok(s) if s.success() => Ok(pick(
                    "Параметры успешно добавлены в реестр Windows.",
                    "Registry entries were successfully imported.",
                    "Параметри успішно додано до реєстру Windows.",
                )
                .to_string()),
                Ok(s) => Err(tr!(
                    "regedit завершился с кодом {0}.",
                    "regedit exited with code {0}.",
                    "regedit завершився з кодом {0}.",
                    s.code().unwrap_or(-1)
                )),
                Err(e) => Err(e.to_string()),
            }
        },
    )
}

/// Interactive confirmation + installation of a Windows `.inf` driver file.
pub fn install_inf_interactive(
    path: &Path,
    drive_c: &Path,
    win_path: &str,
    wine: &WineCommand,
) -> bool {
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "driver.inf".into());
    let summary = read_windows_text(path)
        .map(|t| parse_inf_summary(&t))
        .unwrap_or_default();
    let mut details = Vec::new();
    if let Some(ref p) = summary.provider {
        details.push(tr!("Поставщик: {0}", "Provider: {0}", "Постачальник: {0}", p));
    }
    if let Some(ref c) = summary.class {
        details.push(tr!("Класс: {0}", "Class: {0}", "Клас: {0}", c));
    }
    if let Some(ref v) = summary.driver_ver {
        details.push(tr!("Версия: {0}", "Version: {0}", "Версія: {0}", v));
    }
    let preview = if details.is_empty() {
        path.display().to_string()
    } else {
        details.join("\n")
    };
    let heading = tr!(
        "Установка драйвера: {0}",
        "Install driver: {0}",
        "Встановлення драйвера: {0}",
        fname
    );
    let body = pick(
        "Установить этот Windows-драйвер (.inf) в хранилище драйверов FavorOS?",
        "Install this Windows driver (.inf) into the FavorOS driver store?",
        "Встановити цей Windows-драйвер (.inf) до сховища драйверів FavorOS?",
    )
    .to_string();
    let confirm_label = pick("Установить", "Install", "Встановити").to_string();

    let inf_path = path.to_path_buf();
    let drive_c = drive_c.to_path_buf();
    let win_arg = win_path.to_string();
    let has_default_install = summary.has_default_install;
    let wine = wine.clone();

    run_confirm_dialog(
        &heading,
        &body,
        &preview,
        &confirm_label,
        move || {
            let installed_oem = favor_sys::usb_drivers::install(&inf_path, &drive_c);
            let mut ran_default = false;
            if has_default_install {
                let argv = vec![
                    "rundll32.exe".into(),
                    "setupapi.dll,InstallHinfSection".into(),
                    "DefaultInstall".into(),
                    "132".into(),
                    win_arg.clone(),
                ];
                let _ = wine(&argv)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                ran_default = true;
            }
            match installed_oem {
                Ok(oem) => {
                    let oem_name = oem
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    Ok(tr!(
                        "Драйвер установлен ({0}). Теперь его можно выбрать в Настройках → USB-устройства.",
                        "Driver installed ({0}). You can now select it in Settings → USB devices.",
                        "Драйвер встановлено ({0}). Тепер його можна вибрати в Налаштуваннях → USB-пристрої.",
                        oem_name
                    ))
                }
                Err(_) if ran_default => Ok(pick(
                    "Секция DefaultInstall выполнена.",
                    "DefaultInstall section completed.",
                    "Секцію DefaultInstall виконано.",
                )
                .to_string()),
                Err(e) => Err(e),
            }
        },
    )
}

fn run_confirm_dialog<F>(
    heading: &str,
    body: &str,
    preview: &str,
    confirm_label: &str,
    action: F,
) -> bool
where
    F: FnOnce() -> Result<String, String> + Send + 'static,
{
    use slint::ComponentHandle;
    let Ok(d) = WinFileDialog::new() else {
        return action().is_ok();
    };
    d.set_dark(favor_config::Settings::load(&favor_config::favor_root()).appearance.dark);
    d.set_heading(heading.into());
    d.set_body(body.into());
    d.set_preview(preview.into());
    d.set_confirm_text(confirm_label.into());
    d.set_cancel_text(pick("Отмена", "Cancel", "Скасувати").into());
    d.set_close_text(pick("Готово", "Done", "Готово").into());
    d.set_mode(0);

    let ok_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let action_slot = std::sync::Arc::new(std::sync::Mutex::new(Some(action)));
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
        let ok_flag = ok_flag.clone();
        let action_slot = action_slot.clone();
        d.on_confirm(move || {
            let Some(d) = weak.upgrade() else { return };
            let Some(f) = action_slot.lock().ok().and_then(|mut g| g.take()) else { return };
            d.set_mode(1);
            let weak = d.as_weak();
            let ok_flag_main = ok_flag.clone();
            std::thread::spawn(move || {
                let res = f();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(d) = weak.upgrade() {
                        match res {
                            Ok(msg) => {
                                ok_flag_main.store(true, std::sync::atomic::Ordering::SeqCst);
                                d.set_mode(2);
                                d.set_status(msg.into());
                            }
                            Err(err) => {
                                d.set_mode(3);
                                d.set_status(err.into());
                            }
                        }
                    }
                });
            });
        });
    }
    let _ = d.run();
    ok_flag.load(std::sync::atomic::Ordering::SeqCst)
}

slint::slint! {
    export component WinFileDialog inherits Window {
        in property <bool> dark: true;
        in property <string> heading;
        in property <string> body;
        in property <string> preview;
        in property <string> status;
        // 0 = ask, 1 = working, 2 = success, 3 = error
        in property <int> mode;
        in property <string> confirm-text;
        in property <string> cancel-text;
        in property <string> close-text;
        callback confirm();
        callback cancel();
        title: root.heading;
        width: 480px;
        height: col.preferred-height;
        background: root.dark ? #0D1426F2 : #F7F9FDF2;
        Rectangle { x: -60px; y: -80px; width: 240px; height: 240px; border-radius: 120px; background: @radial-gradient(circle, #38BDF83A 0%, #38BDF800 70%); }
        Rectangle { x: parent.width - 170px; y: parent.height - 150px; width: 220px; height: 220px; border-radius: 110px; background: @radial-gradient(circle, #A78BFA30 0%, #A78BFA00 70%); }
        col := VerticalLayout {
            padding: 24px;
            spacing: 14px;
            Text { text: root.heading; font-size: 17px; font-weight: 700; wrap: word-wrap; color: root.dark ? #F1F5F9 : #0F172A; }
            Text { text: root.body; font-size: 13px; wrap: word-wrap; color: root.dark ? #A9B4C7 : #475569; }
            if root.preview != "": Rectangle {
                border-radius: 10px;
                background: root.dark ? #00000040 : #0F172A0D;
                VerticalLayout {
                    padding: 10px;
                    Text { text: root.preview; font-family: "monospace"; font-size: 11px; wrap: word-wrap; color: root.dark ? #CBD5E1 : #334155; }
                }
            }
            if root.mode == 1: Rectangle {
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
            if root.status != "": Text {
                text: root.status;
                font-size: 13px;
                wrap: word-wrap;
                color: root.mode == 3 ? #F87171 : #34D399;
            }
            HorizontalLayout {
                alignment: end;
                spacing: 8px;
                if root.mode == 0: Rectangle {
                    height: 34px;
                    width: ct.preferred-width + 28px;
                    border-radius: 10px;
                    background: cta.has-hover ? (root.dark ? #FFFFFF22 : #0F172A1C) : (root.dark ? #FFFFFF12 : #0F172A0D);
                    ct := Text { text: root.cancel-text; font-size: 13px; color: root.dark ? #F1F5F9 : #0F172A; }
                    cta := TouchArea { clicked => { root.cancel(); } }
                }
                if root.mode == 0: Rectangle {
                    height: 34px;
                    width: ot.preferred-width + 28px;
                    border-radius: 10px;
                    background: ota.has-hover ? #5CCBFA : #38BDF8;
                    ot := Text { text: root.confirm-text; font-size: 13px; font-weight: 700; color: #062030; }
                    ota := TouchArea { clicked => { root.confirm(); } }
                }
                if root.mode >= 2: Rectangle {
                    height: 34px;
                    width: dt.preferred-width + 28px;
                    border-radius: 10px;
                    background: dta.has-hover ? #5CCBFA : #38BDF8;
                    dt := Text { text: root.close-text; font-size: 13px; font-weight: 700; color: #062030; }
                    dta := TouchArea { clicked => { root.cancel(); } }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf16le_reg_and_extracts_keys() {
        let src = "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\Software\\Demo]\r\n\"Flag\"=dword:00000001\r\n[-HKEY_LOCAL_MACHINE\\Software\\Old]\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        for u in src.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        let decoded = decode_windows_text(&bytes);
        let keys = parse_reg_preview(&decoded, 5);
        assert_eq!(
            keys,
            vec![
                "HKEY_CURRENT_USER\\Software\\Demo",
                "-HKEY_LOCAL_MACHINE\\Software\\Old"
            ]
        );
    }

    #[test]
    fn parses_inf_metadata_and_strings() {
        let inf = r#"
[Version]
Signature="$Windows NT$"
Class=HIDClass
Provider=%Mfg%
DriverVer=06/21/2025,1.2.3.4

[Manufacturer]
%Mfg%=Models,NTamd64

[DefaultInstall.NTamd64]
CopyFiles=Drivers

[Strings]
Mfg="Example Peripherals"
"#;
        let s = parse_inf_summary(inf);
        assert_eq!(s.class.as_deref(), Some("HIDClass"));
        assert_eq!(s.provider.as_deref(), Some("Example Peripherals"));
        assert_eq!(s.driver_ver.as_deref(), Some("06/21/2025,1.2.3.4"));
        assert!(s.has_default_install);
        assert!(s.has_hardware_models);
    }
}
