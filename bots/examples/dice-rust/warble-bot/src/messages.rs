// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

// This part is written by bots/generate.py. Change protocol.json instead.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Bytes;

fn yes() -> bool {
    true
}

fn text() -> String {
    "text".into()
}

pub const VERSION: i64 = 1;

/// A person or a bot.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Person {
    /// Stays the same, also when they change their name.
    pub id: String,
    /// What they are called in this room.
    pub name: String,
    /// They are a bot.
    #[serde(default)]
    pub bot: bool,
}

/// A file that came with a message.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct File {
    /// For `save_file`.
    pub id: String,
    /// Its name, with the ending.
    pub name: String,
    /// How many bytes it has.
    pub size: i64,
    /// `picture`, `video`, `sound` or `other`.
    pub kind: String,
}

/// Something that someone shows.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Stream {
    /// Who shows it.
    pub person: Person,
    /// What it is, such as the name of a game.
    pub title: String,
}

/// The voice of a room, or one of its side rooms.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Voice {
    /// The name of the side room, or nothing for the room itself.
    pub side: String,
    /// Who is in it.
    #[serde(default)]
    pub people: Vec<Person>,
    /// What they show.
    #[serde(default)]
    pub streams: Vec<Stream>,
}

/// A room the bot is in, or its chat with one person.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Room {
    /// Stays the same, also when the room gets a new name.
    pub id: String,
    /// The room's name, or the person's.
    pub name: String,
    /// It is a chat with one person.
    #[serde(default)]
    pub direct: bool,
    /// Everyone in it, the bot too.
    #[serde(default)]
    pub people: Vec<Person>,
    /// Who is in voice, with the room itself first.
    #[serde(default)]
    pub voice: Vec<Voice>,
}

/// Something a command or a question asks for.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Param {
    /// What people see above the field, and the name of its value.
    pub name: String,
    /// `text`, `number`, `yes_no`, `choice`, `person`, `file` or `time`.
    #[serde(default = "text")]
    pub kind: String,
    /// Shown in the field while it is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// What to choose from, or what to suggest for a text.
    #[serde(default)]
    pub options: Vec<String>,
    /// The smallest number it takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    /// The largest number it takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
    /// What it is if nobody changes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// It can stay empty.
    #[serde(default)]
    pub optional: bool,
    /// Warble asks the bot for suggestions while someone types.
    #[serde(default)]
    pub suggests: bool,
}

/// A command people can use.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Command {
    /// Without the slash. Related ones share their first word, as in `music play`.
    pub name: String,
    /// What it does, in a few words.
    #[serde(default)]
    pub about: String,
    /// What it asks for.
    #[serde(default)]
    pub params: Vec<Param>,
}

/// The first thing a program hears.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct HelloEvent {
    /// The version of this list of messages.
    pub version: i64,
    /// The bot itself.
    pub me: Person,
    /// Whose bot it is.
    pub owner: Person,
    /// The folder for whatever the bot wants to keep.
    pub data: String,
    /// It runs in a pretend room, for a test.
    #[serde(default)]
    pub test: bool,
}

/// How a room is now. It comes for every room at the start, and again whenever something about it changes.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct RoomEvent {
    /// The room.
    pub room: Room,
}

/// The bot isn't in this room any more.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct RoomGoneEvent {
    /// The room.
    pub room: String,
}

/// Someone wrote something.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct MessageEvent {
    /// Where.
    pub room: String,
    /// For replies, reactions and the like.
    pub id: String,
    /// Who wrote it.
    pub by: Person,
    /// What they wrote.
    pub text: String,
    /// The message it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// What came with it.
    #[serde(default)]
    pub files: Vec<File>,
    /// It mentions the bot, answers it, or is in a chat with only the bot.
    #[serde(default)]
    pub mentioned: bool,
    /// It was written a while ago, while the bot was away.
    #[serde(default)]
    pub late: bool,
    /// When it was written.
    pub at: i64,
}

/// Someone changed a message of theirs.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct EditedEvent {
    /// Where.
    pub room: String,
    /// The message.
    pub id: String,
    /// Who wrote it.
    pub by: Person,
    /// What it says now.
    pub text: String,
}

