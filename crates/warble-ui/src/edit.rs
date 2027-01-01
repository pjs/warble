// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The text inside a field while someone types in it.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;
use zeroize::Zeroize;

use crate::text::Layout;

/// How long the caret is shown, and then hidden, while it blinks.
const BLINK: f64 = 0.53;
/// It stays on after this many of those, so a window that nobody uses stands still.
const BLINKS: f64 = 20.0;

/// How far a movement or a deletion goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Letter,
    Word,
    Line,
    All,
}

/// What someone goes on doing. All of it is one step to undo.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Run {
    #[default]
    Nothing,
    Typing,
    /// Deleting, backwards or not, as a key that is held down does.
    Deleting(bool),
}

#[derive(Clone, Debug, Default)]
pub struct Edit {
    pub text: String,
    pub caret: usize,
    /// The other end of the selection.
    pub anchor: usize,
    /// Text an input method is still putting together, shown at the caret.
    pub pending: String,
    pub scroll: f32,
    /// When the caret last moved, so it doesn't blink while typing.
    pub touched: f64,
    goal: Option<f32>,
    /// The caret is at the end of a line that goes on below, and not at the start of the next.
    late: bool,
    /// The word that a double click picked, while the mouse is still down.
    word: Option<Range<usize>>,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    run: Run,
    /// The app hasn't seen the last change yet.
    fresh: bool,
}

/// A field that goes takes what was typed in it along, because that can be a passphrase.
impl Drop for Edit {
    fn drop(&mut self) {
        self.text.zeroize();
        self.pending.zeroize();
        self.undo.iter_mut().chain(&mut self.redo).for_each(|(t, _)| t.zeroize());
    }
}

impl Edit {
    pub fn new(text: &str) -> Self {
        let mut e = Self::default();
        text.clone_into(&mut e.text);
        (e.caret, e.anchor) = (text.len(), text.len());
        e
    }

    /// Takes over a value the app set. That can be undone, unless it is only what the app made of something typed just now.
    pub fn sync(&mut self, text: &str, secret: bool) {
        let typed = std::mem::take(&mut self.fresh);
        if self.text != text {
            if !typed && !secret {
                self.save(Run::Nothing);
            }
            text.clone_into(&mut self.text);
            self.caret = text.len();
            self.anchor = text.len();
            self.run = Run::Nothing;
        }
    }

    /// Whether the caret shows, and when that changes.
    pub fn blinks(&self, now: f64) -> (bool, Option<f64>) {
        let n = ((now - self.touched) / BLINK).floor();
        if n >= BLINKS {
            return (true, None);
        }
        (n.rem_euclid(2.0) == 0.0, Some(self.touched + (n + 1.0) * BLINK))
    }

