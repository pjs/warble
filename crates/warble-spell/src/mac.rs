// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The spell checker of macOS, with the languages and the added words of whoever is signed in.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use dispatch2::DispatchQueue;
use objc2_app_kit::NSSpellChecker;
use objc2_foundation::{NSLocale, NSRange, NSString};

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

/// The languages to look in: the one that was chosen for the spelling, or those that the Mac is set to. Where macOS finds
/// out the language by itself, its own list has every language there is a dictionary for.
fn languages(c: &NSSpellChecker) -> Vec<String> {
    let chosen = c.language().to_string();
    if !c.automaticallyIdentifiesLanguages() {
        return vec![chosen];
    }
    let known: Vec<String> = c.availableLanguages().iter().map(|l| l.to_string()).collect();
    let mut all = vec![];
    for l in NSLocale::preferredLanguages().iter() {
        if let Some(k) = super::best(&l.to_string(), &known).filter(|k| !all.contains(k)) {
            all.push(k);
        }
    }
    if all.is_empty() { vec![chosen] } else { all }
}

fn is_right_in(c: &NSSpellChecker, language: &str, word: &str) -> bool {
    let (w, l) = (NSString::from_str(word), NSString::from_str(language));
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
}

/// Whether a language has something to say about words in Latin letters. Hebrew or Korean take whatever is written in them,
/// so nothing would ever be wrong.
fn knows_latin(c: &NSSpellChecker, language: &str) -> bool {
    static KNOWN: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);
    let mut k = KNOWN.lock().expect("nobody panics here");
    let k = k.get_or_insert_default();
    *k.entry(language.to_owned()).or_insert_with(|| !is_right_in(c, language, "xqzvw"))
}

impl super::Checks for Sys {
    fn is_right(&self, word: &str) -> bool {
        ask(|c| {
            let latin = word.chars().any(|c| c.is_ascii_alphabetic());
            let mut all = languages(c);
            all.retain(|l| !latin || knows_latin(c, l));
            all.is_empty() || all.iter().any(|l| is_right_in(c, l, word))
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
