// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What an app asks of the core, and what it hears back.

use std::path::PathBuf;

use warble_crypto::Hash;
use warble_net::{Talk, Way};
use warble_sync::log::{Ask, Field, FileKind, FileRef, Given, Preview};
use warble_sync::members::{Icon, Role};
use zeroize::Zeroizing;

/// A picture someone picked for themselves, a room or an emoji.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Pick {
    #[default]
    Letter,
    Preset(String),
    /// A small PNG, ready to be shared.
    Data(Vec<u8>),
    /// Nothing changes.
    Same,
}

/// A file to send. The app has already looked at what it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Attach {
    pub path: PathBuf,
    pub name: String,
    pub kind: FileKind,
}

/// What someone fills in for a bot.
#[derive(Clone, Debug)]
pub enum Put {
    Is(Given),
    /// A file that goes along.
    File(Attach),
}

/// What opens the identity lock.
#[derive(Clone)]
pub enum Opens {
    Passphrase(Zeroizing<String>),
    /// A key that the system releases after a face, a finger or a PIN.
    System(Zeroizing<[u8; 32]>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum RoomSet {
    Name(String),
    Icon(Pick),
    Rate(u32),
    Relays(bool),
    Relay(String),
    History(bool),
    Limit(u32),
    Approve(bool),
}

/// What someone is told about, in a room.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Tell {
    All,
    #[default]
    Mentions,
    Nothing,
}

pub enum Cmd {
    /// Keeps a picture of what the next start shows first. It is written once everything else is over, and the next start
    /// takes it out again before anything can change, so it is never older than what it shows.
    Still(Vec<u8>),
    // ---- the start ----
    /// Makes a new person.
    Finish {
        name: String,
        face: Pick,
    },
    /// Comes back with the 24 words.
    Recover(Zeroizing<String>),
    /// Signs in with the words another device shows.
    LinkHere(String),
    /// Comes back from a backup file.
    Restore {
        path: PathBuf,
        secret: Zeroizing<String>,
    },
    /// Makes this PC a bot of whoever made the code.
    RunBot(String),

    // ---- you ----
    Name(String),
    Face(Pick),
    Status {
        text: String,
        until: Option<i64>,
    },
    Words,
    /// The words are written down. From now on they exist only there.
    WordsSaved(Option<Opens>),
    Unlock(Opens),
    /// Locks the keys again right away.
    Lock,
    LinkOther,
    LinkDigits(String),
    StopLinking,
    KeepDevice(Hash),
    RemoveDevice(Hash),
    NewAddress,
    NewIdentity(Zeroizing<String>),
    Export {
        path: PathBuf,
        history: bool,
        pass: Option<Zeroizing<String>>,
    },
    /// How big the history would be in a backup.
    Weigh,

    // ---- rooms ----
    MakeRoom {
        name: String,
        icon: Pick,
    },
    ReadInvite(String),
    /// Keeps an invite until someone comes in with it, or forgets it. That also works before anyone is signed in, and the
    /// next start gives it back with [`Event::Invited`].
    HoldInvite(Option<String>),
    Join {
        link: String,
        /// What to be called there, if it is something else than everywhere.
        name: Option<String>,
    },
    /// Looks for someone at the doors of an invite to a room that this person is in already, if nobody there can be
    /// reached. It says nothing about it.
    LookIn(String),
    /// Gives up on the invite to a room.
    StopJoining(Hash),
    LeaveRoom {
        room: Hash,
        delete: bool,
    },
    DeleteRoom(Hash),
    Room {
        room: Hash,
        what: RoomSet,
    },
    Nick {
        room: Hash,
        name: String,
        face: Pick,
    },
    Notify {
        room: Hash,
        what: Tell,
    },
    /// What someone is told about in every room for which they haven't chosen anything themselves.
    Usually(Tell),
    SetRole {
        room: Hash,
        who: Hash,
        role: Role,
    },
    HandOver {
        room: Hash,
        who: Hash,
        words: Zeroizing<String>,
    },
    TakeOver {
        room: Hash,
        yes: bool,
    },
    Invite {
        room: Hash,
        history: bool,
    },
    TurnOff {
        room: Hash,
        invite: Hash,
    },
    LetIn {
        room: Hash,
        who: Hash,
        yes: bool,
    },
    Remove {
        room: Hash,
        who: Vec<Hash>,
        since: Option<i64>,
    },
    /// Shows someone what was said since the message of this change or operation, or everything.
    ShareHistory {
        room: Hash,
        who: Hash,
        from: i64,
    },
    AddEmoji {
        room: Hash,
        name: String,
        png: Vec<u8>,
    },
    /// Brings back one that was deleted just now.
    RestoreEmoji {
        room: Hash,
        name: String,
    },
    DeleteEmoji {
        room: Hash,
        name: String,
    },
    TestRelay(String),

