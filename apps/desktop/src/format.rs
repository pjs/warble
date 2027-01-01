// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The few marks that shape a message: bold, italic, code, links, names and emoji.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

pub use warble_core::marks::{Block, EVERYONE, Piece, blocks, first_link, named, pieces};

use crate::model::{Att, Msg};
use crate::t;

/// What the buttons above the message box put around a text.
pub const BOLD: (&str, &str) = ("**", "**");
pub const ITALIC: (&str, &str) = ("*", "*");
pub const STRIKE: (&str, &str) = ("~~", "~~");
pub const QUOTE: (&str, &str) = ("> ", "");
pub const CODE: (&str, &str) = ("`", "`");
pub const CODES: (&str, &str) = ("```\n", "\n```");

/// Whether nothing was written yet, or one of the buttons was pressed and nothing was written between its marks.
pub fn is_empty(text: &str) -> bool {
    let t = text.trim();
    warble_core::is_blank(t)
        || [BOLD, ITALIC, STRIKE, QUOTE, CODE].iter().any(|(a, b)| t == format!("{a}{b}").trim())
        || blocks(t).iter().all(|b| match b {
            Block::Lines(l) | Block::Quote(l) | Block::Code(l) => warble_core::is_blank(l),
            Block::QuotedCode(l) => l.iter().all(|l| warble_core::is_blank(l)),
        })
}

/// A part of a text with the whole of the words at its ends. A star in the middle of a word is only a star.
pub fn whole_words(text: &str, r: Range<usize>) -> Range<usize> {
    let word = |c: &char| warble_core::marks::in_word(*c);
    let (head, part, tail) = (&text[..r.start], &text[r.clone()], &text[r.end..]);
    let before =
        if part.starts_with(|c| word(&c)) { head.chars().rev().take_while(word).collect() } else { String::new() };
    let after = if part.ends_with(|c| word(&c)) { tail.chars().take_while(word).collect() } else { String::new() };
    r.start - before.len()..r.end + after.len()
}

/// Puts marks around a part of a text, or takes them away if they are there. Without a second one, the first marks a whole
/// line. Gives the new text, and where the part is in it.
pub fn mark(text: &str, r: Range<usize>, a: &str, b: &str) -> (String, Range<usize>) {
    let (mut head, mut part, mut tail) = (&text[..r.start], &text[r.clone()], &text[r.end..]);
    if b.is_empty() {
        let start = head.rfind('\n').map_or(0, |n| n + 1);
        let (before, line) = text.split_at(start);
        return match line.strip_prefix(a) {
            Some(rest) => {
                let back = |at: usize| at.saturating_sub(a.len()).max(start);
                (format!("{before}{rest}"), back(r.start)..back(r.end))
            }
            None => (format!("{before}{a}{line}"), r.start + a.len()..r.end + a.len()),
        };
    }
    // How many letters of a mark are next to the part. Two stars are bold and not twice italic, and three are both.
    let first = a.as_bytes()[0];
    let count = |s: &mut dyn Iterator<Item = u8>| s.take_while(|x| *x == first).count();
    let is_there = |n: usize| match a {
        "*" => n % 2 == 1,
        "`" => n == 1,
        _ => true,
    };
    let within = part.len() >= a.len() + b.len() && part.starts_with(a) && part.ends_with(b);
    if within && is_there(count(&mut part.bytes())) && is_there(count(&mut part.bytes().rev())) {
        part = &part[a.len()..part.len() - b.len()];
    } else if head.ends_with(a)
        && tail.starts_with(b)
        && is_there(count(&mut head.bytes().rev()))
        && is_there(count(&mut tail.bytes()))
    {
        (head, tail) = (&head[..head.len() - a.len()], &tail[b.len()..]);
    } else {
        let at = head.len() + a.len();
        return (format!("{head}{a}{part}{b}{tail}"), at..at + part.len());
    }
    (format!("{head}{part}{tail}"), head.len()..head.len() + part.len())
}

/// Where the words are that a dictionary may know. Links, code, names, commands and abbreviations are left out.
pub fn words(text: &str, names: &[String]) -> Vec<Range<usize>> {
    // The name of a command, and what follows a mark for code that isn't closed yet, is no prose either.
    let start = if text.starts_with('/') { text.find(char::is_whitespace).unwrap_or(text.len()) } else { 0 };
    let known: Vec<String> = names.iter().flat_map(|n| n.split_whitespace()).map(str::to_lowercase).collect();
    let mut out = Vec::new();
    let mut at = start;
    for (i, part) in text[start..].split("```").enumerate() {
        if i % 2 == 0 {
            for (r, p) in pieces(part, names) {
                if matches!(p, Piece::Plain | Piece::Bold | Piece::Italic | Piece::Strike) {
                    let all = part[r.clone()].unicode_word_indices().map(|(n, w)| (at + r.start + n, w));
                    out.extend(all.filter(|(n, w)| is_prose(text, *n, w, &known)).map(|(n, w)| n..n + w.len()));
                }
            }
        }
        at += part.len() + 3;
    }
    out
}

