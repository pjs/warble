// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The state behind the screens.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use warble_keys::Help;
use warble_ui::el::{Handler, Video};
use warble_ui::{Anchor, Ask, Cx, Rect};

use crate::cmd::Cmd;
use crate::dialog::Dlg;
use crate::live::Live;
use crate::model::{
    Art, Buttons, Chat, Command, Device, Id, Invite, ME, Msg, MyBot, Notify, Person, Play, Portrait, Role, Room,
    Shareable, Stream, Tube,
};
use crate::os::NoCamera;
use crate::t;
use crate::view::setup::{Filled, Step};

/// How many messages of a chat are drawn at first.
pub const SHOWN: usize = 120;

/// The version this is.
/// Warble Dev adds the number of its build.
pub const VERSION: &str = match option_env!("WARBLE_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Which commit Warble Dev was built from, in brackets. Nobody needs that for a release, which has a tag of its own.
pub fn commit() -> String {
    option_env!("WARBLE_COMMIT").filter(|_| crate::os::DEV).map(|c| format!(" ({c})")).unwrap_or_default()
}

pub type Act = Handler<App>;

/// A chat, a message in it, and which of its files.
pub type FileAt = (Id, Id, usize);

pub fn act(f: impl Fn(&mut App, &mut Cx) + 'static) -> Act {
    Rc::new(f)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum View {
    #[default]
    App,
    Settings,
    Room,
    Setup,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Os {
    Windows,
    Mac,
    Linux,
}

impl Os {
    pub fn here() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }

    pub fn class(self) -> &'static str {
        match self {
            Self::Windows => "os-win",
            Self::Mac => "os-mac",
            Self::Linux => "os-linux",
        }
    }

    /// What people call a computer with this system.
    pub fn pc(self) -> &'static str {
        if self == Self::Mac { "Mac" } else { "PC" }
    }
}

/// This PC's clock isn't like the friends'.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClockOff {
    pub by: String,
    pub ahead: bool,
    /// Enough of them agree to go by their time.
    pub sure: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Net {
    #[default]
    Ok,
    Reconnecting,
    Off,
}

/// Where you are in voice: a room, and the name of a side room in it, which is empty for the room itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Place {
    pub room: Id,
    pub side: Id,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub with: Id,
    /// When it was answered, in seconds of the app's clock. Before that it is ringing.
    pub since: Option<f64>,
}

/// What you are sharing.
#[derive(Clone)]
pub struct Share {
    pub stream: Stream,
    /// It hasn't begun yet. The system may still ask what to share, or whether it may be shared at all.
    pub asking: bool,
}

/// A stream in a window of its own that stays on top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pop {
    /// In percent.
    pub opacity: u32,
    /// Clicks go to whatever is behind it.
    pub through: bool,
    /// Its place in the line of these windows. A place that was given up is taken again.
    pub place: usize,
}

/// All streams in a window of their own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grid {
    pub room: Id,
    pub focus: Option<Id>,
    pub top: bool,
    pub order: Vec<Id>,
    pub hidden: bool,
}

/// A room you wait to be let into.
#[derive(Clone)]
pub struct Waiting {
    pub room: String,
    /// What the room is called in the list. It is there already if you were in it before.
    pub id: Id,
    pub art: Art,
    /// Who can let you in.
    pub names: Vec<String>,
    pub admin: bool,
    /// When you asked to come in, once it is known.
    pub since: Option<i64>,
    /// Someone is there, but with a version of Warble that doesn't fit this one.
    pub strange: bool,
    /// When to say that nobody has answered, in seconds of the app's clock.
    pub late: f64,
    /// You are let in, and so much of what there is to know about the room has come, in percent.
    pub got: Option<u8>,
}

impl Waiting {
    /// For how long an invite is tried before you hear that it may be of no use.
    pub const PATIENCE: f64 = 30.0;
}

/// Where an emoji goes once it is picked.
#[derive(Clone, Debug, PartialEq)]
pub enum EmojiFor {
    /// The chat and the message.
    Message(Id, Id),
    Draft(Id),
}

/// A command that is being filled in.
#[derive(Clone, Debug, Default)]
pub struct Form {
    pub chat: Id,
    pub bot: Id,
    pub command: Command,
    pub values: Vec<String>,
    pub focus: Option<usize>,
    /// The suggestion that is picked.
    pub hi: usize,
    /// One was taken, or none is wanted, so there are none until something else is typed.
    pub done: bool,
}

/// What Warble keeps on the disk.
#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub total: u64,
    pub free: u64,
    /// By chat, by person and by type, the biggest first.
    pub parts: [Vec<(Id, Used)>; 3],
}

/// The space that some of the files take up, in bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Used {
    pub all: u64,
    /// What others sent. It can be cleared, because it can be had again.
    pub others: u64,
}

/// A file to choose with the system's own window.
#[derive(Clone)]
pub enum Choose {
    /// Things to send. True for pictures and clips only.
    Send(bool),
    Portrait(Rc<dyn Fn(&mut App, Portrait)>),
    /// One file for a bot.
    File(Rc<dyn Fn(&mut App, std::path::PathBuf)>),
    Backup,
    Save {
        chat: Id,
        msg: Id,
        at: usize,
        name: String,
    },
    Export {
        history: bool,
        pass: Option<crate::model::Secret>,
    },
}

#[derive(Clone, Default)]
pub struct Me {
    pub note: String,
    /// How long the note stays.
    pub clear: String,
}

/// Something about the update that is waiting.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Update {
    pub ready: Option<String>,
    /// Putting it in place didn't work out the last time.
    pub again: bool,
    /// There is a newer version that isn't here yet.
    pub newer: Option<String>,
    /// Whether the newer one opens what this one saved, if that is known.
    pub keeps: Option<bool>,
    /// It is on its way.
    pub coming: bool,
    /// Why it can't be. If there is nothing here either, this copy doesn't put new versions in place by itself.
    pub stop: Option<crate::os::update::Stop>,
    /// This copy didn't come from GitHub's releases, so it isn't updated from there.
    pub own: bool,
    /// Updates have not been found for a long time.
    pub stale: bool,
    pub checking: bool,
    /// The last check didn't work out, for example because there is no internet.
    pub failed: bool,
    /// That was because of this computer's clock.
    pub clock: bool,
    /// The last check that worked was days ago.
    pub old: bool,
    /// It hasn't found out yet whether there is a newer one.
    pub unsure: bool,
    /// The newest one, if this system is too old for it.
    pub above: Option<warble_update::Above>,
    /// A friend who already has a newer one, and which.
    pub seen: Option<(String, String)>,
}

/// One line of a menu.
#[derive(Clone, Default)]
pub struct Item {
    pub label: String,
    pub icon: Option<&'static str>,
    /// Shows a room's or a person's picture in place of an icon.
    pub face: Option<Id>,
    pub value: String,
    pub key: &'static str,
    pub check: Option<bool>,
    pub danger: bool,
    /// The menu stays open.
    pub stay: bool,
    pub sub: Vec<Item>,
    pub line: Line,
    pub on: Option<Act>,
}

