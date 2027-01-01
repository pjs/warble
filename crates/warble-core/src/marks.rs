// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The few marks that shape a message: bold, italic, code, links, names and emoji. What shows as someone's name and what
//! tells them that they were named are the same.

use std::ops::Range;

/// A stretch of a line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Piece {
    Plain,
    Code,
    /// Code between two marks on each side, so that it can have one in it.
    LongCode,
    Bold,
    Strike,
    Italic,
    Link,
    Name,
    Emoji,
    /// A letter that is no mark, because a backslash stands before it.
    Letter,
}

impl Piece {
    /// How many letters before and after it are marks and not text.
    pub fn marks(self) -> (usize, usize) {
        match self {
            Self::Bold | Self::Strike | Self::LongCode => (2, 2),
            Self::Code | Self::Italic | Self::Emoji => (1, 1),
            Self::Letter => (1, 0),
            _ => (0, 0),
        }
    }

    /// Whether there can be other marks within it.
    pub fn holds_more(self) -> bool {
        matches!(self, Self::Bold | Self::Strike | Self::Italic)
    }
}

/// Everyone in a room, as in `@everyone`.
pub const EVERYONE: &str = "everyone";

/// Whether a letter is part of a word, going by the letters next to it. Chinese, Japanese, Thai and others are written
/// without spaces, so nothing there tells where a word ends.
pub fn in_word(c: char) -> bool {
    c.is_alphanumeric() && !is_joined(c)
}

/// Whether a letter belongs to a script that is written without spaces, or that puts endings right after a name.
pub fn is_joined(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x109F | 0x1780..=0x17FF | 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF66..=0xFF9F | 0x20000..=0x3FFFF)
}

/// The marks that stand on both sides of something.
const PAIRS: [&str; 5] = ["``", "`", "**", "*", "~~"];

/// The line that is being looked through.
#[derive(Default)]
struct Line {
    end: usize,
    /// Which marks have no second one in the rest of the line. Without this, a long line of first ones takes forever.
    alone: [bool; PAIRS.len()],
    /// A backslash has made a mark a letter here.
    letters: bool,
}

impl Line {
    /// The length of a stretch that starts here between two marks, marks included.
    fn between(&mut self, text: &str, at: usize, mark: &str) -> Option<usize> {
        let alone = &mut self.alone[PAIRS.iter().position(|p| *p == mark)?];
        let line = text[at..self.end].strip_prefix(mark).filter(|_| !*alone)?;
        between(line, mark, alone)
    }
}

/// The same for what follows the first mark. `alone` is set if there is no second one for any other first one either.
fn between(line: &str, mark: &str, alone: &mut bool) -> Option<usize> {
    let code = mark.starts_with('`');
    // A sum such as `2 * 3 * 4` has no marks in it.
    if !code && line.starts_with(char::is_whitespace) {
        return None;
    }
    let letter = mark.as_bytes()[0];
    let mut at = 0;
    while let Some(i) = line[at..].find(char::from(letter)) {
        let start = at + i;
        let run = line[start..].bytes().take_while(|b| *b == letter).count();
        at = start + run;
        if !code && line[..start].ends_with('\\') {
            // This one is only a letter.
            at = start + 1;
            continue;
        }
        if start == 0 && run >= mark.len() {
            return None;
        }
        let end = match (mark, run) {
            // Two stars are bold, and with three, the first ones belong to something inside, as in `***both***`.
            ("*", 2) => continue,
            ("*", _) => at - 1,
            (_, 3) if !code => start + 1,
            _ if run < mark.len() || code && run != mark.len() => continue,
            _ => start,
        };
        // A star inside a word is a sum, the name of a file, or part of the word.
        let inside = mark == "*" && line[end + 1..].starts_with(in_word);
        if inside || !code && line[..end].ends_with(char::is_whitespace) {
            continue;
        }
        return Some(end + 2 * mark.len());
    }
    *alone = true;
    None
}

