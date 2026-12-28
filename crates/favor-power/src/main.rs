//! `favor-power --service`: the root service behind Settings → Power (see `service`).
//! `favor-power --gpu`: the one behind Settings → Graphics (see `gpu`).

fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("--service") => Ok(favor_power::service::run()?),
        Some("--gpu") => Ok(favor_power::gpu::run()?),
        _ => Err(favor_config::open_request::settings_page("power").into()),
    }
}