/// What kind of line it is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Line {
    #[default]
    Choice,
    Separator,
    Head,
    /// The field for your own status.
    Note,
}

impl Item {
    pub fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), ..Self::default() }
    }

    pub fn sep() -> Self {
        Self { line: Line::Separator, ..Self::default() }
    }

    pub fn head(label: impl Into<String>) -> Self {
        Self { label: label.into(), line: Line::Head, ..Self::default() }
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn face(mut self, who: &Id) -> Self {
        self.face = Some(who.clone());
        self
    }

    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    pub fn key(mut self, key: &'static str) -> Self {
        self.key = key;
        self
    }

    pub fn check(mut self, on: bool) -> Self {
        self.check = Some(on);
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn stay(mut self) -> Self {
        self.stay = true;
        self
    }

    pub fn sub(mut self, items: Vec<Self>) -> Self {
        self.sub = items;
        self
    }

    pub fn on(mut self, f: impl Fn(&mut App, &mut Cx) + 'static) -> Self {
        self.on = Some(act(f));
        self
    }
}

/// What a menu holds.
#[derive(Clone)]
pub enum Popup {
    Items(Vec<Item>),
    Person { who: Id, room: Option<Id> },
    Members { room: Id, find: String },
    Connections,
    Update,
    Emoji { find: String, to: EmojiFor },
}

#[derive(Clone)]
pub struct Menu {
    /// The window it opens in, and how high that was.
    pub win: Rc<str>,
    pub room: f32,
    pub at: Anchor,
    pub width: Option<f32>,
    pub label: String,
    pub what: Popup,
    /// What it was opened from, which stays lit as long as it is open.
    pub by: u64,
    /// The submenus that are open: which line, and where that line is.
    pub sub: Vec<(usize, Rect)>,
    pub serial: u32,
}

/// Where a menu opens.
#[derive(Clone, Copy, Debug, Default)]
pub struct Open {
    pub width: Option<f32>,
    /// Lined up with the right edge of what opened it.
    pub right: bool,
    pub up: bool,
    pub side: bool,
    /// The box around it that the menu goes with.
    pub from: Option<&'static str>,
    pub gap: f32,
}

/// A field that has no button to save it.
#[derive(Clone, PartialEq, Eq)]
pub enum Field {
    Me,
    Room(Id),
    Relay(Id),
}

#[derive(Clone)]
pub struct Typed {
    pub field: Field,
    pub text: String,
    /// When to save it, unless you type on.
    pub save: Option<f64>,
    /// When it was saved. If it is called something else a moment later, someone else had the last word.
    pub saved: Option<f64>,
}

/// A short message in the corner.
#[derive(Clone)]
pub struct Toast {
    pub id: u32,
    pub text: String,
    /// A second, quieter line.
    pub more: String,
    pub icon: Option<&'static str>,
    pub bad: bool,
    pub until: Option<f64>,
    pub button: Option<(String, Act)>,
    /// It says why you aren't in this room.
    pub not_in: Option<Id>,
}

/// The shortcuts that a desktop gives out itself, as on Wayland.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeskKeys {
    /// What the desktop calls the key of each one that it was asked for. That is nothing if it has none.
    pub keys: Vec<(&'static str, String)>,
    /// It can show them, to change them there.
    pub opens: bool,
}

/// What the app remembers about how it should look and behave.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: Theme,
    pub contrast: bool,
    pub calm: bool,
    /// Someone has chosen that, so the system's setting doesn't count any more.
    pub calm_set: bool,
    pub large: bool,
    pub mic: String,
    pub speakers: String,
    pub push: bool,
    pub gate_auto: bool,
    pub gate: u32,
    pub echo: bool,
    pub noise: bool,
    pub gain: bool,
    pub stereo: bool,
    pub duck: bool,
    pub duck_by: u32,
    pub under: bool,
    pub under_by: u32,
    pub sounds: bool,
    pub mic_volume: u32,
    pub speaker_volume: u32,
    /// How long the mic stays open after the talk key goes up, in milliseconds.
    pub release: u32,
    #[serde(with = "crate::live::prefs::keys")]
    pub keys: Vec<(&'static str, String)>,
    pub login: bool,
    pub background: bool,
    pub updates: bool,
    pub previews: bool,
    pub auto_download: String,
    pub disk: String,
    pub daily: String,
    pub enter_sends: bool,
    pub spelling: bool,
    pub forward: bool,
    pub upload: String,
    pub notify: Notify,
    pub quiet_in_games: bool,
    pub show_text: bool,
    pub notify_sound: bool,
    pub stream_quality: String,
    pub stream_sound: bool,
    pub stream_cursor: bool,
    pub hardware: bool,
    pub language: String,
    pub embeds: bool,
    pub remember_windows: bool,
    /// Writes "speaking" next to whoever talks.
    pub say_speaking: bool,
    /// Shows who talks while a stream fills the screen.
    pub show_talkers: bool,
    /// Asks the router to let friends in.
    pub open_port: bool,
    /// The games that hide the shortcuts and that nobody wants the helper for, by their programs.
    pub no_helper: Vec<String>,
    /// The desktop may be asked for the usual shortcuts, too.
    pub ask_desk: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        // A MacBook has no mouse with more buttons.
        let (talk, room) = if cfg!(target_os = "macos") { ("Alt+T", "Alt+Shift+T") } else { ("Mouse 4", "Mouse 5") };
        let keys = [
            ("Push to talk", talk),
            ("Talk to the room", room),
            ("Mute", "Ctrl+Shift+M"),
            ("Deafen", "Ctrl+Shift+D"),
            ("Share screen", "Ctrl+Shift+S"),
            ("Leave voice", "Ctrl+Shift+L"),
        ];
        Self {
            theme: Theme::System,
            contrast: false,
            calm: false,
            calm_set: false,
            large: false,
            mic: String::new(),
            speakers: String::new(),
            push: false,
            gate_auto: true,
            gate: 38,
            echo: true,
            noise: true,
            gain: true,
            stereo: false,
            duck: true,
            duck_by: 40,
            under: false,
            under_by: 25,
            sounds: true,
            mic_volume: 100,
            speaker_volume: 100,
            release: 200,
            keys: keys.iter().map(|(n, k)| (*n, (*k).to_owned())).collect(),
            login: true,
            background: true,
            updates: true,
            previews: true,
            auto_download: "25 MB".into(),
            disk: "No limit".into(),
            daily: "1 GB a day".into(),
            enter_sends: true,
            spelling: true,
            forward: true,
            upload: "No limit".into(),
            notify: Notify::Mentions,
            quiet_in_games: true,
            show_text: true,
            notify_sound: true,
            stream_quality: "Auto".into(),
            stream_sound: true,
            stream_cursor: true,
            hardware: true,
            language: "en".into(),
            embeds: true,
            remember_windows: true,
            say_speaking: false,
            show_talkers: true,
            open_port: true,
            no_helper: vec![],
            ask_desk: false,
        }
    }
}

