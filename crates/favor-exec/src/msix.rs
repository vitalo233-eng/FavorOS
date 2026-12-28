//! Unpacking, repository registration, and entry-point resolution for Windows
//! `.msix`, `.appx`, `.msixbundle`, and `.appxbundle` packages.
//!
//! MSIX/APPX archives are standard ZIP files containing `AppxManifest.xml` (or
//! `AppxMetadata/AppxBundleManifest.xml` for bundles). FavorOS computes the exact
//! Windows 11 `PublisherId` (SHA-256 of UTF-16LE Publisher -> 64-bit Base32),
//! `PackageFamilyName`, and `PackageFullName`, extracts packages into
//! `C:\Program Files\WindowsApps\<PackageFullName>\`, writes `.favor-package.ini`
//! metadata consumed by Wine's `kernelbase.dll` / `appxdeploymentclient.dll`,
//! and runs application entrypoints with `FAVOR_PACKAGE_FULL_NAME` set.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppxManifest {
    pub identity_name: String,
    pub publisher: String,
    pub publisher_id: String,
    pub version: String,
    pub architecture: String,
    pub resource_id: String,
    pub family_name: String,
    pub full_name: String,
    pub display_name: Option<String>,
    pub app_id: Option<String>,
    pub executable: Option<String>,
    pub is_framework: bool,
    pub protocols: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPackage {
    pub manifest: AppxManifest,
    pub root_dir: PathBuf,
    pub windows_root: String,
    pub exe_path: Option<PathBuf>,
}

/// Computes the exact 13-character Windows AppX `PublisherId` from a manifest
/// `Publisher` string: SHA-256 of its UTF-16LE encoding, first 8 bytes encoded
/// with Microsoft's 32-character alphabet `0123456789abcdefghjkmnpqrstvwxyz`
/// (MSB-first, 5 bits per character, padded with 1 zero bit to 65 bits).
pub fn compute_publisher_id(publisher: &str) -> String {
    let mut utf16le = Vec::with_capacity(publisher.len() * 2);
    for unit in publisher.encode_utf16() {
        utf16le.extend_from_slice(&unit.to_le_bytes());
    }
    let hash = sha256(&utf16le);
    const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let mut bits: u128 = 0;
    for &b in &hash[..8] {
        bits = (bits << 8) | (b as u128);
    }
    // 64 bits -> shift left by 1 bit to form 65 bits = 13 * 5-bit symbols.
    bits <<= 1;
    let mut out = String::with_capacity(13);
    for i in (0..13).rev() {
        let idx = ((bits >> (i * 5)) & 0x1f) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

/// Parses `AppxManifest.xml` including Identity, Properties, Framework flag,
/// Application Executable (optional for framework packages), and Protocol extensions.
pub fn parse_manifest(xml: &str) -> Option<AppxManifest> {
    let identity_name = extract_tag_attr(xml, "Identity", "Name")?;
    let publisher = extract_tag_attr(xml, "Identity", "Publisher")
        .unwrap_or_else(|| "CN=Unknown".to_string());
    let version = extract_tag_attr(xml, "Identity", "Version")
        .unwrap_or_else(|| "1.0.0.0".to_string());
    let architecture = extract_tag_attr(xml, "Identity", "ProcessorArchitecture")
        .unwrap_or_else(|| "neutral".to_string())
        .to_ascii_lowercase();
    let resource_id = extract_tag_attr(xml, "Identity", "ResourceId").unwrap_or_default();
    let publisher_id = compute_publisher_id(&publisher);
    let family_name = format!("{identity_name}_{publisher_id}");
    let full_name = format!("{identity_name}_{version}_{architecture}_{resource_id}_{publisher_id}");

    let app_id = extract_tag_attr(xml, "Application", "Id");
    let executable = extract_tag_attr(xml, "Application", "Executable");
    let display_name = extract_tag_text(xml, "DisplayName");
    let is_framework = extract_tag_text(xml, "Framework")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
        || executable.is_none();
    let protocols = extract_all_tag_attrs(xml, "uap:Protocol", "Name")
        .into_iter()
        .chain(extract_all_tag_attrs(xml, "Protocol", "Name"))
        .collect();

    Some(AppxManifest {
        identity_name,
        publisher,
        publisher_id,
        version,
        architecture,
        resource_id,
        family_name,
        full_name,
        display_name,
        app_id,
        executable,
        is_framework,
        protocols,
    })
}

#[derive(Debug, Clone)]
struct BundlePackageEntry {
    file_name: String,
    pkg_type: String,
    architecture: String,
}

fn parse_bundle_manifest(xml: &str) -> Vec<BundlePackageEntry> {
    let mut entries = Vec::new();
    let needle = "<Package";
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find(needle) {
        let start = pos + rel + needle.len();
        let rest = &xml[start..];
        let next = rest.as_bytes().first().copied();
        if !matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n')) {
            pos = start;
            continue;
        }
        let Some(end) = rest.find('>') else { break };
        let body = &rest[..end];
        if let Some(file_name) = find_attr(body, "FileName") {
            let pkg_type = find_attr(body, "Type")
                .unwrap_or_else(|| "application".to_string())
                .to_ascii_lowercase();
            let architecture = find_attr(body, "Architecture")
                .unwrap_or_else(|| "neutral".to_string())
                .to_ascii_lowercase();
            entries.push(BundlePackageEntry {
                file_name,
                pkg_type,
                architecture,
            });
        }
        pos = start + end + 1;
    }
    entries
}

fn extract_tag_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    extract_all_tag_attrs(xml, tag, attr).into_iter().next()
}