    // ---- people ----
    MyLink,
    NewDmLink,
    ReadDmLink(String),
    /// Writes to the person behind a link.
    Knock {
        link: String,
        text: String,
    },
    /// Opens a chat with someone from a room.
    Direct(Hash),
    Request {
        who: Hash,
        yes: bool,
    },
    Block {
        who: Hash,
        yes: bool,
    },
    /// The number two people compare to be sure of each other.
    SafetyNumber(Hash),
    Verified {
        who: Hash,
        yes: bool,
    },
    /// This one may have a name like someone else's. It doesn't count for a name that they take later.
    SameName(Hash),
    Volume {
        who: Hash,
        percent: u32,
    },
    /// How loud the stream of someone is.
    StreamVolume {
        who: Hash,
        percent: u32,
    },
    Hush {
        who: Hash,
        yes: bool,
    },
    QuietBot {
        who: Hash,
        yes: bool,
    },
    HoldMessages(Option<Hash>),

    // ---- messages ----
    Say {
        chat: Hash,
        text: String,
        re: Option<Hash>,
        files: Vec<Attach>,
        /// The app's own number for it, which comes back with what became of it.
        post: u64,
    },
    Edit {
        chat: Hash,
        msg: Hash,
        text: String,
    },
    Delete {
        chat: Hash,
        msg: Hash,
    },
    React {
        chat: Hash,
        msg: Hash,
        emoji: String,
        yes: bool,
    },
    Preview {
        chat: Hash,
        msg: Hash,
        preview: Option<Box<Preview>>,
    },
    /// This chat is in front of someone's eyes now, or none is.
    Look(Option<Hash>),
    Draft {
        chat: Hash,
        text: String,
        re: Option<Hash>,
    },
    /// Someone has scrolled up in this chat, so what is there stays while more comes. Or nobody has.
    Stay(Option<Hash>),
    Older(Hash),
    /// The next ones, while the newest are not on the screen.
    Newer(Hash),
    Around {
        chat: Hash,
        msg: Hash,
    },
    /// Back to the newest messages.
    Newest(Hash),
    Search {
        text: String,
        chat: Option<Hash>,
    },
    GetFile {
        chat: Hash,
        file: [u8; 32],
    },
    /// Doesn't load a file any further, and forgets what came of it.
    StopFile([u8; 32]),
    /// Saves a file somewhere, once it is here.
    SaveFile {
        chat: Hash,
        file: [u8; 32],
        to: PathBuf,
    },
    ClearFile([u8; 32]),
    /// How much the files here may take, in bytes, how much from one person a day loads by itself, and how large each
    /// of those may be.
    Space {
        most: Option<u64>,
        daily: u64,
        each: u64,
    },
    Answer {
        chat: Hash,
        msg: Hash,
        choice: Option<u32>,
        values: Vec<Put>,
    },
    Command {
        chat: Hash,
        bot: Hash,
        name: String,
        values: Vec<(String, Put)>,
    },

    // ---- voice ----
    Voice {
        room: Hash,
        side: String,
    },
    LeaveVoice,
    Mute {
        mic: bool,
        sound: bool,
    },
    /// Plays the room's voice quietly while in a side room.
    HearRoom(bool),
    /// Asks the router to let friends in, or stops asking.
    OpenPort(bool),
    /// The room goes on, even if someone's Warble is too old for it.
    MoveOn {
        room: Hash,
        without: Option<Hash>,
    },
    /// Someone else goes to another side room, moved by the owner or an admin.
    Move {
        room: Hash,
        who: Hash,
        side: String,
    },
    RenameSide {
        room: Hash,
        side: String,
        name: String,
    },
    Call(Hash),
    PickUp {
        who: Hash,
        yes: bool,
    },
    /// This device shows something, or stops.
    Show(Option<Showing>),
    /// This device watches someone and can play these formats apart from H.264, or stops.
    Watch {
        who: Hash,
        level: u8,
        plays: u8,
        on: bool,
    },