/// Everything the windows show.
pub struct App {
    pub os: Os,
    /// The system is set to dark.
    pub dark_system: bool,
    /// The system is set to less motion.
    pub calm_system: bool,
    /// Where the desktop puts the buttons of a window, on Linux.
    pub buttons: Buttons,
    pub maximized: bool,
    pub size: (f32, f32),
    /// The core has told of everything that is stored here.
    pub told: bool,
    pub now: f64,
    pub prefs: Prefs,

    pub people: HashMap<Id, Person>,
    pub rooms: Vec<(Id, Room)>,
    /// Conversations by room, or by `@` and the person.
    pub chats: HashMap<Id, Chat>,
    pub dms: Vec<Id>,
    pub requests: Vec<Id>,
    pub me: Me,
    pub net: Net,

    pub voice: Option<Place>,
    pub call: Option<Call>,
    pub mute: bool,
    pub deaf: bool,
    pub(crate) mute_before: bool,
    pub mic_blocked: bool,
    /// The system keeps Warble off the local network.
    pub lan_blocked: bool,
    /// This computer has no password store, so the key to what is saved here is in a file beside it.
    pub key_in_file: bool,
    /// The system shows no notifications of Warble, because it was told so on a Mac, or because this desktop has
    /// nothing that could.
    pub notes_blocked: bool,
    /// You talk while you are muted.
    pub talking_muted: bool,
    /// Your internet can't keep up.
    pub slow: bool,
    /// Someone gets a file from you right now.
    pub giving: bool,
    /// The only other one in voice, once they are out of reach.
    pub missing: Option<Id>,
    pub share: Option<Share>,
    /// What the desktop gave along for bringing the main window to the front.
    pub token: Option<String>,
    /// The stream that takes its place as soon as the system has let you pick something else.
    pub next_share: Option<Stream>,
    /// Shows your own stream.
    pub mirror: bool,
    /// The sound of whoever talks, in five bands.
    pub bands: [f32; 5],

    pub view: View,
    pub cur: Id,
    pub rail: bool,
    /// The window is narrow, so the sidebar folds by itself.
    pub narrow: bool,
    pub(crate) folded: bool,
    /// There is room for the chat or for streams, not for both.
    pub one: bool,
    pub(crate) tuck: bool,
    pub folds: HashMap<Id, bool>,
    pub(crate) folded_at: f64,
    pub panel: bool,
    pub wide: bool,
    pub watch: Vec<Id>,
    /// Streams that ended because a connection did, and when. They open again once they are back.
    pub cut_off: Vec<(Id, f64)>,
    /// Shows a crossed-out screen only after the pointer has left once.
    pub just: HashSet<Id>,
    pub drop: Option<(Id, Id)>,
    /// The room whose settings are open.
    pub room_set: Id,
    pub tab: &'static str,
    pub room_tab: &'static str,

    pub menu: Option<Menu>,
    pub(crate) menus: u32,
    pub toasts: Vec<Toast>,
    /// The note that the mouse or the keyboard is at. It stays until they leave it.
    pub held: Option<u32>,
    /// Where the notices that are there now begin, from the left edge. They keep that place until the last one is gone.
    pub notices_from: Option<f32>,
    pub(crate) toast: u32,
    pub note: String,
    pub update: Update,
    /// The recovery code has been saved.
    pub code_saved: bool,
    /// This device still holds the code, so it can show it.
    pub code_here: bool,
    /// A backup is being opened, which takes a while.
    pub opening: bool,
    /// What is used instead of the speakers and the microphone that are gone.
    pub instead: [String; 2],
    pub code_later: bool,
    pub asks: Vec<Ask>,

