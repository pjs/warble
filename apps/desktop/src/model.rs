// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the screens show: people, rooms, messages, voice and streams. The rest of the app keeps it up to date.

use std::sync::Arc;

use warble_ui::Picture;
use warble_ui::el::Video;

pub type Id = Arc<str>;

/// Something typed or shown that lets its reader in as you, such as a passphrase. It is wiped from memory once it isn't
/// needed any more.
pub type Secret = zeroize::Zeroizing<String>;

/// The same, as a list of words.
pub type SecretWords = zeroize::Zeroizing<Vec<String>>;

/// The id of the person whose app this is.
pub const ME: &str = "me";

/// One of the three buttons of a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    Minimize,
    Maximize,
    Close,
}

/// Which of them a window has on Linux, on the left and on the right.
#[derive(Clone, Debug, PartialEq)]
pub struct Buttons(pub Vec<Button>, pub Vec<Button>);

impl Default for Buttons {
    fn default() -> Self {
        Self(vec![], vec![Button::Minimize, Button::Maximize, Button::Close])
    }
}

impl Buttons {
    /// Reads how GNOME writes it, like `appmenu:minimize,close`.
    #[cfg(any(target_os = "linux", test, feature = "demo"))]
    pub fn read(s: &str) -> Self {
        let side = |s: &str| {
            let one = |s: &str| match s.trim() {
                "minimize" => Some(Button::Minimize),
                "maximize" => Some(Button::Maximize),
                "close" => Some(Button::Close),
                _ => None,
            };
            s.split(',').filter_map(one).collect()
        };
        let (left, right) = s.split_once(':').unwrap_or((s, ""));
        Self(side(left), side(right))
    }
}

/// The picture that stands for a person or a room.
#[derive(Clone, Default)]
pub enum Art {
    /// The first letter of the name.
    #[default]
    Letter,
    Picture(Picture),
    /// One of the line icons.
    Icon(&'static str),
}

/// A picture you pick for yourself, a room or an emoji.
#[derive(Clone, Default)]
pub enum Portrait {
    #[default]
    Letter,
    /// One of the pictures that come with Warble.
    Preset(&'static str),
    /// A picture of your own, and the file it came from.
    Own(Picture, std::path::PathBuf),
    /// The one that is already there.
    Kept(Art),
}

impl Portrait {
    pub fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Letter, Self::Letter) => true,
            (Self::Preset(a), Self::Preset(b)) => a == b,
            _ => false,
        }
    }
}

/// What can be shared.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Source {
    #[default]
    Game,
    Window,
    Screen,
}

/// A window or a screen that is there to be shared.
#[derive(Clone)]
pub struct Shareable {
    pub id: String,
    pub kind: Source,
    pub title: String,
    pub about: String,
    pub still: Option<Picture>,
    /// It has closed since the list was opened.
    pub gone: bool,
}

/// An invite link that still works.
#[derive(Clone, Debug, Default)]
pub struct Invite {
    pub id: Id,
    pub by: Id,
    /// How long it still works, in words.
    pub left: String,
    pub history: bool,
    pub used: u32,
}

/// One of your devices.
#[derive(Clone, Debug, Default)]
pub struct Device {
    pub id: Id,
    pub name: String,
    pub system: String,
    pub icon: &'static str,
    pub seen: String,
    /// It is this one.
    pub here: bool,
    /// It hasn't been around for months.
    pub old: bool,
}