    // ---- bots ----
    Bots(crate::bots::Do),

    // ---- the app ----
    /// The PC woke up, or the network changed.
    Woke,
    /// The owner and admins said to go by the friends' clocks, or not to.
    TrustFriends(bool),
    Helps(crate::Helping),
    /// Someone at a door, handed in by a job of the core itself.
    #[doc(hidden)]
    Door(Box<Talk>),
    Stop,
}

/// What this device shows the others.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Showing {
    pub title: String,
    /// What those in the room see instead of the title who aren't in the call, such as "Window". It goes out in the
    /// place of the title, which only those in the call are told.
    #[serde(skip)]
    pub plain: String,
    pub game: bool,
    /// Such as `1080p60`.
    pub quality: String,
    pub sound: bool,
    /// The sizes it comes in, the largest first: width, height, frames a second and kbps.
    pub layers: Vec<(u32, u32, u32, u32)>,
    /// The window is minimized, so its picture stands still.
    pub small: bool,
}

// ---- what comes back ----

/// How someone is reached.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Reach {
    #[default]
    Not,
    /// The link to them ended a moment ago without a goodbye.
    Lost,
    Linked(Way, u32),
    /// Through another member, who is this far away.
    Via(Hash, u32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PersonView {
    pub id: Hash,
    pub name: String,
    pub face: Icon,
    pub online: bool,
    pub seen: i64,
    pub status: String,
    pub reach: Reach,
    pub verified: bool,
    pub fresh: bool,
    pub blocked: bool,
    /// They go on with a new identity, which is blocked as well.
    pub renewed: bool,
    pub hush: bool,
    pub volume: u32,
    /// How loud their stream is, if that was ever changed.
    pub stream: Option<u32>,
    /// They haven't accepted your message request yet.
    pub asked: bool,
    pub bot: Option<BotView>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BotView {
    pub owner: Hash,
    pub keeps: bool,
    pub about: String,
    pub commands: Vec<Command>,
    pub quiet: bool,
}

/// A command a bot knows.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Command {
    pub name: String,
    pub about: String,
    pub params: Vec<Field>,
}

/// Where one person is in voice.
#[derive(Clone, Debug, PartialEq)]
pub struct Talker {
    pub who: Hash,
    pub mute: bool,
    pub deaf: bool,
    /// Nothing has come from them for a few seconds.
    pub quiet: bool,
    pub shows: Option<Showing>,
    /// Only a public relay leads to them, and streams don't go that way.
    pub far: bool,
    /// Their version of Warble packs streams in another way, so none of the pictures can be shown.
    pub unfit: bool,
    pub watches: Vec<Hash>,
    /// Only watching a stream.
    pub watching: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InviteView {
    pub id: Hash,
    pub by: Hash,
    pub until: i64,
    pub history: bool,
    /// How many got in with it.
    pub used: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoomView {
    pub id: Hash,
    pub settings: warble_sync::members::Settings,
    /// When this person made it or joined it.
    pub since: i64,
    pub members: Vec<(Hash, Role)>,
    /// The names and pictures people go by only here.
    pub nicks: Vec<(Hash, String, Icon)>,
    pub tell: Tell,
    /// They want nothing from this very room.
    pub muted: bool,
    /// The room's voice first, with no name, then the side rooms.
    pub voice: Vec<(String, Vec<Talker>)>,
    pub waiting: Vec<(Hash, Hash, i64, Option<(Hash, i64)>)>,
    pub out: Option<Hash>,
    /// Who wants to hand this person the room.
    pub offer: Option<Hash>,
    /// Whom this person wants to hand it to.
    pub offered: Option<Hash>,
    pub emoji: Vec<(String, FileRef, Hash)>,
    pub invites: Vec<InviteView>,
    pub code: Option<String>,
    /// Whether this device has the room's keys.
    pub ready: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wait {
    Net,
    Anyone,
    Person(Hash),
    /// Others there have a version of Warble that this one can't share keys with.
    Versions,
    /// It was said while this person's clock was far ahead. The others see it from this moment on.
    Until(i64),
    /// Nobody gets it any more: this person is out of the room or was when they wrote it, or has blocked the one it is for.
    Never,
    /// The others have it, and show it in a moment, because there was too much at once.
    Slowed,
}

/// Where a file is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Have {
    #[default]
    There,
    Nowhere,
    Coming(Hash, f32),
    Here,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    Made {
        by: Hash,
    },
    Joined {
        who: Hash,
        by: Hash,
        like: Option<String>,
        open: bool,
    },
    Bot {
        who: Hash,
        by: Hash,
    },
    DeviceAdded {
        who: Hash,
    },
    DeviceGone {
        who: Hash,
    },
    Removed {
        who: Vec<Hash>,
        by: Hash,
        cleared: bool,
        links: bool,
    },
    Left {
        who: Hash,
    },
    Reset {
        who: Hash,
    },
    Owner {
        who: Hash,
    },
    /// They took another name.
    Named {
        who: Hash,
        old: String,
        new: String,
    },
    /// While the room was split, `by` removed these people or gave them another role, and that no longer counts.
    Overruled {
        who: Vec<Hash>,
        by: Hash,
        role: bool,
    },
    /// A device of theirs sent two different things in the same place of its chain.
    TwoWays {
        who: Hash,
    },
    /// They sent something that this version can't read. After an update it is there.
    Newer {
        who: Hash,
    },
    Call {
        who: Hash,
        ms: Option<u32>,
    },
    /// They called, and hung up before anyone answered.
    HungUp {
        who: Hash,
    },
    /// They called, and this person didn't want to talk.
    TurnedDown {
        who: Hash,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct MsgView {
    pub id: Hash,
    pub who: Hash,
    /// Where it belongs in the chat.
    pub at: i64,
    /// The time to show. A clock that is ahead puts a message where it belongs after others, but nothing was written later
    /// than it came.
    pub time: i64,
    pub text: String,
    pub edited: bool,
    pub re: Option<Hash>,
    pub files: Vec<(FileRef, Have)>,
    pub preview: Option<Box<Preview>>,
    pub ask: Option<Box<AskView>>,
    /// The command of a bot that they used, and what they filled in.
    pub command: Option<(String, Vec<(String, Given)>)>,
    pub reactions: Vec<(String, Vec<Hash>)>,
    pub wait: Option<Wait>,
    pub held: Option<bool>,
    pub notice: Option<Notice>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AskView {
    pub ask: Ask,
    pub answers: Vec<(Hash, Option<u32>, Vec<Given>)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatView {
    pub id: Hash,
    pub msgs: Vec<MsgView>,
    pub unread: u32,
    /// How many of them name you.
    pub at: u32,
    /// The first message that was new when someone last looked, and how many were.
    pub new: Option<(Hash, u32)>,
    pub late: Option<(u32, Vec<Hash>, Hash)>,
    pub draft: String,
    pub reply: Option<Hash>,
    pub flood: Option<Hash>,
    pub old: Option<Hash>,
    /// It needs a newer version of Warble than this one.
    pub moved: bool,
    /// Someone whose newer version sends what this one can't read. Everything else goes on.
    pub newer: Option<Hash>,
    /// There are older messages in the database.
    pub more: bool,
    /// The newest message is in the list.
    pub newest: bool,
    /// It isn't, and something new has come since then.
    pub came: bool,
    /// How many messages of this person nobody else has yet.
    pub waiting: u32,
    /// What messages in the list answer, and the one in the message box, as far as it is from before the list.
    pub quoted: Vec<MsgView>,
}

/// As much of a chat as shows while another one is open. It comes before the first picture, and the rest of the chat after.
#[derive(Clone, Debug, PartialEq)]
pub struct Head {
    pub id: Hash,
    pub unread: u32,
    /// How many of them name you.
    pub at: u32,
    /// When the last message was sent, in a chat with one person. The list of them is sorted by that.
    pub last: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceView {
    pub id: Hash,
    pub name: String,
    pub system: String,
    pub online: bool,
    pub seen: i64,
    /// When it was linked.
    pub made: i64,
    pub here: bool,
}

/// How the identity key is kept.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Safe {
    /// The words haven't been written down yet.
    #[default]
    Unsaved,
    Passphrase,
    System,
    /// Someone turned the passphrase down.
    Open,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeView {
    pub id: Hash,
    pub device: Hash,
    pub name: String,
    pub face: Icon,
    pub status: String,
    pub until: Option<i64>,
    pub safe: Safe,
    /// Somebody has written the recovery code down, on this device or another one. If not, and this isn't the device that
    /// still holds it, nobody here can say what it is.
    pub code_saved: bool,
    pub devices: Vec<DeviceView>,
    pub holds: Option<Hash>,
    /// Whether this PC is signed in as a bot, and whose.
    pub bot: Option<Hash>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RequestView {
    pub who: Hash,
    pub name: String,
    pub text: String,
    pub at: i64,
}

/// What an invite link says.
#[derive(Clone, Debug, PartialEq)]
pub struct InviteInfo {
    pub room: Hash,
    pub name: String,
    pub by: String,
    pub until: i64,
}

/// What a direct message link says.
#[derive(Clone, Debug, PartialEq)]
pub struct DmInfo {
    pub who: Hash,
    pub name: String,
    /// There is a way to them without the link.
    pub known: bool,
}

/// How far joining a room has come.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Joining {
    /// The doors to a room are being tried.
    Looking {
        name: String,
        /// They have asked to come in before, and nobody has decided yet as far as they know.
        asked: bool,
    },
    /// They are let in, and so much of what they need to know about the room has come, in percent. Only a large room takes
    /// so long that this is said.
    Getting(u8),
    /// Someone is there, but their Warble and this one don't understand each other. It goes on looking.
    Strange,
    /// One of these has to let them in.
    Waiting {
        names: Vec<String>,
        /// When this person asked to come in.
        since: i64,
    },
    In(Hash),
    /// Nobody let them in.
    Refused,
    /// They have left the room again before the door has answered, so nobody waits for that any more.
    Left,
    Off,
    Expired,
    Full,
    /// The room behind the link is not the one it names, or nobody could prove that they are in it.
    Fake,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Told {
    pub chat: Hash,
    pub who: Hash,
    pub msg: Hash,
    pub text: String,
    /// It names you, answers you, or is a direct message.
    pub at_you: bool,
}

pub enum Event {
    /// There is nobody here yet.
    Fresh,
    /// Someone tried to join this room with an invite of this person, and their version of Warble doesn't fit this one.
    OtherVersion(Hash),
    /// Another device of this person signed this one out. [`Event::Fresh`] comes next.
    TakenOff,
    /// This person has reset their identity since, so this device is signed out. [`Event::Fresh`] comes next.
    WasReset,
    /// So many rooms and chats are stored here that this version can't open. They stay where they are.
    CantOpen(usize),
    /// Whether nothing can be saved, because the disk is full or Warble may not write to its folder. What friends send
    /// doesn't show up until that is over.
    CantSave(bool),
    /// Since the start, everyone has been told, and every room, and the chat that shows first.
    Loaded,
    Me(Box<MeView>),
    Person(Box<PersonView>),
    Room(Box<RoomView>),
    RoomGone(Hash),
    /// What was to be said in a chat couldn't be. It goes back to where it was written.
    Unsaid {
        chat: Hash,
        /// The number that the app gave it.
        post: u64,
    },
    /// Someone reset their identity. The chat with them goes on under the new one.
    Renewed {
        old: Hash,
        new: Hash,
    },
    /// Who is in the call of a direct message.
    Direct {
        who: Hash,
        voice: Vec<Talker>,
    },
    /// Whether this PC has a network at all.
    Online(bool),
    Chat(Box<ChatView>),
    /// The chats that come after the first picture.
    Heads(Vec<Head>),
    Requests(Vec<RequestView>),
    Words(Vec<&'static str>),
    Unlocked(bool),
    /// Something needs the identity lock open, and then again.
    NeedsLock,
    /// The code for another device, and its digits once it is there.
    Linking(Linking),
    InviteInfo(Result<InviteInfo, &'static str>),
    /// An invite was kept that nobody came in with yet.
    Invited(String),
    DmInfo(Result<DmInfo, &'static str>),
    /// How far joining this room has come. Several can be going on beside each other.
    Joining(Hash, Joining),
    /// A new invite link, and whether it shows this PC's address.
    InviteLink {
        room: Hash,
        link: String,
        /// Whether it opens what was said before, too.
        history: bool,
        shows_ip: bool,
    },
    /// Your own link, or nothing as long as it can't work without showing where you are.
    DmLink(Option<String>),
    /// A message went out. The app looks up where its links lead.
    Sent {
        chat: Hash,
        msg: Hash,
        text: String,
        /// The number that the app gave it. Messages that the app didn't send itself have none.
        post: Option<u64>,
    },
    Told(Told),
    /// These messages were deleted, so nothing may go on showing what they said.
    Untold(Vec<Hash>),
    /// These messages were read on another device, so nobody has to be called to them here.
    ReadElsewhere(Vec<Hash>),
    /// A message says something else now.
    Retold {
        msg: Hash,
        text: String,
    },
    Found {
        text: String,
        chat: Option<Hash>,
        hits: Vec<(Hash, MsgView)>,
    },
    /// A file that was asked for is here, or was saved.
    File {
        id: [u8; 32],
        saved: Option<PathBuf>,
    },
    Files(Vec<FileUse>),
    Ringing {
        who: Hash,
        on: bool,
    },
    /// Someone moved this person to another side room.
    Moved {
        by: Hash,
        side: String,
    },
    /// This device joined or left voice.
    InCall(Option<Hash>),
    /// This person joined voice with another of their devices, so this one leaves it.
    InCallOn(Hash),
    /// This person wanted to take a call that isn't there to take any more: it is over, or another of their devices was
    /// first.
    CallGone(Hash),
    Missed {
        who: Hash,
        out: bool,
    },
    /// The clock of this PC is this many milliseconds ahead of the friends', or behind if it is less than nothing. When it
    /// is right again, this is nothing.
    ClockOff {
        ms: i64,
        /// There are enough friends to go by their time instead. With fewer, theirs may be the wrong ones.
        sure: bool,
    },
    Weighed(u64),
    /// A backup is written, or what went wrong.
    Exported(Result<(), String>),
    /// Whether the recovery code or a backup file worked, and otherwise what is wrong: the "words", the "secret" of the
    /// file, the "person" it belongs to, that it is too "old" or from a "newer" version, or that it is "damaged".
    Restored(Result<(), &'static str>),
    RelayWorks(bool),
    /// Someone's Warble is newer. This is the signed list of what it is made of.
    NewerSeen {
        from: Hash,
        list: String,
    },
    /// A notice about updates that is newer than the one here.
    Notice(String),
    SafetyNumber {
        who: Hash,
        number: String,
    },
    Bots(crate::bots::Tell),
    /// The file with everything that is stored here is damaged. The next start says so before it opens it. Where nothing
    /// can run because of that, `CantStart` comes right after this.
    Broken,
    /// What is stored here can't be opened at all, so nothing runs. Why is in the log.
    CantStart,
    /// Something was refused, and why. These words are for the log.
    Refused(String),
    /// Nothing was sent, because a file of that name can't be read. Why is in the words of the system.
    Unread {
        name: String,
        why: String,
    },
    /// Nothing was sent, because these files aren't there any more.
    Gone(Vec<String>),
    /// Whether the words were the right ones to offer a room to someone else.
    Offered(bool),
    Stopped,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Linking {
    /// Show this code, which works until then.
    Code {
        words: Vec<&'static str>,
        until: i64,
    },
    /// The other device is there and shows six digits.
    Digits,
    /// This device shows these.
    Show(String),
    Done(String),
    Wrong,
    /// Other digits were typed on the other device than this one shows.
    Unlike,
    Failed,
}

/// One file here, for the page about space.
#[derive(Clone, Debug, PartialEq)]
pub struct FileUse {
    pub file: FileRef,
    pub by: Hash,
    pub room: Hash,
    pub used: i64,
}
