//! FavorOS Camera: `favor-camera`, `--video` to take a film at once, `--selfie` for
//! the small picture over a screen recording. Without a window: `probe [--try]` lists the cameras in numbers,
//! `feed [number]` gives them to another program (`feed.rs`), `check` tries all they can do; `focus [camera|all] [seconds]` tells how calm the lens is;
//! `bench` times the finder; `portrait <picture> <result>` makes a portrait of a picture; `--screenshots <dir>` draws the window off-screen.

mod desk;
mod feed;
mod selfie;
mod window;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|a| a.as_str()) {
        Some("probe") => favor_camera::probe::run(args.get(1).is_some_and(|a| a == "--try")),
        Some("check") => favor_camera::check::run(args.get(1).map(|a| a.as_str())),
        Some("focus") => favor_camera::check::focus(args.get(1).map(|a| a.as_str()).filter(|a| *a != "all"), args.get(2).and_then(|n| n.parse().ok()).unwrap_or(15)),
        Some("vision") => favor_camera::check::vision(args.get(1).map(|a| a.as_str())),
        Some("feed") => match args.get(1).and_then(|n| n.parse().ok()) {
            Some(n) => feed::run(n)?,
            None => feed::list(),
        },
        Some("bench") => favor_camera::check::bench()?,
        Some("compare") if args.len() > 1 => favor_camera::check::compare(std::path::Path::new(&args[1]))?,
        Some("portrait") if args.len() > 2 => {
            let blur = args.get(3).and_then(|b| b.parse().ok()).unwrap_or(0.5);
            favor_camera::check::portrait(&args[1], &args[2], blur)?
        }
        Some("--screenshots") => return window::shots(std::path::Path::new(args.get(1).map_or(".", |a| a.as_str()))),
        Some("--selfie") => return selfie::run(),
        first => return window::run(first == Some("--video")),
    }
    Ok(())
}