/// One of your bots.
#[derive(Clone, Debug, Default)]
pub struct MyBot {
    pub id: Id,
    pub on: bool,
    /// The computer it runs on, or nothing for this one.
    pub host: String,
    pub rooms: Vec<Id>,
    /// It has never been turned on.
    pub fresh: bool,
    /// It stopped by itself, and why.
    pub broken: Option<String>,
    pub log: Vec<(String, String)>,
    /// The computer it runs on can't be reached.
    pub away: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Kind {
    #[default]
    Text,
    Number {
        min: i64,
        max: i64,
    },
    Pick,
    /// Yes or no.
    Switch,
    Person,
    File,
    /// A day and a time.
    When,
}

/// What someone filled in, ready to go to the bot.
#[derive(Clone, Debug, PartialEq)]
pub enum Filled {
    Text(String),
    Person(Id),
    File(std::path::PathBuf),
    Time(i64),
}

/// One thing a bot command asks for.
#[derive(Clone, Debug, Default)]
pub struct Param {
    pub name: String,
    pub kind: Kind,
    pub hint: String,
    pub start: String,
    pub optional: bool,
    /// What to pick from, or what to suggest while someone types.
    pub options: Vec<String>,
    /// The bot is asked for suggestions while someone types.
    pub suggests: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Command {
    pub name: String,
    pub about: String,
    pub params: Vec<Param>,
}

#[derive(Clone, Default)]
pub struct Bot {
    pub owner: Id,
    /// It has no program of its own and only keeps its rooms going.
    pub keeps: bool,
    pub about: String,
    pub commands: Vec<Command>,
    /// You turned off its questions.
    pub quiet: bool,
}

/// What someone is showing.
#[derive(Clone)]
pub struct Stream {
    pub title: String,
    pub quality: String,
    /// The qualities it comes in, the best first.
    pub steps: Vec<String>,
    pub sound: bool,
    pub watched_by: Vec<Id>,
    /// Only a public relay leads to them, so no picture comes.
    pub far: bool,
    /// Their version of Warble doesn't fit this one, so no picture comes.
    pub unfit: bool,
    /// The window that is shared is minimized, so its picture stands still.
    pub small: bool,
    pub video: Option<Arc<dyn Video>>,
    /// Stands in for the video while there is none.
    pub still: Option<Picture>,
}

#[derive(Clone)]
pub struct Person {
    pub name: String,
    pub art: Art,
    pub color: String,
    pub on: bool,
    /// When they were last around, in words.
    pub seen: String,
    pub note: String,
    /// How you reach them, such as `Direct` or `Through Bob`, and the finer print.
    pub how: String,
    pub detail: String,
    pub ms: u32,
    pub verified: bool,
    pub fresh: bool,
    pub blocked: bool,
    /// They go on with a new identity, which is blocked as well.
    pub renewed: bool,
    /// You muted them for yourself.
    pub hush: bool,
    pub volume: u32,
    /// They have not accepted your message request yet.
    pub asked: bool,
    pub mute: bool,
    pub deaf: bool,
    pub talk: bool,
    /// They are in the same voice, but you can't reach each other.
    pub lost: bool,
    pub bot: Option<Bot>,
    pub stream: Option<Stream>,
}

impl Default for Person {
    fn default() -> Self {
        Self {
            name: String::new(),
            art: Art::Letter,
            color: "#E8E2D4".into(),
            on: false,
            seen: String::new(),
            note: String::new(),
            how: String::new(),
            detail: String::new(),
            ms: 0,
            verified: false,
            fresh: false,
            blocked: false,
            renewed: false,
            hush: false,
            volume: 100,
            asked: false,
            mute: false,
            deaf: false,
            talk: false,
            lost: false,
            bot: None,
            stream: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum Role {
    #[default]
    Member,
    Admin,
    Owner,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Notify {
    All,
    #[default]
    Mentions,
    Nothing,
}

/// Someone with an invite who waits to be let in.
#[derive(Clone, Debug)]
pub struct Knock {
    pub who: Id,
    pub by: Id,
    /// They were removed before: who did it, and when.
    pub back: Option<(Id, String)>,
}

/// A picture of a room's own that works like an emoji.
#[derive(Clone)]
pub struct Emoji {
    pub name: String,
    pub picture: Picture,
}

#[derive(Clone)]
pub struct Room {
    pub name: String,
    pub art: Art,
    pub members: Vec<(Id, Role)>,
    /// Your name in this room, if it is a different one.
    pub nick: String,
    /// Your picture in this room, if it is a different one.
    pub face: Option<Portrait>,
    /// The names and pictures people go by only here. Without a name, it is their usual one.
    pub nicks: Vec<(Id, String, Option<Art>)>,
    pub notify: Notify,
    /// Nothing is wanted from this very room, whatever counts for the others.
    pub muted: bool,
    /// Who is in voice: the room itself first, with no name, then its side rooms.
    pub voice: Vec<(Id, Vec<Id>)>,
    /// Who has the keys of its call without being in voice, mostly to watch a stream.
    pub watchers: Vec<Id>,
    pub knocks: Vec<Knock>,
    /// Who removed you, once you are out.
    pub out: Option<Id>,
    /// Who wants to hand the room over to you.
    pub offer: Option<Id>,
    /// When you made it or joined it.
    pub since: i64,
    /// Whom you want to hand it over to, until they answer.
    pub offered: Option<Id>,
    pub emoji: Vec<Emoji>,
    /// New members can be given what was said before they came.
    pub history: bool,
    /// The most a voice may use, in kbps.
    pub rate: u32,
    /// Public relays may carry what can't go directly.
    pub relays: bool,
    /// The address of a relay of your own.
    pub relay: String,
    /// The most members it takes, or 0 for any number.
    pub limit: u32,
    /// Someone has to let new members in.
    pub approve: bool,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            name: String::new(),
            art: Art::Letter,
            members: Vec::new(),
            nick: String::new(),
            face: None,
            nicks: Vec::new(),
            notify: Notify::Mentions,
            muted: false,
            voice: vec![("".into(), Vec::new())],
            watchers: Vec::new(),
            knocks: Vec::new(),
            out: None,
            offer: None,
            since: 0,
            offered: None,
            emoji: Vec::new(),
            history: true,
            rate: 64,
            relays: true,
            relay: String::new(),
            limit: 100,
            approve: false,
        }
    }
}

impl Room {
    pub fn role(&self, who: &str) -> Option<Role> {
        self.members.iter().find(|(u, _)| &**u == who).map(|(_, r)| *r)
    }

    pub fn channel(&self, name: &str) -> &[Id] {
        self.voice.iter().find(|(n, _)| &**n == name).map_or(&[], |(_, l)| l)
    }

    /// The names of the side rooms.
    pub fn sides(&self) -> impl Iterator<Item = &Id> {
        self.voice.iter().map(|(n, _)| n).filter(|n| !n.is_empty())
    }

    pub fn talkers(&self) -> impl Iterator<Item = &Id> {
        self.voice.iter().flat_map(|(_, l)| l)
    }
}

/// What a message is still waiting for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Wait {
    /// Your own connection.
    Net,
    /// Anyone in the room, because nobody else is around.
    Anyone,
    Person(Id),
    /// Others there have a version of Warble that doesn't fit this one.
    Versions,
    /// The day it is dated, because this PC's clock was far ahead.
    Until(i64),
    /// Nobody gets it any more.
    Never,
    /// The others show it in a moment, because there was too much at once.
    Slowed,
}

/// Where a file is.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Have {
    /// Someone has it, and you can get it.
    #[default]
    There,
    /// Nobody who has it is online.
    Nowhere,
    /// Who it is coming from, and how much of it is here.
    Coming(Id, f32),
    Here,
    /// You saved it to a folder.
    Saved,
}

/// Why a picture that is here doesn't show.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shut {
    /// It is so large that someone has to ask for it.
    Huge,
    /// It isn't whole, or Warble can't read it.
    Broken,
}

/// A file someone sent.
#[derive(Clone, Default)]
pub struct File {
    pub name: String,
    pub size: u64,
    pub have: Have,
    /// The picture itself, or a still of a clip.
    pub picture: Option<Picture>,
    pub shut: Option<Shut>,
    /// How wide and high it is, for pictures and clips.
    pub shape: Option<(u32, u32)>,
    /// How long it plays, in seconds.
    pub length: Option<f64>,
}

impl File {
    /// Its picture is open, or will be as soon as someone gets close to it.
    pub fn can_show(&self) -> bool {
        self.picture.is_some() || self.shut.is_none() && matches!(self.have, Have::Here | Have::Saved)
    }
}

/// A clip or a sound that is playing in the chat.
#[derive(Clone, Default)]
pub struct Play {
    pub chat: Id,
    pub at: f64,
    pub paused: bool,
    /// Where to go on, as soon as the slider has rested there since then.
    pub jump: Option<(f64, f64)>,
    pub video: Option<Arc<dyn Video>>,
    /// You were told that its sound can't be played.
    pub told: bool,
}

/// A video from a site that plays in the chat. There is only one at a time.
#[derive(Clone, Debug, PartialEq)]
pub struct Tube {
    pub chat: Id,
    /// The message, and which of its files.
    pub key: (Id, usize),
    /// It has something to show.
    pub ready: bool,
    /// It fills the screen.
    pub full: bool,
}

/// What a link leads to, fetched by whoever sent it.
#[derive(Clone, Default)]
pub struct Link {
    pub url: String,
    pub site: String,
    pub title: String,
    pub text: String,
    pub still: Option<Picture>,
    /// It has a picture, which may not be open yet.
    pub pictured: bool,
    pub length: Option<f64>,
    /// Whether Warble has a player for it.
    pub plays: bool,
}

/// One answer people can pick, and who did.
#[derive(Clone, Debug, Default)]
pub struct Choice {
    pub text: String,
    pub who: Vec<Id>,
}

/// A question from a bot.
#[derive(Clone, Default)]
pub struct Question {
    pub title: String,
    pub text: String,
    pub picture: Option<Picture>,
    /// It has a picture, which may not be open right now.
    pub pictured: bool,
    pub choices: Vec<Choice>,
    pub fields: Vec<Param>,
    /// What you are filling in.
    pub draft: Vec<String>,
    /// What you answered.
    pub sent: Option<Vec<String>>,
    /// The same, while you change it.
    pub was: Option<Vec<String>>,
    /// Nobody else sees the question.
    pub only: bool,
    /// Everyone sees who answered what. Otherwise, only the bot does.
    pub open: bool,
    /// Why it no longer takes answers.
    pub closed: Option<String>,
    pub won: Option<usize>,
    /// Offers to join the voice of this room.
    pub voice: Option<Id>,
    /// Offers to watch the stream of this person.
    pub stream: Option<Id>,
}

#[derive(Clone)]
pub enum Att {
    File(File),
    Picture(File),
    Clip(File),
    Link(Link),
    Ask(Question),
}

impl Att {
    /// The picture of it that is open, or why there is none.
    pub fn picture(&self) -> (Option<&Picture>, Option<Shut>, bool) {
        match self {
            Self::File(f) | Self::Picture(f) | Self::Clip(f) => (f.picture.as_ref(), f.shut, false),
            Self::Link(l) => (l.still.as_ref(), None, l.pictured),
            Self::Ask(q) => (q.picture.as_ref(), None, q.pictured),
        }
    }
}

/// A line in the chat about something that happened.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// `like` is whose name the new one could be mistaken for. `open` says that they can read what was said before.
    Joined {
        who: Id,
        by: Id,
        like: Option<String>,
        open: bool,
    },
    BotAdded {
        who: Id,
        by: Id,
    },
    DeviceAdded {
        who: Id,
    },
    DeviceGone {
        who: Id,
    },
    Reset {
        who: Id,
    },
    Left {
        who: Id,
    },
    /// They took another name.
    Named {
        who: Id,
        old: String,
        new: String,
    },
    Removed {
        who: Vec<Id>,
        by: Id,
        cleared: bool,
        link: bool,
    },
    Owner {
        who: Id,
    },
    /// While the room was split, `by` removed these people or gave them another role, and that no longer counts.
    Overruled {
        who: Vec<Id>,
        by: Id,
        role: bool,
    },
    /// A device of theirs sent two different things as one.
    TwoWays {
        who: Id,
    },
    /// They sent something that only a newer version can show.
    Newer {
        who: Id,
    },
    /// A call that ended, and how long it was in seconds.
    Call {
        who: Id,
        length: f64,
    },
    Missed {
        who: Id,
        out: bool,
    },
    /// Someone called you, and you turned it down.
    TurnedDown {
        who: Id,
    },
    /// You called someone, and hung up before they answered.
    Called {
        who: Id,
    },
    /// The start of the room.
    Made {
        by: Id,
    },
}

