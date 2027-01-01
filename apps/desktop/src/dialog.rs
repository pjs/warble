// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The windows that open over the app, and what is filled in on each.

use crate::app::{Act, App, Place};
use crate::model::{Id, Portrait, Secret, SecretWords, Source};
use crate::t;

/// What the search shows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Find {
    #[default]
    All,
    Messages,
    Files,
    Links,
}

#[derive(Clone, Default)]
pub struct Search {
    pub text: String,
    /// The line that is picked.
    pub at: usize,
    /// The only chat to look in.
    pub one: Option<Id>,
    pub kind: Find,
}

/// A room you have an invite to but are not in yet. The link itself only says what it is called and who sent it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Door {
    pub link: String,
    /// The room it leads to.
    pub id: String,
    pub room: String,
    pub by: String,
}

/// What a code is scanned for.
#[derive(Clone, Debug, PartialEq)]
pub enum Scan {
    /// Someone's link, to write to them.
    Link,
    /// The safety number of someone.
    Safety(Id),
    /// The code another device of yours shows.
    Device,
}

#[derive(Clone, Default)]
pub struct NewBot {
    pub step: u8,
    pub name: String,
    /// It runs on another computer.
    pub away: bool,
    pub language: usize,
    pub rooms: Vec<Id>,
    /// What the other computer has to be told.
    pub code: Secret,
    /// The computer that used the code, and what it is.
    pub host: String,
    pub host_about: String,
}

#[derive(Clone)]
pub enum Dlg {
    Search(Search),
    New {
        join: bool,
        name: String,
        icon: Portrait,
        link: String,
    },
    /// The step is 0 to choose a name, 1 while looking for someone, and 2 once the invite turns out to be off.
    JoinAs {
        door: Door,
        name: String,
        face: Portrait,
        step: u8,
    },
    /// It keeps what it shows, because it stays until the room can be opened.
    Waiting {
        id: Id,
        room: String,
        names: Vec<String>,
        admin: bool,
    },
    Invite {
        room: Id,
        history: bool,
        all: bool,
        fresh: bool,
    },
    Side {
        room: Id,
        side: Option<Id>,
        name: String,
    },
    Switch(Place),
    SwitchCall {
        who: Id,
    },
    Nick {
        room: Id,
        name: String,
        face: Portrait,
    },
    Code {
        room: Id,
    },
    Unlock {
        room: Id,
        who: Id,
        msg: Id,
    },
    Leave {
        room: Id,
        delete: bool,
        own: bool,
    },
    LeaveOwn {
        room: Id,
    },
    Hand {
        room: Id,
        who: Option<Id>,
        words: Option<SecretWords>,
        /// The words were the wrong ones.
        bad: bool,
    },
    Remove {
        who: Id,
        room: Id,
        clear: bool,
        since: usize,
        too: Vec<Id>,
    },
    Block {
        who: Id,
    },
    DeleteMessage {
        chat: Id,
        msg: Id,
    },
    DeleteRoom {
        room: Id,
    },
    Image {
        chat: Id,
        msg: Id,
        at: usize,
    },
    Share {
        kind: Source,
        at: usize,
        sound: bool,
        quality: usize,
    },
    /// A Mac asks once before any app may see the screen.
    ScreenBlocked,
    MicBlocked,
    /// This desktop has no way for an app to get shortcuts.
    TalkCommands,
    /// The game that hides the talk key: what its window says, and which program it is.
    TalkHelper {
        game: Option<(Option<String>, String)>,
    },
    NewDm {
        text: String,
    },
    MyLink {
        ask: bool,
    },
    Verify {
        who: Id,
        qr: bool,
    },
    Scan(Scan),
    /// The step is 0 for the words, 1 for the check, and 2 for the lock.
    Recovery {
        step: u8,
        words: [Secret; 3],
        pass: Secret,
        back: Option<Box<Dlg>>,
    },
    /// The step is 0 for the code, 1 for the digits, and 2 if they were wrong.
    LinkDevice {
        step: u8,
        words: bool,
        digits: String,
    },
    RemoveDevice {
        id: Id,
    },
    Reset {
        words: SecretWords,
    },
    Address,
    Export {
        history: bool,
        pass: Option<Secret>,
        see: bool,
    },
    Import {
        path: std::path::PathBuf,
        size: u64,
        saved: String,
        locked: bool,
        pass: Secret,
        bad: bool,
    },
    /// Asks for the passphrase where the system has no prompt of its own.
    Lock {
        why: String,
        pass: Secret,
        bad: bool,
        then: Act,
        back: Option<Box<Dlg>>,
    },
    NewEmoji {
        room: Id,
        name: String,
        face: Portrait,
    },
    OldWarble {
        room: Id,
    },
    Quit,
    NewBot(NewBot),
    BotOn {
        id: Id,
        rooms: Vec<Id>,
    },
    BotRooms {
        id: Id,
        rooms: Vec<Id>,
    },
    BotName {
        id: Id,
        name: String,
    },
    BotLog {
        id: Id,
    },
    BotGone {
        id: Id,
    },
    RunAs,
    StopBeingBot,
}

