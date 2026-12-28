//! Google Services (GApps / microG) & Uncertified Device Registration helper (`59.9`).
//!
//! Because custom AOSP builds are not Google Play Protect certified, users sign in after
//! registering their GSF `android_id` at `https://www.google.com/android/uncertified/`.
//! This module reads/generates that `android_id`, formats it for the registration wizard,
//! and reserves the overlay slot for switching to microG.

use std::io::Read;
use std::fs;
use std::path::Path;

use crate::config::{GappsVariant, SystemAndroidConfig, UserAndroidConfig, UserPaths};

pub const PLAY_STORE: &str = "com.android.vending";
pub const UNCERTIFIED_REGISTER_URL: &str = "https://www.google.com/android/uncertified/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleStatus {
    pub variant: GappsVariant,
    pub android_id: Option<String>,
    pub registered: bool,
    pub register_url: &'static str,
}

/// Reads the GSF `android_id` (decimal string) from the running container or cached `/data` file.
pub fn read_android_id(paths: &UserPaths) -> Option<String> {
    // Google Play services write it down when they first reach Google's server.
    let kept = paths.data_dir.join("data/com.google.android.gms/shared_prefs/Checkin.xml");
    if let Some(id) = read_android_file(&kept).and_then(|raw| checkin_android_id(&String::from_utf8_lossy(&raw))) {
        let _ = fs::write(paths.user_dir.join("android_id"), format!("{id}\n"));
        return Some(id);
    }

    // The one known from the last run.
    fs::read_to_string(paths.user_dir.join("android_id"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

/// Android owns this file: no links, no pipes, no endless reads.
fn read_android_file(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(1 << 20).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// `<string name="android_id">…</string>` of the services' settings.
fn checkin_android_id(xml: &str) -> Option<String> {
    let rest = xml.split_once("name=\"android_id\"")?.1;
    let rest = rest.trim_start_matches([' ', '>']).trim_start_matches("value=\"");
    let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (id.len() >= 10 && id.len() <= 20).then_some(id)
}

pub fn status(paths: &UserPaths) -> GoogleStatus {
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    let scfg = SystemAndroidConfig::load(&paths.system_config);
    GoogleStatus {
        variant: scfg.gapps_variant,
        android_id: read_android_id(paths),
        registered: ucfg.google_registered,
        register_url: UNCERTIFIED_REGISTER_URL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_number_of_the_device() {
        let xml = r#"<map><long name="a" value="1" /><string name="android_id">4123456789012345678</string></map>"#;
        assert_eq!(checkin_android_id(xml).as_deref(), Some("4123456789012345678"));
        assert_eq!(checkin_android_id(r#"<long name="android_id" value="4123456789012345678" />"#).as_deref(), Some("4123456789012345678"));
        assert_eq!(checkin_android_id(r#"<string name="android_id">0</string>"#), None);
        assert_eq!(checkin_android_id(""), None);
    }
}