fn extract_all_tag_attrs(xml: &str, tag: &str, attr: &str) -> Vec<String> {
    let mut results = Vec::new();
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
        let Some(end) = rest.find('>') else { break };
        let tag_body = &rest[..end];
        if let Some(val) = find_attr(tag_body, attr) {
            if !results.contains(&val) {
                results.push(val);
            }
        }
        pos = start + end + 1;
    }
    results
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
                                return Some(xml_unescape(&val_rest[..close]));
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

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn extract_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    let text = xml[start..start + end].trim();
    (!text.is_empty() && !text.starts_with("ms-resource:")).then(|| xml_unescape(text))
}

fn sanitize_dir_name(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Installs an `.msix`, `.appx`, `.msixbundle`, or `.appxbundle` package into
/// `drive_c/Program Files/WindowsApps/<PackageFullName>/` and writes its AppModel
/// metadata file `.favor-package.ini`. Works for both application and framework packages.
pub fn install_package(package: &Path, drive_c: &Path) -> Result<InstalledPackage, String> {
    // Detect bundle vs single MSIX/APPX package.
    if let Ok(bundle_xml) = read_zip_entry(package, "AppxMetadata/AppxBundleManifest.xml") {
        return install_bundle(package, &bundle_xml, drive_c);
    }

    let manifest_xml = read_zip_entry(package, "AppxManifest.xml")?;
    let manifest = parse_manifest(&manifest_xml)
        .ok_or_else(|| "AppxManifest.xml does not declare a valid Identity".to_string())?;

    let dir_name = sanitize_dir_name(&manifest.full_name);
    let app_dir = drive_c.join("Program Files/WindowsApps").join(&dir_name);
    let marker = app_dir.join("AppxManifest.xml");
    let already_same = fs::read_to_string(&marker).ok().as_deref() == Some(manifest_xml.as_str());

    if !already_same {
        fs::create_dir_all(&app_dir).map_err(|e| e.to_string())?;
        unzip_into(package, &app_dir)?;
    }

    let windows_root = format!("C:\\Program Files\\WindowsApps\\{dir_name}");
    write_package_metadata(&app_dir, &manifest, &windows_root)?;
    let _ = ensure_gaming_services_package(&app_dir, drive_c);
    let _ = rebuild_activatable_index(drive_c);
    let _ = rebuild_com_registry(drive_c);

    let exe_path = manifest.executable.as_deref().and_then(|raw| {
        let rel = raw.replace('\\', "/");
        resolve_case_insensitive(&app_dir, rel.trim_start_matches('/'))
    });

    Ok(InstalledPackage {
        manifest,
        root_dir: app_dir,
        windows_root,
        exe_path,
    })
}

fn install_bundle(bundle: &Path, bundle_xml: &str, drive_c: &Path) -> Result<InstalledPackage, String> {
    let entries = parse_bundle_manifest(bundle_xml);
    if entries.is_empty() {
        return Err("AppxBundleManifest.xml contains no packages".to_string());
    }

    // Prefer x64 application package, then neutral, then x86.
    let main_entry = entries
        .iter()
        .find(|e| e.pkg_type == "application" && e.architecture == "x64")
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.pkg_type == "application" && e.architecture == "neutral")
        })
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.pkg_type == "application" && e.architecture == "x86")
        })
        .or_else(|| entries.iter().find(|e| e.pkg_type == "application"))
        .or_else(|| entries.first())
        .ok_or_else(|| "no suitable x64/neutral/x86 package found in bundle".to_string())?;

    let staging = std::env::temp_dir().join(format!(
        "favor-bundle-{}-{}",
        std::process::id(),
        sanitize_dir_name(&main_entry.file_name)
    ));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let main_inner = staging.join(&main_entry.file_name);
    extract_zip_member(bundle, &main_entry.file_name, &staging)?;
    let installed = install_package(&main_inner, drive_c);

    // Also overlay matching neutral/scale/en/ru resource packages into the installed root,
    // without overwriting the main package's AppxManifest.xml / signature metadata.
    if let Ok(ref pkg) = installed {
        for res in entries.iter().filter(|e| e.pkg_type == "resource") {
            let lower = res.file_name.to_ascii_lowercase();
            let useful = lower.contains("scale-200")
                || lower.contains("scale-100")
                || lower.contains("language-en")
                || lower.contains("language-ru")
                || lower.contains("language-uk");
            if useful && extract_zip_member(bundle, &res.file_name, &staging).is_ok() {
                let res_path = staging.join(&res.file_name);
                let _ = unzip_resource_into(&res_path, &pkg.root_dir);
            }
        }
        let _ = rebuild_activatable_index(drive_c);
        let _ = rebuild_com_registry(drive_c);
    }

    let _ = fs::remove_dir_all(&staging);
    installed
}

