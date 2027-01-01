// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The shortcuts that work while Warble is in front.

use warble_ui::{Cx, Key};

use crate::app::{Act, App, DeskKeys, View, act, dm};
use crate::cmd::Cmd;
use crate::model::Id;
use crate::{keys, t};

impl App {
    /// What a shortcut is set to.
    pub fn key(&self, name: &str) -> &str {
        let k = self.prefs.keys.iter().find(|(n, _)| *n == name).map_or("", |(_, k)| k.as_str());
        // A desktop that gives out the shortcuts takes no buttons of the mouse.
        if self.desk_keys.is_some() && k.contains("ouse") { "" } else { k }
    }

    /// The desktop has decided about the shortcuts that it was asked for.
    pub fn given_keys(&mut self, keys: Vec<(&'static str, String)>, opens: bool) {
        let none = |d: &DeskKeys| d.keys.iter().any(|(n, k)| *n == "Push to talk" && k.is_empty());
        let now = DeskKeys { keys, opens };
        let new = none(&now) && !self.desk_keys.as_ref().is_some_and(none);
        self.desk_keys = Some(now);
        if new {
            self.check_talk_key();
        }
    }

    /// Says so when nobody can hear you because push to talk has no key.
    pub fn check_talk_key(&mut self) {
        if !self.prefs.push {
            return;
        }
        let (text, button): (String, (String, Act)) = if self.key("Push to talk").is_empty() {
            (t!("Push to talk has no key yet"), (t!("Settings"), act(|a, _| a.settings("keys"))))
        } else if self.desk_gave("Push to talk") == Some("") {
            let again = act(|a: &mut Self, _: &mut Cx| {
                a.send(Cmd::AskKeys);
            });
            (t!("Your desktop gave push to talk no key"), (t!("Ask again"), again))
        } else {
            return;
        };
        let t = self.toast(text);
        t.more = t!("Nobody hears you until it has one.");
        (t.icon, t.bad) = (Some("mic-off"), true);
        t.button = Some(button);
    }

    /// What the desktop made of a shortcut that it was asked for. That is nothing if it has no key.
    pub fn desk_gave(&self, name: &str) -> Option<&str> {
        self.desk_keys.as_ref()?.keys.iter().find(|(n, _)| *n == name).map(|(_, k)| &**k)
    }

    /// What the desktop made of a shortcut, if that isn't what was chosen here.
    pub fn by_desk(&self, name: &str) -> Option<String> {
        let theirs = self.desk_gave(name)?;
        if theirs.is_empty() {
            return Some(t!("Your desktop gave it no key."));
        }
        let same = crate::keys::same(self.key(name), theirs);
        (!same).then(|| t!("In your desktop, it is {key}.", key = theirs))
    }

    pub fn start_capture(&mut self, which: Option<&'static str>) {
        self.capture = which;
    }

    /// A key was pressed for the shortcut that is being recorded.
    pub fn captured(&mut self, key: &str) {
        let Some(which) = self.capture else { return };
        let held = matches!(which, "Push to talk" | "Talk to the room");
        let no = if keys::is_ours(key) {
            Some(t!("Warble uses {keys} for something else already", keys = self.keys(key)))
        } else if !held && keys::types(key) {
            let more = self.keys("Ctrl+").replace('+', "");
            Some(t!("You need that key to type. Hold {key} with it, or pick another.", key = more))
        } else {
            None
        };
        if let Some(no) = no {
            // It goes on waiting for a better one.
            self.toast(no).icon = Some("keyboard");
            return;
        }
        self.capture = None;
        if !key.is_empty() && key == self.key(which) && self.desk_gave(which) == Some("") {
            // The same key again means that the desktop should think again.
            self.send(Cmd::AskKeys);
        }
        let other = self.prefs.keys.iter().find(|(n, k)| *n != which && !key.is_empty() && k == key).map(|k| k.0);
        if let Some(n) = other {
            let name = crate::view::settings::key_name(n);
            self.toast(t!("{name} has no shortcut any more", name = name)).icon = Some("keyboard");
        }
        self.set(|p| {
            for (n, k) in &mut p.keys {
                if *n == which {
                    key.clone_into(k);
                } else if !key.is_empty() && k == key {
                    // One key can't do two things.
                    k.clear();
                }
            }
        });
    }

    /// Any key that nothing else has used.
    pub fn pressed(&mut self, c: &mut Cx) {
        if c.key() == Some(&Key::Escape) {
            self.escape(c);
            return;
        }
        if self.view == View::Setup {
            return;
        }
        let chat = self.view == View::App && (self.room(&self.cur).is_some() || self.cur.starts_with('@'));
        let set = |a: &Self, c: &Cx, n: &str| !a.key(n).is_empty() && c.is(a.key(n));
        // A desktop that gives out the shortcuts keeps their keys to itself. Those that it didn't give out work here.
        // Outside of voice nobody else listens for them.
        let here = |a: &Self, n: &str| {
            let none = a.desk_keys.is_some() && a.desk_gave(n).is_none_or(str::is_empty);
            none || a.voice.is_none() && a.call.is_none()
        };
        if c.is("Ctrl+K") {
            self.open_search(c, None);
        } else if c.is("Ctrl+F") {
            let one = chat.then(|| self.cur.clone());
            self.open_search(c, one);
        } else if c.is("Ctrl+B") {
            self.toggle_rail();
        } else if c.is("Ctrl+,") {
            self.dlg = None;
            self.settings("profile");
        } else if set(self, c, "Mute") && here(self, "Mute") {
            self.toggle_mute();
        } else if set(self, c, "Deafen") && here(self, "Deafen") {
            self.toggle_deaf();
        } else if set(self, c, "Leave voice") {
            self.leave();
        } else if set(self, c, "Share screen") {
            if self.share.is_some() { self.stop_share() } else { self.open_share(c) }
        } else if c.is("Alt+Down") || c.is("Alt+Up") {
            let all: Vec<Id> =
                self.rooms.iter().map(|(r, _)| r.clone()).chain(self.dms.iter().map(|u| dm(u))).collect();
            if all.is_empty() {
                return;
            }
            let at = all.iter().position(|x| *x == self.cur);
            let by = if c.is("Alt+Down") { 1 } else { all.len() - 1 };
            self.go(&all[at.map_or(0, |i| (i + by) % all.len())]);
        } else if chat
            && !c.typing
            && c.is("Ctrl+V")
            && self.dlg.is_none()
            && self.menu.is_none()
            && self.full.is_none()
        {
            c.focus("composer");
            c.ask(warble_ui::Ask::Paste);
        } else if chat && !c.typing && self.dlg.is_none() && self.menu.is_none() && self.full.is_none() {
            // Typing anywhere writes a message.
            let text = c.press.as_ref().and_then(|p| p.text.clone()).filter(|t| t != " ");
            let Some(text) = text else { return };
            c.focus("composer");
            c.ask(warble_ui::Ask::Type(text));
        } else {
            return;
        }
        c.take();
    }

    /// Closes whatever is on top.
    pub fn escape(&mut self, c: &mut Cx) {
        let id = self.cur.clone();
        if self.menu.is_some() {
            self.menu = None;
        } else if self.full.is_some() {
            self.full = None;
        } else if self.dlg.is_some() {
            if matches!(self.dlg, Some(crate::dialog::Dlg::Lock { .. })) { self.back_from_lock(c) } else { self.shut() }
        } else if self.view == View::App
            && (self.form.is_some() || self.chat(&id).is_some_and(|c| c.edit.is_some() || c.reply.is_some()))
        {
            self.form = None;
            let conv = self.chat_mut(&id);
            (conv.edit, conv.reply) = (None, None);
            c.focus("composer");
        } else if self.wide {
            self.wide = false;
        } else if matches!(self.view, View::Settings | View::Room) {
            self.view = View::App;
        } else {
            return;
        }
        c.take();
    }
}
