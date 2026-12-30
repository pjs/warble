// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Says what a copy of a data folder holds, without any network:
//! `cargo run -p warble --features demo --bin look -- <folder>`
//!
//! `--save <file>` also writes down the changes to the member lists. On another computer `--with <file>` tells whether
//! the two would agree on who is in their rooms.

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(Path::new);
    let Some(folder) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("look <copy of a data folder> [--save <file>] [--with <file>]");
        std::process::exit(2);
    };
    match warble::demo::look(Path::new(folder), after("--save"), after("--with")) {
        Ok(s) => print!("{s}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
