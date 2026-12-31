// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How shortcuts are written down.

use warble_ui::{Key, Press};

/// Writes a key press the way the settings keep it, such as `Ctrl+Shift+M`. A modifier alone is not a shortcut yet.
pub fn write(p: &Press) -> Option<String> {
    let key = match &p.key {
        Key::F(n) => format!("F{n}"),
        Key::Up => "Up".into(),
        Key::Down => "Down".into(),
        Key::Left => "Left".into(),
        Key::Right => "Right".into(),
        Key::Home => "Home".into(),
        Key::End => "End".into(),
        Key::PageUp => "Page Up".into(),
        Key::PageDown => "Page Down".into(),
        Key::Delete => "Delete".into(),
        Key::Char(c) if c == " " => "Space".into(),
        Key::Char(c) => p.plain.map_or_else(|| c.to_uppercase(), |c| c.to_uppercase().to_string()),
        _ => return None,
    };
    let mut out = String::new();
    let ctrl = if cfg!(target_os = "macos") { p.mods.meta } else { p.mods.ctrl };
    for (on, name) in [(ctrl, "Ctrl+"), (p.mods.alt, "Alt+"), (p.mods.shift, "Shift+")] {
        if on {
            out.push_str(name);
        }
    }
    Some(out + &key)
}

/// Shortcuts that always do the same here, or in every text field.
const OURS: [&str; 15] = [
    "Ctrl+K",
    "Ctrl+F",
    "Ctrl+B",
    "Ctrl+,",
    "Alt+Up",
    "Alt+Down",
    "Ctrl+A",
    "Ctrl+C",
    "Ctrl+V",
    "Ctrl+X",
    "Ctrl+Z",
    "Ctrl+Y",
    "Ctrl+Shift+Z",
    "Ctrl+Shift+V",
    "Ctrl+Q",
];

pub fn is_ours(key: &str) -> bool {
    OURS.contains(&key) || cfg!(target_os = "macos") && ["Ctrl+H", "Ctrl+M", "Ctrl+W"].contains(&key)
}

/// Whether a key is needed to write a message, so it can't do something else each time.
pub fn types(key: &str) -> bool {
    let key = key.strip_prefix("Shift+").unwrap_or(key);
    let moves = ["Space", "Delete", "Home", "End", "Up", "Down", "Left", "Right"];
    key.chars().count() == 1 || moves.contains(&key)
}

/// Whether a desktop means the same shortcut, which it writes in its own way, such as `Press <Control><Shift>m`.
pub fn same(mine: &str, theirs: &str) -> bool {
    let parts = |s: &str| {
        let mut l: Vec<String> = s
            .split(|c: char| !c.is_alphanumeric())
            .map(|p| match p.to_lowercase().as_str() {
                "control" | "primary" => "ctrl".into(),
                p => p.to_owned(),
            })
            .filter(|p| !p.is_empty() && p != "press")
            .collect();
        l.sort();
        l
    };
    parts(mine) == parts(theirs)
}

#[cfg(test)]
mod tests {
    use warble_ui::Mods;

    use super::*;

    #[test]
    fn writes_shortcuts() {
        let mac = cfg!(target_os = "macos");
        let mods = Mods { ctrl: !mac, meta: mac, shift: true, alt: false };
        let p = Press { key: Key::Char("m".into()), plain: Some('m'), mods, repeat: false, text: None };
        assert_eq!(write(&p).as_deref(), Some("Ctrl+Shift+M"));
        assert!(p.is("Ctrl+Shift+M"));
        let p = Press { key: Key::Other, plain: None, mods, repeat: false, text: None };
        assert_eq!(write(&p), None);
    }

    #[test]
    fn knows_what_is_typed() {
        for k in ["M", "Shift+M", "5", ",", "+", "Shift++", "Space", "Left"] {
            assert!(types(k), "{k}");
        }
        for k in ["", "F8", "Ctrl+M", "Alt+M", "Ctrl++", "Page Up", "Mouse 4", "Middle mouse"] {
            assert!(!types(k), "{k}");
        }
        assert!(is_ours("Ctrl+K") && !is_ours("Ctrl+Shift+K"));
    }

    #[test]
    fn knows_what_desktops_mean() {
        for theirs in ["Ctrl+Shift+M", "Press <Control><Shift>m", "<Primary><Shift>M", "Shift+Ctrl+M"] {
            assert!(same("Ctrl+Shift+M", theirs), "{theirs}");
        }
        assert!(same("Page Up", "Page_Up") && same("F8", "Press F8"));
        assert!(!same("F8", "F9") && !same("M", "Ctrl+M") && !same("", "F8"));
    }
}
