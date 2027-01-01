// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the screens ask the rest of the app to do.

use std::path::PathBuf;

use crate::model::{Filled, Id, Notify, Role, Secret, Unsent};

/// What the rest of the app does for a click. Where you are in voice, who you call, whether you are muted and what your
/// status says are not here, because those are compared with what was said last.
#[derive(Clone, Debug)]
pub enum Cmd {
    // ---- the app itself ----
    /// Something in the settings changed.
    Prefs,
    /// Installs the update that is ready and starts again.
    Restart,
    CheckUpdates,
    /// Opens the date and time settings of the system.
    FixClock,
    /// Opens the privacy settings of the system for the mic or the screen.
    OpenSystemSettings(&'static str),
    /// A file was taken out of a message again. If it was made here for that, it goes away.
    Unattach(std::path::PathBuf),
    /// Puts a text that is too long for the message box into it as a file.
    AttachText(Id, String),
    /// Puts a word into the dictionary.
    AddWord(String),
    InstallTalkHelper,
    RemoveTalkHelper,
    /// Lets the desktop show the shortcuts that it gave out.
    OpenDeskKeys,
    /// Asks the desktop for the shortcuts again, after it gave none.
    AskKeys,
    /// Hides the window and keeps running.
    Hide,

    // ---- who you are ----
    Finish {
        name: String,
        face: Picked,
    },
    /// A device that was linked to others knows now whether it starts with the computer.
    Settled,
    Name(String),
    Face(Picked),
    /// Asks for the 24 words.
    Seed,
    /// The words were written down. The passphrase locks the identity on this computer, where the system has no lock of
    /// its own.
    SeedSaved(Option<Secret>),
    /// The same, with the system's own lock.
    SeedLocked,
    Unlock(Secret),
    Recover(Secret),
    /// Signs in with the words that another device shows.
    LinkHere(Secret),
    /// Shows a code for another device to use.
    LinkOther,
    /// The digits that the other device shows.
    LinkDigits(String),
    StopLinking,
    KeepDevice(Id),
    RemoveDevice(Id),
    NewAddress,
    NewIdentity(Secret),
    Export {
        path: PathBuf,
        history: bool,
        pass: Option<Secret>,
    },
    Restore {
        path: PathBuf,
        secret: Secret,
    },
    /// How big the history would be in a backup.
    Weigh,

    // ---- rooms ----
    MakeRoom {
        name: String,
        icon: Picked,
    },
    /// Reads what an invite link says, without talking to anyone.
    ReadInvite(String),
    /// Keeps an invite over a restart, or forgets it.
    HoldInvite(Option<String>),
    Join {
        link: String,
        name: String,
        face: Picked,
    },
    /// Uses an invite to a room that is here already to find someone there, if nobody is connected.
    LookIn(String),
    StopJoining(Id),
    LeaveRoom {
        room: Id,
        delete: bool,
    },
    DeleteRoom(Id),
    Room {
        room: Id,
        what: RoomSet,
    },
    Nick {
        room: Id,
        name: String,
        face: Option<Picked>,
    },
    Notify {
        room: Id,
        what: Notify,
    },
    SetRole {
        room: Id,
        who: Id,
        role: Role,
    },
    HandOver {
        room: Id,
        who: Id,
        words: Secret,
    },
    /// Takes or refuses a room that its owner hands over to you.
    TakeOver {
        room: Id,
        yes: bool,
    },
    Invite {
        room: Id,
        history: bool,
    },
    TurnOff {
        room: Id,
        invite: Id,
    },
    LetIn {
        room: Id,
        who: Id,
        yes: bool,
    },
    Remove {
        room: Id,
        who: Vec<Id>,
        /// Takes back what they sent since this time, in milliseconds.
        since: Option<i64>,
    },
    ShareHistory {
        room: Id,
        who: Id,
    },
    /// Goes on without the people whose Warble is too old.
    MoveRoomOn {
        room: Id,
    },
    AddEmoji {
        room: Id,
        name: String,
        picture: PathBuf,
    },
    RestoreEmoji {
        room: Id,
        name: String,
    },
    DeleteEmoji {
        room: Id,
        name: String,
    },
    TestRelay(String),

    // ---- people ----
    MyLink,
    NewDmLink,
    /// Writes to the person behind a link.
    Knock(String),
    Request {
        who: Id,
        yes: bool,
    },
    Block {
        who: Id,
        yes: bool,
    },
    SafetyNumber(Id),
    Verified {
        who: Id,
        yes: bool,
    },
    /// Someone may have a name like another's.
    SameName(Id),
    StreamVolume {
        who: Id,
        percent: u32,
    },
    Volume {
        who: Id,
        percent: u32,
    },
    Hush {
        who: Id,
        yes: bool,
    },
    QuietBot {
        who: Id,
        yes: bool,
    },
    /// Who holds your messages while you are away.
    HoldMessages(Option<Id>),

    // ---- messages ----
    Post {
        chat: Id,
        text: String,
        re: Option<Id>,
        files: Vec<PathBuf>,
        /// What goes back into the message box if it can't be said.
        was: Unsent,
    },
    Edit {
        chat: Id,
        msg: Id,
        text: String,
        /// It links to something else than before.
        new_link: bool,
    },
    Delete {
        chat: Id,
        msg: Id,
    },
    React {
        chat: Id,
        msg: Id,
        emoji: String,
        yes: bool,
    },
    Older(Id),
    /// The next ones, while the newest are not loaded.
    Newer(Id),
    /// Back to the newest ones.
    Newest(Id),
    /// Loads the messages around one that is not here yet.
    Around {
        chat: Id,
        msg: Id,
    },
    Search {
        text: String,
        chat: Option<Id>,
    },
    GetFile {
        chat: Id,
        msg: Id,
        at: usize,
    },
    StopFile {
        chat: Id,
        msg: Id,
        at: usize,
    },
    OpenFile {
        chat: Id,
        msg: Id,
        at: usize,
    },
    ShowFile {
        chat: Id,
        msg: Id,
        at: usize,
    },
    SaveFile {
        chat: Id,
        msg: Id,
        at: usize,
        to: PathBuf,
    },
    CopyPicture {
        chat: Id,
        msg: Id,
        at: usize,
    },
    Play {
        chat: Id,
        msg: Id,
        at: usize,
        on: bool,
    },
    ClearSpace {
        by: usize,
        what: Id,
    },

    // ---- voice and streams ----
    Move {
        room: Id,
        who: Id,
        side: Id,
    },
    RenameSide {
        room: Id,
        side: Id,
        name: String,
    },
    PickUp {
        who: Id,
        yes: bool,
    },
    MicTest(bool),
    Sources,
    Share {
        source: String,
        sound: bool,
        quality: String,
    },
    ShareSet {
        sound: bool,
        quality: String,
    },
    StopShare,
    /// How loud someone's stream is for you.
    Loud {
        who: Id,
        volume: u32,
    },
    Camera(bool),

    // ---- bots ----
    Vote {
        chat: Id,
        msg: Id,
        choice: Option<usize>,
    },
    Answer {
        chat: Id,
        msg: Id,
        values: Vec<Filled>,
    },
    /// Someone types a value that the bot has suggestions for.
    Typing {
        chat: Id,
        bot: Id,
        command: String,
        param: String,
        text: String,
    },
    Command {
        chat: Id,
        bot: Id,
        name: String,
        values: Vec<(String, Filled)>,
    },
    NewBot {
        name: String,
        language: String,
    },
    BotCode {
        name: String,
        rooms: Vec<Id>,
    },
    AllowBot(bool),
    Bot {
        id: Id,
        what: BotSet,
    },
    OpenBotsFolder(Option<Id>),
    /// Runs the bot with this code here. Whoever is signed in is signed out once the code has worked.
    RunBot(Secret),
    StopBeingBot,
}

impl Cmd {
    /// Whether it may have to wait until the lock is open, and is then done again. What was typed to get in, or to open
    /// that lock, never does, so nothing remembers it.
    pub fn can_wait(&self) -> bool {
        !matches!(
            self,
            Self::Unlock(_)
                | Self::Recover(_)
                | Self::LinkHere(_)
                | Self::RunBot(_)
                | Self::Restore { .. }
                | Self::NewIdentity(_)
                | Self::HandOver { .. }
        )
    }
}

/// What a room is called and how it works.
#[derive(Clone, Debug, PartialEq)]
pub enum RoomSet {
    Name(String),
    Icon(Picked),
    Rate(u32),
    Relays(bool),
    Relay(String),
    History(bool),
    Limit(u32),
    Approve(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum BotSet {
    On(bool),
    /// Turns it on for the first time, in these rooms.
    Start(Vec<Id>),
    Rooms(Vec<Id>),
    Name(String),
    Remove,
}

/// A picture you picked.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Picked {
    #[default]
    Letter,
    Preset(&'static str),
    File(PathBuf),
    /// Nothing changes.
    Same,
}
