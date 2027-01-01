// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What is in an invite link and in a direct message link. Everything comes after the `#`, so a browser never sends it.

use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use warble_crypto::hybrid::Single;
use warble_crypto::{Hash, derive, pack, unpack_start};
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
    /// Whether the room has the public relays turned off, so that nobody has to knock there. This comes behind everything
    /// else, as older versions don't know it. Whoever makes it up only keeps someone from finding the door.
    #[serde(skip)]
    pub no_public: bool,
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
        write("room", self, if self.no_public { &[1] } else { &[] })
    }

    pub fn read(text: &str) -> Option<Self> {
        let (l, more): (Self, _) = read("room", text)?;
        Some(Self { no_public: more.first() == Some(&1), ..l })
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

    /// People post this link where anyone can read it, so it never says at which addresses they are, whatever is in here.
    pub fn write(&self) -> String {
        let here = Here { direct: vec![], relays: self.here.relays.clone() };
        write("dm", &Self { here, ..self.clone() }, &[])
    }

    pub fn read(text: &str) -> Option<Self> {
        read("dm", text).map(|(l, _)| l)
    }
}

fn write<T: Serialize>(kind: &str, t: &T, more: &[u8]) -> String {
    // The first byte is the version.
    let b = [&[1u8][..], &pack(t), more].concat();
    let dev = matches!(option_env!("WARBLE_CHANNEL"), Some(c) if c.eq_ignore_ascii_case("dev"));
    format!("{PAGE}#{}{kind}/{}", if dev { DEV } else { "" }, BASE64URL_NOPAD.encode(&b))
}

/// Also gives what comes after that.
fn read<T: DeserializeOwned>(kind: &str, text: &str) -> Option<(T, Vec<u8>)> {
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
    if *v == 1 { unpack_start(b).ok().map(|(t, more)| (t, more.to_vec())) } else { None }
}

/// The longest code that is worth a look.
const LONGEST: usize = 6000;

/// The most lines that one is looked for in.
const PIECES: usize = 200;

/// Finds one of Warble's links in what someone pasted, and gives it back without anything around it. Chat and mail apps
/// break links into lines, put invisible characters and marks of their own into them, leave out how they begin, or put
/// the whole link into one of their own.
pub fn find(text: &str) -> Option<String> {
    let unseen = |c: char| matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let mut text: String = text.chars().filter(|c| !unseen(*c)).take(100_000).collect();
    if let Some(l) = find_in(&text) {
        return Some(l);
    }
    if text.contains("urldefense.proofpoint.com/v2/") {
        text = text.replace('_', "/").replace('-', "%");
    }
    // A link in a link in a link is as far as this goes.
    for _ in 0..3 {
        let plain = percent_encoding::percent_decode_str(&text).decode_utf8_lossy().into_owned();
        if plain == text {
            break;
        }
        text = plain;
        if let Some(l) = find_in(&text) {
            return Some(l);
        }
    }
    None
}

/// Where the next line goes on, which starts with a mark in an answer to a mail.
fn next_line(s: &str) -> &str {
    s.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '>' | '=' | '|'))
}

/// What comes after this word, which may be in capitals or go on in the next line.
fn after<'a>(mut s: &'a str, word: &str) -> Option<&'a str> {
    for (n, w) in word.chars().enumerate() {
        let t = if n == 0 { s } else { next_line(s) };
        s = t.strip_prefix(|c: char| c.eq_ignore_ascii_case(&w))?;
    }
    Some(s)
}

