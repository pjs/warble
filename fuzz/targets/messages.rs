// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What devices say to each other before anything of it has been checked. The first byte picks who reads it.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|b: &[u8]| {
    let Some((which, b)) = b.split_first() else { return };
    match which % 3 {
        0 => warble_core::junk::message(b),
        1 => warble_net::junk::hello(b),
        _ => {
            let _ = warble_crypto::mls::package_claim(b);
            let _ = warble_sync::log::read_body(b);
        }
    }
});
