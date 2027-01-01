// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What two linked devices say to each other, and what a room's members say without saving it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use warble_crypto::Hash;
use warble_net::{Here, RelaySpec};
use warble_sync::call::CallMsg;
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::members::SignedChange;
use warble_sync::room::Msg;

use crate::api::{Command, Showing};
use crate::doors::Welcome;
use crate::hold::{Copy, HeldBag};
use crate::papers::Version;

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
    Start(Vec<SignedChange>),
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

impl InVoice {
    /// The same for the whole room, without the title of what is shown.
    pub fn for_all(mut self) -> Self {
        if let Some(s) = &mut self.shows {
            s.title = std::mem::take(&mut s.plain);
        }
        self
    }
}