fn find_in(text: &str) -> Option<String> {
    let all = text.char_indices().filter_map(|(at, c)| match c {
        'r' | 'R' => Some(("room", after(&text[at..], "room/")?)),
        'd' | 'D' => Some(("dm", after(&text[at..], "dm/")?)),
        _ => None,
    });
    // Some apps write a dash of their own instead of one or two.
    let long = |c: char| matches!(c, '\u{2013}' | '\u{2014}');
    let dash = |c: char| matches!(c, '\u{2010}' | '\u{2011}' | '\u{2212}');
    let is_code = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || long(c) || dash(c);
    for (kind, rest) in all.take(20) {
        let fits = |code: &str| {
            let link = format!("{PAGE}#{kind}/{code}");
            let fits = if kind == "room" { RoomLink::read(&link).is_some() } else { DmLink::read(&link).is_some() };
            fits.then_some(link)
        };
        let (mut code, mut rest) = (String::new(), next_line(rest));
        for _ in 0..PIECES {
            let end = rest.find(|c| !is_code(c)).unwrap_or(rest.len());
            if end == 0 || code.len() + end > LONGEST {
                break;
            }
            let was = code.len();
            code.extend(rest[..end].chars().map(|c| if dash(c) { '-' } else { c }));
            // A dash or a mark can also be what stands behind the link, and the link can end with one of its own.
            let marks = code.len() - code.trim_end_matches(['-', '_']).len();
            let before = code[was..].find(long).map_or("", |at| &code[..was + at]);
            for c in (0..=marks.min(4)).map(|n| &code[..code.len() - n]).chain([before]) {
                let found = if c.contains(long) {
                    fits(&c.replace(long, "--")).or_else(|| fits(&c.replace(long, "-")))
                } else {
                    fits(c)
                };
                if found.is_some() {
                    return found;
                }
            }
            let next = next_line(&rest[end..]);
            if next.len() == rest[end..].len() {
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
    fn a_link_says_that_there_are_no_public_relays() {
        let doors = vec![[3; 32]];
        let (room, name, by) = (Hash([1; 48]), "Lounge".to_owned(), "Alice".to_owned());
        let mut l = RoomLink {
            room,
            name,
            by,
            secret: [1; 32],
            until: 5,
            answer: [2; 32],
            here: Here::default(),
            doors,
            no_public: false,
        };
        let usual = l.write();
        assert_eq!(RoomLink::read(&usual), Some(l.clone()));
        l.no_public = true;
        assert_eq!(RoomLink::read(&l.write()), Some(l.clone()));
        // Without it, nothing is different from before, and an older version reads the same from both.
        let bytes = |t: &str| BASE64URL_NOPAD.decode(t.split_once("#room/").unwrap().1.as_bytes()).unwrap();
        assert_eq!(bytes(&l.write()), [bytes(&usual), vec![1]].concat());
    }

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
    fn a_link_to_a_person_never_holds_an_address() {
        let relays = vec![warble_net::RelaySpec { url: "https://relay.example".into(), cert: None }];
        let direct: Vec<std::net::SocketAddr> =
            vec!["203.0.113.77:51820".parse().unwrap(), "[2001:db8::4242]:51820".parse().unwrap()];
        let bytes = |here: Here| {
            let l = DmLink { who: Hash([7; 48]), name: "Alice".into(), door: [1; 32], here };
            let t = l.write();
            (BASE64URL_NOPAD.decode(t.rsplit('/').next().unwrap().as_bytes()).unwrap(), DmLink::read(&t).unwrap())
        };
        let (with, l) = bytes(Here { direct: direct.clone(), relays: relays.clone() });
        let (without, _) = bytes(Here { direct: vec![], relays: relays.clone() });
        assert_eq!(with, without);
        assert!(l.here.direct.is_empty() && l.here.relays == relays);
        let has = |part: &[u8]| with.windows(part.len()).any(|w| w == part);
        assert!(!has(&[203, 0, 113, 77]) && !has(&[0x20, 1, 0x0d, 0xb8]));
        // One that an older version made still leads there.
        let old = DmLink { who: Hash([7; 48]), name: "Alice".into(), door: [1; 32], here: Here { direct, relays } };
        assert_eq!(DmLink::read(&write("dm", &old, &[])), Some(old));
    }

    #[test]
    fn finds_a_link_in_what_was_pasted() {
        let here = Here::default();
        let dm = DmLink { who: Hash([7; 48]), name: "Alice".into(), door: [1; 32], here: here.clone() }.write();
        let (room, by, doors) = ("Lounge".to_owned(), "Bob".to_owned(), vec![[3; 32]; 3]);
        let id = Hash([9; 48]);
        let room = RoomLink {
            room: id,
            name: room,
            by,
            secret: [2; 32],
            until: 5,
            answer: [4; 32],
            here,
            doors,
            no_public: false,
        };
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
