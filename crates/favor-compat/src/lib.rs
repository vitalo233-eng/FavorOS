//! Automatic compatibility profiling engine for FavorOS.
//!
//! Eliminates manual Wine / winetricks / Proton tweaking by inspecting PE
//! metadata (`favor-pe`) and applying declarative rules from `compat-db.toml`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use thiserror::Error;
use favor_pe::{DpiAwareness, ExecutionLevel, PeArch, PeInfo};

const DEFAULT_COMPAT_DB: &str = include_str!("../../../config/compat-db.toml");

#[derive(Debug, Error)]
pub enum CompatError {
    #[error("I/O error reading compat database: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse compat-db.toml: {0}")]
    Parse(#[from] toml::de::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsBackend {
    None,
    Vulkan,
    Dxvk,
    Vkd3d,
    WineD3d,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatDefaults {
    #[serde(default = "default_true")]
    pub use_ntsync: bool,
    #[serde(default = "default_true")]
    pub use_wayland: bool,
    #[serde(default = "default_true")]
    pub enable_dxvk: bool,
    #[serde(default = "default_true")]
    pub enable_vkd3d: bool,
    #[serde(default = "default_true")]
    pub large_address_aware: bool,
    #[serde(default = "default_true")]
    pub shader_cache: bool,
}

fn default_true() -> bool {
    true
}

impl Default for CompatDefaults {
    fn default() -> Self {
        Self {
            use_ntsync: true,
            use_wayland: false,
            enable_dxvk: true,
            enable_vkd3d: true,
            large_address_aware: true,
            shader_cache: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppRule {
    pub name: String,
    #[serde(default)]
    pub match_exe: Vec<String>,
    #[serde(default)]
    pub match_imports: Vec<String>,
    pub windows_version: Option<String>,
    pub graphics_backend: Option<GraphicsBackend>,
    #[serde(default)]
    pub dll_overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub required_runtimes: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Overrides the Wine graphics driver for this program (false = X11 through XWayland,
    /// e.g. for programs that need their tray icon).
    #[serde(default)]
    pub use_wayland: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatDb {
    #[serde(default)]
    pub defaults: CompatDefaults,
    #[serde(default)]
    pub app: Vec<AppRule>,
}

impl CompatDb {
    /// Loads the built-in default compatibility database.
    pub fn load_default() -> Result<Self, CompatError> {
        Ok(toml::from_str(DEFAULT_COMPAT_DB)?)
    }

    /// Loads from a file on disk, falling back to the built-in default if absent.
    pub fn load_from_path_or_default(path: impl AsRef<Path>) -> Result<Self, CompatError> {
        let mut db = Self::load_default()?;
        if path.as_ref().exists() {
            let text = fs::read_to_string(path)?;
            let overlay: CompatDb = toml::from_str(&text)?;
            db.defaults = overlay.defaults;
            db.app.extend(overlay.app);
        }
        Ok(db)
    }

    /// Synthesizes a zero-configuration launch profile from PE binary metadata.
    pub fn build_profile(&self, exe_name: &str, pe: &PeInfo) -> LaunchProfile {
        let exe_lower = exe_name.to_ascii_lowercase();
        let imported = pe.imported_dlls_lower();

        let mut profile = LaunchProfile {
            exe_name: exe_name.to_string(),
            arch: pe.arch,
            is_gui: pe.subsystem.is_gui(),
            is_installer: pe.installer_kind.is_some(),
            requires_elevation: pe
                .manifest
                .as_ref()
                .and_then(|m| m.execution_level)
                == Some(ExecutionLevel::RequireAdministrator),
            dpi_awareness: pe.manifest.as_ref().and_then(|m| m.dpi_awareness),
            windows_version: None,
            graphics_backend: infer_graphics_backend(pe, &imported, &self.defaults),
            use_ntsync: self.defaults.use_ntsync,
            use_wayland: self.defaults.use_wayland && pe.subsystem.is_gui(),
            large_address_aware: self.defaults.large_address_aware && pe.arch == PeArch::X86,
            dll_overrides: BTreeMap::new(),
            required_runtimes: BTreeSet::new(),
            env: BTreeMap::new(),
            extra_args: Vec::new(),
            matched_rules: Vec::new(),
        };

        if pe.is_dotnet {
            profile.required_runtimes.insert("dotnet-mono".to_string());
        }

        // Apply matching declarative rules in order (later rules can refine earlier ones).
        for rule in &self.app {
            let exe_hit = rule
                .match_exe
                .iter()
                .any(|pat| wildcard_match(&pat.to_ascii_lowercase(), &exe_lower));
            let import_hit = rule
                .match_imports
                .iter()
                .any(|dll| imported.iter().any(|imp| imp.eq_ignore_ascii_case(dll)));

            if exe_hit || import_hit {
                profile.matched_rules.push(rule.name.clone());
                if let Some(ref ver) = rule.windows_version {
                    profile.windows_version = Some(ver.clone());
                }
                if let Some(w) = rule.use_wayland {
                    profile.use_wayland = w && pe.subsystem.is_gui();
                }
                if let Some(gb) = rule.graphics_backend {
                    // Never downgrade VKD3D (DX12) to DXVK if a binary imports both DXGI/D3D11 and D3D12
                    if !(profile.graphics_backend == GraphicsBackend::Vkd3d
                        && gb == GraphicsBackend::Dxvk)
                    {
                        profile.graphics_backend = gb;
                    }
                }
                for (k, v) in &rule.dll_overrides {
                    profile.dll_overrides.insert(k.clone(), v.clone());
                }
                for rt in &rule.required_runtimes {
                    profile.required_runtimes.insert(rt.clone());
                }
                for (k, v) in &rule.env {
                    profile.env.insert(k.clone(), v.clone());
                }
                for arg in &rule.extra_args {
                    if !profile.extra_args.contains(arg) {
                        profile.extra_args.push(arg.clone());
                    }
                }
            }
        }

        // Populate system-level environment variables transparently
        if profile.large_address_aware {
            profile
                .env
                .insert("WINE_LARGE_ADDRESS_AWARE".into(), "1".into());
        }
        if profile.use_ntsync {
            profile.env.insert("WINENTSYNC".into(), "1".into());
        }
        if !self.defaults.shader_cache {
            profile.env.entry("DXVK_SHADER_CACHE".into()).or_insert_with(|| "0".into());
            profile.env.entry("VKD3D_SHADER_CACHE_PATH".into()).or_insert_with(|| "0".into());
        }
        if let Some(dpi) = profile.dpi_awareness {
            let label = match dpi {
                DpiAwareness::PerMonitorV2 => "permonitorv2",
                DpiAwareness::PerMonitor => "permonitor",
                DpiAwareness::System => "system",
                DpiAwareness::Unaware => "unaware",
            };
            profile.env.insert("FAVOR_DPI_MODE".into(), label.into());
        }

        profile
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchProfile {
    pub exe_name: String,
    pub arch: PeArch,
    pub is_gui: bool,
    pub is_installer: bool,
    pub requires_elevation: bool,
    pub dpi_awareness: Option<DpiAwareness>,
    /// Another Windows than the system's for this program (`win7`, `win10`...); `None`: the system's.
    pub windows_version: Option<String>,
    pub graphics_backend: GraphicsBackend,
    pub use_ntsync: bool,
    pub use_wayland: bool,
    pub large_address_aware: bool,
    pub dll_overrides: BTreeMap<String, String>,
    pub required_runtimes: BTreeSet<String>,
    pub env: BTreeMap<String, String>,
    pub extra_args: Vec<String>,
    pub matched_rules: Vec<String>,
}

impl LaunchProfile {
    /// Formats DLL overrides into standard `WINEDLLOVERRIDES` syntax (`a=n,b;c=n`).
    pub fn formatted_dll_overrides(&self) -> Option<String> {
        if self.dll_overrides.is_empty() {
            return None;
        }
        let s = self
            .dll_overrides
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(";");
        Some(s)
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == text;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = text;
    if let Some(&first) = parts.first() {
        if !first.is_empty() {
            match rest.strip_prefix(first) {
                Some(r) => rest = r,
                None => return false,
            }
        }
    }
    for &part in &parts[1..parts.len() - 1] {
        if part.is_empty() {
            continue;
        }
        match rest.find(part) {
            Some(idx) => rest = &rest[idx + part.len()..],
            None => return false,
        }
    }
    if let Some(&last) = parts.last() {
        if !last.is_empty() {
            return rest.ends_with(last);
        }
    }
    true
}

fn infer_graphics_backend(
    pe: &PeInfo,
    imported: &[String],
    defaults: &CompatDefaults,
) -> GraphicsBackend {
    if !pe.subsystem.is_gui() {
        return GraphicsBackend::None;
    }
    let has = |dll: &str| imported.iter().any(|i| i == dll);
    if has("d3d12.dll") && defaults.enable_vkd3d {
        GraphicsBackend::Vkd3d
    } else if (has("d3d11.dll") || has("d3d10.dll") || has("d3d9.dll") || has("d3d8.dll"))
        && defaults.enable_dxvk
    {
        GraphicsBackend::Dxvk
    } else if has("vulkan-1.dll") {
        GraphicsBackend::Vulkan
    } else {
        GraphicsBackend::WineD3d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_pe::builder::PeBuilder;

    #[test]
    fn selects_vkd3d_and_vcredist_for_dx12_app() {
        let db = CompatDb::load_default().expect("default db parses");
        let bytes = PeBuilder::new_x64_gui()
            .add_import("d3d12.dll", &["D3D12CreateDevice"])
            .add_import("d3d11.dll", &["D3D11CreateDevice"])
            .add_import("vcruntime140.dll", &["__C_specific_handler"])
            .build();
        let pe = PeInfo::parse(&bytes).unwrap();
        let profile = db.build_profile("CyberGame.exe", &pe);

        assert_eq!(profile.graphics_backend, GraphicsBackend::Vkd3d);
        assert!(profile.use_ntsync);
        // X11 driver for Wine (tray, one driver per Wine session).
        assert!(!profile.use_wayland);
        assert!(profile.required_runtimes.contains("vcredist-2022"));
        assert!(profile.dll_overrides.contains_key("d3d12"));
        assert!(profile.formatted_dll_overrides().unwrap().contains("d3d12=native,builtin"));
    }

    #[test]
    fn wine_uses_the_x11_driver_unless_a_rule_asks_for_wayland() {
        let mut db = CompatDb::load_default().expect("default db parses");
        let bytes = PeBuilder::new_x64_gui().add_import("user32.dll", &["CreateWindowExW"]).build();
        let pe = PeInfo::parse(&bytes).unwrap();
        assert!(!db.build_profile("Editor.exe", &pe).use_wayland);
        db.app.push(AppRule {
            name: "wl".into(),
            match_exe: vec!["editor.exe".into()],
            match_imports: vec![],
            windows_version: None,
            graphics_backend: None,
            dll_overrides: Default::default(),
            required_runtimes: vec![],
            env: Default::default(),
            extra_args: vec![],
            use_wayland: Some(true),
        });
        assert!(db.build_profile("Editor.exe", &pe).use_wayland);
    }

    #[test]
    fn selects_dotnet_and_console_mode_for_cli_app() {
        let db = CompatDb::load_default().expect("default db parses");
        let bytes = PeBuilder::new_x86_console()
            .add_import("mscoree.dll", &["_CorExeMain"])
            .with_dotnet_header()
            .build();
        let pe = PeInfo::parse(&bytes).unwrap();
        let profile = db.build_profile("tool.exe", &pe);

        assert_eq!(profile.graphics_backend, GraphicsBackend::None);
        assert!(!profile.use_wayland);
        assert!(profile.large_address_aware);
        assert!(profile.required_runtimes.contains("dotnet-mono"));
    }

    #[test]
    fn matches_wildcard_ue_and_legacy_cpu_topology_rules() {
        let db = CompatDb::load_default().expect("default db parses");
        let bytes = PeBuilder::new_x64_gui()
            .add_import("d3d12.dll", &["D3D12CreateDevice"])
            .build();
        let pe = PeInfo::parse(&bytes).unwrap();
        let ue = db.build_profile("Palworld-Win64-Shipping.exe", &pe);
        assert_eq!(ue.graphics_backend, GraphicsBackend::Vkd3d);
        assert!(!ue.env.contains_key("VKD3D_FEATURE_LEVEL"), "the card reports its own feature level");
        assert!(ue.matched_rules.iter().any(|r| r.contains("Unreal Engine")));

        let legacy_bytes = PeBuilder::new_x64_gui()
            .add_import("d3d9.dll", &["Direct3DCreate9"])
            .build();
        let legacy_pe = PeInfo::parse(&legacy_bytes).unwrap();
        let legacy = db.build_profile("FalloutNV.exe", &legacy_pe);
        assert_eq!(legacy.env.get("WINE_CPU_TOPOLOGY").map(String::as_str), Some("8"));
        assert_eq!(legacy.env.get("WINE_LARGE_ADDRESS_AWARE").map(String::as_str), Some("1"));
    }
}
