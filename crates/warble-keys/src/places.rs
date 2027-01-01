// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Which key is where on a Mac. macOS only knows places, and the settings call a key by what the keyboard layout that is on
//! writes with it. So M is beside the L on a French keyboard, and not beside the N.

use crate::LATIN;

/// Where the keys are that write something. All others are in the same place on every layout.
const WRITES: u16 = 0x33;

/// The key beside the left Shift, which only some keyboards have. What it is called follows from the layout alone.
const EXTRA: u16 = 0x0a;

/// What the settings call the keys on one layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places(Vec<Option<String>>);

impl Places {
    /// Asks what each key writes without a modifier. Where there is no answer, it counts as one on a keyboard for English.
    pub fn new(writes: impl Fn(u16) -> Option<char>) -> Self {
        let name = |code| {
            let usual = printed(code)?;
            if usual.chars().count() > 1 {
                return Some(usual.to_owned());
            }
            Some(match writes(code).filter(|c| !c.is_control() && !c.is_whitespace()) {
                // On a layout for another alphabet, keys are called by the Latin letter that is printed on them, too.
                Some(c) if c <= LATIN || code == EXTRA => c.to_uppercase().to_string(),
                _ => usual.to_owned(),
            })
        };
        Self((0..WRITES).map(name).collect())
    }

    pub fn name(&self, code: u16) -> Option<&str> {
        match self.0.get(usize::from(code)) {
            Some(n) => n.as_deref(),
            None => printed(code),
        }
    }

    /// Where the key with this name is. One that the layout writes only with Shift, such as a digit in France, is where it
    /// is printed.
    pub fn find(&self, key: &str) -> Option<u16> {
        let all = || 0..0x80;
        all().find(|c| self.name(*c) == Some(key)).or_else(|| all().find(|c| printed(*c) == Some(key)))
    }
}

/// What a key at a place is called on a keyboard for English.
fn printed(code: u16) -> Option<&'static str> {
    const LOW: [&str; 48] = [
        "A", "S", "D", "F", "H", "G", "Z", "X", "C", "V", "§", "B", "Q", "W", "E", "R", "Y", "T", "1", "2", "3", "4",
        "6", "5", "=", "9", "7", "-", "8", "0", "]", "O", "U", "[", "I", "P", "Enter", "L", "J", "'", "K", ";", "\\",
        ",", "/", "N", "M", ".",
    ];
    if let Some(n) = LOW.get(usize::from(code)) {
        return Some(n);
    }
    Some(match code {
        0x30 => "Tab",
        0x31 => "Space",
        0x32 => "`",
        0x33 => "Backspace",
        0x35 => "Escape",
        0x41 => "Num .",
        0x43 => "Num *",
        0x45 => "Num +",
        0x4b => "Num /",
        0x4c => "Num Enter",
        0x4e => "Num -",
        0x52 => "Num 0",
        0x53 => "Num 1",
        0x54 => "Num 2",
        0x55 => "Num 3",
        0x56 => "Num 4",
        0x57 => "Num 5",
        0x58 => "Num 6",
        0x59 => "Num 7",
        0x5b => "Num 8",
        0x5c => "Num 9",
        0x60 => "F5",
        0x61 => "F6",
        0x62 => "F7",
        0x63 => "F3",
        0x64 => "F8",
        0x65 => "F9",
        0x67 => "F11",
        0x69 => "F13",
        0x6a => "F16",
        0x6b => "F14",
        0x6d => "F10",
        0x6f => "F12",
        0x71 => "F15",
        0x73 => "Home",
        0x74 => "Page Up",
        0x75 => "Delete",
        0x76 => "F4",
        0x77 => "End",
        0x78 => "F2",
        0x79 => "Page Down",
        0x7a => "F1",
        0x7b => "Left",
        0x7c => "Right",
        0x7d => "Down",
        0x7e => "Up",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of letters as a layout has them, from the key beside Tab, the one beside Caps Lock, and the one where Z is
    /// in English.
    fn layout(rows: [&str; 3]) -> Places {
        const AT: [&str; 3] = ["QWERTYUIOP[]", "ASDFGHJKL;'", "ZXCVBNM,./"];
        let all: Vec<(char, char)> =
            AT.iter().zip(rows).flat_map(|(at, row)| at.chars().zip(row.chars()).collect::<Vec<_>>()).collect();
        Places::new(move |code| {
            let at = printed(code)?.chars().next()?;
            all.iter().find(|a| a.0 == at).map(|a| a.1)
        })
    }

    #[test]
    fn english() {
        let p = Places::new(|_| None);
        for (code, name) in [(0x2e, "M"), (9, "V"), (0x12, "1"), (0x31, "Space"), (0x60, "F5"), (0x53, "Num 1")] {
            assert_eq!((p.name(code), p.find(name)), (Some(name), Some(code)));
        }
        assert_eq!(p.name(0x7f), None);
        assert_eq!(p.find("Mouse 4"), None);
    }

    #[test]
    fn french() {
        let p = Places::new(|code| match code {
            0x12 => Some('&'),
            0x29 => Some('m'),
            0x2e => Some(','),
            0x2b => Some(';'),
            0x00 => Some('q'),
            0x0c => Some('a'),
            _ => None,
        });
        assert_eq!(p.find("M"), Some(0x29), "beside the L");
        assert_eq!(p.find(","), Some(0x2e), "where M is in English");
        assert_eq!((p.find("A"), p.find("Q")), (Some(0x0c), Some(0x00)));
        assert_eq!((p.find("&"), p.find("1")), (Some(0x12), Some(0x12)), "both are printed on it");
    }

    #[test]
    fn german_and_dvorak() {
        let p = layout(["qwertzuiopü+", "asdfghjklöä", "yxcvbnm,.-"]);
        assert_eq!((p.find("Z"), p.find("Y"), p.find("M")), (Some(0x10), Some(0x06), Some(0x2e)));
        assert_eq!(p.find("Ö"), Some(0x29));
        let p = layout(["',.pyfgcrl/=", "aoeuidhtns-", ";qjkxbmwvz"]);
        assert_eq!((p.find("M"), p.find("V"), p.find("S")), (Some(0x2e), Some(0x2f), Some(0x29)));
        assert_eq!(p.name(0x09), Some("K"));
    }

    #[test]
    fn russian() {
        let p = layout(["йцукенгшщзхъ", "фывапролджэ", "ячсмитьбю."]);
        for (code, name) in [(0x2e, "M"), (0x09, "V"), (0x2b, ","), (0x29, ";")] {
            assert_eq!((p.name(code), p.find(name)), (Some(name), Some(code)));
        }
    }

    #[test]
    fn what_writes_nothing_keeps_its_name() {
        let p = Places::new(|_| Some('\u{10}'));
        assert_eq!((p.name(0x2e), p.name(0x31), p.name(0x24)), (Some("M"), Some("Space"), Some("Enter")));
    }
}