fn is_prose(text: &str, at: usize, word: &str, names: &[String]) -> bool {
    let c = |c: char| {
        // These are written without spaces, so nothing here knows where a word ends.
        let joined = matches!(c as u32, 0x0E00..=0x109F | 0x1780..=0x17FF | 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0x20000..);
        (c.is_alphabetic() && !joined) || matches!(c, '\'' | '’')
    };
    let small = word.to_lowercase();
    let base = small.trim_end_matches("'s").trim_end_matches("’s");
    // Capitals inside a word are for names of things and for abbreviations.
    word.chars().all(c)
        && !word.chars().skip(1).any(char::is_uppercase)
        && !text[..at].ends_with(['@', '#', '/', '\\', '_', ':'])
        && !names.iter().any(|n| n == &small || n == base)
}

/// With more lines than this, only the first of a message show at first, and how many those are.
const TALL: usize = 30;
const FIRST: usize = 20;

/// The start of a message that would push the others out of sight. About `wide` letters go on a line.
pub fn start(text: &str, wide: usize) -> Option<String> {
    if text.len() / wide + text.bytes().filter(|b| *b == b'\n').count() < TALL {
        return None;
    }
    let room = |c: char| if matches!(c as u32, 0x1100..=0x11FF | 0x2E80..=0xFFDC | 0x1F000..) { 2 } else { 1 };
    let rows = |l: &str| l.chars().map(room).sum::<usize>().div_ceil(wide).max(1);
    if text.lines().map(rows).sum::<usize>() <= TALL {
        return None;
    }
    let (mut left, mut end, mut within) = (FIRST, 0, false);
    for line in text.split_inclusive('\n') {
        let n = rows(line.trim_end_matches('\n'));
        if n <= left {
            (left, end) = (left - n, end + line.len());
            continue;
        }
        // Of a paragraph that goes on for long, only the start shows. Of anything shorter, nothing does.
        if n > FIRST / 2 && left > 1 {
            let mut had = 0;
            let fits = line.char_indices().find(|(_, c)| {
                had += room(*c);
                had > left * wide
            });
            let part = &line[..fits.map_or(line.len(), |(i, _)| i)];
            end += part.rfind(char::is_whitespace).filter(|i| *i > part.len() / 2).unwrap_or(part.len());
            within = true;
        }
        break;
    }
    let mut out = text[..end].trim_end().to_owned();
    if within {
        out.push('…');
    }
    // Code that is cut off is still code.
    if out.matches("```").count() % 2 == 1 && text[end..].contains("```") {
        out.push_str("\n```");
    }
    Some(out)
}

/// A message on one line. Without any words, it is what came with it.
pub fn line(m: &Msg) -> String {
    let text = plain(&m.text);
    if text.is_empty() { files(m) } else { text }
}

/// What came with a message, in a few words.
pub fn files(m: &Msg) -> String {
    let Some(first) = m.files.first() else { return String::new() };
    let name = match first {
        Att::File(f) | Att::Picture(f) | Att::Clip(f) => f.name.clone(),
        Att::Link(l) => l.url.clone(),
        Att::Ask(q) => q.title.clone(),
    };
    match m.files.len() - 1 {
        0 => name,
        n => t!("{name} and {n} more", name = name, n = n),
    }
}

/// A message as someone reads it out, with the code in it.
pub fn aloud(m: &Msg) -> String {
    let text = flat(&m.text, true);
    if text.is_empty() { files(m) } else { text }
}

/// Text on one line, without its marks. Of a block of code, it only says that there is one.
pub fn plain(text: &str) -> String {
    flat(text, false)
}

fn flat(text: &str, code: bool) -> String {
    let mut out = String::new();
    for b in blocks(text) {
        if !out.is_empty() {
            out.push(' ');
        }
        match b {
            Block::Code(c) if code => out.push_str(&words_of(c)),
            Block::QuotedCode(l) if code => out.push_str(&words_of(&l.join(" "))),
            Block::Code(_) | Block::QuotedCode(_) => out.push_str("code"),
            Block::Lines(l) | Block::Quote(l) => unmark(l, &mut out),
        }
    }
    out
}

