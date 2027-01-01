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
    format!("{PAGE}#{kind}/{}", BASE64URL_NOPAD.encode(&b))
}

fn read<T: DeserializeOwned>(kind: &str, text: &str) -> Option<T> {
    let text = text.trim();
    let page = text.split_once('#').map(|(_, r)| r);
    let rest = page.or_else(|| text.strip_prefix("warble://")).or_else(|| text.strip_prefix("warble-dev://"))?;
    let code = rest.trim_start_matches('/').strip_prefix(kind)?.strip_prefix('/')?;
    let b = BASE64URL_NOPAD.decode(code.trim_end_matches('/').as_bytes()).ok()?;
    if b.len() > 4000 {
        return None;
    }
    let (v, b) = b.split_first()?;
    if *v == 1 { unpack_open(b).ok() } else { None }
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
        assert_eq!(DmLink::read(&t.replace(&format!("{PAGE}#"), "warble://")), Some(l.clone()));
        assert_eq!(RoomLink::read(&t), None);
        // A newer version can have put more behind it.
        let more = [&[1u8][..], &pack(&l), b"something new"].concat();
        assert_eq!(DmLink::read(&format!("warble://dm/{}", BASE64URL_NOPAD.encode(&more))), Some(l));
        assert_eq!(DmLink::read("https://pjs.github.io/warble/#dm/AAAA"), None);
    }
}
