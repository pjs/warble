// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What was said in a room.
//!
//! Everything a device adds forms a chain: each link carries the hash of the one before, so the newest signature from a
//! device vouches for everything it sent earlier. A link holds only the hash of its body. A deleted message leaves the
//! link behind and nothing else, and since each body starts with random bytes, its hash can't be used to guess the text.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use warble_crypto::hybrid::{Key, Signature, Use};
use warble_crypto::{Hash, bytes, pack, random, unpack_open};

use crate::cards::Signed;

/// The longest text in one message, in characters. Anything longer goes as a text file.
pub const TEXT: usize = 4000;
/// The largest body every app accepts.
pub const BODY: usize = 64 * 1024;

/// How to get a file and open it. The key travels only inside messages, so whoever passes the file on can't read it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FileRef {
    /// The BLAKE3 hash of the encrypted file.
    #[serde(with = "bytes")]
    pub id: [u8; 32],
    #[serde(with = "bytes")]
    pub key: [u8; 32],
    /// How big it is once it is open.
    pub size: u64,
    pub name: String,
    pub kind: FileKind,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum FileKind {
    #[default]
    Other,
    Picture {
        w: u32,
        h: u32,
    },
    Sound {
        ms: u32,
    },
    /// A video, with a small still picture that the sender's app made.
    Clip {
        w: u32,
        h: u32,
        ms: u32,
        still: Vec<u8>,
    },
    /// Whatever a later version adds. This is the last kind: with any other, nobody with an older version could read the
    /// message that the file is in. They show it as any other file.
    Later {
        kind: u16,
        what: Vec<u8>,
    },
}

/// What a link leads to. The sender's app looked it up, so nobody else has to touch the site.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Preview {
    pub url: String,
    pub site: String,
    pub title: String,
    pub text: String,
    pub still: Vec<u8>,
    pub ms: u32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum FieldKind {
    #[default]
    Text,
    Number {
        min: i64,
        max: i64,
    },
    Pick,
    Switch,
    Person,
    File,
    /// A date and a time, in milliseconds since 1970.
    When,
}

/// One thing a bot asks for, in a command or in a question.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Field {
    pub name: String,
    pub kind: FieldKind,
    pub hint: String,
    pub start: String,
    pub optional: bool,
    pub options: Vec<String>,
    /// The bot suggests answers as someone types.
    pub suggests: bool,
}

/// What someone filled in.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Given {
    Text(String),
    Person(Hash),
    File(FileRef),
    /// In milliseconds since 1970.
    Time(i64),
}

impl Default for Given {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

/// A card a bot posts in the chat.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ask {
    pub title: String,
    pub text: String,
    pub picture: Option<FileRef>,
    pub choices: Vec<String>,
    pub fields: Vec<Field>,
    /// Who it is for, or everyone.
    pub only: Vec<Hash>,
    /// Everyone sees who answered what.
    pub open: bool,
    /// Why it takes no more answers.
    pub closed: Option<String>,
    pub won: Option<u32>,
    /// Has a button to join voice.
    pub voice: bool,
    /// Has a button to watch this person's stream.
    pub stream: Option<Hash>,
}

/// The name and picture someone goes by.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub face: crate::members::Icon,
    /// Only for this room.
    pub nick: bool,
}

