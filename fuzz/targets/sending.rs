// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Files that are about to be sent, as they lose what they say about the place and the camera.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|b: &[u8]| warble_core::junk::file(b));