/// Backwards-compatible helper: installs the package and requires an application entrypoint `.exe`.
pub fn unpack_package(package: &Path, drive_c: &Path) -> Result<(AppxManifest, PathBuf), String> {
    let installed = install_package(package, drive_c)?;
    let exe_path = installed.exe_path.ok_or_else(|| {
        format!(
            "package '{}' is a framework/resource package without an executable entrypoint",
            installed.manifest.full_name
        )
    })?;
    Ok((installed.manifest, exe_path))
}

/// Lists all installed AppX/MSIX packages under `drive_c/Program Files/WindowsApps/`.
pub fn list_packages(drive_c: &Path) -> Vec<InstalledPackage> {
    let root = drive_c.join("Program Files/WindowsApps");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("AppxManifest.xml");
        let Ok(xml) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Some(manifest) = parse_manifest(&xml) else {
            continue;
        };
        let dir_name = entry.file_name().to_string_lossy().to_string();
        let windows_root = format!("C:\\Program Files\\WindowsApps\\{dir_name}");
        let exe_path = manifest.executable.as_deref().and_then(|raw| {
            let rel = raw.replace('\\', "/");
            resolve_case_insensitive(&dir, rel.trim_start_matches('/'))
        });
        out.push(InstalledPackage {
            manifest,
            root_dir: dir,
            windows_root,
            exe_path,
        });
    }
    out.sort_by(|a, b| a.manifest.full_name.cmp(&b.manifest.full_name));
    out
}

/// Removes an installed AppX/MSIX package by full name or family name.
pub fn remove_package(name_or_full: &str, drive_c: &Path) -> Result<String, String> {
    let packages = list_packages(drive_c);
    let target = packages
        .into_iter()
        .find(|p| {
            p.manifest.full_name.eq_ignore_ascii_case(name_or_full)
                || p.manifest.family_name.eq_ignore_ascii_case(name_or_full)
                || p.manifest.identity_name.eq_ignore_ascii_case(name_or_full)
        })
        .ok_or_else(|| format!("package '{name_or_full}' is not installed"))?;

    fs::remove_dir_all(&target.root_dir).map_err(|e| e.to_string())?;
    let _ = rebuild_activatable_index(drive_c);
    let _ = rebuild_com_registry(drive_c);
    Ok(target.manifest.full_name)
}

