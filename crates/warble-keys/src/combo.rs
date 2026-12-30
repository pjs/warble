// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a shortcut is, and finding out when one goes down or up.

use std::collections::HashSet;

/// A shortcut the way it is written in the settings: `Ctrl+Shift+M`, `Mouse 4`, `Right Alt`, `Controller LB`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Combo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Empty when nothing is set.
    pub key: String,
}

impl Combo {
    pub fn read(text: &str) -> Self {
        let mut c = Self::default();
        let mut rest = text;
        loop {
            rest = if let Some(r) = rest.strip_prefix("Ctrl+") {
                c.ctrl = true;
                r
            } else if let Some(r) = rest.strip_prefix("Alt+") {
                c.alt = true;
                r
            } else if let Some(r) = rest.strip_prefix("Shift+") {
                c.shift = true;
                r
            } else {
                break;
            };
        }
        rest.clone_into(&mut c.key);
        c
    }

    pub fn is_set(&self) -> bool {
        !self.key.is_empty()
    }

    pub fn is_mouse(&self) -> bool {
        self.key.starts_with("Mouse ") || self.key == "Middle mouse"
    }

    pub fn is_controller(&self) -> bool {
        self.key.starts_with("Controller ")
    }

    pub fn is_keyboard(&self) -> bool {
        self.is_set() && !self.is_mouse() && !self.is_controller()
    }

    /// How many other keys it needs. The shortcut that needs the most wins.
    fn weight(&self) -> u32 {
        u32::from(self.ctrl) + u32::from(self.alt) + u32::from(self.shift)
    }
}

/// Follows what is held down and says when a shortcut goes down or up.
#[derive(Debug, Default)]
pub struct Watch {
    want: Vec<Combo>,
    held: HashSet<String>,
    down: HashSet<usize>,
}

impl Watch {
    /// The shortcuts that are down, together with those that the system says are.
    #[cfg(any(target_os = "macos", test))]
    pub fn down(&self, given: &std::collections::BTreeSet<usize>) -> Vec<Combo> {
        let all: std::collections::BTreeSet<usize> = self.down.iter().chain(given).copied().collect();
        all.into_iter().filter_map(|i| self.want.get(i).cloned()).collect()
    }

    /// What to watch from now on. What was down goes up.
    pub fn set(&mut self, want: Vec<Combo>) -> Vec<(usize, bool)> {
        self.want = want;
        self.held.clear();
        self.down.drain().map(|i| (i, false)).collect()
    }

    #[cfg(any(windows, test))]
    pub fn is_idle(&self) -> bool {
        self.down.is_empty()
    }

    #[cfg(any(windows, test))]
    pub fn is_down(&self, i: usize) -> bool {
        self.down.contains(&i)
    }

    /// Whether the shortcut with this number does anything.
    #[cfg(any(windows, test))]
    pub fn wants(&self, i: usize) -> bool {
        self.want.get(i).is_some_and(Combo::is_set)
    }

    fn holds(&self, what: &str) -> bool {
        [what, &format!("Left {what}"), &format!("Right {what}")].iter().any(|k| self.held.contains(*k))
    }

    /// Whether everything that a shortcut needs is held.
    fn is_held(&self, c: &Combo) -> bool {
        // A lone modifier may be written with its side or without.
        c.is_set()
            && (self.holds(&c.key))
            && (!c.ctrl || self.holds("Ctrl"))
            && (!c.alt || self.holds("Alt"))
            && (!c.shift || self.holds("Shift"))
    }

    /// A key, a mouse button or a controller button went down or up.
    pub fn key(&mut self, name: &str, down: bool) -> Vec<(usize, bool)> {
        if down {
            if !self.held.insert(name.to_owned()) {
                // The keyboard repeats keys that are held.
                return vec![];
            }
        } else {
            self.held.remove(name);
        }
        let mut out = vec![];
        for i in 0..self.want.len() {
            let on = self.is_held(&self.want[i]);
            if !on && self.down.remove(&i) {
                out.push((i, false));
            }
        }
        if down {
            // Only the key that finishes a shortcut starts it, so moving on to Shift doesn't.
            let all: Vec<usize> = (0..self.want.len())
                .filter(|i| self.is_held(&self.want[*i]) && ends_with(&self.want[*i], name))
                .collect();
            let most = all.iter().map(|i| self.want[*i].weight()).max().unwrap_or(0);
            for i in all.into_iter().filter(|i| self.want[*i].weight() == most) {
                if self.down.insert(i) {
                    out.push((i, true));
                }
            }
        }
        out
    }

