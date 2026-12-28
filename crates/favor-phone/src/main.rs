//! `favor-phone`: calls gone by, people and the keypad; `favor-phone --messages`: SMS. The modem
//! belongs to `favor-celld`; the call itself is shown by the desktop.
//!
//!   favor-phone [NUMBER | tel:NUMBER | people.vcf]
//!   favor-phone --messages [NUMBER | sms:NUMBER]

mod messages;
mod phone;
mod shots;
mod view;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use favor_cell::{Answer, Ask, News};
use favor_config::Settings;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

slint::include_modules!();

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let settings = Settings::load(&favor_config::favor_root());
    favor_config::i18n::set_lang(&settings.locale.language);
    let given = |i: usize| args.get(i).cloned().unwrap_or_default();
    let done = match given(0).as_str() {
        "--screenshots" => shots::render(args.get(1).map_or(".", String::as_str)),
        "--messages" => messages::window(&settings, &given(1)),
        s if s.starts_with("sms:") || s.starts_with("smsto:") => messages::window(&settings, s),
        s => phone::window(&settings, s),
    };
    if let Err(e) = done {
        eprintln!("favor-phone: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

pub type Failed = Box<dyn std::error::Error>;

/// The number of `tel:+380…`, `sms:+380…?body=…` or as it is.
fn number_in(arg: &str) -> Option<String> {
    let n = arg.split_once(':').map_or(arg, |(_, n)| n);
    let n = n.split(['?', ';']).next().unwrap_or_default().trim_start_matches("//").replace("%2B", "+").replace("%2b", "+").replace("%20", " ").replace("%23", "#");
    favor_cell::number::clean(&n)
}

fn run_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| "/tmp".into(), PathBuf::from)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn h24() -> bool {
    Settings::load(&favor_config::favor_root()).panel.clock_24h
}

fn contacts() -> PathBuf {
    favor_cell::contacts::file(&PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/root".into())))
}

fn list<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn all<T: Clone + 'static>(m: &ModelRc<T>) -> Vec<T> {
    m.iter().collect()
}

/// Asks the service away from the window and comes back with the answer.
fn later<U: ComponentHandle + 'static>(ui: &U, what: Ask, then: impl FnOnce(&U, Answer) + Send + 'static) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let a = favor_cell::ask(&what);
        let _ = weak.upgrade_in_event_loop(move |ui| then(&ui, a));
    });
}

/// Hears the service as long as the window is open; `None`: it is gone.
fn follow<U: ComponentHandle + 'static>(ui: &U, heard: fn(&U, Option<News>)) {
    let weak = ui.as_weak();
    std::thread::spawn(move || loop {
        if let Ok(mut f) = favor_cell::follow() {
            while let Some(n) = f.next() {
                if weak.upgrade_in_event_loop(move |ui| heard(&ui, Some(n))).is_err() {
                    return;
                }
            }
        }
        if weak.upgrade_in_event_loop(move |ui| heard(&ui, None)).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    });
}

/// Starts this program again with these words: its other window.
fn other(args: &[&str]) {
    let me = std::env::current_exe().unwrap_or_else(|_| "favor-phone".into());
    if let Err(e) = std::process::Command::new(me).args(args).spawn() {
        eprintln!("favor-phone: {e}");
    }
}

fn copy(what: &str) -> bool {
    use std::io::Write;
    let child = std::process::Command::new("wl-copy").stdin(std::process::Stdio::piped()).spawn();
    child.is_ok_and(|mut c| c.stdin.take().is_some_and(|mut i| i.write_all(what.as_bytes()).is_ok()) && c.wait().is_ok_and(|s| s.success()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_name_a_number() {
        assert_eq!(number_in("tel:+380-44-000-00-01").as_deref(), Some("+380440000001"));
        assert_eq!(number_in("sms:%2B380440000001?body=x").as_deref(), Some("+380440000001"));
        assert_eq!(number_in("0440000001").as_deref(), Some("0440000001"));
        assert_eq!(number_in("tel:abc"), None);
    }
}
