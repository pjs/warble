// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The shortcuts that work in any app.

use warble_keys::{Combo, Heard, by_desktop};
use warble_ui::window::Waker;

use super::{News, tell};
use crate::app::Prefs;
use crate::live::Wake;

/// The ones that work everywhere. The others only do while Warble is in front, so that no other app loses them.
const EVERYWHERE: [&str; 4] = ["Push to talk", "Talk to the room", "Mute", "Deafen"];

pub struct Keys(warble_keys::Keys);

/// A shortcut that is watched everywhere, and whether it does something right now.
fn wanted(p: &Prefs, name: &str) -> (String, bool) {
    let k = p.keys.iter().find(|k| k.0 == name).map(|k| k.1.clone()).unwrap_or_default();
    // Without it, nobody waits for the talk key.
    let on = name != EVERYWHERE[0] || p.push;
    (if by_desktop() && Combo::read(&k).is_mouse() { String::new() } else { k }, on)
}

/// Whether the system may ask about the shortcuts. Nobody is asked about the usual ones, which few people know of.
pub fn may_ask(p: &Prefs) -> bool {
    let usual = Prefs::default();
    let chosen = EVERYWHERE.iter().any(|n| {
        let (now, on) = wanted(p, n);
        on && now != wanted(&usual, n).0
    });
    p.push || p.ask_desk || chosen
}

impl Keys {
    pub fn start(wake: Waker<Wake>) -> Self {
        Self(warble_keys::Keys::start(move |h| {
            let n = match h {
                Heard::Key(i, down) => News::Key(EVERYWHERE.get(i).copied().unwrap_or_default(), down),
                Heard::Pressed(k) => News::Pressed(k),
                Heard::Nothing => News::NoKeys,
                Heard::Given { keys, opens } => {
                    let name = |i: usize| EVERYWHERE.get(i).copied().unwrap_or_default();
                    News::Given(keys.into_iter().map(|(i, k)| (name(i), k)).collect(), opens)
                }
                Heard::Hidden(game, program) => News::Hidden(game, program),
                Heard::Helper(h) => News::Helper(h),
            };
            tell(&wake, n);
        }))
    }

    pub fn set(&mut self, p: &Prefs) {
        self.0.set(&EVERYWHERE.map(|n| wanted(p, n)), may_ask(p));
    }

    pub fn busy(&mut self, in_voice: bool) {
        self.0.on(in_voice);
    }

    /// A shortcut is being recorded in the settings.
    pub fn record(&mut self, on: bool) {
        self.0.record(on);
    }

    pub fn ask_again(&mut self) {
        self.0.ask_again();
    }

    pub fn open_desktop(&mut self) {
        self.0.open_desktop();
    }

    pub fn install_helper(&mut self) {
        self.0.install_helper();
    }

    pub fn remove_helper(&mut self) {
        self.0.remove_helper();
    }

    pub fn helper_changed(&mut self) {
        self.0.helper_changed();
    }
}
