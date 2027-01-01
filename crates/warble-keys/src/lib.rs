// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Shortcuts that work in any app, even in a game: keys, mouse buttons and controller buttons.
//!
//! Windows and X11 tell every program about every key. Warble listens only while you are in voice, compares each key
//! with the few shortcuts it was given, and forgets it. On Wayland the desktop itself watches the keys and only says
//! that a shortcut was used. On macOS a shortcut with modifiers works the same way, and a single key asks for leave.

mod combo;
#[cfg(windows)]
pub mod helper;
#[cfg(feature = "app")]
mod keys;
#[cfg(all(feature = "app", target_os = "macos"))]
mod mac;
#[cfg(any(all(feature = "app", target_os = "macos"), test))]
mod places;
#[cfg(all(feature = "app", target_os = "linux"))]
mod portal;
#[cfg(windows)]
pub mod raw;
#[cfg(all(feature = "app", target_os = "linux"))]
mod x11;

pub use combo::{Combo, Watch};

/// Whether the desktop gives out the shortcuts itself, as on Wayland. It takes keys of the keyboard only.
pub fn by_desktop() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|w| !w.is_empty())
}

/// What a key with this number has printed on it on a keyboard for English. Windows calls it a scan code, and X11 counts
/// from 8 more. On a layout for another alphabet, such as Cyrillic or Greek, the settings call the key by it, so that a
/// shortcut works whichever layout is on.
#[cfg(any(windows, all(feature = "app", target_os = "linux"), test))]
fn latin(scan: u32) -> Option<char> {
    const ROWS: [(u32, &str); 4] =
        [(0x0c, "-="), (0x10, "QWERTYUIOP[]"), (0x1e, "ASDFGHJKL;'`"), (0x2b, "\\ZXCVBNM,./")];
    ROWS.iter().find_map(|(first, row)| row.chars().nth(scan.checked_sub(*first)? as usize))
}

/// Latin letters with accents end here.
#[cfg(any(windows, all(feature = "app", any(target_os = "linux", target_os = "macos")), test))]
const LATIN: char = '\u{24f}';

#[cfg(feature = "app")]
pub use keys::{Heard, Help, Keys};
#[cfg(all(feature = "app", windows))]
pub use raw::is_admin;

#[cfg(test)]
mod tests {
    #[test]
    fn what_is_printed_on_a_key() {
        for (scan, c) in [(0x32, 'M'), (0x10, 'Q'), (0x1e, 'A'), (0x2c, 'Z'), (0x33, ','), (0x29, '`'), (0x0c, '-')] {
            assert_eq!(super::latin(scan), Some(c));
        }
        for none in [0, 0x0e, 0x1c, 0x2a, 0x36, 0x56] {
            assert_eq!(super::latin(none), None, "{none:#x}");
        }
    }
}
