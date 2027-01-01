// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What two linked devices say to each other, and what a room's members say without saving it.
//!
//! # Getting along with other versions
//!
//! Friends never update at the same moment, and nobody can change a version that is out. So this holds for everything that
//! goes to someone else or is stored, here and in `doors.rs`, `call.rs`, `cards.rs`, `log.rs`, `members.rs` and `room.rs`:
//!
//! 1. A kind of message is known by its place in its enum. A new one goes to the end, and its place is taken for good once
//!    it is in `dev`. None is ever moved, removed or changed, and no field is added to one. What a message has to say in
//!    addition goes behind it, see [`warble_crypto::unpack_open`].
//! 2. Whoever gets a kind that they don't know leaves it alone and goes on. So nothing may depend on an answer to a new
//!    kind: whoever sends it does the same as before for those who don't answer, or first hears from the other device that
//!    it knows the new kind. What they haven't said, they don't know. The number of a version isn't enough to tell,
//!    because it says nothing about builds in between.
//! 3. Everyone has to follow all changes to the member list. So [`Act`](warble_sync::members::Act) and everything in it
//!    never get a new kind or a new field. Whatever is new there is an
//!    [`Act::Later`](warble_sync::members::Act::Later), which older versions keep and pass on. One person can say 2 MB with
//!    them in all, and no version may ever take more, or others would lack what comes after. What is new about a known
//!    kind goes into one right before it. If it has a say in who is in the room or in what anyone may do, it only counts
//!    once the room has moved to a new format. Older versions then say that they need an update.
//! 4. Something new that is said for good, a [`What`](warble_sync::log::What), is kept by versions that don't know it. They
//!    say that something came that they can't show, and after their update it is there, if
//!    [`KINDS`](warble_sync::log::KINDS) goes up with it. What nobody has to see is a
//!    [`What::Later`](warble_sync::log::What::Later) instead, and older versions don't mention it.
//! 5. A new kind of file or of picture for a person is a [`FileKind::Later`](warble_sync::log::FileKind::Later) or an
//!    [`Icon::Later`](warble_sync::members::Icon::Later). Any other makes everything around it unreadable: the whole
//!    message, a list with the names of others, or what a person's devices keep in common.
//!
//! `doors/old.rs` keeps a sample of each message, and `.github/versions.py` puts this version into one room with those that
//! came before it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use warble_crypto::Hash;
use warble_net::{Here, RelaySpec};
use warble_sync::call::CallMsg;
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::members::Changes;
use warble_sync::room::Msg;

use crate::api::{Command, Showing};
use crate::doors::Welcome;
use crate::hold::{Copy, HeldBag};
use crate::media::LEVELS;
use crate::papers::Version;
use crate::people::clean;

/// Between two linked devices.
#[derive(Serialize, Deserialize)]
pub enum Wire {
    Room {
        room: Hash,
        msg: Msg,
    },
    /// Where this device can be found, and whether others have come straight to it.
    Here {
        here: Here,
        open: bool,
    },
    /// Where another device can be found. If it has no link to this one yet, both try at the same moment.
    Found {
        device: Hash,
        here: Here,
    },
    /// This device doesn't know that room.
    Unknown(Hash),
    /// The changes of a room that the other device belongs to.
    Start(Changes),
    Call {
        room: Hash,
        call: Hash,
        msg: CallMsg,
    },
    /// The numbers of the copies of someone's record that this device holds for them.
    Copies {
        who: Hash,
        numbers: Vec<u64>,
    },
    WantCopy {
        who: Hash,
        number: u64,
    },
    Copy(Box<Copy>),
    /// What a person's own devices keep, for one that had a group of its own until now.
    Keeps(Vec<(String, warble_sync::log::Moment, Option<Vec<u8>>)>),
    /// Direct messages for someone who is away, for the bot that holds them, or from it.
    Hold(HeldBag),
    /// They have arrived.
    Held {
        room: Hash,
        ops: Vec<Hash>,
    },
    /// Something for the bots page, between a person's own device and their bot elsewhere.
    Bot(crate::bots::Far),
    /// What everyone in a room is called, for a device that has just been let in by another one of its person, and for a
    /// bot of theirs.
    Names(Hash, Vec<Signed<warble_sync::log::Named>>),
    /// A new device of someone asks to be put back into rooms that they are in, as at a front door.
    Back {
        card: Box<Signed<DeviceCard>>,
        rooms: Vec<Hash>,
    },
    /// It is back in one of them.
    Welcome(Box<Welcome>),
    /// What the other device is to leave its records in the DHT for this one under, next to the address keys. It comes
    /// with every link.
    Tag([u8; 32]),
    /// The other device's tag is stored.
    HasTag,
    /// Comes first on every link, also with no rooms in it: a hash of the names that are known here in each room that both
    /// are in and that weren't said there. Versions that don't say this are sent the names without asking. A hash of zeros
    /// asks which names are known at all.
    NamesHash(Vec<(Hash, Hash)>),
    /// Which names are known here, if the other side's hash is another one, or if some of them are new. Each says whose it is,
    /// and from when.
    NamesKnown(Hash, Vec<(u64, warble_sync::log::Moment)>),
    /// Asks for some of them.
    NamesWanted(Hash, Vec<u64>),
    /// Something in a room that is only for this device.
    Aside(Hash, Aside),
    /// What leads to the place in the DHT where the members of a big room find each other, and what stands for everyone who
    /// had been taken off the list when it was made.
    Spot {
        room: Hash,
        mark: Hash,
        secret: [u8; 32],
    },
    /// A part of one of these that is too big for a single message, and how many more parts follow. See [`Pieces`].
    Piece(u32, Vec<u8>),
}

