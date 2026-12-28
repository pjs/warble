// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The shortcuts that work while Warble is in front.

use warble_ui::{Cx, Key};

use crate::app::{App, View, dm};
use crate::model::{Id, ME};
use crate::view::streams;

impl App {
    /// What a shortcut is set to.
    pub fn key(&self, name: &str) -> &str {
        self.prefs.keys.iter().find(|(n, _)| *n == name).map_or("", |(_, k)| k)
    }

    pub fn start_capture(&mut self, which: Option<&'static str>) {
        self.capture = which;
    }

    /// A key was pressed for the shortcut that is being recorded.
    pub fn captured(&mut self, key: &str) {
        let Some(which) = self.capture.take() else { return };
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
    pub fn pressed(&mut self, c: &mut Cx, typing: bool) {
        if c.key() == Some(&Key::Escape) {
            self.escape(c);
            return;
        }
        if self.view == View::Setup {
            return;
        }
        let chat = self.view == View::App && (self.room(&self.cur).is_some() || self.cur.starts_with('@'));
        let set = |a: &Self, c: &Cx, n: &str| !a.key(n).is_empty() && c.is(a.key(n));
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
        } else if chat && !typing && self.dlg.is_none() && self.menu.is_none() && self.full.is_none() {
            // Typing anywhere writes a message.
            let plain = !c.mods.ctrl && !c.mods.alt && !c.mods.meta;
            if let Some(Key::Char(k)) = c.key().filter(|_| plain) {
                if k != " " {
                    let k = k.clone();
                    c.focus("composer");
                    c.ask(warble_ui::Ask::Type(k));
                }
            } else {
                return;
            }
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
        } else if self.edit.is_some() || self.form.is_some() || self.chat(&id).is_some_and(|c| c.reply.is_some()) {
            self.edit = None;
            self.form = None;
            self.chat_mut(&id).reply = None;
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

    // ---- shortcuts that work everywhere ----

    /// The talk key went down or up.
    pub fn talk_key(&mut self, down: bool) {
        if self.prefs.push {
            self.edit(ME).talk = down && self.voice.is_some();
        }
    }

    /// Whether there is anything to show in the panel.
    pub fn streams(&self) -> bool {
        streams::any(self)
    }
}