fn words_of(code: &str) -> String {
    code.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Adds the text of some lines without the marks in it, also those within others.
fn unmark(text: &str, out: &mut String) {
    for (r, p) in pieces(text, &[]) {
        let (a, b) = if p == Piece::Emoji { (0, 0) } else { p.marks() };
        let part = &text[r.start + a..r.end - b];
        if p.holds_more() {
            unmark(part, out);
        } else {
            out.push_str(&part.replace('\n', " "));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn very_tall_messages_start_short() {
        let many = |n: usize, l: &str| vec![l; n].join("\n");
        assert_eq!(start("Hello", 90), None);
        assert_eq!(start(&many(TALL, "one line"), 90), None, "it isn't that tall yet");
        assert_eq!(start(&many(800, "one line"), 90).unwrap(), many(FIRST, "one line"));
        assert_eq!(start(&many(16, &"word ".repeat(30)), 90).unwrap(), many(10, &"word ".repeat(30)).trim_end());
        let long = "word ".repeat(2000);
        let s = start(&long, 90).unwrap();
        assert!(s.ends_with("word…") && (1700..=1804).contains(&s.len()), "{}", s.len());
        assert!(start(&"字".repeat(2000), 90).unwrap().chars().count() <= FIRST * 45 + 1);
        let code = format!("Look:\n```rust\n{}\n```\nIs that right?", many(100, "let a = 1;"));
        let s = start(&code, 90).unwrap();
        assert_eq!(blocks(&s), [Block::Lines("Look:"), Block::Code(&many(FIRST - 2, "let a = 1;"))]);
        // The code ends before the cut.
        let code = format!("```\nlet a = 1;\n```\n{}", many(100, "one line"));
        assert!(start(&code, 90).unwrap().ends_with("one line"));
    }

    #[test]
    fn marks_alone_are_nothing() {
        for (a, b) in [BOLD, ITALIC, STRIKE, QUOTE, CODE, CODES] {
            assert!(is_empty(&mark("", 0..0, a, b).0));
            assert!(is_empty("\u{200b} "));
            assert!(!is_empty(&mark("a", 0..1, a, b).0));
        }
        assert!(is_empty(" \n") && !is_empty("*") && !is_empty("~"));
        assert!(is_empty("```\n```") && is_empty("``````") && is_empty("```\n \n``` ```\n```"));
        assert!(!is_empty("```\n``` a") && !is_empty("```\na\n```") && !is_empty("```"));
    }

    #[test]
    fn marks_and_unmarks() {
        let twice = |text: &str, r: Range<usize>, a: &str, b: &str, want: &str| {
            let (one, at) = mark(text, r.clone(), a, b);
            assert_eq!(one, want);
            assert_eq!(one[at.clone()], text[r.clone()]);
            assert_eq!(mark(&one, at, a, b), (text.to_owned(), r));
        };
        twice("say two words", 4..13, "**", "**", "say **two words**");
        twice("say two words", 4..13, "*", "*", "say *two words*");
        twice("a **b** c", 4..5, "*", "*", "a ***b*** c");
        twice("a *b* c", 3..4, "**", "**", "a ***b*** c");
        twice("a", 1..1, "~~", "~~", "a~~~~");
        twice("let x", 0..5, "```\n", "\n```", "```\nlet x\n```");
        twice("one\ntwo", 5..6, "> ", "", "one\n> two");
        assert_eq!(whole_words("say twofold words", 7..11), 4..11);
        assert_eq!(whole_words("say (two) words", 4..9), 4..9);
        assert_eq!(whole_words("重要的", 0..6), 0..6);
        // The marks can be picked, too.
        assert_eq!(mark("a **b** c", 2..7, "**", "**"), ("a b c".into(), 2..3));
        assert_eq!(mark("**b**", 0..5, "*", "*"), ("***b***".into(), 1..6));
        assert_eq!(mark("> two", 0..1, "> ", ""), ("two".into(), 0..0));
    }

    #[test]
    fn finds_words() {
        let names = ["Zorblax Prime".to_owned()];
        let w = |t: &'static str| words(t, &names).into_iter().map(|r| &t[r]).collect::<Vec<_>>();
        assert_eq!(w("I don't, *relly* **know**!"), ["I", "don't", "relly", "know"]);
        assert_eq!(w("see https://a.example/wrold and `cde` or a.txt"), ["see", "and", "or", "a"][..3]);
        assert_eq!(w("Zorblax's and @Zorblax Prime and @nobdy"), ["and", "and"]);
        assert_eq!(w("/pol start naow"), ["start", "naow"]);
        assert_eq!(w("one ```\nlet x\n``` two ```unclosd"), ["one", "two"]);
        assert_eq!(w("LOL GitHub iPhone 3rd x2 你好 привет"), ["привет"]);
    }

    #[test]
    fn previews_have_no_marks() {
        for (text, want) in [
            ("**bold *both* bold**", "bold both bold"),
            ("***all***", "all"),
            ("**`code` ~~no~~**", "code no"),
            (r"\*no* 2*3*4", "*no* 2*3*4"),
            ("**two** jumps\n```\ncode\n```", "two jumps code"),
            ("> ```\n> x\n> ```", "code"),
        ] {
            assert_eq!(plain(text), want);
        }
    }
}
