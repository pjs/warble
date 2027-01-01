// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The standard emoji, by name and by kind.

use crate::format::Piece;
use emojis::{Emoji, Group, UnicodeVersion};

use crate::t;

/// What the picker starts with until you have used others.
pub const OFTEN: [&str; 8] = ["👍", "😂", "🔥", "❤️", "🎉", "👀", "😭", "🫡"];

/// Newer ones would be an empty box for friends whose system is a few years old. Those that someone sends still show if
/// the system has them.
fn is_known(e: &&'static Emoji) -> bool {
    e.unicode_version() <= UnicodeVersion::new(15, 1)
}

pub fn name(e: &str) -> String {
    emojis::get(e).map_or_else(|| e.to_owned(), |e| short(e).to_owned())
}

/// What a screen reader says for one. The short codes are for typing.
pub fn spoken(e: &str) -> String {
    emojis::get(e).map_or_else(|| e.trim_matches(':').to_owned(), |e| e.name().to_owned())
}

fn short(e: &'static Emoji) -> &'static str {
    e.shortcode().unwrap_or_else(|| e.name())
}

/// Emoji whose name has these letters in it: first the one that is called just that, then the ones that start with them.
pub fn find(text: &str, most: usize) -> Vec<&'static Emoji> {
    let text = text.to_lowercase();
    let mut all: Vec<((bool, usize, usize), &Emoji)> = emojis::iter()
        .filter(is_known)
        .filter_map(|e| {
            let of = |name: &str, more| name.find(&text).map(|at| (name.len() > text.len(), at + more, name.len()));
            let in_code = e.shortcodes().filter_map(|c| of(c, 0));
            Some((in_code.chain(of(e.name(), 1)).min()?, e))
        })
        .collect();
    all.sort_by_key(|(at, _)| *at);
    all.into_iter().map(|(_, e)| e).take(most).collect()
}

/// Puts emoji where their names stand between colons, except in code and links. A room's own ones keep their names.
pub fn fill(text: &str, own: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, part) in text.split("```").enumerate() {
        if i > 0 {
            out.push_str("```");
        }
        for (r, piece) in crate::format::pieces(part, &[]) {
            let part = &part[r];
            if i % 2 == 1 || matches!(piece, Piece::Code | Piece::LongCode | Piece::Link) {
                out.push_str(part);
                continue;
            }
            let mut rest = part;
            while let Some(at) = rest.find(':') {
                let (before, name) = (&rest[..=at], &rest[at + 1..]);
                let name = name.split_once(':').map(|(n, _)| n).filter(|n| !own.iter().any(|o| o == n));
                if let Some((n, e)) = name.and_then(|n| Some((n, emojis::get_by_shortcode(n)?))) {
                    out.push_str(&before[..at]);
                    out.push_str(e.as_str());
                    rest = &rest[at + n.len() + 2..];
                } else {
                    out.push_str(before);
                    rest = &rest[at + 1..];
                }
            }
            out.push_str(rest);
        }
    }
    out
}

pub fn groups() -> Vec<(String, Vec<&'static str>)> {
    let of = |g: Group| g.emojis().filter(is_known).map(Emoji::as_str).collect::<Vec<_>>();
    vec![
        (t!("Faces"), of(Group::SmileysAndEmotion)),
        (t!("People"), of(Group::PeopleAndBody)),
        (t!("Games and things"), [of(Group::Activities), of(Group::Objects)].concat()),
        (t!("Animals and nature"), of(Group::AnimalsAndNature)),
        (t!("Food"), of(Group::FoodAndDrink)),
        (t!("Places"), of(Group::TravelAndPlaces)),
        (t!("Symbols"), of(Group::Symbols)),
        (t!("Flags"), of(Group::Flags)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_by_name() {
        assert_eq!(find("tada", 1)[0].as_str(), "🎉");
        assert!(find("fire", 5).iter().any(|e| e.as_str() == "🔥"));
        assert!(find("zzzz", 5).is_empty());
        assert_eq!(find("bird", 5)[0].as_str(), "🐦");
        assert!(!groups()[0].1.contains(&"\u{1faeb}"));
        assert_eq!(find("fire", 5)[0].as_str(), "🔥");
        assert_eq!(find("heart", 5)[0].as_str(), "❤️");
    }

    #[test]
    fn names_become_emoji() {
        let own = ["tada".to_owned(), "owl".to_owned()];
        assert_eq!(fill("so :fire: and **:+1:**, :owl:", &own), "so 🔥 and **👍**, :owl:");
        assert_eq!(fill(":tada:", &own), ":tada:");
        assert_eq!(fill(":tada::tada:", &[]), "🎉🎉");
        for same in ["at 10:30:45", "`:fire:`", "```\n:fire:\n```", "https://a.example/:fire:", ":", "::", "a: b :c"] {
            assert_eq!(fill(same, &[]), same);
        }
    }
}