    /// Forgets what is held, because the system stopped telling.
    pub fn let_go(&mut self) -> Vec<(usize, bool)> {
        self.held.clear();
        self.down.drain().map(|i| (i, false)).collect()
    }
}

/// Whether a key is the one a shortcut names, apart from its modifiers.
fn ends_with(c: &Combo, name: &str) -> bool {
    c.key == name || name.strip_prefix("Left ").or_else(|| name.strip_prefix("Right ")) == Some(&c.key)
}

pub fn is_modifier(name: &str) -> bool {
    matches!(name.strip_prefix("Left ").or_else(|| name.strip_prefix("Right ")), Some("Ctrl" | "Alt" | "Shift"))
}

/// Whether a window finds out about a key by itself while it records a shortcut.
pub fn window_tells(name: &str) -> bool {
    let mut c = name.chars();
    let one = c.next().is_some() && c.next().is_none();
    let f = name.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok());
    let named = [
        "Up",
        "Down",
        "Left",
        "Right",
        "Home",
        "End",
        "Page Up",
        "Page Down",
        "Delete",
        "Space",
        "Escape",
        "Tab",
        "Enter",
        "Backspace",
    ];
    one || f || named.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(all: &[&str]) -> Watch {
        let mut w = Watch::default();
        w.set(all.iter().map(|s| Combo::read(s)).collect());
        w
    }

    #[test]
    fn reads() {
        let c = Combo::read("Ctrl+Shift+M");
        assert_eq!((c.ctrl, c.alt, c.shift, &*c.key), (true, false, true, "M"));
        assert_eq!(Combo::read("Ctrl++").key, "+");
        assert!(Combo::read("Mouse 4").is_mouse());
        assert!(Combo::read("Controller LB").is_controller());
        assert!(!Combo::read("").is_set());
    }

    #[test]
    fn talking_works_while_you_run() {
        let mut w = watch(&["V", "Ctrl+Shift+M"]);
        assert_eq!(w.key("Left Shift", true), []);
        assert_eq!(w.key("V", true), [(0, true)]);
        assert_eq!(w.key("V", true), [], "a repeat");
        assert_eq!(w.key("Left Shift", false), []);
        assert_eq!(w.key("V", false), [(0, false)]);
    }

    #[test]
    fn whole_shortcuts() {
        let mut w = watch(&["M", "Ctrl+Shift+M"]);
        w.key("Left Ctrl", true);
        w.key("M", true);
        w.key("M", false);
        w.key("Right Shift", true);
        assert_eq!(w.key("M", true), [(1, true)], "the longer one wins");
        assert_eq!(w.key("Left Ctrl", false), [(1, false)]);
        assert_eq!(w.key("M", false), []);
        assert_eq!(w.key("Left Ctrl", true), []);
    }

    #[test]
    fn lone_modifiers_and_changes() {
        let mut w = watch(&["Right Ctrl", "Mouse 4"]);
        assert_eq!(w.key("Left Ctrl", true), []);
        assert_eq!(w.key("Right Ctrl", true), [(0, true)]);
        assert_eq!(w.key("Mouse 4", true), [(1, true)]);
        assert_eq!(w.key("Right Ctrl", false), [(0, false)]);
        assert_eq!(w.let_go(), [(1, false)]);
        w.key("Mouse 4", true);
        assert_eq!(w.set(vec![]), [(1, false)]);
        assert!(is_modifier("Left Alt") && !is_modifier("Left"));
        assert!(window_tells("M") && window_tells("F12") && !window_tells("Caps Lock") && !window_tells("Mouse 4"));
    }
}
