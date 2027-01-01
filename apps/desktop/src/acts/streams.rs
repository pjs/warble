// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Sharing your screen, and where you watch the screens of others.

use warble_ui::Cx;

use crate::app::{App, Grid, Pop, Share, dm};
use crate::cmd::Cmd;
use crate::dialog::Dlg;
use crate::model::{Id, ME, Source, Stream};
use crate::t;

/// How loud a stream starts, so that a game never drowns the people.
const VOLUME: u32 = 70;

impl App {
    // ---- sharing ----

    pub fn open_share(&mut self, c: &mut Cx) {
        self.sources.retain(|s| !s.gone);
        self.sources_old = true;
        let names = ["Auto", "Smooth", "Sharp", "Source"];
        let quality = names.iter().position(|n| *n == self.prefs.stream_quality).unwrap_or(0);
        let kind = [Source::Game, Source::Window, Source::Screen]
            .into_iter()
            .find(|k| self.sources.iter().any(|s| s.kind == *k))
            .unwrap_or_default();
        self.ask(c, Dlg::Share { kind, at: 0, sound: self.prefs.stream_sound, quality });
    }

    pub fn start_share(&mut self) {
        let Some(Dlg::Share { kind, at, sound, quality }) = self.dlg.clone() else { return };
        let Some(s) = self.sources.iter().filter(|s| s.kind == kind).nth(at).filter(|s| !s.gone).cloned() else {
            return;
        };
        self.shut();
        let name = Dlg::qualities()[quality].0.clone();
        let sound = sound && !self.no_stream_sound;
        self.send(Cmd::Share { source: s.id.clone(), sound, quality: name.clone() });
        let stream = Stream {
            title: s.title,
            quality: name,
            steps: Vec::new(),
            sound,
            watched_by: Vec::new(),
            far: false,
            unfit: false,
            small: false,
            video: None,
            still: s.still,
        };
        if self.core.is_some() && self.streams() {
            // What is shared now goes on until then, so that nothing is lost when you change your mind.
            self.next_share = Some(stream);
        } else {
            self.share = Some(Share { stream, asking: self.core.is_some() });
        }
    }

    pub fn set_opacity(&mut self, who: &Id, percent: u32) {
        self.opacity = percent;
        self.pop(who).opacity = percent;
    }

    pub fn set_share(&mut self, f: impl FnOnce(&mut Stream)) {
        let Some(s) = &mut self.share else { return };
        f(&mut s.stream);
        let (sound, quality) = (s.stream.sound, s.stream.quality.clone());
        self.send(Cmd::ShareSet { sound, quality });
    }

    pub fn stop_share(&mut self) {
        self.next_share = None;
        if self.share.take().is_some() {
            self.send(Cmd::StopShare);
        }
        self.hide_self();
        self.tidy();
    }

    /// Your own stream is never shown to you unless you ask. Hiding it changes nothing for the people watching.
    pub fn show_self(&mut self) {
        self.mirror = true;
        self.menu = None;
        if let Some(g) = &mut self.grid {
            g.hidden = false;
            return;
        }
        let to = match (&self.call, &self.voice) {
            (Some(c), _) => Some(dm(&c.with)),
            (None, Some(v)) => Some(v.room.clone()),
            _ => None,
        };
        if let Some(to) = to {
            self.go(&to);
        }
        self.panel = true;
    }

    pub fn hide_self(&mut self) {
        self.mirror = false;
        self.menu = None;
        let me = |u: &Option<Id>| u.as_deref() == Some(ME);
        if me(&self.large) {
            self.large = None;
        }
        if me(&self.full) {
            self.full = None;
        }
        if let Some(g) = self.grid.as_mut().filter(|g| me(&g.focus)) {
            g.focus = None;
        }
    }

    // ---- watching ----

    /// Tells the other side how much of a stream you need.
    pub(crate) fn tune(&self, who: &Id) {
        self.send(Cmd::Loud { who: who.clone(), volume: self.stream_volume(who) });
    }

    pub fn stream_volume(&self, who: &Id) -> u32 {
        self.stream_volumes.get(who).copied().unwrap_or(VOLUME)
    }

    pub fn set_stream_volume(&mut self, who: &Id, to: u32) {
        self.stream_volumes.insert(who.clone(), to);
        self.send(Cmd::StreamVolume { who: who.clone(), percent: to });
        self.tune(who);
    }

    pub fn set_watch_quality(&mut self, who: &Id, to: &str) {
        self.watch_quality.insert(who.clone(), to.to_owned());
        self.tune(who);
    }

    /// Starts a stream. The second click of a double click doesn't do anything else to what is under the pointer by then.
    pub fn start_stream(&mut self, who: &Id, now: f64) {
        if now - self.picked >= 0.25 {
            self.picked = now;
            self.watch(who);
        }
    }

    // ---- windows of their own ----

    pub fn pop(&mut self, who: &Id) -> &mut Pop {
        let at = self.pops.iter().position(|(u, _)| u == who).unwrap_or_else(|| {
            let place = (0..).find(|n| self.pops.iter().all(|(_, p)| p.place != *n)).unwrap_or(0);
            self.pops.push((who.clone(), Pop { opacity: self.opacity, through: false, place }));
            self.pops.len() - 1
        });
        &mut self.pops[at].1
    }

