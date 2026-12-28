//! `Access` backend: «may this program use the camera?», asked by `favor-ask`.

use super::{dialog, get_str, owned};
use std::collections::HashMap;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// `(id, label, [(option, name)], initial)`; without options it is a plain yes or no.
type Choice = (String, String, Vec<(String, String)>, String);

pub fn choices(options: &HashMap<String, OwnedValue>) -> Vec<Choice> {
    options.get("choices").and_then(|v| v.try_clone().ok()).and_then(|v| Value::from(v).try_into().ok()).unwrap_or_default()
}

pub fn choice_args(choices: &[Choice]) -> Vec<String> {
    let mut args = Vec::new();
    for (id, label, options, initial) in choices {
        args.extend(["--choice".into(), id.clone(), label.clone(), initial.clone(), options.len().to_string()]);
        args.extend(options.iter().flat_map(|(o, n)| [o.clone(), n.clone()]));
    }
    args
}

/// `id=option` lines of the window, only for what was asked.
pub fn chosen(out: &str, choices: &[Choice]) -> Vec<(String, String)> {
    out.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(id, _)| choices.iter().any(|c| c.0 == *id))
        .map(|(id, o)| (id.to_string(), o.to_string()))
        .collect()
}

pub struct Access;

#[zbus::interface(name = "org.freedesktop.impl.portal.Access")]
impl Access {
    #[allow(clippy::too_many_arguments)]
    async fn access_dialog(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        parent: String,
        title: String,
        subtitle: String,
        body: String,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let asked = choices(&options);
        let mut args = vec!["--title".to_string(), title, "--subtitle".into(), subtitle, "--body".into(), body];
        for (key, arg) in [("icon", "--icon"), ("deny_label", "--deny"), ("grant_label", "--grant")] {
            args.extend([arg.to_string(), get_str(&options, key).replace('_', if key == "icon" { "_" } else { "" })]);
        }
        args.extend(choice_args(&asked));
        match dialog::run(conn, handle, &parent, "favor-ask", &args).await {
            Some(out) => (0, HashMap::from([("choices".to_string(), owned(Value::from(chosen(&out, &asked))))])),
            None => (1, HashMap::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_go_to_the_window_and_back() {
        let list: Vec<Choice> = vec![("cam".into(), "Camera".into(), vec![("a".into(), "Front".into())], "a".into()), ("keep".into(), "Remember".into(), vec![], "true".into())];
        let o = HashMap::from([("choices".to_string(), owned(Value::from(list.clone())))]);
        assert_eq!(choices(&o), list);
        assert_eq!(choice_args(&list).join(" "), "--choice cam Camera a 1 a Front --choice keep Remember true 0");
        assert_eq!(chosen("cam=a\nother=x\n", &list), [("cam".to_string(), "a".to_string())]);
        assert!(choices(&HashMap::new()).is_empty());
    }
}