    pub dlg: Option<Dlg>,
    /// Where a chat goes once that is loaded: to one message, or to its end.
    pub seek: Option<(Id, Option<Id>)>,
    /// The keyboard goes there as well.
    pub seek_keys: bool,
    /// A message that was jumped to, and until when it is lit.
    pub hit: Option<(Id, f64)>,
    /// The very tall messages that show in full.
    pub unfolded: HashSet<Id>,
    /// The message under the pointer or the keyboard.
    pub hover: Option<Id>,
    pub playing: HashMap<(Id, usize), Play>,
    pub tube: Option<Tube>,
    /// The time of day, in milliseconds since 1970.
    pub clock: i64,
    /// What the clock of this computer is off by, in words.
    pub clock_off: Option<ClockOff>,
    /// How many messages are drawn.
    pub shown: usize,
    /// 1 when the chat is scrolled up, 2 when something new came in meanwhile.
    pub far: u8,
    /// How many that is, if it is known.
    pub below: u32,
    /// The first new message is out of sight over the top.
    pub above: bool,
    /// The files in messages that are close to what is on the screen. Only their pictures are opened.
    pub near: HashSet<FileAt>,
    /// More of them came close.
    pub nearer: bool,
    /// How many pixels wide one point is.
    pub fine: f32,
    pub files_over: bool,
    /// Text in the message box is selected.
    pub sel: bool,
    /// The formatting buttons stay.
    pub tools: bool,
    pub caret: usize,
    /// Which offer above the message box is picked.
    pub hi: usize,
    /// The text for which the offers were closed.
    pub shut: Option<String>,
    pub form: Option<Form>,
    pub emoji_rows: usize,
    /// The emoji you use most.
    pub often: Vec<String>,
    /// You came back with your recovery code and have no rooms yet.
    pub back: bool,
    /// The message request that is open.
    pub request: Option<Id>,
    /// Whom you have just blocked, and whether they were in your direct messages.
    pub listed: HashMap<Id, bool>,
    /// Why a pasted link is no good.
    pub link_wrong: Option<String>,
    /// The invite links by room, and whether they share what was said before.
    pub invite_links: HashMap<(Id, bool), String>,
    pub invites: HashMap<Id, Vec<Invite>>,
    /// The code of each room.
    pub codes: HashMap<Id, String>,
    /// The safety number with each person.
    pub safety: HashMap<Id, String>,
    pub sources: Vec<Shareable>,
    /// They are from the last time that someone looked at them.
    pub sources_old: bool,
    /// This system can't share the sound of one app.
    pub no_stream_sound: bool,
    /// This desktop gives apps no shortcuts, so Warble's own commands stand in.
    pub talk_commands: bool,
    /// The desktop gives out the shortcuts that work everywhere.
    pub desk_keys: Option<DeskKeys>,
    /// A window can ask to stay above others.
    pub tops: bool,
    pub my_link: String,
    /// It can't be made yet without showing your address.
    pub link_waits: bool,
    pub camera: Option<Arc<dyn Video>>,
    /// Why the camera shows nothing.
    pub no_camera: Option<NoCamera>,
    /// Who is calling.
    pub ringing: Option<Id>,
    /// A game fills the screen while it rings, and the card lies on top of that.
    pub over_game: bool,
    /// Your 24 words, only while they are on the screen.
    pub seed: crate::model::SecretWords,
    /// The words are locked on this computer.
    pub locked: bool,
    /// The system has no lock of its own for them that works here, so it takes a passphrase.
    pub no_lock: bool,
    /// The graphics card may be used for streams, but it doesn't work.
    pub card_fails: bool,
    /// Whether the mouse pointer is in the stream can't be changed before the next one.
    pub pointer_waits: bool,
    /// The system was asked to lock them and didn't.
    pub lock_failed: bool,
    /// What another device has to type to link.
    pub link_words: crate::model::SecretWords,
    pub link_minutes: u32,
    pub devices: Vec<Device>,
    /// How big the history would be in a backup.
    pub history_size: u64,
    pub quit: bool,
    /// It starts anew once it has ended.
    pub again: bool,
    /// In the order in which the invites were used.
    pub waiting: Vec<Waiting>,
    pub mics: Vec<String>,
    pub speakers: Vec<String>,
    /// How loud the mic is.
    pub mic_level: f32,
    /// The same while the mic is tested.
    pub mic_test: Option<f32>,
    /// The test has heard you.
    pub mic_heard: bool,
    /// When the test began.
    pub mic_since: f64,
    /// The sidebar was folded or unfolded by hand, so what is in it slides in.
    pub slid: bool,
    /// The messages that are too far away to be seen, with how tall they are. Only their place is kept.
    pub away: HashMap<Id, f32>,
    /// How wide the chat is.
    pub chat_width: f32,
    pub pops: Vec<(Id, Pop)>,
    /// The stream that fills the screen.
    pub full: Option<Id>,
    /// The stream that is large in the panel.
    pub large: Option<Id>,
    /// Messages that came in while streams cover the chat.
    pub missed: u32,
    /// How streams were laid out before the last click on one: `wide`, `large` and what the streams window showed.
    pub unclicked: Option<(bool, Option<Id>, Option<Id>)>,
    /// When the pointer was last moved over a stream that fills the screen, and whether that was long enough ago for
    /// everything that lies over the stream to go away.
    pub still: (f64, bool),
    pub panel_width: f32,
    /// How wide the panel was when its edge was grabbed.
    pub grabbed: f32,
    pub sizes: HashMap<&'static str, (f32, f32)>,
    /// How tall each stream is shown, wherever it was shown last.
    pub tiles: HashMap<(Id, crate::view::streams::At), f32>,
    pub grid: Option<Grid>,
    pub drop_stream: Option<Id>,
    pub watch_quality: HashMap<Id, String>,
    pub stream_volumes: HashMap<Id, u32>,
    /// How see-through the next pop-out is, in percent: as much as the last one that was changed.
    pub opacity: u32,
    pub bots: Vec<MyBot>,
    /// The bot that holds your messages while you are away.
    pub holder: Option<Id>,
    pub bots_folder: String,
    /// The shortcut that is being recorded.
    pub capture: Option<&'static str>,
    /// What to look for in the list of members.
    pub find_member: String,
    /// Older messages the search found.
    pub found: Vec<(Id, Msg)>,
    pub filled: Filled,
    pub step: Step,
    /// The words that were looked up. For a wrong one, it says what may have been meant.
    pub spelled: HashMap<String, Option<Vec<String>>>,
    /// The helper that sees the talk key in games that run as administrator.
    pub helper: Help,
    /// This account can have programs that run as administrator, which the helper has to be.
    pub admin: bool,
    /// The picture you picked for yourself.
    pub my_face: Portrait,
    /// What you are typing in a field that has no button to save it.
    pub typed: Option<Typed>,
    /// The field for a relay of your own is open.
    pub own_relay: bool,
    /// Whether a relay that was typed is being tried.
    pub testing: bool,
    /// What this computer runs, such as `Windows 11`.
    pub system: String,
    pub usage: Usage,
    pub usage_by: usize,
    pub choose: Vec<Choose>,
    /// Hands what the screens ask for to the rest of the app. Without it, they only pretend, for tests and pictures.
    pub core: Option<Rc<dyn Fn(Cmd)>>,
    /// What to do once the system has asked who you are.
    pub pending: Option<Act>,
    /// Things that need an event of their own to happen in.
    pub wishes: Vec<Act>,
    /// The main window is closed, and Warble keeps running.
    pub hidden: bool,
    /// The main window is open, but minimized or all behind others.
    pub covered: bool,
    /// What is selected in the message box.
    pub selected: std::ops::Range<usize>,
    pub(crate) made: u32,
    pub(crate) picked: f64,
    /// The core, the sound card and the system. Without it, the screens only show themselves.
    pub(crate) live: Option<Box<Live>>,
}