/// Messages were deleted.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct DeletedEvent {
    /// Where.
    pub room: String,
    /// The messages.
    #[serde(default)]
    pub ids: Vec<String>,
}

/// Someone reacted to a message, or took it back.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ReactionEvent {
    /// Where.
    pub room: String,
    /// To what.
    pub message: String,
    /// Who.
    pub by: Person,
    /// With what.
    pub emoji: String,
    /// They took it back if this is false.
    #[serde(default)]
    pub on: bool,
}

/// Someone used one of the bot's commands. Warble has checked the values already.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct CommandEvent {
    /// Where.
    pub room: String,
    /// The message with the command, for a reply.
    pub id: String,
    /// Who used it.
    pub by: Person,
    /// Which one.
    pub name: String,
    /// What they filled in. A person is a `Person`, a file is a `File`, and a time is a number.
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
}

/// Someone answered a question of the bot, changed their answer, or took it back.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct AnswerEvent {
    /// Where.
    pub room: String,
    /// Which one.
    pub question: String,
    /// Who.
    pub by: Person,
    /// The button they pressed, counted from 0, or nothing if they pressed none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button: Option<i64>,
    /// What they filled in.
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    /// They took their answer back if this is false.
    #[serde(default)]
    pub on: bool,
}

/// Someone fills in a field that suggests something. Answer with `suggest`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct TypingEvent {
    /// To be repeated in the answer.
    pub id: i64,
    /// Where.
    pub room: String,
    /// Who.
    pub by: Person,
    /// For which command.
    pub command: String,
    /// In which field.
    pub param: String,
    /// What it says so far.
    pub text: String,
}

/// Someone else came into a room.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct JoinedEvent {
    /// Which one.
    pub room: String,
    /// Who.
    pub person: Person,
}

/// Someone left a room, or was removed.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct LeftEvent {
    /// Which one.
    pub room: String,
    /// Who.
    pub person: Person,
}

/// Someone else joined voice.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct VoiceJoinedEvent {
    /// Where.
    pub room: String,
    /// In which side room, or nothing for the room itself.
    pub side: String,
    /// Who.
    pub person: Person,
}

/// Someone else left voice.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct VoiceLeftEvent {
    /// Where.
    pub room: String,
    /// In which side room, or nothing for the room itself.
    pub side: String,
    /// Who.
    pub person: Person,
}

/// Someone shows something.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct StreamStartedEvent {
    /// Where.
    pub room: String,
    /// What.
    pub stream: Stream,
}

/// Someone stopped showing something.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct StreamEndedEvent {
    /// Where.
    pub room: String,
    /// Who.
    pub person: Person,
}

/// Someone calls the bot back after it called them. Pick up by joining voice in their chat, or `decline`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct CallEvent {
    /// The chat with them.
    pub room: String,
    /// Who.
    pub by: Person,
}

/// 10 ms of what one person says, or of what they show. It comes only after `listen`, and only while there is something
/// to hear.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct SoundEvent {
    /// Whose it is.
    pub person: Person,
    /// It is the sound of their stream, not their voice.
    #[serde(default)]
    pub stream: bool,
    /// When it was heard.
    pub at: i64,
    /// 48,000 samples a second, two channels, 16 bits, little-endian.
    pub pcm: Bytes,
}

/// One picture of a stream the bot watches, as it was encoded.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct VideoEvent {
    /// Whose stream it is.
    pub person: Person,
    /// Milliseconds since the stream began.
    pub at: i64,
    /// It needs none of the pictures before it.
    #[serde(default)]
    pub key: bool,
    /// `h264`.
    pub codec: String,
    /// In pixels.
    pub width: i64,
    /// In pixels.
    pub height: i64,
    /// The encoded picture.
    pub data: Bytes,
}

/// The bot isn't in voice any more.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct VoiceEndedEvent {}

/// What came of an action that had a number, `n`, in it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct DoneEvent {
    /// The number.
    pub n: i64,
    /// The new message, question or chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Where the file is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Why it didn't work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The bot was turned off. The program has a few seconds to end.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct StopEvent {}

