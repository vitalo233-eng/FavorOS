//! Prints the configuration of a chain, for trying it in a PipeWire of its own:
//! `cargo run -p favor-sound --example conf -- mic echo denoise_on=1`.
use favor_sound::engine::{conf, index, values, Chain, Links};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let chain = if args.first().is_some_and(|a| a == "mic") { Chain::Mic } else { Chain::Output };
    let mut v = values(chain, &Default::default());
    for a in &args {
        if let Some((name, x)) = a.split_once('=') {
            if let (Some(i), Ok(x)) = (index(chain, name), x.parse()) {
                v[i] = x;
            }
        }
    }
    print!("{}", conf(chain, &v, Links { echo: args.iter().any(|a| a == "echo"), strong: args.iter().any(|a| a == "strong") }));
}
