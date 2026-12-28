//! Prints what this computer's graphics cards tell and offer. Only reads.
use std::{sync::Arc, time::Duration};

fn main() {
    let env = Arc::new(favor_sys::gpuctl::Env::default());
    for mut c in favor_sys::gpuctl::find(&env, vec![]) {
        c.live();
        std::thread::sleep(Duration::from_secs(1));
        println!("{:#?}", c.live());
        println!("{:#?}", c.caps());
        println!("{:#?}", c.info());
    }
}