#[derive(Clone)]
pub struct Msg {
    pub id: Id,
    pub who: Id,
    /// When it was sent, in milliseconds since 1970.
    pub at: i64,
    pub text: String,
    pub edited: bool,
    /// The message it answers.
    pub re: Option<Id>,
    pub files: Vec<Att>,
    pub reactions: Vec<(String, Vec<Id>)>,
    pub wait: Option<Wait>,
    /// It has just arrived, so the line that says it is waiting fades.
    pub got: bool,
    /// Their bot holds it for them, or has handed it over.
    pub held: Option<bool>,
    pub notice: Option<Notice>,
}

impl Default for Msg {
    fn default() -> Self {
        Self {
            id: "".into(),
            who: "".into(),
            at: 0,
            text: String::new(),
            edited: false,
            re: None,
            files: Vec::new(),
            reactions: Vec::new(),
            wait: None,
            got: false,
            held: None,
            notice: None,
        }
    }
}

/// Something you have put in the message box and not sent yet.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub name: String,
    pub size: u64,
    pub path: std::path::PathBuf,
    pub picture: Option<Picture>,
    /// It has its place, but it wasn't looked at yet.
    pub opening: bool,
}

/// What was in a message box.
#[derive(Clone, Debug, Default)]
pub struct Unsent {
    pub draft: String,
    pub files: Vec<Pending>,
    pub reply: Option<Id>,
}

