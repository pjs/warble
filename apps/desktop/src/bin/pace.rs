// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Measures how quickly the app answers, with 60 rooms and a hundred people in one of them:
//! `cargo run --release -p warble --features demo --bin pace -- [part of a name]`

fn main() {
    warble::demo::pace::run(&std::env::args().nth(1).unwrap_or_default());
}
