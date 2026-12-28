//! `favor-privacy --daemon`: the service of the session (root); `--state`: the state as text.
//! The page about it is in Settings → Privacy.

use favor_config::privacy::FEED;
use favor_privacy::{daemon, State};
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("--daemon") => Ok(daemon::run(&favor_config::favor_root())?),
        Some("--state") => {
            let s = State::read(Path::new(FEED), Path::new("/proc")).ok_or("the service is not running")?;
            print!("{}", toml::to_string(&s)?);
            Ok(())
        }
        _ => Err(favor_config::open_request::settings_page("privacy").into()),
    }
}