/// A profile with a signature of its own, so that whoever comes in later can be handed it without anything else that was
/// said before.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Named {
    pub room: Hash,
    pub by: Hash,
    pub at: Moment,
    pub profile: Profile,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum What {
    Say {
        text: String,
        re: Option<Hash>,
        files: Vec<FileRef>,
        preview: Option<Box<Preview>>,
        ask: Option<Box<Ask>>,
    },
    Edit {
        of: Hash,
        text: String,
    },
    /// The bot changed or closed its question.
    EditAsk {
        of: Hash,
        ask: Box<Ask>,
    },
    /// The preview was removed, or came in after the message was sent.
    Preview {
        of: Hash,
        preview: Option<Box<Preview>>,
    },
    Delete {
        of: Vec<Hash>,
    },
    React {
        of: Hash,
        emoji: String,
        on: bool,
    },
    Profile(Box<Signed<Named>>),
    /// A call that ended after this many milliseconds, or that nobody picked up.
    Call {
        ms: Option<u32>,
    },
    /// Someone answers a question. Private answers are sealed for the bot.
    Answer {
        of: Hash,
        choice: Option<u32>,
        values: Vec<Given>,
    },
    /// Someone uses a command of a bot. What they left as it was isn't in it.
    Command {
        bot: Hash,
        name: String,
        values: Vec<(String, Given)>,
    },
    /// Something only some devices can open.
    Sealed {
        /// The devices, each with the key sealed for it.
        to: Vec<(Hash, Vec<u8>)>,
        body: Vec<u8>,
    },
    /// Something a person's own devices keep in common. The newest value of a name counts.
    Keep {
        name: String,
        value: Option<Vec<u8>>,
    },
    /// The keys behind an invite, for every member who may answer it.
    InviteKeys {
        id: Hash,
        answer: Vec<u8>,
        contacts: Vec<Contact>,
    },
    /// Spare one-off addresses this device answers at, for invites made while it is away.
    Spares(Vec<Contact>),
    /// Someone called, and hung up before the other one answered.
    HungUp,
    /// Whatever a later version says without anyone having to see it. Versions that don't know it keep it and show nothing.
    /// For any other kind that they don't know, they say that something came that they can't show.
    Later {
        kind: u16,
        what: Vec<u8>,
    },
}

/// A one-off address made for an invite, and the device behind it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    pub device: Hash,
    #[serde(with = "bytes")]
    pub address: [u8; 32],
}

/// How many kinds of [`What`] and of what is in it this version knows: [`What`], [`FileKind`], [`FieldKind`], [`Given`]
/// and [`Icon`](crate::members::Icon). One that it doesn't know makes all of it unreadable, so after an update that brings
/// a new one, what couldn't be read is looked at again.
pub const KINDS: u32 = 16 + 5 + 7 + 4 + 4;

impl What {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Say { text: text.into(), re: None, files: vec![], preview: None, ask: None }
    }

    pub fn is_message(&self) -> bool {
        matches!(self, Self::Say { .. })
    }
}

/// A moment, made from a clock and a counter, that never runs behind what its author had already seen.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Moment {
    /// Milliseconds since 1970.
    pub ms: i64,
    pub tick: u32,
}

impl Moment {
    /// Now, or just after the newest thing seen, whichever is later.
    pub fn next(now: i64, newest: Self) -> Self {
        if now > newest.ms { Self { ms: now, tick: 0 } } else { Self { ms: newest.ms, tick: newest.tick + 1 } }
    }
}

/// One place in a device's chain.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub room: Hash,
    /// The device.
    pub by: Hash,
    pub place: u64,
    pub prev: Hash,
    pub epoch: Hash,
    pub at: Moment,
    /// By how much `at` is later than the clock of whoever said it, in milliseconds. It is when someone else's clock was
    /// ahead, because everything comes after what was there before.
    pub ahead: u32,
    pub body: Hash,
}

impl Link {
    pub fn hash(&self) -> Hash {
        Hash::of("warble operation", &[&pack(self)])
    }

    /// When it was said, by the clock of whoever said it. What comes after what goes by `at`.
    pub fn said(&self) -> i64 {
        said(self.at.ms, self.ahead)
    }
}

/// How far something may be dated after the clock of whoever it is from.
const PULLED: u32 = 25 * 60 * 60 * 1000;

/// The time on the clock of whoever dated something this far ahead of it.
pub(crate) fn said(at: i64, ahead: u32) -> i64 {
    at.saturating_sub(ahead.min(PULLED).into())
}

/// How far ahead of this clock a date is.
pub(crate) fn ahead(at: i64, now: i64) -> u32 {
    at.saturating_sub(now).clamp(0, PULLED.into()).try_into().unwrap_or(0)
}

/// A body: random bytes, then what it says.
pub fn write_body(what: &What) -> Vec<u8> {
    let salt: [u8; 16] = random();
    [salt.as_slice(), &pack(what)].concat()
}

