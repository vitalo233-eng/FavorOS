//! Unpacking and entry-point resolution for Windows `.msix` and `.appx` packages.
//!
//! MSIX/APPX archives are standard ZIP files containing `AppxManifest.xml` which declares
//! the package `<Identity Name="..."/>`, `<Properties><DisplayName>...</DisplayName>`,
//! and `<Application Executable="..."/>`. FavorOS extracts them into
//! `C:\Program Files\WindowsApps\<IdentityName>\` and runs the entrypoint `.exe` natively.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppxManifest {
    pub identity_name: String,
    pub display_name: Option<String>,
    pub executable: String,
}

/// Parses `<Identity Name="..."/>`, `<DisplayName>...</DisplayName>`, and
/// `<Application ... Executable="..."/>` from `AppxManifest.xml`.
pub fn parse_manifest(xml: &str) -> Option<AppxManifest> {
    let identity_name = extract_tag_attr(xml, "Identity", "Name")?;
    let executable = extract_tag_attr(xml, "Application", "Executable")?;
    let display_name = extract_tag_text(xml, "DisplayName");
    Some(AppxManifest {
        identity_name,
        display_name,
        executable,
    })
}

fn extract_tag_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let needle = format!("<{tag}");
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find(&needle) {
        let start = pos + rel + needle.len();
        let rest = &xml[start..];
        let next = rest.as_bytes().first().copied();
        if !matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>')) {
            pos = start;
            continue;
        }
        let end = rest.find('>')?;
        let tag_body = &rest[..end];
        if let Some(val) = find_attr(tag_body, attr) {
            return Some(val);
        }
        pos = start + end + 1;
    }
    None
}

fn find_attr(body: &str, attr: &str) -> Option<String> {
    let mut i = 0;
    let bytes = body.as_bytes();
    while i < bytes.len() {
        if let Some(rel) = body[i..].find(attr) {
            let start = i + rel;
            let before_ok = start == 0 || bytes[start - 1].is_ascii_whitespace();
            let after = start + attr.len();
            if before_ok && after < bytes.len() {
                let tail = body[after..].trim_start();
                if let Some(after_eq) = tail.strip_prefix('=') {
                    let after_eq = after_eq.trim_start();
                    if let Some(q) = after_eq.as_bytes().first().copied() {
                        if q == b'"' || q == b'\'' {
                            let val_rest = &after_eq[1..];
                            if let Some(close) = val_rest.find(q as char) {
                                return Some(val_rest[..close].to_string());
                            }
                        }
                    }
                }
            }
            i = after;
        } else {
            break;
        }
    }
    None
}

fn extract_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    let text = xml[start..start + end].trim();
    (!text.is_empty() && !text.starts_with("ms-resource:")).then(|| text.to_string())
}

fn sanitize_dir_name(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect()
}

/// Unpacks `package` (`.msix`/`.appx`) into `drive_c/Program Files/WindowsApps/<IdentityName>/`
/// and returns the resolved path to the executable declared in `AppxManifest.xml`.
pub fn unpack_package(package: &Path, drive_c: &Path) -> Result<(AppxManifest, PathBuf), String> {
    // Read AppxManifest.xml directly from the ZIP archive first.
    let manifest_xml = read_zip_entry(package, "AppxManifest.xml")?;
    let manifest = parse_manifest(&manifest_xml)
        .ok_or_else(|| "AppxManifest.xml does not declare an Identity and Application Executable".to_string())?;

    let app_dir = drive_c
        .join("Program Files/WindowsApps")
        .join(sanitize_dir_name(&manifest.identity_name));
    let marker = app_dir.join("AppxManifest.xml");
    let already_same = fs::read_to_string(&marker).ok().as_deref() == Some(manifest_xml.as_str());

    if !already_same {
        fs::create_dir_all(&app_dir).map_err(|e| e.to_string())?;
        let status = Command::new("unzip")
            .arg("-qo")
            .arg(package)
            .arg("-d")
            .arg(&app_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("failed to run unzip: {e}"))?;
        if !status.success() {
            return Err(format!("unzip failed with status {:?}", status.code()));
        }
    }

    let rel_exe = manifest.executable.replace('\\', "/");
    let rel_exe = rel_exe.trim_start_matches('/');
    let exe_path = resolve_case_insensitive(&app_dir, rel_exe)
        .ok_or_else(|| format!("package executable '{}' not found after unpacking", manifest.executable))?;
    Ok((manifest, exe_path))
}

fn read_zip_entry(archive: &Path, entry: &str) -> Result<String, String> {
    let out = Command::new("unzip")
        .arg("-p")
        .arg(archive)
        .arg(entry)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run unzip: {e}"))?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(format!("could not read {entry} from {}", archive.display()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

fn resolve_case_insensitive(base: &Path, rel: &str) -> Option<PathBuf> {
    let mut cur = base.to_path_buf();
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        let direct = cur.join(part);
        if direct.exists() {
            cur = direct;
            continue;
        }
        let target = part.to_ascii_lowercase();
        let found = fs::read_dir(&cur)
            .ok()?
            .flatten()
            .find(|e| e.file_name().to_string_lossy().to_ascii_lowercase() == target)?;
        cur = found.path();
    }
    cur.is_file().then_some(cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_appx_manifest() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="Contoso.SampleApp" Publisher="CN=Contoso" Version="1.2.3.0" />
  <Properties>
    <DisplayName>Sample App</DisplayName>
  </Properties>
  <Applications>
    <Application Id="App" Executable="bin\SampleApp.exe" EntryPoint="Windows.FullTrustApplication" />
  </Applications>
</Package>"#;
        let m = parse_manifest(xml).unwrap();
        assert_eq!(m.identity_name, "Contoso.SampleApp");
        assert_eq!(m.display_name.as_deref(), Some("Sample App"));
        assert_eq!(m.executable, r"bin\SampleApp.exe");
    }
}