    pub fn pop_out(&mut self, who: &Id) {
        self.pop(who).through = false;
        if !self.watch.contains(who) {
            self.watch.push(who.clone());
            self.tune(who);
        }
        if let Some(g) = &mut self.grid
            && g.focus.as_ref() == Some(who)
        {
            g.focus = None;
        }
        if self.grid.is_some() && self.grid_order().is_empty() && !(self.share.is_some() && self.mirror) {
            self.grid = None;
        }
        self.full = None;
        self.menu = None;
        self.wide = false;
        self.panel = self.grid.is_none() && self.watch.iter().any(|u| !self.pops.iter().any(|(p, _)| p == u));
    }

    pub fn pop_in(&mut self, who: &Id) {
        self.pops.retain(|(u, _)| u != who);
        if let Some(g) = &mut self.grid {
            g.hidden = false;
            if !g.order.contains(who) {
                g.order.push(who.clone());
            }
            self.asks.push(warble_ui::Ask::Raise("streams".into()));
            return;
        }
        self.panel = true;
        self.view = crate::app::View::App;
        self.asks.push(warble_ui::Ask::Front);
    }

    pub fn open_streams_window(&mut self) {
        let room = match (&self.call, &self.voice) {
            _ if self.room(&self.cur).is_some() => self.cur.clone(),
            (Some(c), _) => dm(&c.with),
            (None, Some(v)) => v.room.clone(),
            _ => self.home(),
        };
        let mut order = self.watch.clone();
        for u in self.live(&room) {
            if !order.contains(&u) {
                order.push(u);
            }
        }
        let focus = self.large.take();
        self.grid = Some(Grid { room, focus, top: true, order, hidden: false });
        self.panel = false;
        self.wide = false;
        self.pops.clear();
        self.menu = None;
    }

    pub fn streams_back(&mut self) {
        self.grid = None;
        self.panel = true;
        self.view = crate::app::View::App;
        self.asks.push(warble_ui::Ask::Front);
    }

    /// The button in the top bar.
    pub fn toggle_streams(&mut self) {
        let alone = !self.panel && !self.mirror && self.streams() && !self.others_stream();
        match &mut self.grid {
            Some(g) if g.hidden => g.hidden = false,
            Some(_) => self.streams_back(),
            None if alone => self.show_self(),
            None => self.toggle_panel(),
        }
    }

    /// Whether someone else shares something where you are looking.
    fn others_stream(&self) -> bool {
        !self.live(&self.cur).is_empty()
    }

    /// What the streams window shows, in the order you left it: whatever is being watched, and everyone else live in its
    /// room.
    pub fn grid_order(&self) -> Vec<Id> {
        let Some(g) = &self.grid else { return Vec::new() };
        let here = self.live(&g.room);
        let mut out: Vec<Id> = Vec::new();
        for u in g.order.iter().chain(&self.watch).chain(&here) {
            let popped = self.pops.iter().any(|(p, _)| p == u);
            let there = self.watch.contains(u) || here.contains(u);
            if there && !popped && self.stream(u).is_some() && !out.contains(u) {
                out.push(u.clone());
            }
        }
        out
    }

    /// Puts one stream where another one is.
    pub fn order_streams(&mut self, moved: &Id, onto: &Id) {
        let mut l = self.grid_order();
        let (Some(from), Some(to)) = (l.iter().position(|u| u == moved), l.iter().position(|u| u == onto)) else {
            return;
        };
        let u = l.remove(from);
        l.insert(to, u);
        if let Some(g) = &mut self.grid {
            g.order = l;
        }
    }

    /// Streams instead of the chat, or beside it again.
    pub fn set_wide(&mut self, on: bool) {
        self.wide = on;
        self.missed = 0;
    }

    pub fn sidebar_width(&self) -> f32 {
        if self.rail || self.narrow { 52.0 } else { 264.0 }
    }

    /// How much of the window the sidebar takes away from what is beside it. What comes over that stands in its middle.
    pub fn covered(&self) -> f32 {
        let over = self.dlg.is_some() || self.full.is_some() || self.tube.as_ref().is_some_and(|t| t.full);
        let whole = over || self.view == crate::app::View::Setup;
        if whole { 0.0 } else { self.sidebar_width() }
    }

    pub fn toggle_rail(&mut self) {
        self.rail = !self.rail;
        self.slid = true;
    }

    /// Closes what shows a stream that has ended.
    pub fn tidy(&mut self) {
        let gone: Vec<Id> = self.watch.iter().filter(|u| self.stream(u).is_none()).cloned().collect();
        self.watch.retain(|u| !gone.contains(u));
        self.pops.retain(|(u, _)| !gone.contains(u));
        if self.full.as_ref().is_some_and(|u| gone.contains(u)) {
            self.full = None;
        }
        if self.large.as_ref().is_some_and(|u| gone.contains(u)) {
            self.large = None;
        }
        if self.panel && !crate::view::streams::any(self) {
            self.panel = false;
            self.wide = false;
        }
    }

    /// Opens the streams again that a lost connection had closed. After a few minutes nobody expects that any more.
    pub fn watch_again(&mut self) {
        let now = self.now;
        self.cut_off.retain(|(_, t)| now - t < 180.0);
        let here: Vec<Id> =
            self.cut_off.iter().filter(|(u, _)| self.stream(u).is_some()).map(|(u, _)| u.clone()).collect();
        self.cut_off.retain(|(u, _)| !here.contains(u));
        for u in here {
            let menu = self.menu.take();
            self.watch(&u);
            self.menu = menu;
        }
    }

    /// An invite to share again after the system said no.
    pub fn screen_refused(&mut self, c: &mut Cx) {
        self.share = None;
        if self.os == crate::app::Os::Mac {
            self.ask(c, Dlg::ScreenBlocked);
        } else {
            self.toast(t!("Your screen isn’t shared")).icon = Some("monitor-x");
        }
    }
}
