// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Finds misspelled words, and what they may have been meant to be. All of it happens on this device: Windows and macOS
//! have a spell checker of their own, and on Linux Warble reads the Hunspell dictionaries that are installed.
//!
//! A word is right if it is right in any of the languages someone uses.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

#[cfg(target_os = "linux")]
use linux as sys;
#[cfg(target_os = "macos")]
use mac as sys;
#[cfg(windows)]
use win as sys;

use std::path::PathBuf;
use std::sync::mpsc;

/// The most corrections that are worth offering.
const HINTS: usize = 5;

/// What the spell checker of a system can do.
trait Checks {
    /// Whether a word is right. Without any dictionary, every word is.
    fn is_right(&self, word: &str) -> bool;
    /// What a wrong word may have been meant to be, the likeliest first.
    fn hints(&self, word: &str) -> Vec<String>;
    fn add(&mut self, word: &str);
}

/// A word that was looked up.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Checked {
    pub word: String,
    /// The corrections, if it is wrong.
    pub wrong: Option<Vec<String>>,
}

enum Ask {
    Check(Vec<String>),
    Add(String),
}

/// Looks up words on a thread of its own, because a dictionary takes a moment to open.
pub struct Speller(mpsc::Sender<Ask>);

impl Speller {
    /// `own` is the file with the words that were added, on a system that doesn't keep them itself. `tell` hears about
    /// every word that was asked for.
    pub fn start(own: PathBuf, tell: impl Fn(Vec<Checked>) + Send + 'static) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("spell".into()).spawn(move || {
            let mut sys = sys::Sys::open(own);
            for a in rx {
                match a {
                    Ask::Check(words) => tell(words.into_iter().map(|w| check(&sys, w)).collect()),
                    Ask::Add(w) => sys.add(&w),
                }
            }
        })?;
        Ok(Self(tx))
    }

    pub fn check(&self, words: Vec<String>) {
        let _ = self.0.send(Ask::Check(words));
    }

    /// Adds a word to the dictionary of whoever uses this computer.
    pub fn add(&self, word: String) {
        let _ = self.0.send(Ask::Add(word));
    }
}

/// Short words that every dictionary of a language has, for each way of writing. Nothing for Latin letters, and an empty
/// list for the ones that Warble can't tell apart from no dictionary at all.
fn common(word: &str) -> Option<&'static [&'static str]> {
    let c = word.chars().find(|c| c.is_alphabetic() && *c > '\u{24f}' && !('\u{1e00}'..='\u{1eff}').contains(c))?;
    Some(match c {
        '\u{370}'..='\u{3ff}' | '\u{1f00}'..='\u{1fff}' => &["και", "είναι"],
        '\u{400}'..='\u{52f}' => &["это", "що", "това", "што", "шта", "және"],
        '\u{590}'..='\u{5ff}' => &["של", "איז"],
        '\u{600}'..='\u{6ff}' | '\u{750}'..='\u{77f}' => &["على", "است", "ہے"],
        '\u{900}'..='\u{97f}' => &["है", "आहे", "छ"],
        '\u{ac00}'..='\u{d7a3}' => &["그리고"],
        _ => &[],
    })
}

/// The dictionary for a language such as `en-US`, or for the language in general, which may be `en`.
#[cfg(any(target_os = "macos", test))]
fn best(language: &str, known: &[String]) -> Option<String> {
    let mut l = language.replace('-', "_");
    loop {
        if let Some(k) = known.iter().find(|k| k.replace('-', "_").eq_ignore_ascii_case(&l)) {
            return Some(k.clone());
        }
        l.truncate(l.rfind('_')?);
    }
}

fn check(sys: &impl Checks, word: String) -> Checked {
    // Dictionaries know only the straight one.
    let plain = word.replace('’', "'");
    // Someone who writes Hebrew now and then may have no dictionary for it, and then none of it is wrong.
    let known = common(&word).is_none_or(|l| l.iter().any(|w| sys.is_right(w)));
    let wrong = (known && !sys.is_right(&plain)).then(|| {
        let mut hints: Vec<String> = vec![];
        for h in sys.hints(&plain) {
            let h = if word.contains('’') { h.replace('\'', "’") } else { h };
            if h != word && !hints.contains(&h) && hints.len() < HINTS {
                hints.push(h);
            }
        }
        hints
    });
    Checked { word, wrong }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Few(&'static [&'static str]);

    impl Checks for Few {
        fn is_right(&self, word: &str) -> bool {
            self.0.contains(&word)
        }

        fn hints(&self, _: &str) -> Vec<String> {
            vec![]
        }

        fn add(&mut self, _: &str) {}
    }

    #[test]
    fn a_language_finds_its_dictionary() {
        let known = ["en", "en_GB", "pt_BR", "de"].map(str::to_owned);
        let best = |l: &str| best(l, &known);
        assert_eq!(best("en-US").as_deref(), Some("en"));
        assert_eq!(best("en-GB").as_deref(), Some("en_GB"));
        assert_eq!(best("de-Latn-AT").as_deref(), Some("de"));
        assert_eq!((best("pt-PT"), best("ja")), (None, None));
    }

    #[test]
    fn no_dictionary_is_no_mistake() {
        let wrong = |d: &'static [&'static str], w: &str| check(&Few(d), w.into()).wrong.is_some();
        let english: &[&str] = &["hello"];
        assert!(wrong(english, "helo") && wrong(english, "café") && !wrong(english, "hello"));
        assert!(!wrong(english, "שלום") && !wrong(english, "привет") && !wrong(english, "こんにちは"));
        assert!(wrong(&["hello", "של"], "שלומ") && !wrong(&["hello", "של"], "привет"));
    }
}