/// The most of something big that goes into one message.
const PIECE: usize = 8 << 20;
/// How big something in parts can be.
const ALL: usize = 256 << 20;

/// Cuts up what is longer than `most`.
pub fn pieces(b: &[u8], most: usize) -> Option<impl Iterator<Item = (u32, &[u8])>> {
    let all = b.chunks(PIECE.min(most));
    let n = all.len() as u32;
    (b.len() > most).then(|| all.enumerate().map(move |(i, p)| (n - 1 - i as u32, p)))
}

/// What has come so far of something in parts.
#[derive(Default)]
pub struct Pieces {
    left: u32,
    so_far: Vec<u8>,
}

impl Pieces {
    /// Gives all of it with the last part. If it goes on with something else, or gets too big, it begins anew.
    pub fn add(&mut self, left: u32, piece: Vec<u8>) -> Option<Vec<u8>> {
        if !self.so_far.is_empty() && self.left.checked_sub(1) != Some(left) {
            *self = Self::default();
        }
        if piece.is_empty() || self.so_far.len() + piece.len() > ALL || left as usize > ALL / PIECE {
            *self = Self::default();
            return None;
        }
        self.left = left;
        self.so_far.extend(piece);
        (left == 0).then(|| std::mem::take(self).so_far)
    }
}

/// Something in a room that only one device is told.
#[derive(Serialize, Deserialize)]
pub enum Aside {
    /// Someone types a value for a command of the bot that this goes to, which may suggest some.
    Typing { command: String, param: String, text: String },
    /// What the bot suggests, for the device where it was typed.
    Suggest { command: String, param: String, text: String, options: Vec<String> },
}

/// To everyone in a room, unsaved.
#[derive(Clone, Serialize, Deserialize)]
#[expect(clippy::large_enum_variant, reason = "nearly all of them are beats")]
pub enum Signal {
    Beat(Beat),
    /// The commands of a bot.
    Commands {
        about: String,
        list: Vec<Command>,
    },
    /// The owner or an admin moves someone to another side room.
    Move {
        who: Hash,
        side: String,
    },
    RenameSide {
        side: String,
        name: String,
    },
    /// Someone won't pick up.
    Decline {
        call: Hash,
    },
    /// Someone types a value for a command, and the bot may suggest some. Only earlier versions say this to everyone.
    Typing {
        bot: Hash,
        command: String,
        param: String,
        text: String,
    },
    /// What a bot of an earlier version suggests.
    Suggest {
        to: Hash,
        command: String,
        param: String,
        text: String,
        options: Vec<String>,
    },
    /// Those in voice that this device only reaches through a public relay, so it can't pass streams on to them. It
    /// comes with every beat while there are any.
    Far(Vec<Hash>),
    /// The way the pictures of a stream are packed. It comes right before every beat of whoever shares one.
    Packing(u8),
    /// The title of what this device shows, sealed for those in its call. The others only pass it on.
    Title {
        call: Hash,
        sealed: Vec<u8>,
    },
    /// An [`Aside`] for a device that this one has no link to, sealed for it.
    Aside {
        to: Hash,
        sealed: Vec<u8>,
    },
}

/// One short update from a device, every half minute and whenever something changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Beat {
    pub time: i64,
    /// The app is closing.
    pub bye: bool,
    pub status: String,
    pub voice: Option<InVoice>,
    /// Others have come straight to this device since it came online.
    pub open: bool,
    /// The relay it runs for the room.
    pub relays: Vec<RelaySpec>,
    /// It forwards voice for a call, whichever it is.
    pub host: Option<Hash>,
    /// How good a host it would be.
    pub score: u32,
    pub version: Version,
    /// The number of the newest notice about updates that it has.
    pub notice: u64,
}

