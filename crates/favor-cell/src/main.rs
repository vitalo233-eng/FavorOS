//! `favor-celld`: the service of mobile networks. See the library.

fn main() {
    if let Err(e) = favor_cell::service::run() {
        eprintln!("[favor-celld] {e}");
        std::process::exit(1);
    }
}
