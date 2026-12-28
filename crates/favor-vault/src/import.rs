//! Passwords from a CSV file of Chrome (and its relatives), Firefox or Bitwarden.

use crate::{EntryKind, VaultData, VaultEntry};
use zeroize::{Zeroize, Zeroizing};

pub const MAX_CSV: u64 = 32 << 20;

/// Records of a CSV file (RFC 4180): quotes, commas and line breaks inside quotes.
fn records(text: &str) -> Vec<Vec<Zeroizing<String>>> {
    let mut rows = Vec::new();
    let mut row: Vec<Zeroizing<String>> = Vec::new();
    let mut field = Zeroizing::new(String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted && chars.peek() == Some(&'\n') => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows.retain(|r| r.iter().any(|f| !f.is_empty()));
    rows
}

/// `example.org` of an address: a title when the file has none.
pub fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let h = rest.split(['/', '?', '#']).next().unwrap_or("");
    let h = h.rsplit('@').next().unwrap_or("");
    h.strip_prefix("www.").unwrap_or(h).to_string()
}

/// The sign-ins of the file, or `None` when it is none of the known kinds.
pub fn parse(text: &str) -> Option<Vec<VaultEntry>> {
    let mut rows = records(text.trim_start_matches('\u{feff}')).into_iter();
    let head: Vec<String> = rows.next()?.iter().map(|h| h.trim().to_ascii_lowercase()).collect();
    let col = |names: &[&str]| head.iter().position(|h| names.contains(&h.as_str()));
    let password = col(&["password", "login_password"])?;
    let user = col(&["username", "login_username"])?;
    let url = col(&["url", "login_uri"]);
    let name = col(&["name"]);
    let note = col(&["note", "notes"]);
    let totp = col(&["login_totp", "totp", "otpauth"]);
    let kind = col(&["type"]);
    if url.is_none() && name.is_none() {
        return None;
    }
    let mut out = Vec::new();
    for row in rows {
        let get = |i: Option<usize>| i.and_then(|i| row.get(i)).map(|f| f.trim_end_matches(['\r', '\n']).to_string()).unwrap_or_default();
        // Firefox keeps its account among the passwords; it is of no use elsewhere.
        let address = get(url);
        if address.starts_with("chrome://") {
            continue;
        }
        let is_note = get(kind) == "note";
        let mut e = VaultEntry::new(if is_note { EntryKind::SecureNote } else { EntryKind::Login });
        e.title = get(name);
        e.username = get(Some(user));
        e.secret = get(Some(password));
        // Bitwarden puts several addresses in one field.
        e.url = address.split(',').next().unwrap_or("").to_string();
        e.totp_secret = get(totp);
        e.notes = get(note);
        e.changed = crate::now();
        if e.title.is_empty() {
            e.title = host(&e.url);
        }
        if e.title.is_empty() && e.username.is_empty() && e.secret.is_empty() {
            continue;
        }
        out.push(e);
    }
    Some(out)
}

/// The entries that are not in the vault yet.
pub fn only_new(data: &VaultData, found: Vec<VaultEntry>) -> Vec<VaultEntry> {
    let mut seen: std::collections::HashSet<[u8; 32]> = data.entries.iter().map(mark).collect();
    found.into_iter().filter(|e| seen.insert(mark(e))).collect()
}

fn mark(e: &VaultEntry) -> [u8; 32] {
    let mut all = [&e.title, &e.username, &e.secret, &e.url, &e.totp_secret, &e.notes].map(|s| format!("{}:{s}", s.len())).concat();
    let d = ring::digest::digest(&ring::digest::SHA256, all.as_bytes());
    all.zeroize();
    d.as_ref().try_into().unwrap_or([0; 32])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_firefox_and_bitwarden() {
        let chrome = "\u{feff}name,url,username,password,note\r\nShop,https://shop.org/a,alex,\"p,\"\"a\n b\",\r\n,https://www.mail.org/login,me@mail.org,x,home\r\n";
        let v = parse(chrome).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].title.as_str(), v[0].secret.as_str()), ("Shop", "p,\"a\n b"));
        assert_eq!((v[1].title.as_str(), v[1].notes.as_str()), ("mail.org", "home"));

        let firefox = "\"url\",\"username\",\"password\",\"httpRealm\",\"formActionOrigin\",\"guid\",\"timeCreated\",\"timeLastUsed\",\"timePasswordChanged\"\n\"https://a.org\",\"u\",\"p\",,\"https://a.org\",\"{x}\",\"1\",\"1\",\"1\"\n\"chrome://FirefoxAccounts\",\"u\",\"token\",\"r\",,\"{y}\",\"1\",\"1\",\"1\"";
        let v = parse(firefox).unwrap();
        assert_eq!((v.len(), v[0].title.as_str(), v[0].username.as_str()), (1, "a.org", "u"));

        let bitwarden = "folder,favorite,type,name,notes,fields,reprompt,login_uri,login_username,login_password,login_totp\n,,login,Git,,,0,\"https://git.org,https://git.io\",dev,pw,JBSWY3DPEHPK3PXP\n,,note,Safe,\"two\nlines\",,0,,,,\n";
        let v = parse(bitwarden).unwrap();
        assert_eq!((v[0].url.as_str(), v[0].totp_secret.as_str()), ("https://git.org", "JBSWY3DPEHPK3PXP"));
        assert_eq!((v[1].kind, v[1].notes.as_str()), (EntryKind::SecureNote, "two\nlines"));
    }

    #[test]
    fn the_same_file_twice_adds_nothing() {
        let csv = "name,url,username,password\nA,https://a.org,u,p\nA,https://a.org,u,p\nA,https://a.org,u,other\n";
        let mut data = VaultData::default();
        let new = only_new(&data, parse(csv).unwrap());
        assert_eq!(new.len(), 2);
        data.entries.extend(new);
        assert!(only_new(&data, parse(csv).unwrap()).is_empty());
    }

    #[test]
    fn other_files_are_not_taken() {
        for bad in ["", "a,b,c\n1,2,3\n", "username,password\nu,p\n", "\"", "name\n"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
        // A quote never closed and short rows lose nothing and do not panic.
        assert_eq!(parse("name,url,username,password\nA\nB,u,v,\"open").unwrap().len(), 2);
    }
}
