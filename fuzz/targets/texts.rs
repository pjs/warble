// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Everything that is text: links and codes that someone pastes, the files of a bot and what it says, and the lists that
//! updates go by.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|s: &str| {
    warble_core::junk::text(s);
    warble_update::junk::text(s);
    let _ = warble_crypto::codes::LinkSecret::from_words(s);
    let _ = warble_crypto::codes::LinkSecret::from_code(s);
    let _ = warble_crypto::identity::Master::from_words(s);
});
