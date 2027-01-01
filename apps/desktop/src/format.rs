// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The few marks that shape a message: bold, italic, code, links, names and emoji.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::model::{Att, Msg};
use crate::t;

/// A stretch of a line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Piece {
    Plain,
    Code,
    Bold,
    Strike,
    Italic,
    Link,
    Name,
    Emoji,
}

impl Piece {
    /// How many letters on each side are marks and not text.
    pub fn marks(self) -> usize {
        match self {
            Self::Bold | Self::Strike => 2,
            Self::Code | Self::Italic | Self::Emoji => 1,
            _ => 0,
        }
    }
}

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
        })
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

/// The length of a stretch between two marks, marks included.
fn between(s: &str, mark: &str) -> Option<usize> {
    let rest = s.strip_prefix(mark)?;
    let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
    let mut end = line.find(mark).filter(|e| *e > 0)?;
    let letter = &mark[..1];
    if mark.len() == 2 {
        // Of three marks in a row, the first belongs to something inside, as in `***both***`.
        let run = line[end..].bytes().take_while(|b| *b == letter.as_bytes()[0]).count();
        end += usize::from(run == 3);
    }
    // A sum such as `2 * 3 * 4` has no marks in it.
    let loose = mark != "`" && (line.starts_with(char::is_whitespace) || line[..end].ends_with(char::is_whitespace));
    (!loose).then_some(end + 2 * mark.len())
}

fn link(s: &str) -> Option<usize> {
    let head = ["https://", "http://", "warble://"].into_iter().find(|h| s.starts_with(h))?;
    let mut end =
        s.find(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"')).unwrap_or(s.len());
    // What ends a sentence isn't part of the link.
    while let Some(c) = s[..end].chars().next_back() {
        let open = c == ')' && s[..end].matches('(').count() >= s[..end].matches(')').count();
        if !matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | '\'' | '”' | '’' | '*' | '~' | '`') || open {
            break;
        }
        end -= c.len_utf8();
    }
    (end > head.len()).then_some(end)
}

/// The first link in a text.
pub fn first_link(text: &str) -> Option<&str> {
    let at = ["https://", "http://", "warble://"].iter().filter_map(|h| text.find(h)).min()?;
    link(&text[at..]).map(|n| &text[at..at + n])
}

fn emoji(s: &str) -> Option<usize> {
    let rest = s.strip_prefix(':')?;
    let n = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))?;
    (n > 0 && rest[n..].starts_with(':')).then_some(n + 2)
}

