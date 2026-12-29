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

fn check(sys: &impl Checks, word: String) -> Checked {
    // Dictionaries know only the straight one.
    let plain = word.replace('’', "'");
    let wrong = (!sys.is_right(&plain)).then(|| {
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
