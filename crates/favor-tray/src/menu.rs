//! `com.canonical.dbusmenu`: the menus of tray items, as a simple tree for the panel.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedValue, Type, Value};

const MENU_IFACE: &str = "com.canonical.dbusmenu";

#[derive(Serialize, Debug, Clone, PartialEq, Default)]
pub struct Node {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    /// Some(state) for checkmark / radio items.
    pub checked: Option<bool>,
    pub children: Vec<Node>,
}

#[derive(Deserialize, Type, Debug)]
#[allow(dead_code)]
struct RawLayout(i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// "_File" → "File" ("__" stays one underscore).
pub fn strip_mnemonic(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '_' {
            if it.peek() == Some(&'_') {
                out.push('_');
                it.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn node_from(id: i32, props: &HashMap<String, OwnedValue>, children: Vec<Node>) -> Option<Node> {
    let get_s = |k: &str| props.get(k).and_then(|v| <&str>::try_from(&**v).ok().map(str::to_string));
    let get_b = |k: &str| props.get(k).and_then(|v| bool::try_from(&**v).ok());
    if get_b("visible") == Some(false) {
        return None;
    }
    let separator = get_s("type").as_deref() == Some("separator");
    let checked = match get_s("toggle-type").as_deref() {
        Some("checkmark") | Some("radio") => Some(props.get("toggle-state").and_then(|v| i32::try_from(&**v).ok()).unwrap_or(0) == 1),
        _ => None,
    };
    Some(Node {
        id,
        label: strip_mnemonic(&get_s("label").unwrap_or_default()),
        enabled: get_b("enabled").unwrap_or(true),
        separator,
        checked,
        children,
    })
}

/// A child of `av`: a variant holding `(ia{sv}av)`.
fn node_from_value(v: &Value<'_>) -> Option<Node> {
    let v = match v {
        Value::Value(inner) => &**inner,
        other => other,
    };
    let Value::Structure(s) = v else { return None };
    let f = s.fields();
    let id = match f.first()? {
        Value::I32(i) => *i,
        _ => return None,
    };
    let props: HashMap<String, OwnedValue> = match f.get(1)? {
        Value::Dict(d) => HashMap::try_from(d.try_clone().ok()?).ok()?,
        _ => HashMap::new(),
    };
    let children = match f.get(2) {
        Some(Value::Array(a)) => a.iter().filter_map(node_from_value).collect(),
        _ => vec![],
    };
    node_from(id, &props, children)
}

/// The whole menu below the root.
pub fn layout(conn: &Connection, service: &str, path: &str) -> zbus::Result<Vec<Node>> {
    let p = Proxy::new(conn, service, path, MENU_IFACE)?;
    let _ = p.call_method("AboutToShow", &(0i32));
    let reply = p.call_method("GetLayout", &(0i32, -1i32, Vec::<String>::new()))?;
    let (_rev, root): (u32, RawLayout) = reply.body().deserialize()?;
    Ok(root.2.iter().filter_map(|c| node_from_value(c)).collect())
}

pub fn click(conn: &Connection, service: &str, path: &str, id: i32) {
    if let Ok(p) = Proxy::new(conn, service, path, MENU_IFACE) {
        let _ = p.call_method("Event", &(id, "clicked", Value::I32(0), 0u32));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mnemonics_and_props() {
        assert_eq!(strip_mnemonic("_Quit"), "Quit");
        assert_eq!(strip_mnemonic("a__b"), "a_b");
        let mut p: HashMap<String, OwnedValue> = HashMap::new();
        p.insert("label".into(), OwnedValue::try_from(Value::from("_Show window")).unwrap());
        p.insert("toggle-type".into(), OwnedValue::try_from(Value::from("checkmark")).unwrap());
        p.insert("toggle-state".into(), OwnedValue::try_from(Value::I32(1)).unwrap());
        let n = node_from(3, &p, vec![]).unwrap();
        assert_eq!(n.label, "Show window");
        assert_eq!(n.checked, Some(true));
        assert!(n.enabled);
        p.insert("visible".into(), OwnedValue::try_from(Value::Bool(false)).unwrap());
        assert!(node_from(3, &p, vec![]).is_none());
    }
}