impl Dlg {
    pub fn new_room() -> Self {
        Self::New { join: false, name: String::new(), icon: Portrait::Preset("flame"), link: String::new() }
    }

    pub fn join_room() -> Self {
        Self::New { join: true, name: String::new(), icon: Portrait::Preset("flame"), link: String::new() }
    }

    pub fn new_dm() -> Self {
        Self::NewDm { text: String::new() }
    }

    pub fn verify(who: &Id) -> Self {
        Self::Verify { who: who.clone(), qr: false }
    }

    pub fn remove(who: &Id, room: &Id) -> Self {
        Self::Remove { who: who.clone(), room: room.clone(), clear: false, since: 1, too: Vec::new() }
    }

    pub fn remove_and_clear(who: &Id, room: &Id) -> Self {
        Self::Remove { who: who.clone(), room: room.clone(), clear: true, since: 0, too: Vec::new() }
    }

    pub fn leave(room: &Id) -> Self {
        Self::Leave { room: room.clone(), delete: false, own: false }
    }

    pub fn recovery(back: Option<Self>) -> Self {
        Self::Recovery { step: 0, words: Default::default(), pass: Secret::default(), back: back.map(Box::new) }
    }

    pub fn link() -> Self {
        Self::LinkDevice { step: 0, words: false, digits: String::new() }
    }

    /// The names of the ways a stream can look.
    pub fn qualities() -> [(String, String); 4] {
        [
            (t!("Auto"), t!("Fits each friend’s connection")),
            (t!("Smooth"), t!("Best for fast games")),
            (t!("Sharp"), t!("Best for text and code")),
            (t!("Source"), t!("Everything your screen shows")),
        ]
    }

    /// Whether it shows something that would let others in as you: a recovery code, a link code, or a passphrase.
    pub fn is_secret(&self) -> bool {
        matches!(
            self,
            Self::Recovery { .. }
                | Self::Import { locked: false, .. }
                | Self::LinkDevice { step: 0 | 1, .. }
                | Self::Hand { words: Some(_), .. }
                | Self::Reset { .. }
                | Self::Export { see: true, .. }
        )
    }

    /// Whether it opens with the keyboard in a field.
    pub fn types(&self) -> bool {
        matches!(
            self,
            Self::Search(_)
                | Self::New { .. }
                | Self::JoinAs { .. }
                | Self::Side { .. }
                | Self::Nick { .. }
                | Self::NewDm { .. }
                | Self::LinkDevice { step: 1, .. }
                | Self::Recovery { step: 1.., .. }
                | Self::Import { .. }
                | Self::Lock { .. }
                | Self::NewEmoji { .. }
                | Self::BotName { .. }
                | Self::NewBot(NewBot { step: 0, .. })
                | Self::Reset { .. }
                | Self::Hand { words: Some(_), .. }
        )
    }