const HEADS: [&str; 3] = ["https://", "http://", "warble://"];

/// Marks that end a sentence in Chinese and Japanese, and brackets. No space follows them, and no address has them.
fn ends_link(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{3003}' | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301f}')
        || matches!(
            c,
            '！' | '，'
                | '．'
                | '：'
                | '；'
                | '？'
                | '（'
                | '）'
                | '［'
                | '］'
                | '｛'
                | '｝'
                | '｡'
                | '､'
                | '｢'
                | '｣'
        )
}

fn link(s: &str) -> Option<usize> {
    let head = HEADS.into_iter().find(|h| s.starts_with(h))?;
    let ends = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"') || ends_link(c);
    let mut end = s.find(ends).unwrap_or(s.len());
    let (opens, mut closes) = (s[..end].matches('(').count(), s[..end].matches(')').count());
    // What ends a sentence isn't part of the link, but a bracket that was opened in it is.
    while let Some(c) = s[..end].chars().next_back() {
        let open = c == ')' && opens >= closes;
        if !matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | '\'' | '”' | '’' | '*' | '~' | '`') || open {
            break;
        }
        closes -= usize::from(c == ')');
        end -= c.len_utf8();
    }
    (end > head.len()).then_some(end)
}

/// The first link in a text.
pub fn first_link(text: &str) -> Option<&str> {
    let at = HEADS.iter().filter_map(|h| text.find(h)).min()?;
    link(&text[at..]).map(|n| &text[at..at + n])
}

fn emoji(s: &str) -> Option<usize> {
    let rest = s.strip_prefix(':')?;
    let n = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))?;
    (n > 0 && rest[n..].starts_with(':')).then_some(n + 2)
}

/// How much of a text is this name, whether in capitals or not.
fn name(s: &str, name: &str) -> Option<usize> {
    let mut rest = s.chars();
    for n in name.chars() {
        let c = rest.next()?;
        if c != n && !c.to_lowercase().eq(n.to_lowercase()) {
            return None;
        }
    }
    (!name.is_empty() && !rest.as_str().starts_with(in_word)).then(|| s.len() - rest.as_str().len())
}

/// Splits text into plain and marked stretches. `names` are the ones that can be mentioned.
pub fn pieces(text: &str, names: &[String]) -> Vec<(Range<usize>, Piece)> {
    let mut out = Vec::new();
    let (mut at, mut plain) = (0, 0);
    let mut line = Line::default();
    while at < text.len() {
        let s = &text[at..];
        if at >= line.end {
            // The end of a line belongs to the line before it, where nothing starts.
            let skip = usize::from(s.starts_with('\n'));
            line = Line { end: s[skip..].find('\n').map_or(text.len(), |n| at + skip + n), ..Line::default() };
        }
        let c = s.as_bytes()[0];
        let before = text[..at].chars().next_back();
        let start = !before.is_some_and(in_word);
        // After a backslash, a mark is only a letter.
        let letter = before == Some('\\') && matches!(c, b'*' | b'~' | b'`');
        let found = match c {
            _ if letter => None,
            b'`' if s.starts_with("``") => line.between(text, at, "``").map(|n| (n, Piece::LongCode)),
            b'`' => line.between(text, at, "`").map(|n| (n, Piece::Code)),
            b'*' => line.between(text, at, "**").map(|n| (n, Piece::Bold)).or_else(|| {
                if s.starts_with("**") || !start {
                    None
                } else {
                    line.between(text, at, "*").map(|n| (n, Piece::Italic))
                }
            }),
            b'~' => line.between(text, at, "~~").map(|n| (n, Piece::Strike)),
            // In the path of a folder, such as `C:\*.txt` or `games\*.txt`, the backslash belongs there. At the end of a
            // word it is meant as in `\*this\*`.
            b'\\' if (start || line.letters) && !matches!(before, Some(':' | '\\')) => {
                let is = s[1..].starts_with(['*', '~', '`']);
                line.letters |= is;
                is.then_some((2, Piece::Letter))
            }
            b'h' | b'w' if start => link(s).map(|n| (n, Piece::Link)),
            b'@' if start => names.iter().filter_map(|n| name(&s[1..], n)).max().map(|n| (n + 1, Piece::Name)),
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

/// Which of the names a message mentions, as they are written there. Code and links mention nobody.
pub fn named<'a>(text: &'a str, names: &[String]) -> Vec<&'a str> {
    fn look<'a>(line: &'a str, names: &[String], out: &mut Vec<&'a str>) {
        for (r, p) in pieces(line, names) {
            let (a, b) = p.marks();
            let part = &line[r.start + a..r.end - b];
            if p == Piece::Name {
                out.push(&part[1..]);
            } else if p.holds_more() {
                look(part, names, out);
            }
        }
    }
    let mut out = vec![];
    if text.contains('@') {
        for b in blocks(text) {
            if let Block::Lines(l) | Block::Quote(l) = b {
                look(l, names, &mut out);
            }
        }
    }
    out
}

