//! Access points of the internet, by the code of the operator.

use std::path::Path;

/// From the package mobile-broadband-provider-info.
pub const LIST: &str = "/usr/share/mobile-broadband-provider-info/apns-conf.xml";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Apn {
    pub name: String,
    pub user: String,
    pub password: String,
}

fn attribute(tag: &str, name: &str) -> String {
    let key = format!(" {name}=\"");
    let Some(at) = tag.find(&key) else { return String::new() };
    let value = &tag[at + key.len()..];
    let value = &value[..value.find('"').unwrap_or(0)];
    value.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// What to try for the operator (`mcc` and `mnc` as one number), in this order. The first is
/// nameless: most networks of today give their own.
fn candidates_in(list: &str, operator: &str) -> Vec<Apn> {
    let mut out = vec![Apn::default()];
    for tag in list.split("<apn ").skip(1) {
        let tag = format!(" {}", tag.split('>').next().unwrap_or_default());
        if format!("{}{}", attribute(&tag, "mcc"), attribute(&tag, "mnc")) != operator || attribute(&tag, "type").contains("mms") {
            continue;
        }
        let a = Apn { name: attribute(&tag, "apn"), user: attribute(&tag, "user"), password: attribute(&tag, "password") };
        if !a.name.is_empty() && !out.contains(&a) {
            out.push(a);
        }
    }
    out[1..].sort_by_key(|a| a.name != "internet");
    out
}

pub fn candidates(operator: &str) -> Vec<Apn> {
    candidates_in(&std::fs::read_to_string(Path::new(LIST)).unwrap_or_default(), operator)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operator_finds_its_access_points() {
        let list = r#"<?xml version="1.0"?><apns>
            <apn carrier="A&amp;B" mcc="255" mnc="99" apn="old.example" user="u&amp;v" password="p" type="default,supl"/>
            <apn carrier="MMS" mcc="255" mnc="99" apn="mms.example" type="default,mms"/>
            <apn carrier="N" mcc="255" mnc="99" apn="internet" type="default,supl"/>
            <apn carrier="N" mcc="255" mnc="99" apn="internet" type="default,supl"/>
            <apn carrier="Other" mcc="255" mnc="98" apn="other" type="default"/></apns>"#;
        let names: Vec<String> = candidates_in(list, "25599").into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["", "internet", "old.example"]);
        assert_eq!(candidates_in(list, "25599")[2].user, "u&v");
        assert_eq!(candidates_in("", "25599"), [Apn::default()]);
    }
}
