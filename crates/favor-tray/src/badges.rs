//! Counters on dock icons (unread messages): programs announce them with the
//! `com.canonical.Unity.LauncherEntry.Update(app_uri, {count, count-visible, …})` signal, as for
//! the docks of Ubuntu and KDE (Telegram, Thunderbird, Element, Chromium apps). Written to
//! `badges.json` beside `items.json`: `{"badges": {"org.telegram.desktop": 5}}` (desktop ids
//! without `.desktop`). A counter goes with the program that sent it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

/// desktop id → (count, sender's unique bus name).
pub type Badges = Arc<Mutex<HashMap<String, (u32, String)>>>;

/// `application://org.telegram.desktop.desktop` → `org.telegram.desktop`.
pub fn desktop_id(app_uri: &str) -> Option<String> {
    let id = app_uri.strip_prefix("application://").unwrap_or(app_uri);
    let id = id.strip_suffix(".desktop").unwrap_or(id);
    (!id.is_empty() && !id.contains('/')).then(|| id.to_string())
}

/// The counter an `Update` sets: `Some(0)` clears it, `None` leaves it as it is.
pub fn count_of(props: &HashMap<String, OwnedValue>) -> Option<u32> {
    let visible = props.get("count-visible").and_then(|v| bool::try_from(v).ok());
    let count = props
        .get("count")
        .and_then(|v| i64::try_from(v).ok().or_else(|| u64::try_from(v).ok().map(|c| c as i64)).or_else(|| i32::try_from(v).ok().map(i64::from)));
    match (visible, count) {
        (Some(false), _) => Some(0),
        (_, Some(c)) if visible != Some(false) => Some(c.clamp(0, u32::MAX as i64) as u32),
        (Some(true), None) => None,
        _ => None,
    }
}

pub fn write(path: &PathBuf, badges: &HashMap<String, (u32, String)>) {
    let map: HashMap<&String, u32> = badges.iter().filter(|(_, (c, _))| *c > 0).map(|(k, (c, _))| (k, *c)).collect();
    let json = serde_json::json!({ "badges": map }).to_string();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

/// Listens on the session bus (blocking: a thread of its own).
pub fn listen(conn: Connection, badges: Badges) {
    let Ok(rule) = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("com.canonical.Unity.LauncherEntry")
        .and_then(|b| b.member("Update"))
        .map(|b| b.build())
    else {
        return;
    };
    let Ok(iter) = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, Some(64)) else { return };
    for msg in iter.flatten() {
        let sender = msg.header().sender().map(|s| s.to_string()).unwrap_or_default();
        let Ok((uri, props)) = msg.body().deserialize::<(String, HashMap<String, OwnedValue>)>() else { continue };
        let (Some(id), Some(count)) = (desktop_id(&uri), count_of(&props)) else { continue };
        if let Ok(mut b) = badges.lock() {
            if count == 0 {
                b.remove(&id);
            } else {
                b.insert(id, (count, sender));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn props(v: &[(&str, Value<'static>)]) -> HashMap<String, OwnedValue> {
        v.iter().map(|(k, v)| (k.to_string(), OwnedValue::try_from(v.clone()).unwrap())).collect()
    }

    #[test]
    fn counters_from_launcher_entry_updates() {
        assert_eq!(desktop_id("application://org.telegram.desktop.desktop").as_deref(), Some("org.telegram.desktop"));
        assert_eq!(desktop_id("application://thunderbird.desktop").as_deref(), Some("thunderbird"));
        assert_eq!(count_of(&props(&[("count", Value::I64(5)), ("count-visible", Value::Bool(true))])), Some(5));
        assert_eq!(count_of(&props(&[("count", Value::I64(5)), ("count-visible", Value::Bool(false))])), Some(0));
        assert_eq!(count_of(&props(&[("count", Value::I64(3))])), Some(3));
        assert_eq!(count_of(&props(&[("progress", Value::F64(0.5))])), None);
    }
}
