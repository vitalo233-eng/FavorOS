//! `favor-hotspot --service` is the root service; `on`, `off` and `state` ask it from a terminal.

use favor_hotspot::{ask, service, Request};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let req = match std::env::args().nth(1).as_deref() {
        Some("--service") => return Ok(service::run()?),
        Some("on") => Request::On,
        Some("off") => Request::Off,
        Some("state") => Request::State,
        _ => return Err("favor-hotspot on | off | state".into()),
    };
    let mut state = ask(&req).map_err(|e| format!("{e:?}"))?;
    // A terminal keeps what it shows.
    state.config.password.clear();
    println!("{}", serde_json::to_string_pretty(&state)?);
    Ok(())
}