/// A conversation.
#[derive(Clone, Default)]
pub struct Chat {
    pub unread: u32,
    /// Messages that name you.
    pub at: u32,
    pub msgs: Vec<Msg>,
    /// Older ones that are answered here. They are not in the list.
    pub quoted: Vec<Msg>,
    /// Older ones are there, but not loaded.
    pub more: bool,
    /// Newer ones are there, but not loaded.
    pub later: bool,
    /// More of them were asked for and haven't come yet.
    pub asked: bool,
    /// The first message you had not read when you last looked.
    pub new: Option<Id>,
    /// Older messages that came in late: how many, from whom, and the first of them.
    /// How many there are from there on, until someone gets there.
    pub missed: u32,
    pub late: Option<(u32, Vec<Id>, Id)>,
    /// What you are writing.
    pub draft: String,
    pub files: Vec<Pending>,
    pub reply: Option<Id>,
    /// The message you are changing, and its text.
    pub edit: Option<(Id, String)>,
    /// How many of your messages nobody else has yet.
    pub waiting: u32,
    /// You jumped to the late messages that begin with this one, so they aren't offered again.
    pub jumped: Option<Id>,
    /// Someone has been flooding this room.
    pub flood: Option<Id>,
    /// You know about this one, and don't mind.
    pub ignored: Option<Id>,
    /// Who still runs a Warble that is too old for this room.
    pub old: Option<Id>,
    /// It needs a newer Warble than this one.
    pub moved: bool,
    /// Whose newer Warble sends something that this one can't follow.
    pub newer: Option<Id>,
}

