// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The very first databases of a program, opened at the same moment. It stands alone, because only the first ones count.

use std::sync::Barrier;

use warble_sync::store::Store;

#[test]
fn many_at_once() {
    let go = Barrier::new(16);
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| {
                go.wait();
                Store::in_memory().expect("it opens");
            });
        }
    });
}
