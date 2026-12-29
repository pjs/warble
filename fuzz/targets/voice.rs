// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Voice as it arrives: packets that are late, missing, or not voice at all.

#![no_main]

use libfuzzer_sys::fuzz_target;
use warble_voice::jitter::Incoming;

fuzz_target!(|b: &[u8]| {
    let Some(mut voice) = Incoming::new() else { return };
    let (mut b, mut now, mut out) = (b, 0.0, [0.0; 960]);
    // Each packet says how far its number is from the one before, how long nothing came, and how long it is.
    while let [step, wait, len, rest @ ..] = b {
        let (packet, after) = rest.split_at(rest.len().min(usize::from(*len)));
        let seq = (now as u32).wrapping_add_signed(i32::from(*step as i8));
        voice.put(seq, packet, now * 10.0);
        for _ in 0..=wait % 8 {
            voice.take(&mut out, now * 10.0);
            assert!(out.iter().all(|s| s.is_finite()));
            now += 1.0;
        }
        b = after;
    }
});