pub fn body_hash(body: &[u8]) -> Hash {
    Hash::of("warble body", &[body])
}

pub fn read_body(body: &[u8]) -> Option<What> {
    if body.len() > BODY {
        return None;
    }
    unpack_open(body.get(16..)?).ok()
}

/// A link with what it says, unless that was deleted or hasn't come yet.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub link: Link,
    pub body: Option<Arc<Vec<u8>>>,
}

impl Item {
    pub fn is_sound(&self) -> bool {
        self.body.as_ref().is_none_or(|b| b.len() <= BODY && body_hash(b) == self.link.body)
    }
}

/// Signs a link.
pub fn sign(key: &Key, link: &Link) -> Signature {
    key.sign(Use::Operation, &link.hash().0)
}

/// How fast things may show up. Nobody types faster than this, and whoever sends faster is slowed down, never cut off.
///
/// It goes by the times in the chain itself, so every app shows the same messages at the same pace.
#[derive(Clone, Debug, Default)]
pub struct Pace {
    /// When the last few were allowed to show.
    recent: std::collections::VecDeque<i64>,
    day: i64,
    today: u32,
    last: i64,
}

impl Pace {
    /// How many may come at once, and in how long.
    const BURST: usize = 10;
    const WINDOW: i64 = 10_000;
    /// After this many in a day, one every ten seconds.
    const DAY: u32 = 5000;
    const SLOW: i64 = 10_000;

