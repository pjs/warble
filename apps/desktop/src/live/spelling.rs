// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Has the words in the message boxes looked up.

use std::collections::HashSet;

use warble_spell::Speller;

use super::{Live, Wake};
use crate::app::App;
use crate::view::chat::names_in;

/// Words are forgotten once there are this many, so that a long evening of chat doesn't fill the memory.
const MOST: usize = 20_000;

#[derive(Default)]
pub struct Spelling {
    /// It opens with the first word, and stays shut if the system has none.
    speller: Option<Option<Speller>>,
    /// The texts as they were last time.
    seen: (String, String),
    asked: HashSet<String>,
}

impl Live {
    fn speller(&mut self) -> Option<&Speller> {
        let (wake, own) = (self.wake.clone(), self.dir.join("words.txt"));
        let start = || {
            Speller::start(own, move |w| wake.wake(Wake::Spelled(w)))
                .map_err(|e| log::warn!("no spell check: {e}"))
                .ok()
        };
        self.spelling.speller.get_or_insert_with(start).as_ref()
    }

    /// Asks about words that nobody has asked about yet.
    pub fn check_spelling(&mut self, a: &mut App) {
        if !a.prefs.spelling {
            return;
        }
        let draft = a.chat(&a.cur).map(|c| c.draft.as_str()).unwrap_or_default();
        let edit = a.chat(&a.cur).and_then(|c| c.edit.as_ref()).map_or("", |(_, t)| t);
        if (draft, edit) == (self.spelling.seen.0.as_str(), self.spelling.seen.1.as_str()) {
            return;
        }
        let seen = (draft.to_owned(), edit.to_owned());
        let names = names_in(a, &a.cur);
        if self.spelling.asked.len() > MOST {
            self.spelling.asked.clear();
            a.spelled.clear();
        }
        let mut new = vec![];
        for t in [&seen.0, &seen.1] {
            for r in crate::format::words(t, &names) {
                if self.spelling.asked.insert(t[r.clone()].to_owned()) {
                    new.push(t[r].to_owned());
                }
            }
        }
        self.spelling.seen = seen;
        if !new.is_empty()
            && let Some(s) = self.speller()
        {
            s.check(new);
        }
    }

    pub fn add_word(&mut self, word: String) {
        if let Some(s) = self.speller() {
            s.add(word);
        }
    }
}
