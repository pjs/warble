// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the app says. The English text is written where it is used, and `languages/en.ftl` is the list of all of it.
//! Every other language is a copy of that file in the same folder, named after its code. A text that is missing from
//! one shows in English.

use std::borrow::Cow;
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
    let first = if out.starts_with(|c: char| c.is_ascii_alphabetic()) { "" } else { "n-" };
    let last = if english.starts_with('(') {
        "-in-brackets"
    } else if english.starts_with(|c: char| c.is_ascii_lowercase()) {
        "-in-text"
    } else if english.ends_with('?') {
        "-question"
    } else {
        ""
    };
    format!("{first}{out}{last}")
}

/// Reads a Fluent file of plain messages. An empty one goes back to English.
fn load(ftl: &str) {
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

include!(concat!(env!("OUT_DIR"), "/languages.rs"));

/// The languages there are, by their code and their own name.
pub fn languages() -> Vec<(String, String)> {
    let name = |ftl: &str| Some(ftl.lines().next()?.strip_prefix('#')?.trim().to_owned());
    LANGUAGES.iter().map(|(code, ftl)| ((*code).to_owned(), name(ftl).unwrap_or_else(|| (*code).into()))).collect()
}

/// Shows everything in this language from now on.
pub fn speak(code: &str) {
    match LANGUAGES.iter().find(|(c, _)| *c == code && code != "en") {
        Some((_, ftl)) => load(ftl),
        None => load(""),
    }
}

/// A text in the language the app is set to, with the names in braces filled in.
pub fn say(english: &str, fill: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut out = OTHER
        .with_borrow(|o| if o.is_empty() { None } else { o.get(&id(english)).cloned() })
        .unwrap_or_else(|| english.to_owned());
    for (name, value) in fill {
        out = out.replace(&format!("{{{name}}}"), &apart(&value.to_string()));
    }
    out
}

/// Something to put into a sentence. Names in Arabic or Hebrew are read from right to left, and would turn the words around
/// them about, too, so they are marked as a piece of their own. Nothing of that shows.
pub fn apart(text: &str) -> Cow<'_, str> {
    let right_to_left = |c| {
        matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefe}')
            || matches!(c, '\u{10800}'..='\u{10fff}' | '\u{1e800}'..='\u{1efff}')
    };
    if text.contains(right_to_left) { format!("\u{2068}{text}\u{2069}").into() } else { text.into() }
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
    use std::collections::BTreeMap;
    use std::path::Path;

    /// The texts in a source file: every string right after `t!(`.
    fn texts(src: &str) -> Vec<String> {
        let mut out = vec![];
        for (at, _) in src.match_indices("t!(") {
            // Not `format!(` and the like.
            if src[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let Some(s) = src[at + 3..].trim_start().strip_prefix('"') else { continue };
            let mut text = String::new();
            let mut c = s.chars();
            while let Some(x) = c.next() {
                match x {
                    '"' => break,
                    '\\' => match c.next() {
                        Some('n') => text.push('\n'),
                        Some('\n') => c = c.as_str().trim_start().chars(),
                        Some(x) => text.push(x),
                        None => break,
                    },
                    x => text.push(x),
                }
            }
            out.push(text);
        }
        out
    }

    fn walk(dir: &Path, all: &mut BTreeMap<String, String>) {
        for f in std::fs::read_dir(dir).unwrap() {
            let f = f.unwrap().path();
            if f.is_dir() && !f.ends_with("demo") {
                walk(&f, all);
            } else if f.extension().is_some_and(|e| e == "rs") && !f.ends_with("text.rs") {
                for t in texts(&std::fs::read_to_string(&f).unwrap()) {
                    if let Some(was) = all.insert(id(&t), t.clone()) {
                        assert_eq!(was, t, "two texts have the same name");
                    }
                }
            }
        }
    }

    /// `WARBLE_WRITE=1 cargo test -p warble lists_every_text` writes the list again.
    #[test]
    fn lists_every_text() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut all = BTreeMap::new();
        walk(&here.join("src"), &mut all);
        let mut ftl = String::from("# English\n\n");
        for (id, t) in all {
            let t = t.replace('{', "{ $").replace('}', " }").replace('\n', "\n    ");
            ftl.push_str(&format!("{id} = {t}\n"));
        }
        let file = here.join("languages/en.ftl");
        if std::env::var_os("WARBLE_WRITE").is_some() {
            std::fs::write(&file, &ftl).unwrap();
        }
        let is = std::fs::read_to_string(&file).unwrap_or_default().replace("\r\n", "\n");
        assert!(is == ftl, "languages/en.ftl is out of date");
    }

    #[test]
    fn names_texts_after_their_words() {
        assert_eq!(id("Join voice in {name}"), "join-voice-in-name");
        assert_eq!(id("You can’t hear each other"), "you-cant-hear-each-other");
        assert_eq!(id("24 words that bring you back"), "n-24-words-that-bring-you-back");
        assert_eq!(id("yesterday"), "yesterday-in-text");
        assert_eq!(id("Quit Warble?"), "quit-warble-question");
    }

    #[test]
    fn names_from_right_to_left_leave_the_sentence_as_it_is() {
        use warble_ui::text::{Face, Fit, Run, Text};
        let mut all = Text::new(false);
        let face = Face::of(&warble_ui::style::Style::default());
        let mut order = |text: &str| -> Vec<String> {
            let run = Run { text: text.into(), face: face.clone(), node: 0, space: None };
            let l = all.layout(&[run], Fit::default());
            let mut words: Vec<(f32, &str)> = text
                .split([' ', '\u{2068}', '\u{2069}'])
                .filter(|w| !w.is_empty())
                .map(|w| (l.boxes(text.find(w).map(|i| i..i + w.len()).unwrap())[0].1, w))
                .collect();
            words.sort_by(|a, b| a.0.total_cmp(&b.0));
            words.into_iter().map(|w| w.1.to_owned()).collect()
        };
        for name in ["ירון", "محمد", "Bob"] {
            assert_eq!(order(&t!("{name} is calling", name = name)), [name, "is", "calling"]);
            assert_eq!(order(&t!("Call with {name}, {time}", name = name, time = "5 min"))[..2], ["Call", "with"]);
        }
        assert_eq!(t!("{name} is calling", name = "Bob"), "Bob is calling", "nothing is added where it isn’t needed");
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
