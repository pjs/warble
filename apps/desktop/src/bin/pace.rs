// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Measures how quickly the app answers, with 60 rooms and a hundred people in one of them:
//! `cargo run --release -p warble --features demo --bin pace -- [part of a name]`
//!
//! With `smooth` in front of it, it measures every picture of everything that moves, as at 240 Hz. `window` does the same
//! in a real window, in step with the screen, and `free` as fast as the computer can.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let name = |i: usize| args.get(i).map_or("", String::as_str);
    match name(0) {
        "window" => warble::demo::smooth::window(name(1), false),
        "free" => warble::demo::smooth::window(name(1), true),
        "smooth" => warble::demo::smooth::run(name(1)),
        only => warble::demo::pace::run(only),
    }
}
