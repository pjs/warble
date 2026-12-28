// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What happens when something on the screen is used.

mod chat;
mod keys;
mod rooms;
mod streams;
mod you;

use warble_ui::Cx;

use crate::app::{Act, App, Os, act};
use crate::cmd::Cmd;
use crate::dialog::Dlg;
use crate::t;

impl App {
    /// Hands something to the rest of the app. Returns false where there is nobody to do it, as in tests and pictures.
    pub fn send(&self, what: Cmd) -> bool {
        match &self.core {
            Some(f) => {
                f(what);
                true
            }
            None => false,
        }
    }

    /// Changes a preference and keeps it.
    pub fn set(&mut self, f: impl FnOnce(&mut crate::app::Prefs)) {
        let was = self.prefs.clone();
        f(&mut self.prefs);
        if self.prefs != was {
            self.send(Cmd::Prefs(Box::new(self.prefs.clone())));
        }
    }

    /// Asks for what a dialog shows before it opens.
    pub fn wants(&mut self, what: &Dlg) {
        match what {
            Dlg::Search(s) => {
                self.found.clear();
                self.send(Cmd::Search { text: s.text.clone(), chat: s.one.clone() });
            }
            Dlg::Invite { room, history, .. } => {
                if !self.invite_links.contains_key(&(room.clone(), *history)) {
                    self.send(Cmd::Invite { room: room.clone(), history: *history });
                }
                self.send(Cmd::Invites(room.clone()));
            }
            Dlg::Code { room } => {
                self.send(Cmd::RoomCode(room.clone()));
            }
            Dlg::Share { .. } => {
                self.send(Cmd::Sources);
            }
            Dlg::MyLink { .. } => {
                self.send(Cmd::MyLink);
            }
            Dlg::Verify { who, .. } => {
                self.send(Cmd::SafetyNumber(who.clone()));
            }
            Dlg::Scan(_) => {
                self.camera_blocked = false;
                self.send(Cmd::Camera(true));
            }
            Dlg::Recovery { step: 0, .. } => {
                self.send(Cmd::Seed);
            }
            Dlg::LinkDevice { step: 0, .. } => {
                self.send(Cmd::LinkOther);
            }
            Dlg::Export { .. } => {
                self.send(Cmd::Weigh);
            }
            _ => {}
        }
    }

    /// The system asks who you are before anything that could let someone else become you. Chat, calls and joining rooms
    /// never ask.
    pub fn lock(&mut self, c: &mut Cx, why: String, then: impl Fn(&mut Self, &mut Cx) + 'static) {
        let then = act(then);
        // Windows and macOS have a prompt of their own. On Linux it is the passphrase you chose.
        if self.os == Os::Linux && self.locked {
            let back = self.dlg.take().map(Box::new);
            c.focus("first");
            self.dlg = Some(Dlg::Lock { why, pass: String::new(), bad: false, then, back });
        } else if self.send(Cmd::Unlock(why)) {
            self.pending = Some(then);
        } else {
            then(self, c);
        }
    }

    pub fn try_unlock(&mut self, c: &mut Cx) {
        let Some(Dlg::Lock { pass, .. }) = &self.dlg else { return };
        if pass.trim().is_empty() {
            return;
        }
        if !self.send(Cmd::Unlock(pass.clone())) {
            self.unlocked(c, true);
        }
    }

    /// The answer to a lock: it was you, or it was not.
    pub fn unlocked(&mut self, c: &mut Cx, yes: bool) {
        if let Some(Dlg::Lock { bad, .. }) = &mut self.dlg {
            if !yes {
                *bad = true;
                c.ask(warble_ui::Ask::Focus("first".into(), true));
                return;
            }
        }
        let then: Option<Act> = match self.dlg.take() {
            Some(Dlg::Lock { then, back, .. }) => {
                self.dlg = back.map(|b| *b);
                Some(then)
            }
            d => {
                self.dlg = d;
                self.pending.take()
            }
        };
        if let Some(f) = then.filter(|_| yes) {
            f(self, c);
        }
    }

    pub fn back_from_lock(&mut self, _: &mut Cx) {
        if let Some(Dlg::Lock { back, .. }) = self.dlg.take() {
            self.dlg = back.map(|b| *b);
        }
    }

    /// Opens a link that leads out of Warble.
    pub fn browse(&mut self, c: &mut Cx, url: &str) {
        c.ask(warble_ui::Ask::Open(url.to_owned()));
    }

    /// Opens a link someone sent. An invite opens here, the rest in the browser.
    pub fn follow(&mut self, c: &mut Cx, url: &str) {
        match crate::links::kind(url) {
            Some(_) => self.open_link(c, url),
            None => self.browse(c, url),
        }
    }

    pub fn check_updates(&mut self) {
        self.update.checking = true;
        if !self.send(Cmd::CheckUpdates) {
            self.update.checking = false;
            self.toast(t!("You have the latest version")).icon = Some("circle-check");
        }
    }
}
