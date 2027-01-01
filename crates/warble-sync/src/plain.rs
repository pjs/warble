// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Text the way people type it into a search: small letters, and without their accents.

use unicode_normalization::char::decompose_compatible;

/// "Köln, STRASSE" becomes "koln, strasse", and so does "Köln, Straße".
pub fn plain(text: &str) -> String {
    letters(text).map(|(_, c)| c).collect()
}

/// The same letter by letter, each with the place in the text that it comes from.
pub fn letters(text: &str) -> impl Iterator<Item = (usize, char)> {
    text.char_indices().flat_map(|(at, c)| one(c).into_iter().map(move |c| (at, c)))
}

fn one(c: char) -> Vec<char> {
    if c.is_ascii() {
        // Marks for bold, italic and code can stand in the middle of a word.
        return if matches!(c, '*' | '~' | '`') { vec![] } else { vec![c.to_ascii_lowercase()] };
    }
    let mut out = vec![];
    for c in c.to_lowercase() {
        // Letters that only look different, such as full-width ones, are the same.
        decompose_compatible(c, |c| match c {
            // Accents. Marks of other scripts change what a word says, so they stay.
            '\u{300}'..='\u{36f}' => {}
            // Vowels in Hebrew and Arabic, and the line that makes a word longer. Most people leave them out.
            '\u{591}'..='\u{5bd}' | '\u{5bf}' | '\u{5c1}'..='\u{5c2}' | '\u{5c4}'..='\u{5c5}' | '\u{5c7}' => {}
            '\u{610}'..='\u{61a}' | '\u{640}' | '\u{64b}'..='\u{652}' | '\u{670}' => {}
            // What nobody sees.
            '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' | '\u{fe00}'..='\u{fe0f}' => {}
            '‘' | '’' | '‚' | 'ʼ' => out.push('\''),
            '“' | '”' | '„' => out.push('"'),
            'ß' => out.extend(['s', 's']),
            'æ' => out.extend(['a', 'e']),
            'œ' => out.extend(['o', 'e']),
            'ø' => out.push('o'),
            'ł' => out.push('l'),
            'đ' => out.push('d'),
            'ı' => out.push('i'),
            c => out.push(c),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents_go() {
        assert_eq!(plain("Köln, Straße"), "koln, strasse");
        assert_eq!(plain("Ko\u{308}ln"), plain("Köln"));
        assert_eq!(plain("İstanbul, Łódź, Ærø, Đà Nẵng"), "istanbul, lodz, aero, da nang");
        assert_eq!(plain("ガ"), plain("カ\u{3099}"));
        assert_ne!(plain("ガ"), plain("カ"));
        for (a, b) in [
            ("don’t", "don't"),
            ("„so“", "\"so\""),
            ("ＡＢＣ１", "abc1"),
            ("ﬁnd", "find"),
            ("مُحَمَّد", "محمد"),
            ("שָׁלוֹם", "שלום"),
            ("co\u{ad}op", "coop"),
            ("a\u{200b}b", "ab"),
            ("hello **wor**ld", "hello world"),
        ] {
            assert_eq!(plain(a), b);
        }
        assert_eq!(letters("aß").collect::<Vec<_>>(), [(0, 'a'), (1, 's'), (1, 's')]);
    }
}