impl Default for App {
    fn default() -> Self {
        let mut people = HashMap::new();
        people.insert(Id::from(ME), Person { on: true, ..Person::default() });
        Self {
            os: Os::here(),
            dark_system: false,
            calm_system: false,
            buttons: Buttons::default(),
            maximized: false,
            size: (1200.0, 800.0),
            told: false,
            now: 0.0,
            prefs: Prefs::default(),
            people,
            rooms: Vec::new(),
            chats: HashMap::new(),
            dms: Vec::new(),
            requests: Vec::new(),
            me: Me::default(),
            net: Net::Ok,
            voice: None,
            call: None,
            mute: false,
            deaf: false,
            mute_before: false,
            mic_blocked: false,
            lan_blocked: false,
            key_in_file: false,
            notes_blocked: false,
            talking_muted: false,
            slow: false,
            giving: false,
            missing: None,
            share: None,
            token: None,
            next_share: None,
            mirror: false,
            bands: [0.0; 5],
            view: View::App,
            cur: "home".into(),
            rail: false,
            narrow: false,
            folded: false,
            one: false,
            tuck: false,
            folds: HashMap::new(),
            folded_at: -1.0,
            panel: false,
            wide: false,
            cut_off: Vec::new(),
            watch: Vec::new(),
            just: HashSet::new(),
            drop: None,
            room_set: "".into(),
            tab: "profile",
            room_tab: "general",
            menu: None,
            menus: 0,
            toasts: Vec::new(),
            held: None,
            notices_from: None,
            toast: 0,
            note: String::new(),
            update: Update::default(),
            code_saved: false,
            code_here: true,
            opening: false,
            instead: Default::default(),
            code_later: false,
            asks: Vec::new(),
            dlg: None,
            seek: None,
            seek_keys: false,
            hit: None,
            unfolded: HashSet::new(),
            hover: None,
            playing: HashMap::new(),
            tube: None,
            clock: 0,
            clock_off: None,
            shown: SHOWN,
            far: 0,
            below: 0,
            above: false,
            near: HashSet::new(),
            nearer: false,
            fine: 1.0,
            files_over: false,
            sel: false,
            tools: false,
            caret: 0,
            hi: 0,
            shut: None,
            form: None,
            emoji_rows: 0,
            often: crate::emoji::OFTEN.iter().map(|e| (*e).to_owned()).collect(),
            back: false,
            request: None,
            listed: HashMap::new(),
            link_wrong: None,
            invite_links: HashMap::new(),
            invites: HashMap::new(),
            codes: HashMap::new(),
            safety: HashMap::new(),
            sources: Vec::new(),
            sources_old: false,
            no_stream_sound: false,
            talk_commands: false,
            desk_keys: None,
            tops: true,
            my_link: String::new(),
            link_waits: false,
            camera: None,
            no_camera: None,
            ringing: None,
            over_game: false,
            seed: crate::model::SecretWords::default(),
            locked: false,
            no_lock: false,
            card_fails: false,
            pointer_waits: false,
            lock_failed: false,
            link_words: crate::model::SecretWords::default(),
            link_minutes: 10,
            devices: Vec::new(),
            history_size: 0,
            quit: false,
            again: false,
            waiting: vec![],
            mics: Vec::new(),
            speakers: Vec::new(),
            mic_level: 0.0,
            mic_test: None,
            mic_heard: false,
            mic_since: 0.0,
            slid: false,
            away: HashMap::new(),
            chat_width: 0.0,
            pops: Vec::new(),
            full: None,
            large: None,
            missed: 0,
            unclicked: None,
            still: (0.0, false),
            panel_width: 404.0,
            grabbed: 0.0,
            sizes: HashMap::new(),
            tiles: HashMap::new(),
            grid: None,
            drop_stream: None,
            watch_quality: HashMap::new(),
            stream_volumes: HashMap::new(),
            opacity: 100,
            bots: Vec::new(),
            holder: None,
            bots_folder: String::new(),
            capture: None,
            find_member: String::new(),
            found: Vec::new(),
            filled: Filled::default(),
            step: Step::Start,
            spelled: HashMap::new(),
            helper: Help::No,
            admin: true,
            my_face: Portrait::Letter,
            typed: None,
            own_relay: false,
            testing: false,
            system: String::new(),
            usage: Usage::default(),
            usage_by: 0,
            choose: Vec::new(),
            core: None,
            pending: None,
            wishes: Vec::new(),
            hidden: false,
            covered: false,
            selected: 0..0,
            made: 0,
            picked: -1.0,
            live: None,
        }
    }
}

/// The conversation with a person.
pub fn dm(who: &str) -> Id {
    format!("@{who}").into()
}

impl App {
    // ---- looking things up ----