/// How someone wants to have a stream.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Want {
    /// The best size.
    pub level: u8,
    /// The formats they can play apart from H.264, with one bit for each.
    pub plays: u8,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct InVoice {
    pub call: Hash,
    /// How many are in it, for telling which of two calls goes on.
    pub size: u32,
    /// The side room, or nothing for the room's own voice.
    pub side: String,
    pub mute: bool,
    pub deaf: bool,
    pub shows: Option<Showing>,
    pub watches: BTreeMap<Hash, Want>,
    /// Only there to watch.
    pub watching: bool,
    /// In a side room, with the room's voice quietly underneath.
    pub hears: bool,
    /// Sending to everyone is too much for their line, so one member should do it for the whole call.
    pub weak: bool,
    pub since: i64,
}

/// The longest title of a stream, and the most streams that someone watches.
const TITLE: usize = 300;
const WATCHES: usize = 200;
/// The longest side of a picture and the most pictures a second that anyone is believed.
const SIZE: u32 = 16_384;
const FPS: u32 = 1000;

impl InVoice {
    /// The same for the whole room, without the title of what is shown.
    pub fn for_all(mut self) -> Self {
        if let Some(s) = &mut self.shows {
            s.title = std::mem::take(&mut s.plain);
        }
        self
    }

    /// Leaves out what no Warble says. All of it is shown and kept, and a changed app can claim anything.
    pub fn tidy(&mut self) {
        if let Some(s) = &mut self.shows {
            (s.title, s.quality) = (clean(&s.title, TITLE), clean(&s.quality, 16));
            s.plain = clean(&s.plain, TITLE);
            s.layers.retain(|&(w, h, fps, _)| [w, h].iter().all(|n| (1..=SIZE).contains(n)) && fps <= FPS);
            s.layers.truncate(LEVELS);
        }
        while self.watches.len() > WATCHES {
            self.watches.pop_last();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Any of these numbers and words may come from a changed app.
    #[test]
    fn a_made_up_stream_is_cut_down() {
        let good = (1920, 1080, 60, 8000);
        let bad = [(0, 1080, 60, 1), (u32::MAX, 1080, 60, 1), (16_000, 16_385, 60, 1), (1280, 720, 1001, 1)];
        let mut layers = bad.to_vec();
        layers.extend(vec![good; 100_000]);
        let shows = Showing {
            title: "a\n\u{202e}b".repeat(100_000),
            quality: "1080p60".repeat(1000),
            layers,
            ..Showing::default()
        };
        let watches = (0..1000u16).map(|i| (Hash(std::array::from_fn(|n| i.to_be_bytes()[n % 2])), Want::default()));
        let mut v = InVoice { shows: Some(shows), watches: watches.collect(), ..InVoice::default() };
        v.tidy();
        let s = v.shows.as_ref().unwrap();
        assert!(s.title.starts_with("abab") && s.title.chars().count() <= 300 && s.quality.chars().count() <= 16);
        assert_eq!((&s.layers[..], v.watches.len()), (&[good; 3][..], 200));
        // What is true stays as it is, and so does what was cut down already.
        let shows = Showing { title: "Häuser – 家".into(), quality: "1440p120".into(), ..Showing::default() };
        let honest = InVoice { shows: Some(shows), ..InVoice::default() };
        for v in [v, honest] {
            let mut again = v.clone();
            again.tidy();
            assert!(again == v);
        }
    }

    #[test]
    fn something_big_comes_in_parts() {
        let b: Vec<u8> = (0..100_u8).collect();
        assert!(pieces(&b, 100).is_none());
        let all: Vec<(u32, Vec<u8>)> = pieces(&b, 30).unwrap().map(|(n, p)| (n, p.to_vec())).collect();
        assert_eq!(all.iter().map(|(n, p)| (*n, p.len())).collect::<Vec<_>>(), [(3, 30), (2, 30), (1, 30), (0, 10)]);
        let mut p = Pieces::default();
        // The link broke off after the first two, and it begins anew on the next one.
        let came: Vec<_> = all[..2].iter().chain(&all).filter_map(|(n, x)| p.add(*n, x.clone())).collect();
        assert_eq!(came, [b]);
        assert!(p.so_far.is_empty());
        assert!(p.add(u32::MAX, vec![1]).is_none() && p.so_far.is_empty(), "nobody waits for that much");
        for n in (0..=32).rev() {
            assert!(p.add(n, vec![0; PIECE]).is_none());
            assert!(p.so_far.len() <= ALL);
        }
    }
}
