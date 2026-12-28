// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Pictures of a stream.

#![no_main]

use libfuzzer_sys::fuzz_target;
use warble_screen::Picture;
use warble_screen::code::{Decode, Decoder};

fuzz_target!(|b: &[u8]| {
    let (mut d, mut p) = (Decoder::new().unwrap(), Picture::default());
    let mut b = b;
    while let [a, c, rest @ ..] = b {
        let (packet, after) = rest.split_at(rest.len().min(usize::from(u16::from_le_bytes([*a, *c]))));
        let _ = d.decode(packet, &mut p);
        b = after;
    }
});
