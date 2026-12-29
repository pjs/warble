// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The spell checker of macOS, with the languages and the added words of whoever is signed in.

use std::path::PathBuf;

use dispatch2::DispatchQueue;
use objc2_app_kit::NSSpellChecker;
use objc2_foundation::{NSRange, NSString};

pub struct Sys;

impl Sys {
    pub fn open(_: PathBuf) -> Self {
        Self
    }
}

/// Like the rest of the interface, it belongs on the main thread. Each question is short, so nobody notices.
fn ask<T: Send>(what: impl FnOnce(&NSSpellChecker) -> T + Send) -> Option<T> {
    let mut out = None;
    DispatchQueue::main().exec_sync(|| out = Some(what(&NSSpellChecker::sharedSpellChecker())));
    out
}

/// The languages to look in. Without a choice, it is the one the system uses.
fn languages(c: &NSSpellChecker) -> Vec<String> {
    let all: Vec<String> = c.userPreferredLanguages().iter().map(|l| l.to_string()).collect();
    if all.is_empty() { vec![c.language().to_string()] } else { all }
}

impl super::Checks for Sys {
    fn is_right(&self, word: &str) -> bool {
        ask(|c| {
            let w = NSString::from_str(word);
            languages(c).iter().any(|l| {
                let l = NSString::from_str(l);
                // SAFETY: nobody asks for the number of words, which may be left out.
                let r = unsafe {
                    c.checkSpellingOfString_startingAt_language_wrap_inSpellDocumentWithTag_wordCount(
                        &w,
                        0,
                        Some(&l),
                        false,
                        0,
                        std::ptr::null_mut(),
                    )
                };
                r.length == 0
            })
        })
        .unwrap_or(true)
    }

    fn hints(&self, word: &str) -> Vec<String> {
        ask(|c| {
            let w = NSString::from_str(word);
            let all = NSRange::new(0, w.length());
            let mut out = vec![];
            for l in languages(c) {
                let l = NSString::from_str(&l);
                if let Some(g) = c.guessesForWordRange_inString_language_inSpellDocumentWithTag(all, &w, Some(&l), 0) {
                    out.extend(g.iter().map(|g| g.to_string()));
                }
            }
            out
        })
        .unwrap_or_default()
    }

    fn add(&mut self, word: &str) {
        ask(|c| c.learnWord(&NSString::from_str(word)));
    }
}
