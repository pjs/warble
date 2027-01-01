// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What is in an invite link and in a direct message link. Everything comes after the `#`, so a browser never sends it.

use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use warble_crypto::hybrid::Single;
use warble_crypto::{Hash, derive, pack, unpack_open};
use warble_net::{Here, Lead};
use warble_sync::members::invite_id;

pub const PAGE: &str = "https://pjs.github.io/warble/";
/// Stands before the links of Warble Dev, so that the page hands them to that one.
const DEV: &str = "dev/";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoomLink {
    /// The hash of the room's first entry, which is also its name for apps.
    pub room: Hash,
    pub name: String,
    pub by: String,
    pub secret: [u8; 32],
    pub until: i64,
    /// The fingerprint of the key that the room proves itself with.
    pub answer: [u8; 32],
    /// Where the inviter's door is.
    pub here: Here,
    /// The doors to try, the inviter's first.
    pub doors: Vec<[u8; 32]>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DmLink {
    pub who: Hash,
    pub name: String,
    pub door: [u8; 32],
    pub here: Here,
}

pub fn answer_print(public: &[u8]) -> [u8; 32] {
    blake3::derive_key("warble 2026 answer key", public)
}

impl RoomLink {
    /// What the room knows this invite by. It doesn't give the secret away.
    pub fn id(secret: &[u8; 32]) -> Hash {
        invite_id(Self::key(secret).public())
    }

    pub fn key(secret: &[u8; 32]) -> Single {
        Single::from_seed(&derive(secret, b"", "warble invite key"))
    }

    /// The word at the doors of an invite. Everyone who may answer there knows it, also without the link.
    pub fn word(id: &Hash, answer: &[u8; 32]) -> [u8; 32] {
        derive(&[&id.0[..], answer].concat(), b"", "warble word at an invite")
    }

    /// What leads to its doors, the inviter's first.
    pub fn leads(&self) -> Vec<Lead> {
        let word = Self::word(&Self::id(&self.secret), &self.answer);
        self.doors.iter().map(|d| Lead { door: *d, word }).collect()
    }

    pub fn write(&self) -> String {
        write("room", self)
    }

    pub fn read(text: &str) -> Option<Self> {
        read("room", text)
    }
}

impl DmLink {
    /// The word at the door of a person's link.
    pub fn word(who: &Hash) -> [u8; 32] {
        derive(&who.0, b"", "warble word at a person")
    }

    pub fn lead(&self) -> Lead {
        Lead { door: self.door, word: Self::word(&self.who) }
    }

    pub fn write(&self) -> String {
        write("dm", self)
    }

    pub fn read(text: &str) -> Option<Self> {
        read("dm", text)
    }
}

fn write<T: Serialize>(kind: &str, t: &T) -> String {
    // The first byte is the version.
    let b = [&[1u8][..], &pack(t)].concat();
    let dev = matches!(option_env!("WARBLE_CHANNEL"), Some(c) if c.eq_ignore_ascii_case("dev"));
    format!("{PAGE}#{}{kind}/{}", if dev { DEV } else { "" }, BASE64URL_NOPAD.encode(&b))
}

fn read<T: DeserializeOwned>(kind: &str, text: &str) -> Option<T> {
    let text = text.trim();
    let page = text.split_once('#').map(|(_, r)| r);
    let rest = page.or_else(|| text.strip_prefix("warble://")).or_else(|| text.strip_prefix("warble-dev://"))?;
    let rest = rest.trim_start_matches('/');
    let code = rest.strip_prefix(DEV).unwrap_or(rest).strip_prefix(kind)?.strip_prefix('/')?;
    let b = BASE64URL_NOPAD.decode(code.trim_end_matches('/').as_bytes()).ok()?;
    if b.len() > 4000 {
        return None;
    }
    let (v, b) = b.split_first()?;
    if *v == 1 { unpack_open(b).ok() } else { None }
}

/// The longest code that is worth a look.
const LONGEST: usize = 6000;

/// Finds one of Warble's links in what someone pasted, and gives it back without anything around it. Chat and mail apps
/// break links into lines, put invisible characters and marks of their own into them, or leave out how they begin.
pub fn find(text: &str) -> Option<String> {
    let unseen = |c: char| matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let text: String = text.chars().filter(|c| !unseen(*c)).take(100_000).collect();
    let mut all: Vec<_> = ["room", "dm"]
        .into_iter()
        .flat_map(|kind| text.match_indices(kind).map(move |(at, _)| (at, kind)))
        .filter_map(|(at, kind)| Some((at, kind, text[at + kind.len()..].strip_prefix('/')?)))
        .collect();
    all.sort_unstable_by_key(|(at, ..)| *at);
    let is_code = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    for (_, kind, mut rest) in all.into_iter().take(20) {
        let mut code = String::new();
        while code.len() <= LONGEST {
            let end = rest.find(|c| !is_code(c)).unwrap_or(rest.len());
            code += &rest[..end];
            let link = format!("{PAGE}#{kind}/{code}");
            let fits = if kind == "room" { RoomLink::read(&link).is_some() } else { DmLink::read(&link).is_some() };
            if fits {
                return Some(link);
            }
            // The rest of it may be in the next line, which starts with a mark in an answer to a mail.
            let next = rest[end..].trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '>' | '=' | '|'));
            if end == 0 || next.len() == rest[end..].len() {
                break;
            }
            rest = next;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_come_back() {
        let l = DmLink { who: Hash([7; 48]), name: "Alice".into(), door: [1; 32], here: Here::default() };
        let t = l.write();
        assert!(t.starts_with("https://pjs.github.io/warble/#dm/"));
        assert_eq!(DmLink::read(&t), Some(l.clone()));
        assert_eq!(DmLink::read(&t.replace('#', "#dev/")), Some(l.clone()));
        assert_eq!(DmLink::read(&t.replace(&format!("{PAGE}#"), "warble://")), Some(l.clone()));
        assert_eq!(RoomLink::read(&t), None);
        // A newer version can have put more behind it.
        let more = [&[1u8][..], &pack(&l), b"something new"].concat();
        assert_eq!(DmLink::read(&format!("warble://dm/{}", BASE64URL_NOPAD.encode(&more))), Some(l));
        assert_eq!(DmLink::read("https://pjs.github.io/warble/#dm/AAAA"), None);
    }

    #[test]
    fn finds_a_link_in_what_was_pasted() {
        let here = Here::default();
        let dm = DmLink { who: Hash([7; 48]), name: "Alice".into(), door: [1; 32], here: here.clone() }.write();
        let (room, by, doors) = ("Lounge".to_owned(), "Bob".to_owned(), vec![[3; 32]; 3]);
        let id = Hash([9; 48]);
        let room = RoomLink { room: id, name: room, by, secret: [2; 32], until: 5, answer: [4; 32], here, doors };
        for link in [dm, room.write()] {
            let link = link.replace("dev/", "");
            let bare = link.strip_prefix("https://").unwrap();
            let (first, second) = link.split_at(link.len() - 70);
            let (first, second) = (&first[..first.len() - 40], [&first[first.len() - 40..], second].concat());
            let zero = second.replacen('A', "\u{200b}A\u{ad}", 1);
            for text in [
                link.clone(),
                format!("  {link}\n"),
                format!("Come in: {link}. See you there!"),
                format!("<{link}>"),
                format!("“{link}”, she said"),
                format!("({link})"),
                format!("[our room]({link})"),
                bare.to_owned(),
                format!("www.{bare}"),
                format!("http://{bare}/"),
                format!("{link}?fbclid=IwAR0room/x"),
                link.replace("/#", "/?utm_source=dm/chat#"),
                link.replace("/#", "/#dev/"),
                link.replace("https://pjs.github.io/warble/#", "warble://"),
                format!("{first}\n{second}"),
                format!("> {first}\r\n> {second}\n> Bye"),
                format!("{first}=\n{second}"),
                format!("{first}{zero}"),
                format!("dm/ me in the room/ {link}"),
            ] {
                assert_eq!(find(&text).as_ref(), Some(&link), "{text}");
            }
            assert_eq!(find(&link[..link.len() - 5]), None);
        }
        for text in ["", "room/", "Is the room/hall free?", "https://pjs.github.io/warble/#room/q7Zk2vXn9TfR"] {
            assert_eq!(find(text), None, "{text}");
        }
    }
}
