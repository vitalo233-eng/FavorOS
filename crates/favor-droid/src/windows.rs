//! Windows of Android programs. Android itself opens them (`FavorBridge`, `Windows.java`): every
//! program gets a display of its own, shown on the desktop as a window.

use crate::config::UserPaths;
use crate::container;

const PROVIDER: &str = "content://ua.pp.favoros.bridge";

/// Opens `package`, or `uri` in it, or `uri` in whatever program opens such addresses.
pub fn open(paths: &UserPaths, package: Option<&str>, uri: Option<&str>, token: Option<&str>) -> Result<(), String> {
    call(paths, "open", &[("package", package), ("uri", uri), ("token", token)])
}

/// Asks the bridge program inside Android.
pub fn call(paths: &UserPaths, method: &str, extras: &[(&str, Option<&str>)]) -> Result<(), String> {
    let mut args = vec![
        "/system/bin/content".to_string(),
        "call".into(),
        "--uri".into(),
        PROVIDER.into(),
        "--method".into(),
        method.into(),
    ];
    for &(key, value) in extras {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            args.extend(["--extra".to_string(), extra(key, v)]);
        }
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    answer(&container::exec_in_container(paths, &args)?)
}

/// `content` takes a value apart at its colons, so addresses go through it percent-encoded.
fn extra(key: &str, value: &str) -> String {
    let mut out = format!("{key}:s:");
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `Result: Bundle[{result=ok}]`, or an error in its place.
fn answer(out: &str) -> Result<(), String> {
    if out.contains("result=ok") {
        return Ok(());
    }
    let said = out.split_once("result=error: ").map(|(_, e)| e.trim().trim_end_matches("}]"));
    Err(said.unwrap_or("Android did not open the window").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_reach_android_in_one_piece() {
        assert_eq!(extra("package", "org.mozilla.firefox"), "package:s:org.mozilla.firefox");
        assert_eq!(extra("uri", "https://a.b/ж?x=1"), "uri:s:https%3A%2F%2Fa.b%2F%D0%B6%3Fx%3D1");
    }

    #[test]
    fn errors_of_android_are_shown() {
        assert_eq!(answer("Result: Bundle[{result=ok}]\n"), Ok(()));
        assert_eq!(
            answer("Result: Bundle[{result=error: x has nothing to open}]\n"),
            Err("x has nothing to open".into())
        );
        assert!(answer("[ERROR] Unsupported").is_err());
    }
}