/// Scans every installed package's `AppxManifest.xml` under `WindowsApps/` for
/// `<InProcessServer><Path>...</Path><ActivatableClass ActivatableClassId="..." /></InProcessServer>`
/// and writes `WindowsApps/.favor-activatable.ini` (`ClassId=C:\Program Files\WindowsApps\<Dir>\<Dll>`)
/// so Wine's `combase.dll` (`RoGetActivationFactory`) can activate MSIX / WinUI 3 / WindowsAppRuntime classes.
pub fn rebuild_activatable_index(drive_c: &Path) -> Result<usize, String> {
    let winapps = drive_c.join("Program Files/WindowsApps");
    let Ok(entries) = fs::read_dir(&winapps) else {
        return Ok(0);
    };
    let mut lines = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let mut dirs: Vec<_> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .collect();
    dirs.sort_by_key(|e| e.file_name());

    for entry in dirs {
        let dir = entry.path();
        let dir_name = entry.file_name().to_string_lossy().to_string();
        let Ok(xml) = fs::read_to_string(dir.join("AppxManifest.xml")) else {
            continue;
        };
        for (rel_dll, class_id) in parse_in_process_servers(&xml) {
            if seen.insert(class_id.clone()) {
                let win_dll = format!(
                    "C:\\Program Files\\WindowsApps\\{}\\{}",
                    dir_name,
                    rel_dll.replace('/', "\\")
                );
                lines.push(format!("{class_id}={win_dll}"));
            }
        }
    }

    let count = lines.len();
    let content = lines.join("\n") + if lines.is_empty() { "" } else { "\n" };
    fs::write(winapps.join(".favor-activatable.ini"), content).map_err(|e| e.to_string())?;
    Ok(count)
}

/// Returns Windows paths (`C:\Program Files\WindowsApps\<Dir>`) of all installed framework packages
/// so `favor-win` can append them to `WINEPATH` for MSIX executables.
pub fn framework_windows_paths(drive_c: &Path) -> Vec<String> {
    list_packages(drive_c)
        .into_iter()
        .filter(|p| p.manifest.is_framework)
        .map(|p| p.windows_root)
        .collect()
}

fn parse_in_process_servers(xml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let open = "<InProcessServer>";
    let close = "</InProcessServer>";
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find(open) {
        let start = pos + rel + open.len();
        let Some(end_rel) = xml[start..].find(close) else { break };
        let block = &xml[start..start + end_rel];
        if let Some(dll_path) = extract_tag_text(block, "Path") {
            for class_id in extract_all_tag_attrs(block, "ActivatableClass", "ActivatableClassId") {
                out.push((dll_path.clone(), class_id));
            }
        }
        pos = start + end_rel + close.len();
    }
    out
}

