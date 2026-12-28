// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Pictures, clips and voice messages from others, as the locked-down helper opens them.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|b: &[u8]| warble_media::junk::file(b));
