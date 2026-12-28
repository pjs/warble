// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Takes pictures of the app with made-up people in it:
//! `cargo run -p warble --features demo --bin pictures -- <folder> [name…]`
//!
//! `SIZE=1200x800` sets the size of the window, `SCALE=2` draws twice as fine, and `DARK=1` uses the dark look.

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(folder) = args.next() else {
        eprintln!("pictures <folder> [name…]");
        std::process::exit(2);
    };
    let names: Vec<String> = args.collect();
    if let Err(e) = warble::demo::pictures(std::path::Path::new(&folder), &names) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