/// A message cut into its lines and code blocks.
#[derive(Debug, Eq, PartialEq)]
pub enum Block<'a> {
    Lines(&'a str),
    Quote(&'a str),
    Code(&'a str),
    /// The lines of code in a quote.
    QuotedCode(Vec<&'a str>),
}

const FENCE: &str = "```";

pub fn blocks(text: &str) -> Vec<Block<'_>> {
    let mut out = Vec::new();
    let mut rest = text;
    // Everything before this has been looked through, and no code in a quote ends before the other.
    let (mut from, mut open) = (0, 0);
    while let Some(a) = rest[from..].find(FENCE).map(|a| from + a) {
        let line = rest[..a].rfind('\n').map_or(0, |i| i + 1);
        if rest[line..].starts_with("> ") {
            let mut seen = 0;
            let found = if line < open { None } else { quoted_code(&rest[line..], &mut seen) };
            open = open.max(line + seen);
            if let Some((code, n)) = found {
                lines(&rest[..line], &mut out);
                out.push(Block::QuotedCode(code));
                (rest, from, open) = (&rest[line + n..], 0, 0);
            } else {
                from = rest[a..].find('\n').map_or(rest.len(), |i| a + i + 1);
            }
            continue;
        }
        let Some(b) = rest[a + 3..].find(FENCE) else { break };
        lines(&rest[..a], &mut out);
        let code = &rest[a + 3..a + 3 + b];
        // The language of the code may stand on the first line, before any of the code.
        let code = match code.split_once('\n') {
            Some((first, more)) if !more.is_empty() && first.chars().all(is_language) => more,
            _ => code,
        };
        out.push(Block::Code(code.strip_suffix('\n').unwrap_or(code)));
        (rest, from, open) = (&rest[a + b + 6..], 0, 0);
    }
    lines(rest, &mut out);
    out
}

/// Code in a quote, where each line has its own mark, and how long all of it is. `seen` is how far there is no end to it.
fn quoted_code<'a>(text: &'a str, seen: &mut usize) -> Option<(Vec<&'a str>, usize)> {
    let mut all = text.split_inclusive('\n');
    let first = all.next()?;
    let mut n = first.len();
    if !first.strip_prefix("> ")?.trim_end().strip_prefix(FENCE)?.chars().all(is_language) {
        return None;
    }
    let mut code = vec![];
    for line in all {
        // An empty line may have lost its space.
        let Some(l) = line.strip_prefix('>') else { break };
        let l = l.strip_prefix(' ').unwrap_or(l).trim_end_matches('\n');
        n += line.len();
        if l.trim_end() == FENCE {
            return (!code.is_empty()).then_some((code, n));
        }
        code.push(l);
    }
    *seen = n;
    None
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

#[cfg(test)]
mod tests {
    use super::*;
    use Piece::*;

    fn cut(text: &str) -> Vec<(&str, Piece)> {
        let names = ["Carol", "Carol Ann", "太郎"].map(String::from);
        pieces(text, &names).into_iter().map(|(r, p)| (&text[r], p)).collect()
    }

    #[test]
    fn brackets_at_the_end_of_a_link() {
        assert_eq!(link("https://a.b/((x))"), Some("https://a.b/((x))".len()));
        assert_eq!(link("https://a.b/(x))"), Some("https://a.b/(x)".len()));
        // A long run of them doesn't take time that grows with its square.
        let many = format!("https://a.b/{}", ")".repeat(200_000));
        let start = std::time::Instant::now();
        assert_eq!(link(&many), Some("https://a.b/".len()));
        assert!(start.elapsed().as_millis() < 500, "{:?}", start.elapsed());
    }

    #[test]
    fn a_long_text_takes_no_longer_than_its_length() {
        let start = std::time::Instant::now();
        for (one, n) in [
            ("*a ", 1),
            ("**a ", 1),
            ("~~a ", 1),
            ("`a``` ", 1),
            ("``a` ", 1),
            ("* a", 1),
            ("\\*a", 1),
            ("**a ~~b ", 1),
            ("> ```a\n", 0),
            ("> *a\n", 0),
        ] {
            let text = one.repeat(200_000 / one.len());
            let found = pieces(&text, &[]);
            assert!(n == 0 || found.len() >= n, "{one}: {}", found.len());
            named(&(text + "@"), &[]);
        }
        let link = format!("https://a.b/{}", ")".repeat(200_000));
        assert_eq!(first_link(&link), Some("https://a.b/"));
        let took = start.elapsed();
        assert!(took.as_secs() < 5, "{took:?}");
    }

    #[test]
    fn a_backslash_on_both_sides_of_a_word() {
        let shown =
            |t: &str| pieces(t, &[]).into_iter().map(|(r, p)| &t[r.start + p.marks().0..r.end]).collect::<String>();
        assert_eq!(shown("2 \\*so\\* 3"), "2 *so* 3");
        assert_eq!(shown("\\~\\~no\\~\\~"), "~~no~~");
        assert_eq!(shown("games\\*.txt and C:\\*.txt"), "games\\*.txt and C:\\*.txt");
    }

    #[test]
    fn a_mark_that_stays_alone_ends_with_its_line() {
        let cut = |t| pieces(t, &[]).into_iter().filter(|p| p.1 != Plain).map(|(r, p)| (&t[r], p)).collect::<Vec<_>>();
        assert_eq!(cut("*a *b\n*c*"), [("*c*", Italic)]);
        assert_eq!(cut("** a *b* `c ~~d~~"), [("*b*", Italic), ("~~d~~", Strike)]);
        assert_eq!(cut("* a *b*"), [("*b*", Italic)]);
        let q = "> ```a\n> x\nno\n> ```\n> y\n> ```";
        assert_eq!(blocks(q).last(), Some(&Block::QuotedCode(vec!["y"])));
    }

    #[test]
    fn finds_marks() {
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
        assert_eq!(cut("``a`b``"), [("``a`b``", LongCode)]);
        assert_eq!(cut("*a **b** c*"), [("*a **b** c*", Italic)]);
    }

    /// Sums, file names and words with a star in them show as they were written.
    #[test]
    fn stars_in_words_are_stars() {
        for t in ["2*3*4=24", "a*b*c", "Kolleg*innen und Freund*innen", r"C:\*.txt C:\a\*.doc", "*.rs *.md", r"a\*b\*"]
        {
            assert_eq!(cut(t), [(t, Plain)]);
        }
        assert_eq!(cut("*a*b c*"), [("*a*b c*", Italic)]);
        assert_eq!(cut("(*a*), *b*."), [("(", Plain), ("*a*", Italic), ("), ", Plain), ("*b*", Italic), (".", Plain)]);
        assert_eq!(cut("half **wor**d"), [("half ", Plain), ("**wor**", Bold), ("d", Plain)]);
        // There are no spaces between these words.
        assert_eq!(cut("这是*重要*的"), [("这是", Plain), ("*重要*", Italic), ("的", Plain)]);
        assert_eq!(cut(r"\*a*"), [(r"\*", Letter), ("a*", Plain)]);
        assert_eq!(cut(r"*a \* b*"), [(r"*a \* b*", Italic)]);
        assert_eq!(cut(r"`\*` ¯\_(ツ)_/¯"), [(r"`\*`", Code), (r" ¯\_(ツ)_/¯", Plain)]);
    }

    #[test]
    fn finds_names_and_links() {
        assert_eq!(cut("@Carol Ann hi"), [("@Carol Ann", Name), (" hi", Plain)]);
        assert_eq!(cut("@Caroline, me@Carol"), [("@Caroline, me@Carol", Plain)]);
        assert_eq!(cut("see https://a.b/c(d)."), [("see ", Plain), ("https://a.b/c(d)", Link), (".", Plain)]);
        assert_eq!(cut("(https://a.b/c)"), [("(", Plain), ("https://a.b/c", Link), (")", Plain)]);
        assert_eq!(cut("https://"), [("https://", Plain)]);
        assert_eq!(cut("看https://a.b/x，然后"), [("看", Plain), ("https://a.b/x", Link), ("，然后", Plain)]);
        assert_eq!(cut("「https://a.b/x」。"), [("「", Plain), ("https://a.b/x", Link), ("」。", Plain)]);
        assert_eq!(cut("https://a.b/中文"), [("https://a.b/中文", Link)]);
        assert_eq!(cut("你好@carol!"), [("你好", Plain), ("@carol", Name), ("!", Plain)]);
        assert_eq!(cut("@太郎さん"), [("@太郎", Name), ("さん", Plain)]);
    }

    #[test]
    fn names_the_right_ones() {
        let names = ["Bob", "Bob Smith", EVERYONE].map(String::from);
        let n = |t: &'static str| named(t, &names);
        assert_eq!(n("hi @Bob!"), ["Bob"]);
        assert_eq!(n("@bob and **~~@BOB~~**"), ["bob", "BOB"]);
        assert_eq!(n("> @Bob Smith"), ["Bob Smith"]);
        assert_eq!(n("@Everyone"), ["Everyone"]);
        for t in
            ["@Bobby", "me@bob", "Bob", "@", "`@Bob`", "```\n@Bob\n```", "https://a.b/@Bob", "> ```\n> @Bob\n> ```"]
        {
            assert!(n(t).is_empty(), "{t}");
        }
    }

    #[test]
    fn cuts_blocks() {
        use Block::{Code, Lines, Quote, QuotedCode};
        assert_eq!(blocks("a\nb\n```\nx  y\n```\nc"), [Lines("a\nb"), Code("x  y"), Lines("c")]);
        assert_eq!(blocks("```c++\nint x;\n```"), [Code("int x;")]);
        assert_eq!(blocks("```int x;\nint y;```"), [Code("int x;\nint y;")]);
        assert_eq!(blocks("```\nword\n```"), [Code("word")]);
        assert_eq!(blocks("```one```"), [Code("one")]);
        assert_eq!(blocks("> q\nr\n> s"), [Quote("q"), Lines("r"), Quote("s")]);
        assert_eq!(blocks("```never closed"), [Lines("```never closed")]);
        // In a quote, every line has its mark.
        assert_eq!(
            blocks("a\n> ```rs\n> x\n>\n> y\n> ```\nb"),
            [Lines("a"), QuotedCode(vec!["x", "", "y"]), Lines("b")]
        );
        assert_eq!(blocks("> ```\n> x\n```\ny\n```"), [Quote("```"), Quote("x"), Code("y")]);
        assert_eq!(blocks("```\n> x\n```"), [Code("> x")]);
    }
}