/// What Warble tells a bot.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Hello(HelloEvent),
    Room(RoomEvent),
    RoomGone(RoomGoneEvent),
    Message(MessageEvent),
    Edited(EditedEvent),
    Deleted(DeletedEvent),
    Reaction(ReactionEvent),
    Command(CommandEvent),
    Answer(AnswerEvent),
    Typing(TypingEvent),
    Joined(JoinedEvent),
    Left(LeftEvent),
    VoiceJoined(VoiceJoinedEvent),
    VoiceLeft(VoiceLeftEvent),
    StreamStarted(StreamStartedEvent),
    StreamEnded(StreamEndedEvent),
    Call(CallEvent),
    Sound(SoundEvent),
    Video(VideoEvent),
    VoiceEnded(VoiceEndedEvent),
    Done(DoneEvent),
    Stop(StopEvent),
}

/// The program can take events now. This has to be the first thing it says.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Ready {
    /// Its commands.
    #[serde(default)]
    pub commands: Vec<Command>,
}

/// Writes a message.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Say {
    /// Where.
    pub room: String,
    /// What.
    pub text: String,
    /// The message it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// The paths of files to send with it.
    #[serde(default)]
    pub files: Vec<String>,
}

/// Changes a message of the bot.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Edit {
    /// Where.
    pub room: String,
    /// Which one.
    pub message: String,
    /// What it says from now on.
    pub text: String,
}

/// Deletes a message of the bot.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Delete {
    /// Where.
    pub room: String,
    /// Which one.
    pub message: String,
}

/// Reacts to a message, or takes it back.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct React {
    /// Where.
    pub room: String,
    /// Which one.
    pub message: String,
    /// With what.
    pub emoji: String,
    /// False takes it back.
    #[serde(default = "yes")]
    pub on: bool,
}

/// Posts a question that people answer with buttons or fields. With both, each answer holds the button and the fields
/// as they are by then.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Ask {
    /// Where.
    pub room: String,
    /// The question.
    pub title: String,
    /// More about it.
    #[serde(default)]
    pub text: String,
    /// The people who see it, or nobody for everyone.
    #[serde(default)]
    pub to: Vec<String>,
    /// The path of a picture to show above it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    /// What to choose from.
    #[serde(default)]
    pub buttons: Vec<String>,
    /// What to fill in.
    #[serde(default)]
    pub fields: Vec<Param>,
    /// Everyone sees who answered what. Otherwise, only the bot does.
    #[serde(default)]
    pub open: bool,
    /// Adds a button to join voice.
    #[serde(default)]
    pub voice: bool,
    /// Adds a button to watch this person's stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<String>,
}

/// Replaces a question. The answers stay.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Change {
    /// Where.
    pub room: String,
    /// Which one.
    pub question: String,
    /// The question.
    pub title: String,
    /// More about it.
    #[serde(default)]
    pub text: String,
    /// What to choose from.
    #[serde(default)]
    pub buttons: Vec<String>,
    /// What to fill in.
    #[serde(default)]
    pub fields: Vec<Param>,
    /// Everyone sees who answered what.
    #[serde(default)]
    pub open: bool,
    /// Has a button to join voice.
    #[serde(default)]
    pub voice: bool,
    /// Has a button to watch this person's stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<String>,
}

/// Takes no more answers to a question.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Close {
    /// Where.
    pub room: String,
    /// Which one.
    pub question: String,
    /// What it says below, such as `Closed` or `Friday it is`.
    #[serde(default)]
    pub why: String,
    /// The button that won, counted from 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<i64>,
}

/// Suggests something for a field that someone types in.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Suggest {
    /// The number from `typing`.
    pub id: i64,
    /// The suggestions, the best first.
    #[serde(default)]
    pub options: Vec<String>,
}

/// Saves a file from a message, and fetches it first if it isn't here yet.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct SaveFile {
    /// Where the message is.
    pub room: String,
    /// Which file.
    pub file: String,
    /// The path to save it at. Otherwise it goes to the folder for the bot's data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

/// Opens the chat with someone the bot shares a room with.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ChatWith {
    /// Who.
    pub person: String,
}

