//! `favor-fans --service`: the root service behind Settings → Fans (see `service`).

fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("--service") => Ok(favor_fans::service::guard()?),
        Some("--worker") => Ok(favor_fans::service::work()?),
        _ => Err(favor_config::open_request::settings_page("fans").into()),
    }
}