    /// When something dated `at` may show.
    pub fn show(&mut self, at: i64) -> i64 {
        let day = at.div_euclid(86_400_000);
        if day != self.day {
            (self.day, self.today) = (day, 0);
        }
        self.today += 1;
        let mut t = at.max(self.last);
        if self.recent.len() == Self::BURST {
            t = t.max(self.recent[0] + Self::WINDOW);
            self.recent.pop_front();
        }
        if self.today > Self::DAY {
            t = t.max(self.last + Self::SLOW);
        }
        self.recent.push_back(t);
        self.last = t;
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::members::Icon;

    #[test]
    fn bodies_come_back() {
        let w = What::React { of: Hash([3; 48]), emoji: "👍".into(), on: true };
        let b = write_body(&w);
        assert_eq!(read_body(&b), Some(w.clone()));
        assert_ne!(body_hash(&b), body_hash(&write_body(&w)), "the same words never have the same hash");
        assert_eq!(read_body(&b[..20]), None);
        assert_eq!(read_body(&[]), None);
    }

    /// Messages stay in people's databases, so what was written once has to stay readable. If this test fails, leave the
    /// old form as it is, and add a new kind at the end.
    #[test]
    fn what_is_stored_keeps_its_form() {
        let h = Hash([7; 48]);
        let one = || "a".to_owned();
        let clip = FileKind::Clip { w: 1, h: 2, ms: 3, still: vec![4] };
        let file = |kind| FileRef { id: [1; 32], key: [2; 32], size: 3, name: one(), kind };
        let field = |kind| Field { kind, options: vec![one()], optional: true, suggests: true, ..Field::default() };
        let (number, last) = (FieldKind::Number { min: 1, max: 2 }, FieldKind::When);
        let kinds =
            [FieldKind::Text, number, FieldKind::Pick, FieldKind::Switch, FieldKind::Person, FieldKind::File, last];
        let ask = Ask {
            title: one(),
            text: one(),
            picture: Some(file(clip.clone())),
            choices: vec![one()],
            fields: kinds.map(field).to_vec(),
            only: vec![h],
            open: true,
            closed: Some(one()),
            won: Some(1),
            voice: true,
            stream: Some(h),
        };
        let preview = Preview { url: one(), site: one(), title: one(), text: one(), still: vec![1], ms: 1 };
        let files = [FileKind::Other, FileKind::Picture { w: 1, h: 2 }, FileKind::Sound { ms: 1 }, clip].map(file);
        let given = vec![Given::Text(one()), Given::Person(h), Given::File(file(FileKind::Other)), Given::Time(5)];
        let contact = Contact { device: h, address: [1; 32] };
        let all = [
            What::Say {
                text: one(),
                re: Some(h),
                files: files.to_vec(),
                preview: Some(Box::new(preview.clone())),
                ask: Some(Box::new(ask.clone())),
            },
            What::Edit { of: h, text: one() },
            What::EditAsk { of: h, ask: Box::new(ask) },
            What::Preview { of: h, preview: Some(Box::new(preview)) },
            What::Delete { of: vec![h] },
            What::React { of: h, emoji: one(), on: true },
            What::Call { ms: Some(1) },
            What::Answer { of: h, choice: Some(1), values: given.clone() },
            What::Command { bot: h, name: one(), values: vec![(one(), given[0].clone())] },
            What::Sealed { to: vec![(h, vec![1])], body: vec![1] },
            What::Keep { name: one(), value: Some(vec![1]) },
            What::InviteKeys { id: h, answer: vec![1], contacts: vec![contact.clone()] },
            What::Spares(vec![contact]),
            What::HungUp,
        ];
        let icons = [Icon::Letter, Icon::Preset(one()), Icon::File(file(FileKind::Other))];
        let named = icons.map(|face| {
            let profile = Profile { name: one(), face, nick: true };
            Named { room: h, by: h, at: Moment { ms: 1, tick: 2 }, profile }
        });
        let later = (
            What::Later { kind: 500, what: vec![1] },
            FileKind::Later { kind: 500, what: vec![1] },
            Icon::Later { kind: 500, what: vec![1] },
        );
        assert_eq!(pack(&later), [15, 244, 3, 1, 1, 4, 244, 3, 1, 1, 3, 244, 3, 1, 1]);
        // What is stored is read again after an update only if `KINDS` counts all of them. Without the new ones, this doesn't
        // compile.
        let whats = match &all[0] {
            What::Say { .. }
            | What::Edit { .. }
            | What::EditAsk { .. }
            | What::Preview { .. }
            | What::Delete { .. } => 16,
            What::React { .. } | What::Profile(_) | What::Call { .. } | What::Answer { .. } | What::Command { .. } => {
                15
            }
            What::Sealed { .. }
            | What::Keep { .. }
            | What::InviteKeys { .. }
            | What::Spares(_)
            | What::HungUp
            | What::Later { .. } => 16,
        };
        let files = match files[0].kind {
            FileKind::Other | FileKind::Picture { .. } | FileKind::Sound { .. } | FileKind::Clip { .. } => 5,
            FileKind::Later { .. } => 5,
        };
        let fields = match FieldKind::Text {
            FieldKind::Text | FieldKind::Number { .. } | FieldKind::Pick | FieldKind::Switch => 7,
            FieldKind::Person | FieldKind::File | FieldKind::When => 7,
        };
        let given = match &given[0] {
            Given::Text(_) | Given::Person(_) | Given::File(_) | Given::Time(_) => 4,
        };
        let icons = match &named[0].profile.face {
            Icon::Letter | Icon::Preset(_) | Icon::File(_) | Icon::Later { .. } => 4,
        };
        assert_eq!(whats + files + fields + given + icons, KINDS);
        let link =
            Link { room: h, by: h, place: 1, prev: h, epoch: h, at: Moment { ms: 1, tick: 2 }, ahead: 3, body: h };
        assert_eq!(Hash::of("form", &[&pack(&all), &pack(&named), &pack(&link)]).short(), "d21edecf");
    }

    #[test]
    fn moments_never_go_back() {
        let a = Moment::next(100, Moment::default());
        let b = Moment::next(50, a);
        assert!(b > a);
        assert_eq!(Moment::next(200, b), Moment { ms: 200, tick: 0 });
    }

    #[test]
    fn a_flood_slows_down() {
        let mut p = Pace::default();
        assert!((0..10).all(|_| p.show(1000) == 1000));
        assert!(p.show(1000) > 1000);
        let mut p = Pace::default();
        assert!((0..100).all(|n| p.show(n * 1000) == n * 1000), "ordinary chatting is never slowed");
        let mut p = Pace::default();
        let last = (0..5010).map(|_| p.show(0)).last().unwrap();
        assert!(last > 5000 * 1000);
    }
}