    pub fn person(&self, who: &str) -> &Person {
        thread_local!(static NOBODY: &'static Person = Box::leak(Box::new(Person { name: t!("Someone"), ..Person::default() })));
        self.people.get(who).unwrap_or_else(|| NOBODY.with(|n| *n))
    }

    pub fn edit(&mut self, who: &str) -> &mut Person {
        self.people.entry(who.into()).or_default()
    }

    pub fn name(&self, who: &str) -> String {
        self.person(who).name.clone()
    }

    /// Someone you know already whose name a stranger's could be mistaken for, everywhere or in a room, or you yourself.
    pub fn namesake(&self, stranger: &Id) -> Option<(Id, String)> {
        let name = warble_core::plain(&self.name(stranger));
        let nicks = self.rooms.iter().flat_map(|(_, r)| {
            let mine = std::iter::once((Id::from(ME), &r.nick));
            r.nicks.iter().map(|(u, n, _)| (u.clone(), n)).chain(mine)
        });
        let all = self.people.iter().map(|(u, p)| (u.clone(), &p.name)).chain(nicks);
        let mut all = all.filter(|(u, _)| u != stranger && !self.requests.contains(u));
        let found = all.find(|(_, n)| !name.is_empty() && warble_core::plain(n) == name);
        found.map(|(u, n)| (u, n.clone()))
    }

    /// Someone's name in a room, where they may have a different one.
    pub fn name_in(&self, who: &str, room: &str) -> String {
        match self.room(room) {
            Some(r) if who == ME && !r.nick.is_empty() => r.nick.clone(),
            Some(r) => {
                let nick = r.nicks.iter().find(|n| &*n.0 == who && !n.1.is_empty());
                nick.map_or_else(|| self.name(who), |n| n.1.clone())
            }
            None => self.name(who),
        }
    }

    /// When someone who isn't here now was last here.
    pub fn last_seen(&self, who: &str) -> String {
        let p = self.person(who);
        if p.seen.is_empty() { t!("Offline") } else { t!("Last seen {when}", when = p.seen) }
    }

    /// Someone's picture in a room.
    pub fn art_in(&self, who: &str, room: &str) -> &Art {
        let there = self.room(room).and_then(|r| r.nicks.iter().find(|n| &*n.0 == who));
        there.and_then(|n| n.2.as_ref()).unwrap_or(&self.person(who).art)
    }

    /// The name of someone in voice, in the room they are there in.
    pub fn name_here(&self, who: &str) -> String {
        self.name_in(who, self.room_here(who))
    }

    /// The room that someone is in voice in, or else yours. Streams can be watched from outside.
    pub fn room_here(&self, who: &str) -> &str {
        let there = self.rooms.iter().find(|(_, r)| r.voice.iter().any(|(_, l)| l.iter().any(|u| &**u == who)));
        there.map_or(self.voice_room(), |(id, _)| id)
    }

    /// The room you are in voice in, or nothing.
    pub fn voice_room(&self) -> &str {
        self.voice.as_ref().map_or("", |v| &v.room)
    }

    pub fn room(&self, id: &str) -> Option<&Room> {
        self.rooms.iter().find(|(r, _)| &**r == id).map(|(_, r)| r)
    }

    pub fn room_mut(&mut self, id: &str) -> Option<&mut Room> {
        self.rooms.iter_mut().find(|(r, _)| &**r == id).map(|(_, r)| r)
    }

    /// The person a conversation is with, if it is one.
    pub fn with(&self, chat: &str) -> Option<Id> {
        chat.strip_prefix('@').map(Id::from)
    }

    pub fn chat(&self, id: &str) -> Option<&Chat> {
        self.chats.get(id)
    }

    /// Nothing can be written here: you were removed, or it needs a newer Warble than this one.
    pub fn is_closed(&self, chat: &str) -> bool {
        self.room(chat).is_some_and(|r| r.out.is_some()) || self.chat(chat).is_some_and(|c| c.moved)
    }

    pub fn chat_mut(&mut self, id: &str) -> &mut Chat {
        self.chats.entry(id.into()).or_default()
    }

    pub fn unread(&self, id: &str) -> (u32, u32) {
        self.chats.get(id).map_or((0, 0), |c| (c.unread, c.at))
    }

    pub fn up(&self, who: &str) -> bool {
        who == ME || self.person(who).on
    }

    pub fn is_bot(&self, who: &str) -> bool {
        self.person(who).bot.is_some()
    }

    /// A person's own status line. It only shows while they are online.
    pub fn note_of(&self, who: &str) -> String {
        if who == ME {
            return self.me.note.clone();
        }
        let p = self.person(who);
        if self.net != Net::Off && p.on && !p.blocked { p.note.clone() } else { String::new() }
    }

    /// Where someone is in voice.
    pub fn in_voice(&self, who: &str) -> Option<Place> {
        self.rooms.iter().find_map(|(id, r)| {
            let (side, _) = r.voice.iter().find(|(_, l)| l.iter().any(|u| &**u == who))?;
            Some(Place { room: id.clone(), side: side.clone() })
        })
    }

    /// Whether you hear someone right now.
    pub fn talking(&self, who: &str) -> bool {
        let p = self.person(who);
        let quiet = if who == ME { self.mute || self.deaf || self.mic_blocked } else { p.mute || p.deaf };
        p.talk && !quiet && !p.hush && !p.lost && self.net == Net::Ok
    }

    /// Everyone in the same voice or call as you, you included.
    pub fn mates(&self) -> Vec<Id> {
        if let Some(c) = &self.call {
            return if c.since.is_some() { vec![c.with.clone(), ME.into()] } else { Vec::new() };
        }
        let Some(v) = &self.voice else { return Vec::new() };
        self.room(&v.room).map(|r| r.channel(&v.side).to_vec()).unwrap_or_default()
    }

    /// Whether you were in this room before and wait to be let in again.
    pub fn comes_back(&self, room: &str) -> bool {
        self.waits_for(room).is_some() && self.room(room).is_some_and(|r| r.out.is_some())
    }

    /// The rooms you wait for, apart from those that have a line of their own already.
    pub fn waits_in_line(&self) -> impl Iterator<Item = &Waiting> {
        self.waiting.iter().filter(|w| !self.comes_back(&w.id))
    }

    pub fn anyone_talking(&self) -> bool {
        self.mates().iter().any(|u| self.talking(u))
    }

    /// Who is live in a room, or in the call that belongs to a chat, apart from you.
    pub fn live(&self, chat: &str) -> Vec<Id> {
        let live = |u: &&Id| &***u != ME && !self.person(u).blocked && self.person(u).stream.is_some();
        match (self.room(chat), &self.call) {
            (Some(r), _) => r.talkers().filter(live).cloned().collect(),
            (None, Some(c)) if c.since.is_some() && *dm(&c.with) == *chat => {
                Some(&c.with).filter(live).cloned().into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    /// What a chat is called: the room, or the person.
    pub fn title_of(&self, chat: &str) -> Option<String> {
        self.room(chat).map(|r| r.name.clone()).or_else(|| self.with(chat).map(|u| self.name(&u)))
    }

    pub fn stream(&self, who: &str) -> Option<&Stream> {
        self.person(who).stream.as_ref()
    }

    pub fn role(&self, room: &str, who: &str) -> Option<Role> {
        self.room(room)?.role(who)
    }

    /// Whether you are an admin of a room.
    pub fn admin(&self, room: &str) -> bool {
        self.role(room, ME).is_some_and(|r| r > Role::Member)
    }

    pub fn here(&self, room: &str, side: &str) -> bool {
        self.voice.as_ref().is_some_and(|v| &*v.room == room && &*v.side == side)
    }

    /// Whether your own stream is on.
    pub fn streams(&self) -> bool {
        self.share.as_ref().is_some_and(|s| !s.asking)
    }

    /// Whether the main window shows something that nobody who watches this screen may see. The window is hidden from
    /// captures for that long where the system can do that, and Warble's own stream stands still.
    pub fn shows_secret(&self) -> bool {
        self.dlg.as_ref().is_some_and(Dlg::is_secret)
            || self.view == View::Setup && matches!(self.step, Step::Words | Step::Code | Step::Backup)
    }

    /// Whether the system can lock the identity by itself: with Windows Hello, or with Touch ID.
    pub fn has_lock(&self) -> bool {
        self.os != Os::Linux && !self.no_lock
    }

    /// Whether nothing moves that doesn't have to.
    pub fn calm(&self) -> bool {
        self.prefs.calm || !self.prefs.calm_set && self.calm_system
    }

    pub fn dark(&self) -> bool {
        self.prefs.theme == Theme::Dark || (self.prefs.theme == Theme::System && self.dark_system)
    }

    /// A shortcut the way this system writes it.
    pub fn keys(&self, combo: &str) -> String {
        if self.os != Os::Mac {
            return combo.to_owned();
        }
        combo
            .replace("Ctrl+Shift+", "⇧⌘")
            .replace("Ctrl+", "⌘")
            .replace("Alt+", "⌥")
            .replace("Shift+", "⇧")
            .replace("Enter", "↩")
    }

    // ---- menus, windows and messages in the corner ----

    pub fn open(&mut self, cx: &Cx, what: Popup, o: Open) {
        self.open_named(cx, what, o, String::new());
    }

    pub fn open_named(&mut self, cx: &Cx, what: Popup, o: Open, label: String) {
        let of = o.from.map_or(cx.rect, |c| cx.near(c));
        let at = if cx.context {
            Anchor::Below { of: Rect::new(cx.pointer.x, cx.pointer.y, 0.0, 0.0), gap: 0.0, end: false }
        } else if o.side {
            Anchor::Beside { of, gap: 16.0, middle: false }
        } else if o.up {
            Anchor::Above { of, gap: 6.0 + o.gap, end: o.right }
        } else {
            Anchor::Below { of, gap: 6.0, end: o.right }
        };
        self.menus += 1;
        let main = cx.win.is_empty() || &*cx.win == "main";
        let (win, serial) = (if main { "main".into() } else { cx.win.clone() }, self.menus);
        // What opens from a menu takes its place, and still belongs to what that one was opened from.
        let inside = cx.boxes.iter().any(|(k, _)| k.contains(&warble_ui::css::atom("menu")));
        let by = self.menu.as_ref().filter(|_| inside).map_or(cx.id, |m| m.by);
        let (room, width, sub) = (cx.window.y, o.width, Vec::new());
        self.menu = Some(Menu { win, room, at, width, label, what, by, sub, serial });
        self.note.clone_from(&self.me.note);
    }

    pub fn items(&mut self, cx: &Cx, items: Vec<Item>, o: Open) {
        // A menu is called like what it belongs to.
        let mut name: String = cx.name.trim().chars().take(60).collect();
        if name.len() < cx.name.trim().len() {
            name.push('…');
        }
        self.open_named(cx, Popup::Items(items), o, name);
    }

    pub fn toast(&mut self, text: impl Into<String>) -> &mut Toast {
        self.toast += 1;
        if self.toasts.len() > 2 {
            self.toasts.remove(0);
        }
        let until = Some(self.now + 4.2);
        let t = Toast {
            id: self.toast,
            text: text.into(),
            more: String::new(),
            icon: None,
            bad: false,
            until,
            button: None,
            not_in: None,
        };
        self.toasts.push(t);
        let last = self.toasts.len() - 1;
        &mut self.toasts[last]
    }

    /// Something went wrong. Nobody waits for such a line, so it stays for longer.
    pub fn fault(&mut self, text: impl Into<String>) -> &mut Toast {
        let until = Some(self.now + 8.0);
        let t = self.toast(text);
        (t.icon, t.until) = (Some("circle-alert"), until);
        t
    }

    /// Says why you aren't in a room. It stays, because you may have waited for long and be somewhere else by now.
    pub fn didnt_join(&mut self, room: &Id, why: String) {
        let t = self.toast(why);
        (t.icon, t.until, t.not_in) = (Some("link"), None, Some(room.clone()));
    }

    /// Once the next try begins or you are in, what was wrong with this room before says nothing any more.
    pub fn joins_anew(&mut self, room: &Id) {
        self.toasts.retain(|t| t.not_in.as_ref() != Some(room));
    }

    /// Says why something didn't work. When the same is in the way of one thing after the other, that is said once.
    pub fn didnt_work(&mut self, why: String) {
        let until = Some(self.now + 8.0);
        match self.toasts.iter_mut().find(|t| t.text == why) {
            Some(t) => t.until = until,
            None => {
                self.fault(why);
            }
        }
    }

    /// Notes go away by themselves, but not while someone is at one of them, such as on the way to its button.
    pub fn old_toasts(&mut self) -> bool {
        let (now, held, had) = (self.now, self.held, self.toasts.len());
        for t in self.toasts.iter_mut().filter(|t| Some(t.id) == held) {
            t.until = t.until.map(|t| t.max(now + 2.0));
        }
        self.toasts.retain(|t| t.until.is_none_or(|t| t > now));
        self.toasts.len() != had
    }

    pub fn untoast(&mut self, id: u32) {
        self.toasts.retain(|t| t.id != id);
    }

    // ---- going places ----

    pub fn go(&mut self, id: &Id) {
        // A room that was unfolded stays unfolded, so nothing in the sidebar moves under the pointer.
        if self.room(&self.cur).is_some() {
            self.folds.entry(self.cur.clone()).or_insert(true);
        }
        if std::mem::replace(&mut self.view, View::App) != View::App {
            // Coming back from the settings leads to where the chat was. Whoever opens a chat wants to see what is new.
            self.asks.push(Ask::ScrollEnd("messages".into()));
        }
        if self.one || *id != self.cur {
            self.panel = !self.one && self.panel && self.watch.iter().any(|u| !self.popped(u));
        }
        if *id != self.cur {
            self.near.clear();
            (self.shown, self.seek) = (SHOWN, None);
            (self.far, self.below, self.above) = (0, 0, false);
            // Whoever comes back to the chat that is left here wants to see its end, not where a jump had led.
            if self.chat(&self.cur).is_some_and(|c| c.later || c.msgs.len() > SHOWN) {
                self.send(Cmd::Newest(self.cur.clone()));
            }
            // The message box comes with the text that was left in it.
            self.caret = self.chat(id).map_or(0, |c| c.draft.len());
            self.selected = self.caret..self.caret;
        }
        self.cur = id.clone();
        self.asks.push(Ask::Show(format!("chat {id}")));
        self.newest(id);
        self.wide = false;
        self.menu = None;
        self.form = None;
        self.request = None;
        if let Some(c) = self.chats.get_mut(id) {
            (c.unread, c.at) = (0, 0);
        }
        if self.dlg.is_none() {
            // Whoever was changing a message goes on with that.
            let edits = self.chats.get(id).is_some_and(|c| c.edit.is_some());
            self.asks.push(Ask::Focus(if edits { "edit" } else { "composer" }.into(), false));
        }
        self.left_menu();
    }

    /// A file of a message comes close to what is on the screen, or goes away from there.
    pub fn close_by(&mut self, at: FileAt, close: bool) {
        if close {
            self.nearer |= self.near.insert(at);
        } else {
            self.near.remove(&at);
        }
    }

    /// In a narrow window the sidebar opens over the chat, and closes once something is picked.
    fn left_menu(&mut self) {
        if self.narrow {
            self.rail = true;
        }
    }

    pub fn home(&self) -> Id {
        self.rooms.first().map_or_else(|| "home".into(), |(id, _)| id.clone())
    }

    pub fn dm(&mut self, who: &Id) {
        if !self.dms.contains(who) {
            self.dms.insert(0, who.clone());
        }
        let id = dm(who);
        self.chats.entry(id.clone()).or_default();
        self.go(&id);
    }

    pub fn settings(&mut self, tab: &'static str) {
        self.view = View::Settings;
        self.tab = tab;
        self.asks.push(Ask::Show(format!("tab-{tab}")));
        self.menu = None;
        self.left_menu();
    }

    pub fn room_settings(&mut self, tab: &'static str, room: &Id) {
        self.view = View::Room;
        self.room_tab = tab;
        self.room_set = room.clone();
        self.asks.push(Ask::Show(format!("tab-{tab}")));
        self.menu = None;
        self.left_menu();
    }

    /// Follows the size of the window: folds the sidebar when it gets narrow, and lets chat and streams take turns.
    pub fn fit(&mut self, size: (f32, f32)) {
        let was = self.narrow;
        self.arrange(size);
        // What stands there doesn't jump when something else opens or closes, unless the window itself has another shape.
        if was != self.narrow || self.toasts.is_empty() && self.ringing.is_none() {
            self.notices_from = None;
        }
        if !self.toasts.is_empty() || self.ringing.is_some() {
            self.notices_from.get_or_insert(self.covered());
        }
    }

    fn arrange(&mut self, size: (f32, f32)) {
        // What a menu belongs to goes somewhere else with the edges of the window.
        if size != self.size && self.menu.as_ref().is_some_and(|m| &*m.win == "main") {
            self.menu = None;
        }
        self.size = size;
        if self.view == View::Setup {
            return;
        }
        let narrow = size.0 < 680.0;
        if narrow && !self.narrow && !self.rail {
            self.rail = true;
            self.folded = true;
        }
        if !narrow && self.narrow {
            if self.folded {
                self.rail = false;
            }
            self.folded = false;
        }
        self.narrow = narrow;
        let side = if narrow || self.rail { 52.0 } else { 264.0 };
        let one = size.0 - side < 620.0;
        if one != self.one {
            self.one = one;
            if !one && self.tuck {
                self.tuck = false;
                self.panel = self.watch.iter().any(|u| !self.popped(u));
            }
        }
    }

    /// Clicking a room opens it and shows who is in it. Clicking the open room folds it, and again unfolds it. A second
    /// click right after the first is ignored, so the list never closes and reopens in a blink.
    pub fn look(&mut self, room: &Id, now: f64) {
        if now - self.folded_at < 0.25 {
            return;
        }
        self.folded_at = now;
        let open = self.cur == *room && self.view == View::App;
        if !open || self.wide {
            self.go(room);
            self.folds.insert(room.clone(), true);
        } else if self.room(room).is_some_and(|r| r.talkers().next().is_some()) {
            self.folds.insert(room.clone(), !self.unfolded(room));
        }
    }

    pub fn unfolded(&self, room: &Id) -> bool {
        let there = self.room(room).is_some_and(|r| r.talkers().next().is_some());
        there && self.folds.get(room).copied().unwrap_or(self.cur == *room && self.view == View::App)
    }

    // ---- voice ----

    /// Takes someone out of voice. A side room that is now empty closes.
    fn without(&mut self, who: &str) {
        for (_, r) in &mut self.rooms {
            for (_, l) in &mut r.voice {
                l.retain(|u| &**u != who);
            }
            r.voice.retain(|(n, l)| n.is_empty() || !l.is_empty());
        }
    }

    fn put(&mut self, who: &Id, room: &str, side: &Id) {
        self.without(who);
        if let Some(r) = self.room_mut(room) {
            match r.voice.iter_mut().find(|(n, _)| n == side) {
                Some((_, l)) => l.push(who.clone()),
                None => r.voice.push((side.clone(), vec![who.clone()])),
            }
        }
    }

    pub fn join(&mut self, room: &Id, side: &Id) {
        if self.room(room).is_none() || self.is_closed(room) || self.here(room, side) {
            return;
        }
        if self.voice.as_ref().is_none_or(|v| v.room != *room) {
            self.share = None;
        }
        let new = self.voice.is_none();
        self.put(&ME.into(), room, side);
        self.voice = Some(Place { room: room.clone(), side: side.clone() });
        self.call = None;
        self.folds.insert(room.clone(), true);
        self.talking_muted = false;
        if new {
            self.check_talk_key();
        }
    }

    pub fn move_to(&mut self, who: &Id, room: &Id, side: &Id) {
        if &**who == ME {
            return self.join(room, side);
        }
        self.put(who, room, side);
        self.send(Cmd::Move { room: room.clone(), who: who.clone(), side: side.clone() });
    }

    pub fn leave(&mut self) {
        self.without(ME);
        self.hush_all();
        self.voice = None;
        self.call = None;
        self.share = None;
        self.slow = false;
        self.talking_muted = false;
        self.cut_off.clear();
    }

    /// Nobody talks as far as you know. Only a call you are in can tell.
    pub fn hush_all(&mut self) {
        self.people.values_mut().for_each(|p| p.talk = false);
    }

    pub fn toggle_mute(&mut self) {
        self.mute = !(self.mute || self.deaf);
        self.deaf = false;
        self.talking_muted = false;
    }

    pub fn toggle_deaf(&mut self) {
        self.deaf = !self.deaf;
        if self.deaf {
            self.mute_before = self.mute;
        } else {
            self.mute = self.mute_before;
        }
        self.talking_muted = false;
    }

    pub fn call(&mut self, who: &Id) {
        if !self.person(who).on || self.call.as_ref().is_some_and(|c| c.with == *who) {
            return;
        }
        self.leave();
        self.unwatch(who);
        self.call = Some(Call { with: who.clone(), since: None });
        self.go(&dm(who));
    }

    // ---- streams ----

    pub fn watch(&mut self, who: &Id) {
        if !self.watch.contains(who) {
            self.watch.push(who.clone());
        }
        let popped = self.popped(who);
        match &mut self.grid {
            Some(g) if !g.order.contains(who) => g.order.push(who.clone()),
            Some(_) => {}
            None => self.panel |= !popped,
        }
        self.menu = None;
    }

    pub fn popped(&self, who: &Id) -> bool {
        self.pops.iter().any(|(u, _)| u == who)
    }

    pub fn unwatch(&mut self, who: &Id) {
        self.watch.retain(|u| u != who);
        self.pops.retain(|(u, _)| u != who);
        if let Some(g) = self.grid.as_mut().filter(|g| g.focus.as_ref() == Some(who)) {
            g.focus = None;
        }
        for x in [&mut self.full, &mut self.large] {
            x.take_if(|u| u == who);
        }
        self.wide = self.wide && !self.watch.is_empty();
    }

    /// Closing the panel stops what was playing in it. Streams in windows of their own carry on.
    pub fn close_panel(&mut self) {
        self.panel = false;
        self.wide = false;
        let pops = &self.pops;
        self.watch.retain(|u| pops.iter().any(|(p, _)| p == u));
    }

    pub fn toggle_panel(&mut self) {
        if !self.panel {
            self.panel = true;
            self.tuck = false;
        } else if self.one {
            self.panel = false;
            self.tuck = true;
        } else {
            self.close_panel();
        }
    }

    // ---- people ----

    /// Blocking hides someone everywhere on your side. They aren't told.
    pub fn block(&mut self, who: &Id) {
        let p = self.edit(who);
        p.blocked = true;
        let name = p.name.clone();
        self.unlist(who, true);
        self.menu = None;
        self.send(Cmd::Block { who: who.clone(), yes: true });
        let u = who.clone();
        self.toast(t!("{name} is blocked", name = name)).button =
            Some((t!("Undo"), act(move |a, _| a.unblock(&u, true))));
    }

    /// Takes someone's chat out of the sidebar, or brings it back.
    pub fn unlist(&mut self, who: &Id, yes: bool) {
        if yes {
            self.listed.insert(who.clone(), self.dms.contains(who));
            self.dms.retain(|u| u != who);
            self.requests.retain(|u| u != who);
            self.unwatch(who);
            if self.cur == dm(who) || &*self.cur == "req" && self.requests.is_empty() {
                self.go(&self.home());
            }
        } else if self.listed.remove(who) == Some(true) && !self.dms.contains(who) {
            self.dms.push(who.clone());
        }
    }

    pub fn unblock(&mut self, who: &Id, quiet: bool) {
        let p = self.edit(who);
        p.blocked = false;
        let name = p.name.clone();
        self.unlist(who, false);
        self.menu = None;
        self.send(Cmd::Block { who: who.clone(), yes: false });
        if !quiet {
            self.toast(t!("{name} is unblocked", name = name));
        }
    }

    pub fn save_note(&mut self, note: &str, close: bool) {
        note.trim().clone_into(&mut self.me.note);
        self.note.clone_from(&self.me.note);
        if self.me.note.is_empty() {
            self.me.clear.clear();
        }
        if close {
            self.menu = None;
        }
    }
}