/// Joins voice, and leaves where the bot was before.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct JoinVoice {
    /// Where.
    pub room: String,
    /// A side room, which is made if there is none with this name, or nothing for the room itself.
    #[serde(default)]
    pub side: String,
}

/// Leaves voice.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct LeaveVoice {}

/// Doesn't pick up when someone calls.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Decline {
    /// Who.
    pub person: String,
}

/// Plays sound in voice, after what is still to be played.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Play {
    /// 48,000 samples a second, two channels, 16 bits, little-endian.
    pub pcm: Bytes,
}

/// Drops what is still to be played.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct StopPlaying {}

/// Starts or stops the `sound` events while the bot is in voice.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Listen {
    /// Whether to hear.
    #[serde(default = "yes")]
    pub on: bool,
}

/// Starts or stops the `video` events of someone's stream.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Watch {
    /// Whose.
    pub person: String,
    /// Whether to watch.
    #[serde(default = "yes")]
    pub on: bool,
}

/// Sets the note on the bot's card.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Status {
    /// The note, or nothing.
    pub text: String,
}

/// Writes a line to the bot's log, which its owner can read.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Log {
    /// The line.
    pub text: String,
}

/// What a bot can do.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Ready(Ready),
    Say(Say),
    Edit(Edit),
    Delete(Delete),
    React(React),
    Ask(Ask),
    Change(Change),
    Close(Close),
    Suggest(Suggest),
    SaveFile(SaveFile),
    ChatWith(ChatWith),
    JoinVoice(JoinVoice),
    LeaveVoice(LeaveVoice),
    Decline(Decline),
    Play(Play),
    StopPlaying(StopPlaying),
    Listen(Listen),
    Watch(Watch),
    Status(Status),
    Log(Log),
}

impl From<Ready> for Action {
    fn from(a: Ready) -> Self {
        Self::Ready(a)
    }
}

impl From<Say> for Action {
    fn from(a: Say) -> Self {
        Self::Say(a)
    }
}

impl From<Edit> for Action {
    fn from(a: Edit) -> Self {
        Self::Edit(a)
    }
}

impl From<Delete> for Action {
    fn from(a: Delete) -> Self {
        Self::Delete(a)
    }
}

impl From<React> for Action {
    fn from(a: React) -> Self {
        Self::React(a)
    }
}

impl From<Ask> for Action {
    fn from(a: Ask) -> Self {
        Self::Ask(a)
    }
}

impl From<Change> for Action {
    fn from(a: Change) -> Self {
        Self::Change(a)
    }
}

impl From<Close> for Action {
    fn from(a: Close) -> Self {
        Self::Close(a)
    }
}

impl From<Suggest> for Action {
    fn from(a: Suggest) -> Self {
        Self::Suggest(a)
    }
}

impl From<SaveFile> for Action {
    fn from(a: SaveFile) -> Self {
        Self::SaveFile(a)
    }
}

impl From<ChatWith> for Action {
    fn from(a: ChatWith) -> Self {
        Self::ChatWith(a)
    }
}

impl From<JoinVoice> for Action {
    fn from(a: JoinVoice) -> Self {
        Self::JoinVoice(a)
    }
}

impl From<LeaveVoice> for Action {
    fn from(a: LeaveVoice) -> Self {
        Self::LeaveVoice(a)
    }
}

impl From<Decline> for Action {
    fn from(a: Decline) -> Self {
        Self::Decline(a)
    }
}

impl From<Play> for Action {
    fn from(a: Play) -> Self {
        Self::Play(a)
    }
}

impl From<StopPlaying> for Action {
    fn from(a: StopPlaying) -> Self {
        Self::StopPlaying(a)
    }
}

impl From<Listen> for Action {
    fn from(a: Listen) -> Self {
        Self::Listen(a)
    }
}

impl From<Watch> for Action {
    fn from(a: Watch) -> Self {
        Self::Watch(a)
    }
}

impl From<Status> for Action {
    fn from(a: Status) -> Self {
        Self::Status(a)
    }
}

impl From<Log> for Action {
    fn from(a: Log) -> Self {
        Self::Log(a)
    }
}