/// Splits text into plain and marked stretches. `names` are the ones that can be mentioned.
pub fn pieces(text: &str, names: &[String]) -> Vec<(Range<usize>, Piece)> {
    let mut out = Vec::new();
    let (mut at, mut plain) = (0, 0);
    while at < text.len() {
        let s = &text[at..];
        let c = s.as_bytes()[0];
        let start = at == 0 || !text[..at].chars().next_back().is_some_and(char::is_alphanumeric);
        let found = match c {
            b'`' => between(s, "`").map(|n| (n, Piece::Code)),
            b'*' => between(s, "**")
                .map(|n| (n, Piece::Bold))
                .or_else(|| if s.starts_with("**") { None } else { between(s, "*").map(|n| (n, Piece::Italic)) }),
            b'~' => between(s, "~~").map(|n| (n, Piece::Strike)),
            b'h' | b'w' if start => link(s).map(|n| (n, Piece::Link)),
            b'@' if start => names
                .iter()
                .filter(|n| {
                    let rest = s[1..].strip_prefix(n.as_str());
                    !n.is_empty() && rest.is_some_and(|r| !r.starts_with(char::is_alphanumeric))
                })
                .map(String::len)
                .max()
                .map(|n| (n + 1, Piece::Name)),
            b':' => emoji(s).map(|n| (n, Piece::Emoji)),
            _ => None,
        };
        if let Some((n, piece)) = found {
            if plain < at {
                out.push((plain..at, Piece::Plain));
            }
            out.push((at..at + n, piece));
            at += n;
            plain = at;
        } else {
            at += s.chars().next().map_or(1, char::len_utf8);
        }
    }
    if plain < text.len() {
        out.push((plain..text.len(), Piece::Plain));
    }
    out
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

/// A message cut into its lines and code blocks.
#[derive(Debug, Eq, PartialEq)]
pub enum Block<'a> {
    Lines(&'a str),
    Quote(&'a str),
    Code(&'a str),
}

pub fn blocks(text: &str) -> Vec<Block<'_>> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(a) = rest.find("```") {
        let Some(b) = rest[a + 3..].find("```") else { break };
        lines(&rest[..a], &mut out);
        let code = &rest[a + 3..a + 3 + b];
        // The language of the code may stand on the first line, before any of the code.
        let code = match code.split_once('\n') {
            Some((first, more)) if !more.is_empty() && first.chars().all(is_language) => more,
            _ => code,
        };
        out.push(Block::Code(code.strip_suffix('\n').unwrap_or(code)));
        rest = &rest[a + b + 6..];
    }
    lines(rest, &mut out);
    out
}

fn is_language(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-' | '.' | '_')
}

fn lines<'a>(text: &'a str, out: &mut Vec<Block<'a>>) {
    let text = text.strip_prefix('\n').unwrap_or(text);
    let text = text.strip_suffix('\n').unwrap_or(text);
    if text.is_empty() {
        return;
    }
    // Lines that aren't quotes stay together, so a long message is one paragraph for the layout.
    let mut from = 0;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if let Some(q) = line.strip_prefix("> ") {
            if from < at {
                let l = &text[from..at];
                out.push(Block::Lines(l.strip_suffix('\n').unwrap_or(l)));
            }
            out.push(Block::Quote(q.strip_suffix('\n').unwrap_or(q)));
            from = at + line.len();
        }
        at += line.len();
    }
    if from < text.len() {
        out.push(Block::Lines(&text[from..]));
    }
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
            Block::Code(c) if code => out.push_str(&c.split_whitespace().collect::<Vec<_>>().join(" ")),
            Block::Code(_) => out.push_str("code"),
            Block::Lines(l) | Block::Quote(l) => {
                for (r, p) in pieces(l, &[]) {
                    let m = if p == Piece::Emoji { 0 } else { p.marks() };
                    out.push_str(&l[r.start + m..r.end - m].replace('\n', " "));
                }
            }
        }
    }
    out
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

    fn cut(text: &str) -> Vec<(&str, Piece)> {
        pieces(text, &["Carol".into(), "Carol Ann".into()]).into_iter().map(|(r, p)| (&text[r], p)).collect()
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
        // The marks can be picked, too.
        assert_eq!(mark("a **b** c", 2..7, "**", "**"), ("a b c".into(), 2..3));
        assert_eq!(mark("**b**", 0..5, "*", "*"), ("***b***".into(), 1..6));
        assert_eq!(mark("> two", 0..1, "> ", ""), ("two".into(), 0..0));
    }

    #[test]
    fn finds_marks() {
        use Piece::*;
        assert_eq!(cut("a **b** c"), [("a ", Plain), ("**b**", Bold), (" c", Plain)]);
        assert_eq!(
            cut("*x* ~~y~~ `z`"),
            [("*x*", Italic), (" ", Plain), ("~~y~~", Strike), (" ", Plain), ("`z`", Code)]
        );
        assert_eq!(cut("2 * 3 * 4 ** 5 ** 6 ~~ 7 ~~"), [("2 * 3 * 4 ** 5 ** 6 ~~ 7 ~~", Plain)]);
        assert_eq!(cut("` a `"), [("` a `", Code)]);
        assert_eq!(cut("**a"), [("**a", Plain)]);
        assert_eq!(cut("**a\nb** *****"), [("**a\nb** *****", Plain)]);
        // Marks inside of marks.
        assert_eq!(cut("***both***"), [("***both***", Bold)]);
        assert_eq!(cut("**a *b* c** d"), [("**a *b* c**", Bold), (" d", Plain)]);
        assert_eq!(cut("**a *b***"), [("**a *b***", Bold)]);
        assert_eq!(cut("~~a **b** ~ c~~"), [("~~a **b** ~ c~~", Strike)]);
        assert_eq!(cut(":owl: at 10:30:15"), [(":owl:", Emoji), (" at 10", Plain), (":30:", Emoji), ("15", Plain)]);
    }

    #[test]
    fn finds_names_and_links() {
        use Piece::*;
        assert_eq!(cut("@Carol Ann hi"), [("@Carol Ann", Name), (" hi", Plain)]);
        assert_eq!(cut("@Caroline, me@Carol"), [("@Caroline, me@Carol", Plain)]);
        assert_eq!(cut("see https://a.b/c(d)."), [("see ", Plain), ("https://a.b/c(d)", Link), (".", Plain)]);
        assert_eq!(cut("(https://a.b/c)"), [("(", Plain), ("https://a.b/c", Link), (")", Plain)]);
        assert_eq!(cut("https://"), [("https://", Plain)]);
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
    fn cuts_blocks() {
        use Block::*;
        assert_eq!(blocks("a\nb\n```\nx  y\n```\nc"), [Lines("a\nb"), Code("x  y"), Lines("c")]);
        assert_eq!(blocks("```c++\nint x;\n```"), [Code("int x;")]);
        assert_eq!(blocks("```int x;\nint y;```"), [Code("int x;\nint y;")]);
        assert_eq!(blocks("```\nword\n```"), [Code("word")]);
        assert_eq!(blocks("```one```"), [Code("one")]);
        assert_eq!(blocks("> q\nr\n> s"), [Quote("q"), Lines("r"), Quote("s")]);
        assert_eq!(blocks("```never closed"), [Lines("```never closed")]);
        assert_eq!(plain("**two** jumps\n```\ncode\n```"), "two jumps code");
    }
}
