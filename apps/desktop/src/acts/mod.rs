// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What happens when something on the screen is used.

pub mod chat;
mod keys;
mod rooms;
mod streams;
mod you;

use warble_ui::Cx;

use crate::app::{Act, App, act};
use crate::cmd::Cmd;
use crate::dialog::{Dlg, Scan};
use crate::links;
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
            self.send(Cmd::Prefs);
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
                self.no_camera = None;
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
        // Windows and macOS have a prompt of their own. Without that it is the passphrase you chose.
        if self.locked {
            let back = self.dlg.take().map(Box::new);
            c.focus("first");
            self.dlg = Some(Dlg::Lock { why, pass: crate::model::Secret::default(), bad: false, then, back });
        } else if self.send(Cmd::Unlock(why.into())) {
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
        if let Some(Dlg::Lock { bad, .. }) = &mut self.dlg
            && !yes
        {
            *bad = true;
            c.ask(warble_ui::Ask::Focus("first".into(), true));
            return;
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

    /// Nothing on this computer opens links, so the link can be taken elsewhere.
    pub fn no_browser(&mut self, url: String) {
        self.toasts.retain(|t| t.icon != Some("external-link"));
        let t = self.fault(t!("No browser opened"));
        t.icon = Some("external-link");
        t.button = Some((t!("Copy link"), act(move |_, c| c.ask(warble_ui::Ask::Copy(url.clone())))));
    }

    /// Opens a link someone sent. An invite opens here, the rest in the browser.
    pub fn follow(&mut self, c: &mut Cx, url: &str) {
        match crate::links::kind(url) {
            Some(_) => self.open_link(c, url),
            None => self.browse(c, url),
        }
    }

    /// The camera saw a code. One that means nothing here is passed over, so that a wrong one doesn't end the search.
    pub fn scanned(&mut self, c: &mut Cx, text: &str) {
        let Some(Dlg::Scan(what)) = self.dlg.clone() else { return };
        match what {
            Scan::Link => {
                if links::find(text).is_some() {
                    self.shut();
                    self.open_link(c, text);
                }
            }
            Scan::Safety(who) => {
                if text.len() != 60 || !text.bytes().all(|b| b.is_ascii_digit()) {
                    return;
                }
                if self.safety.get(&who).is_some_and(|n| n.replace(' ', "") == text) {
                    self.set_verified(&who, true);
                } else {
                    self.shut();
                    let t = t!("That isn’t {name}’s code", name = self.name(&who));
                    let t = self.toast(t);
                    (t.icon, t.bad) = (Some("shield-alert"), true);
                }
            }
            Scan::Device => {
                if text.split_whitespace().count() == 12 {
                    self.shut();
                    self.link_here(text.to_owned().into());
                }
            }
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