/// Parses `<com:ExeServer Executable="..."><com:Class Id="..." /></com:ExeServer>` (and unprefixed
/// `<ExeServer>`) entries from an MSIX `AppxManifest.xml`.
pub fn parse_com_exe_servers(xml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (open_tag, close_tag) in [("<com:ExeServer", "</com:ExeServer>"), ("<ExeServer", "</ExeServer>")] {
        let mut pos = 0;
        while let Some(rel) = xml[pos..].find(open_tag) {
            let tag_start = pos + rel + open_tag.len();
            let rest = &xml[tag_start..];
            if !matches!(rest.as_bytes().first(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                pos = tag_start;
                continue;
            }
            let Some(head_end) = rest.find('>') else { break };
            let head = &rest[..head_end];
            let body_start = tag_start + head_end + 1;
            let Some(close_rel) = xml[body_start..].find(close_tag) else { break };
            let body = &xml[body_start..body_start + close_rel];
            if let Some(exe) = find_attr(head, "Executable") {
                for clsid in extract_all_tag_attrs(body, "com:Class", "Id")
                    .into_iter()
                    .chain(extract_all_tag_attrs(body, "Class", "Id"))
                {
                    out.push((exe.clone(), clsid));
                }
            }
            pos = body_start + close_rel + close_tag.len();
        }
    }
    out
}

/// Parses `<ProxyStub ClassId="..."><Path>foo.dll</Path><Interface InterfaceId="..." /></ProxyStub>`
/// entries from an MSIX `AppxManifest.xml`, returning `(class_id, dll_path, interface_ids)`.
pub fn parse_proxy_stubs(xml: &str) -> Vec<(String, String, Vec<String>)> {
    let mut out = Vec::new();
    for (open_tag, close_tag) in [("<ProxyStub", "</ProxyStub>"), ("<com:ProxyStub", "</com:ProxyStub>")] {
        let mut pos = 0;
        while let Some(rel) = xml[pos..].find(open_tag) {
            let tag_start = pos + rel + open_tag.len();
            let rest = &xml[tag_start..];
            if !matches!(rest.as_bytes().first(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                pos = tag_start;
                continue;
            }
            let Some(head_end) = rest.find('>') else { break };
            let head = &rest[..head_end];
            let body_start = tag_start + head_end + 1;
            let Some(close_rel) = xml[body_start..].find(close_tag) else { break };
            let body = &xml[body_start..body_start + close_rel];
            if let Some(clsid) = find_attr(head, "ClassId").or_else(|| find_attr(head, "Id")) {
                if let Some(path) = extract_tag_text(body, "Path")
                    .or_else(|| find_attr(head, "DllPath"))
                {
                    if path.to_ascii_lowercase().ends_with(".dll") {
                        let ifaces: Vec<String> = extract_all_tag_attrs(body, "Interface", "InterfaceId")
                            .into_iter()
                            .chain(extract_all_tag_attrs(body, "com:Interface", "Id"))
                            .collect();
                        out.push((clsid, path, ifaces));
                    }
                }
            }
            pos = body_start + close_rel + close_tag.len();
        }
    }
    out
}

fn format_braced_guid(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('{').trim_end_matches('}');
    format!("{{{trimmed}}}")
}

fn reg_escape_string(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_json_u32_field(json: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)? + needle.len();
    let rest = json[idx..].trim_start().strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// When an MSIX package (such as `Microsoft.GamingApp`) ships `gamingservicesconfig.json`,
/// ensures a matching `Microsoft.GamingServices_<version>_x64__8wekyb3d8bbwe/.favor-package.ini`
/// entry exists so `PackageManager` dependency verification succeeds natively.
pub fn ensure_gaming_services_package(app_dir: &Path, drive_c: &Path) -> Result<bool, String> {
    let cfg_path = app_dir.join("gamingservicesconfig.json");
    let Ok(cfg) = fs::read_to_string(&cfg_path) else {
        return Ok(false);
    };
    let major = parse_json_u32_field(&cfg, "major").unwrap_or(39);
    let minor = parse_json_u32_field(&cfg, "minor").unwrap_or(119);
    let build = parse_json_u32_field(&cfg, "build").unwrap_or(19001);
    let revision = parse_json_u32_field(&cfg, "revision").unwrap_or(0);
    let version = format!("{major}.{minor}.{build}.{revision}");
    let full_name = format!("Microsoft.GamingServices_{version}_x64__8wekyb3d8bbwe");
    let winapps = drive_c.join("Program Files/WindowsApps");
    let gs_dir = winapps.join(&full_name);
    fs::create_dir_all(&gs_dir).map_err(|e| e.to_string())?;
    let win_root = format!("C:\\Program Files\\WindowsApps\\{full_name}");
    let ini = format!(
        "[Package]\n\
FullName={full_name}\n\
FamilyName=Microsoft.GamingServices_8wekyb3d8bbwe\n\
Name=Microsoft.GamingServices\n\
Publisher=CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US\n\
PublisherId=8wekyb3d8bbwe\n\
Version={version}\n\
Architecture=x64\n\
ResourceId=\n\
DisplayName=Gaming Services\n\
IsFramework=0\n\
RootPath={win_root}\n"
    );
    fs::write(gs_dir.join(".favor-package.ini"), ini).map_err(|e| e.to_string())?;
    let sys32 = drive_c.join("windows/system32");
    if sys32.is_dir() {
        for candidate in [
            "/opt/favoros/wine/share/favoros/gamingservices.exe",
            "/opt/wine-stable/share/favoros/gamingservices.exe",
        ] {
            let src = Path::new(candidate);
            if src.is_file() {
                let _ = fs::copy(src, sys32.join("gamingservices.exe"));
                let _ = fs::copy(src, sys32.join("gamingservicesnet.exe"));
                break;
            }
        }
    }
    Ok(true)
}

/// Generates `WindowsApps/.favor-msix-com.reg` registering:
/// - Edge WebView2 policy arguments (`--no-sandbox --disable-gpu-sandbox`)
/// - All installed MSIX `<com:ExeServer>` out-of-process COM servers (`LocalServer32`)
/// - All installed MSIX `<ProxyStub>` COM proxy/stub DLLs and interface mappings
/// - `GamingServices` / `GamingServicesNet` Windows service entries when present
pub fn rebuild_com_registry(drive_c: &Path) -> Result<PathBuf, String> {
    let winapps = drive_c.join("Program Files/WindowsApps");
    fs::create_dir_all(&winapps).map_err(|e| e.to_string())?;

    let mut reg = String::from("Windows Registry Editor Version 5.00\r\n\r\n");
    reg.push_str(
        "[HKEY_LOCAL_MACHINE\\SOFTWARE\\Policies\\Microsoft\\Edge\\WebView2\\AdditionalBrowserArguments]\r\n\
\"*\"=\"--no-sandbox --disable-gpu-sandbox --use-gl=disabled\"\r\n\r\n",
    );

    let mut has_gaming_services = false;
    if let Ok(entries) = fs::read_dir(&winapps) {
        let mut dirs: Vec<_> = entries.flatten().filter(|e| e.path().is_dir()).collect();
        dirs.sort_by_key(|e| e.file_name());
        for entry in dirs {
            let dir = entry.path();
            let dir_name = entry.file_name().to_string_lossy().to_string();
            if dir_name.starts_with("Microsoft.GamingServices_") {
                has_gaming_services = true;
            }
            let Ok(xml) = fs::read_to_string(dir.join("AppxManifest.xml")) else {
                continue;
            };
            for (exe, clsid) in parse_com_exe_servers(&xml) {
                let guid = format_braced_guid(&clsid);
                let win_exe = format!(
                    "C:\\Program Files\\WindowsApps\\{}\\{}",
                    dir_name,
                    exe.replace('/', "\\")
                );
                reg.push_str(&format!(
                    "[HKEY_LOCAL_MACHINE\\SOFTWARE\\Classes\\CLSID\\{guid}\\LocalServer32]\r\n@=\"{}\"\r\n\r\n",
                    reg_escape_string(&win_exe)
                ));
            }
            for (clsid, dll, ifaces) in parse_proxy_stubs(&xml) {
                let guid = format_braced_guid(&clsid);
                let win_dll = format!(
                    "C:\\Program Files\\WindowsApps\\{}\\{}",
                    dir_name,
                    dll.replace('/', "\\")
                );
                reg.push_str(&format!(
                    "[HKEY_LOCAL_MACHINE\\SOFTWARE\\Classes\\CLSID\\{guid}\\InprocServer32]\r\n@=\"{}\"\r\n\"ThreadingModel\"=\"Both\"\r\n\r\n",
                    reg_escape_string(&win_dll)
                ));
                for iid in ifaces {
                    let iguid = format_braced_guid(&iid);
                    reg.push_str(&format!(
                        "[HKEY_LOCAL_MACHINE\\SOFTWARE\\Classes\\Interface\\{iguid}\\ProxyStubClsid32]\r\n@=\"{guid}\"\r\n\r\n"
                    ));
                }
            }
        }
    }

    if has_gaming_services {
        reg.push_str(
            "[HKEY_LOCAL_MACHINE\\Microsoft\\GamingServices]\r\n\
\"ServiceRetryTimeout\"=dword:00000001\r\n\r\n",
        );
        for (svc, exe) in [
            ("GamingServices", "C:\\windows\\system32\\gamingservices.exe"),
            ("GamingServicesNet", "C:\\windows\\system32\\gamingservicesnet.exe"),
        ] {
            reg.push_str(&format!(
                "[HKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Services\\{svc}]\r\n\
\"Type\"=dword:00000010\r\n\
\"Start\"=dword:00000002\r\n\
\"ErrorControl\"=dword:00000001\r\n\
\"ImagePath\"=\"{}\"\r\n\
\"DisplayName\"=\"Gaming Services\"\r\n\
\"ObjectName\"=\"LocalSystem\"\r\n\r\n",
                reg_escape_string(exe)
            ));
        }
    }

    let reg_path = winapps.join(".favor-msix-com.reg");
    fs::write(&reg_path, reg).map_err(|e| e.to_string())?;
    Ok(reg_path)
}

/// Returns the `PackageFullName` if `exe_path` resides inside an installed WindowsApps package.
pub fn package_full_name_for_path(exe_path: &Path) -> Option<String> {
    let mut cur = exe_path.parent()?;
    for _ in 0..6 {
        let ini = cur.join(".favor-package.ini");
        if let Ok(text) = fs::read_to_string(&ini) {
            for line in text.lines() {
                if let Some(val) = line.strip_prefix("FullName=") {
                    let v = val.trim();
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
        cur = cur.parent()?;
    }
    None
}

fn write_package_metadata(
    app_dir: &Path,
    manifest: &AppxManifest,
    windows_root: &str,
) -> Result<(), String> {
    let mut ini = String::new();
    ini.push_str("[Package]\n");
    ini.push_str(&format!("FullName={}\n", manifest.full_name));
    ini.push_str(&format!("FamilyName={}\n", manifest.family_name));
    ini.push_str(&format!("Name={}\n", manifest.identity_name));
    ini.push_str(&format!("Publisher={}\n", manifest.publisher));
    ini.push_str(&format!("PublisherId={}\n", manifest.publisher_id));
    ini.push_str(&format!("Version={}\n", manifest.version));
    ini.push_str(&format!("Architecture={}\n", manifest.architecture));
    ini.push_str(&format!("ResourceId={}\n", manifest.resource_id));
    ini.push_str(&format!(
        "DisplayName={}\n",
        manifest.display_name.as_deref().unwrap_or(&manifest.identity_name)
    ));
    ini.push_str(&format!(
        "AppId={}\n",
        manifest.app_id.as_deref().unwrap_or("App")
    ));
    ini.push_str(&format!(
        "Executable={}\n",
        manifest.executable.as_deref().unwrap_or("")
    ));
    ini.push_str(&format!(
        "IsFramework={}\n",
        if manifest.is_framework { 1 } else { 0 }
    ));
    ini.push_str(&format!("RootPath={windows_root}\n"));
    fs::write(app_dir.join(".favor-package.ini"), ini).map_err(|e| e.to_string())
}

fn unzip_into(archive: &Path, dest: &Path) -> Result<(), String> {
    let status = Command::new("unzip")
        .arg("-qo")
        .arg(archive)
        .arg("-d")
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("failed to run unzip: {e}"))?;
    if !status.success() {
        return Err(format!("unzip failed with status {:?}", status.code()));
    }
    Ok(())
}

fn unzip_resource_into(archive: &Path, dest: &Path) -> Result<(), String> {
    let status = Command::new("unzip")
        .arg("-qo")
        .arg(archive)
        .arg("-d")
        .arg(dest)
        .args(["-x", "AppxManifest.xml", "AppxBlockMap.xml", "AppxSignature.p7x", "[Content_Types].xml"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("failed to run unzip: {e}"))?;
    if !status.success() {
        return Err(format!("unzip resource failed with status {:?}", status.code()));
    }
    Ok(())
}

fn extract_zip_member(archive: &Path, member: &str, dest: &Path) -> Result<(), String> {
    let status = Command::new("unzip")
        .arg("-qo")
        .arg(archive)
        .arg(member)
        .arg("-d")
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("failed to run unzip: {e}"))?;
    if !status.success() {
        return Err(format!("failed to extract {member} from {}", archive.display()));
    }
    Ok(())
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

/// Minimal pure-Rust SHA-256 (FIPS 180-4) for Windows AppX `PublisherId` hashing.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_exact_microsoft_publisher_id() {
        // Canonical Windows 11 Microsoft Store publisher ID: 8wekyb3d8bbwe
        let id = compute_publisher_id(
            "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US",
        );
        assert_eq!(id, "8wekyb3d8bbwe");
    }

    #[test]
    fn parses_appx_manifest_and_framework_packages() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="Microsoft.GamingApp" Publisher="CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US" Version="2405.1001.27.0" ProcessorArchitecture="x64" />
  <Properties>
    <DisplayName>Xbox</DisplayName>
  </Properties>
  <Applications>
    <Application Id="Microsoft.Xbox.App" Executable="XboxPcApp.exe" EntryPoint="Windows.FullTrustApplication">
      <Extensions>
        <uap:Extension Category="windows.protocol">
          <uap:Protocol Name="xbox" />
        </uap:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>"#;
        let m = parse_manifest(xml).unwrap();
        assert_eq!(m.identity_name, "Microsoft.GamingApp");
        assert_eq!(m.publisher_id, "8wekyb3d8bbwe");
        assert_eq!(m.family_name, "Microsoft.GamingApp_8wekyb3d8bbwe");
        assert_eq!(m.full_name, "Microsoft.GamingApp_2405.1001.27.0_x64__8wekyb3d8bbwe");
        assert_eq!(m.display_name.as_deref(), Some("Xbox"));
        assert_eq!(m.executable.as_deref(), Some("XboxPcApp.exe"));
        assert!(!m.is_framework);
        assert_eq!(m.protocols, vec!["xbox".to_string()]);

        let fw_xml = r#"<Package>
  <Identity Name="Microsoft.WindowsAppRuntime.1.5" Publisher="CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US" Version="5001.178.1908.0" ProcessorArchitecture="x64" />
  <Properties><DisplayName>Windows App Runtime</DisplayName><Framework>true</Framework></Properties>
</Package>"#;
        let fw = parse_manifest(fw_xml).unwrap();
        assert!(fw.is_framework);
        assert!(fw.executable.is_none());
        assert_eq!(fw.family_name, "Microsoft.WindowsAppRuntime.1.5_8wekyb3d8bbwe");
    }

    #[test]
    fn parses_com_exe_servers_proxy_stubs_and_generates_reg() {
        let xml = r#"<Package>
  <Identity Name="Microsoft.GamingApp" Publisher="CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US" Version="2701.1001.36.0" ProcessorArchitecture="x64" />
  <Applications>
    <Application Id="App" Executable="XboxPcAppCE.exe">
      <Extensions>
        <com:Extension Category="windows.comServer">
          <com:ComServer>
            <com:ExeServer Executable="XboxPcAppFT.exe">
              <com:Class Id="2DE3095A-B49E-418F-B5C1-69D2CCF62A8F" DisplayName="XboxPcAppFT" />
            </com:ExeServer>
          </com:ComServer>
        </com:Extension>
      </Extensions>
    </Application>
  </Applications>
  <Extensions>
    <Extension Category="windows.activatableClass.proxyStub">
      <ProxyStub ClassId="b6fbef4c-449e-4ace-b6b6-077a3648dd34">
        <Path>xCommsPs.dll</Path>
        <Interface Name="IFoo" InterfaceId="3f984725-5096-5b55-8f2d-6ba4ddf10e8b" />
      </ProxyStub>
    </Extension>
  </Extensions>
</Package>"#;
        let exes = parse_com_exe_servers(xml);
        assert_eq!(
            exes,
            vec![("XboxPcAppFT.exe".to_string(), "2DE3095A-B49E-418F-B5C1-69D2CCF62A8F".to_string())]
        );
        let ps = parse_proxy_stubs(xml);
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].0, "b6fbef4c-449e-4ace-b6b6-077a3648dd34");
        assert_eq!(ps[0].1, "xCommsPs.dll");
        assert_eq!(ps[0].2, vec!["3f984725-5096-5b55-8f2d-6ba4ddf10e8b".to_string()]);

        let tmp = std::env::temp_dir().join(format!("favor-msix-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let app_dir = tmp.join("Program Files/WindowsApps/Microsoft.GamingApp_2701.1001.36.0_x64__8wekyb3d8bbwe");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(app_dir.join("AppxManifest.xml"), xml).unwrap();
        fs::write(
            app_dir.join("gamingservicesconfig.json"),
            r#"{"version":{"major":39,"minor":119,"build":19001,"revision":0}}"#,
        )
        .unwrap();

        assert!(ensure_gaming_services_package(&app_dir, &tmp).unwrap());
        let reg_path = rebuild_com_registry(&tmp).unwrap();
        let reg = fs::read_to_string(&reg_path).unwrap();
        assert!(reg.contains("--no-sandbox --disable-gpu-sandbox"));
        assert!(reg.contains("{2DE3095A-B49E-418F-B5C1-69D2CCF62A8F}\\LocalServer32"));
        assert!(reg.contains("XboxPcAppFT.exe"));
        assert!(reg.contains("{b6fbef4c-449e-4ace-b6b6-077a3648dd34}\\InprocServer32"));
        assert!(reg.contains("{3f984725-5096-5b55-8f2d-6ba4ddf10e8b}\\ProxyStubClsid32"));
        assert!(reg.contains("SYSTEM\\CurrentControlSet\\Services\\GamingServices"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