    pub fn range(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn picked(&self) -> &str {
        &self.text[self.range()]
    }

    /// The text as it shows, with what an input method puts together in the place of whatever is picked.
    pub fn shown(&self) -> String {
        let mut t = self.text.clone();
        if !self.pending.is_empty() {
            t.replace_range(self.range(), &self.pending);
        }
        t
    }

    /// Where the caret shows: the line, and how far along it.
    pub fn place(&self, lines: &Layout) -> (usize, f32) {
        if !self.pending.is_empty() {
            lines.caret(self.range().start + self.pending.len())
        } else if self.late {
            lines.caret_late(self.caret)
        } else {
            lines.caret(self.caret)
        }
    }

    fn save(&mut self, run: Run) {
        if run == Run::Nothing || run != self.run {
            self.undo.push((self.text.clone(), self.caret));
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.run = run;
        (self.goal, self.late) = (None, false);
    }

    /// Puts text in place of whatever is picked.
    pub fn insert(&mut self, new: &str, multiline: bool, max: Option<usize>) -> bool {
        // Word and PDFs end some lines and pages with other signs than the usual one.
        let ends = |c| matches!(c, '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}');
        let clean: String = new.replace("\r\n", "\n").replace(ends, "\n");
        // A line that was copied whole, such as a passphrase from a note, often brings its end along.
        let clean = if multiline { clean } else { clean.trim_matches('\n').replace('\n', " ") };
        let mut clean: String = clean.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
        if let Some(max) = max {
            let room = max.saturating_sub(self.text.chars().count() - self.picked().chars().count());
            clean = clean.chars().take(room).collect();
        }
        if clean.is_empty() && self.caret == self.anchor {
            return false;
        }
        let typing =
            clean.graphemes(true).count() == 1 && !clean.contains(char::is_whitespace) && self.caret == self.anchor;
        self.save(if typing { Run::Typing } else { Run::Nothing });
        self.fresh = true;
        let r = self.range();
        self.text.replace_range(r.clone(), &clean);
        self.caret = r.start + clean.len();
        self.anchor = self.caret;
        true
    }

    pub fn delete(&mut self, back: bool, step: Step) -> bool {
        let alone = self.caret == self.anchor;
        if alone {
            self.anchor = if back { self.before(self.caret, step) } else { self.after(self.caret, step) };
            if self.anchor == self.caret {
                return false;
            }
        }
        self.save(if alone { Run::Deleting(back) } else { Run::Nothing });
        self.fresh = true;
        let r = self.range();
        self.text.replace_range(r.clone(), "");
        self.caret = r.start;
        self.anchor = r.start;
        true
    }

    fn swap(&mut self, undo: bool) -> bool {
        let (from, to) = if undo { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some((text, caret)) = from.pop() else { return false };
        to.push((std::mem::replace(&mut self.text, text), self.caret));
        self.caret = caret.min(self.text.len());
        self.anchor = self.caret;
        self.run = Run::Nothing;
        self.fresh = true;
        true
    }

    pub fn undo(&mut self) -> bool {
        self.swap(true)
    }

    pub fn redo(&mut self) -> bool {
        self.swap(false)
    }

    fn before(&self, at: usize, step: Step) -> usize {
        let head = &self.text[..at];
        match step {
            Step::Letter => head.grapheme_indices(true).next_back().map_or(0, |(i, _)| i),
            Step::Word => {
                head.split_word_bound_indices().rev().find(|(_, w)| !w.trim().is_empty()).map_or(0, |(i, _)| i)
            }
            Step::Line => head.rfind('\n').map_or(0, |i| i + 1),
            Step::All => 0,
        }
    }

    fn after(&self, at: usize, step: Step) -> usize {
        let tail = &self.text[at..];
        at + match step {
            Step::Letter => tail.graphemes(true).next().map_or(0, str::len),
            Step::Word => tail
                .split_word_bound_indices()
                .find(|(_, w)| !w.trim().is_empty())
                .map_or(tail.len(), |(i, w)| i + w.len()),
            Step::Line => tail.find('\n').unwrap_or(tail.len()),
            Step::All => tail.len(),
        }
    }

    /// Moves the caret along the text. `keep` leaves the other end of the selection where it is.
    pub fn walk(&mut self, back: bool, step: Step, keep: bool) {
        let r = self.range();
        self.caret = if !keep && !r.is_empty() && step == Step::Letter {
            if back { r.start } else { r.end }
        } else if back {
            self.before(self.caret, step)
        } else {
            self.after(self.caret, step)
        };
        if !keep {
            self.anchor = self.caret;
        }
        (self.goal, self.late) = (None, false);
        self.run = Run::Nothing;
    }

    /// Goes to the start or the end of the line that the caret is in, as it shows.
    pub fn edge(&mut self, back: bool, keep: bool, lines: &Layout) {
        let (i, _) = self.place(lines);
        let Some(l) = lines.lines.get(i) else { return self.walk(back, Step::Line, keep) };
        let end = l.range.end.min(self.text.len());
        self.go(if back { l.range.start } else { end }, keep);
        self.late = !back && lines.lines.get(i + 1).is_some_and(|n| n.range.start == end);
    }

    /// Goes up or down by this many lines, and no further than the first or the last one.
    pub fn leap(&mut self, up: bool, by: usize, keep: bool, lines: &Layout) {
        for _ in 0..by.max(1) {
            if !self.climb(up, keep, lines) {
                return self.walk(up, Step::All, keep);
            }
        }
    }

    /// Moves the caret up or down a line. Returns `false` when there is no line that way.
    pub fn climb(&mut self, up: bool, keep: bool, lines: &Layout) -> bool {
        let (line, x) = self.place(lines);
        let goal = *self.goal.get_or_insert(x);
        let to = if up { line.checked_sub(1) } else { Some(line + 1).filter(|l| *l < lines.lines.len()) };
        let Some(to) = to else { return false };
        self.caret = lines.hit_line(&lines.lines[to], goal).min(self.text.len());
        self.late = false;
        if !keep {
            self.anchor = self.caret;
        }
        self.run = Run::Nothing;
        true
    }

    /// Puts the caret somewhere, as a click does.
    pub fn go(&mut self, at: usize, keep: bool) {
        self.caret = at.min(self.text.len());
        while !self.text.is_char_boundary(self.caret) {
            self.caret -= 1;
        }
        if !keep {
            self.anchor = self.caret;
        }
        (self.goal, self.late) = (None, false);
        self.run = Run::Nothing;
    }

    fn word_at(&self, at: usize) -> Option<Range<usize>> {
        let word = self.text.split_word_bound_indices().find(|(i, w)| at >= *i && at < i + w.len());
        word.map(|(i, w)| i..i + w.len())
    }

    /// Picks the word at a place, as a double click does.
    pub fn pick_word(&mut self, at: usize) {
        self.go(at, false);
        self.word = self.word_at(at);
        if let Some(w) = self.word.clone() {
            (self.anchor, self.caret) = (w.start, w.end);
        }
    }

    /// Goes on picking word by word, as the mouse does when it moves after a double click.
    pub fn pick_words(&mut self, at: usize) {
        let Some(first) = self.word.clone() else { return self.go(at, true) };
        let to = self.word_at(at).unwrap_or(at..at);
        (self.anchor, self.caret) =
            if at < first.start { (first.end, to.start) } else { (first.start, to.end.max(first.end)) };
        (self.goal, self.late) = (None, false);
    }

    /// Picks everything up to the next break, as a triple click does.
    pub fn pick_line(&mut self, at: usize) {
        self.go(at, false);
        (self.anchor, self.caret) = (self.before(self.caret, Step::Line), self.after(self.caret, Step::Line));
    }

    pub fn pick_all(&mut self) {
        (self.anchor, self.caret) = (0, self.text.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_and_undoes() {
        let mut e = Edit::new("hello");
        assert!(e.insert(" ", false, None));
        for c in ["w", "o", "w"] {
            e.insert(c, false, None);
        }
        assert_eq!(e.text, "hello wow");
        assert!(e.undo());
        assert_eq!(e.text, "hello ");
        assert!(e.redo());
        assert_eq!(e.text, "hello wow");
        assert!(e.delete(true, Step::Word));
        assert_eq!(e.text, "hello ");
    }

    #[test]
    fn brings_back_all_that_a_held_key_deleted() {
        let long = "word ".repeat(200);
        for back in [true, false] {
            let mut e = Edit::new(&long);
            e.go(if back { long.len() } else { 0 }, false);
            while e.delete(back, Step::Letter) {}
            assert_eq!(e.text, "");
            assert!(e.undo());
            assert_eq!(e.text, long);
            assert!(!e.undo());
        }
        // Moving the caret, typing, and deleting the other way each begin a new step.
        let mut e = Edit::new("one two");
        e.delete(true, Step::Letter);
        e.insert("x", false, None);
        e.delete(true, Step::Letter);
        e.walk(true, Step::Word, false);
        e.delete(true, Step::Letter);
        e.delete(false, Step::Letter);
        let mut was = vec![];
        while e.undo() {
            was.push(e.text.clone());
        }
        assert_eq!(was, ["onetw", "one tw", "one twx", "one tw", "one two"]);
    }

    #[test]
    fn undoes_what_the_app_did() {
        let mut e = Edit::new("two words");
        e.sync("**two words**", false);
        assert!(e.undo());
        assert_eq!(e.text, "two words");
        e.sync("two words", false);
        assert!(e.redo());
        assert_eq!(e.text, "**two words**");
        e.sync("**two words**", false);
        // What is typed and changed by the app on the way is one step.
        e.insert("a", false, None);
        e.sync("**two words**A", false);
        assert!(e.undo());
        assert_eq!(e.text, "**two words**");
        // A secret that the app takes away doesn't come back.
        let mut e = Edit::new("secret");
        e.sync("", true);
        assert!(!e.undo());
    }

    #[test]
    fn stops_blinking() {
        let mut e = Edit::default();
        e.touched = 5.0;
        let (mut now, mut shown) = (5.0, vec![]);
        while let (on, Some(next)) = e.blinks(now) {
            shown.push(on);
            assert!(next > now);
            now = next + 1e-6;
        }
        assert_eq!(shown, [true, false].repeat(10));
        assert_eq!(e.blinks(now), (true, None));
        e.touched = now;
        assert!(e.blinks(now + 0.6).1.is_some());
    }

    #[test]
    fn keeps_letters_whole() {
        let mut e = Edit::new("né👩‍🚀");
        e.walk(true, Step::Letter, false);
        assert_eq!(e.caret, "né".len());
        e.delete(true, Step::Letter);
        assert_eq!(e.text, "n👩‍🚀");
        e.insert("a\nb", false, None);
        assert_eq!(e.text, "na b👩‍🚀");
    }

    #[test]
    fn keeps_lines_apart() {
        let text = "one\r\ntwo\rthree\u{b}four\u{c}five\u{85}six\u{2028}seven\u{2029}eight\r\n";
        let mut e = Edit::default();
        e.insert(text, true, None);
        assert_eq!(e.text, "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n");
        // In a field with one line, the end of a line that was copied whole doesn't count.
        let mut e = Edit::default();
        e.insert(text, false, None);
        assert_eq!(e.text, "one two three four five six seven eight");
        let mut e = Edit::default();
        assert!(!e.insert("\r\n", false, None));
    }

    #[test]
    fn stops_at_the_limit() {
        let mut e = Edit::new("abc");
        assert!(e.insert("defg", false, Some(5)));
        assert_eq!(e.text, "abcde");
        assert!(!e.insert("x", false, Some(5)));
    }
}
