// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the app says. The English text is written where it is used. Other languages are Fluent files that name each
//! text after its English words, and a text that is missing from one shows in English.

use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    static OTHER: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// The name a text has in a Fluent file: `Join voice in {name}` becomes `join-voice-in-name`.
pub fn id(english: &str) -> String {
    let mut out = String::new();
    for c in english.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !matches!(c, '’' | '\'' | '{' | '}') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 60 {
            break;
        }
    }
    let out = out.trim_end_matches('-');
    if out.starts_with(|c: char| c.is_ascii_alphabetic()) { out.to_owned() } else { format!("n-{out}") }
}

/// Reads a Fluent file of plain messages. An empty one goes back to English.
pub fn load(ftl: &str) {
    let mut map = HashMap::new();
    let mut last: Option<String> = None;
    for line in ftl.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            last = None;
        } else if line.starts_with(' ') {
            if let Some(v) = last.as_ref().and_then(|k| map.get_mut(k)) {
                let v: &mut String = v;
                if !v.is_empty() {
                    v.push('\n');
                }
                v.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once('=') {
            let k = k.trim().to_owned();
            map.insert(k.clone(), v.trim().replace("{ $", "{").replace("{$", "{").replace(" }", "}"));
            last = Some(k);
        }
    }
    OTHER.with_borrow_mut(|o| *o = map);
}

/// The languages there are, by their code and their own name.
pub fn languages() -> Vec<(String, String)> {
    vec![("en".into(), "English".into())]
}

/// A text in the language the app is set to, with the names in braces filled in.
pub fn say(english: &str, fill: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut out = OTHER
        .with_borrow(|o| if o.is_empty() { None } else { o.get(&id(english)).cloned() })
        .unwrap_or_else(|| english.to_owned());
    for (name, value) in fill {
        out = out.replace(&format!("{{{name}}}"), &value.to_string());
    }
    out
}

/// `t!("Join")`, or `t!("{name} is blocked", name = who)`.
#[macro_export]
macro_rules! t {
    ($text:literal) => { $crate::text::say($text, &[]) };
    ($text:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::text::say($text, &[$((stringify!($name), &$value)),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_texts_after_their_words() {
        assert_eq!(id("Join voice in {name}"), "join-voice-in-name");
        assert_eq!(id("You can’t hear each other"), "you-cant-hear-each-other");
        assert_eq!(id("24 words that bring you back"), "n-24-words-that-bring-you-back");
    }

    #[test]
    fn falls_back_to_english() {
        load("# Deutsch\njoin = Beitreten\nname-is-blocked = { $name } ist blockiert\n");
        assert_eq!(t!("Join"), "Beitreten");
        assert_eq!(t!("{name} is blocked", name = "Eve"), "Eve ist blockiert");
        assert_eq!(t!("Leave"), "Leave");
        load("");
        assert_eq!(t!("Join"), "Join");
    }
}