impl Chat {
    /// Puts something that couldn't be said back into the message box, before what was typed since.
    pub fn take_back(&mut self, was: Unsent) {
        if self.draft.is_empty() {
            self.draft = was.draft;
        } else if !was.draft.is_empty() {
            self.draft = format!("{}\n{}", was.draft, self.draft);
        }
        self.files.splice(..0, was.files);
        self.reply = self.reply.take().or(was.reply);
    }

    /// Shows what became of a file that is in the message box. It may have been taken out or sent meanwhile.
    pub fn opened(&mut self, file: &Pending) {
        for f in self.files.iter_mut().filter(|f| f.path == file.path) {
            f.clone_from(file);
        }
    }

    pub fn has_words(&self) -> bool {
        self.msgs.iter().any(|m| m.notice.is_none())
    }

    pub fn msg(&self, id: &str) -> Option<&Msg> {
        self.msgs.iter().find(|m| &*m.id == id)
    }

    /// The message that another one answers.
    pub fn answered(&self, id: &str) -> Option<&Msg> {
        self.msg(id).or_else(|| self.quoted.iter().find(|m| &*m.id == id))
    }

    pub fn msg_mut(&mut self, id: &str) -> Option<&mut Msg> {
        self.msgs.iter_mut().find(|m| &*m.id == id)
    }
}