    /// Tells one dialog from the next, so that the next one opens in the middle again.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Search(_) => "search",
            Self::New { .. } => "new",
            Self::JoinAs { .. } => "join",
            Self::Waiting { .. } => "waiting",
            Self::Invite { .. } => "invite",
            Self::Side { .. } => "side",
            Self::Switch(_) => "switch",
            Self::SwitchCall { .. } => "switch-call",
            Self::Nick { .. } => "nick",
            Self::Code { .. } => "code",
            Self::Unlock { .. } => "unlock",
            Self::Leave { .. } => "leave",
            Self::LeaveOwn { .. } => "leave-own",
            Self::Hand { .. } => "hand",
            Self::Remove { .. } => "remove",
            Self::Block { .. } => "block",
            Self::DeleteMessage { .. } => "delete-message",
            Self::DeleteRoom { .. } => "delete-room",
            Self::Image { .. } => "image",
            Self::Share { .. } => "share",
            Self::ScreenBlocked => "screen",
            Self::MicBlocked => "mic",
            Self::TalkCommands => "talk-commands",
            Self::TalkHelper { .. } => "talk-helper",
            Self::NewDm { .. } => "new-dm",
            Self::MyLink { .. } => "my-link",
            Self::Verify { .. } => "verify",
            Self::Scan(_) => "scan",
            Self::Recovery { .. } => "recovery",
            Self::LinkDevice { .. } => "link-device",
            Self::RemoveDevice { .. } => "remove-device",
            Self::Reset { .. } => "reset",
            Self::Address => "address",
            Self::Export { .. } => "export",
            Self::Import { .. } => "import",
            Self::Lock { .. } => "lock",
            Self::NewEmoji { .. } => "new-emoji",
            Self::OldWarble { .. } => "old",
            Self::Quit => "quit",
            Self::NewBot(_) => "new-bot",
            Self::BotOn { .. } => "bot-on",
            Self::BotRooms { .. } => "bot-rooms",
            Self::BotName { .. } => "bot-name",
            Self::BotLog { .. } => "bot-log",
            Self::BotGone { .. } => "bot-gone",
            Self::RunAs => "run-as",
            Self::StopBeingBot => "stop-bot",
        }
    }
}

/// How far back to clear what someone sent, and that many milliseconds.
pub fn since() -> [(String, Option<i64>); 4] {
    const HOUR: i64 = 3_600_000;
    [
        (t!("The last hour"), Some(HOUR)),
        (t!("Today"), Some(24 * HOUR)),
        (t!("The last 7 days"), Some(7 * 24 * HOUR)),
        (t!("Everything"), None),
    ]
}

/// Changes what is filled in on the dialog that is open.
#[macro_export]
macro_rules! dlg {
    ($a:expr, $p:pat => $e:expr) => {
        if let Some($p) = &mut $a.dlg {
            $e;
        }
    };
}

impl App {
    /// Opens a dialog.
    pub fn ask(&mut self, c: &mut warble_ui::Cx, what: Dlg) {
        self.menu = None;
        self.wants(&what);
        c.focus(if what.types() { "first" } else { "dialog" });
        self.dlg = Some(what);
    }

    pub fn shut(&mut self) {
        // They knew the words, so the code is saved, also without the lock that comes last.
        if matches!(self.dlg, Some(Dlg::Recovery { step: 2, .. })) {
            self.send(crate::cmd::Cmd::SeedSaved(None));
            return self.done_recovery();
        }
        if matches!(self.dlg, Some(Dlg::JoinAs { .. })) {
            self.send(crate::cmd::Cmd::HoldInvite(None));
        }
        // However it's closed, whoever waits at the other end hears that nothing comes of it.
        match &self.dlg {
            Some(Dlg::LinkDevice { .. } | Dlg::NewBot(NewBot { step: 2, .. })) => {
                self.send(crate::cmd::Cmd::StopLinking);
            }
            Some(Dlg::NewBot(NewBot { step: 3, .. })) => {
                self.send(crate::cmd::Cmd::AllowBot(false));
            }
            _ => {}
        }
        self.dlg = None;
    }
}
