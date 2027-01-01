// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The picture of the window that the next start shows first, until there is a real one. It is made when Warble ends, from
//! the same data that the next start reads, and is kept in the encrypted database.

use serde::{Deserialize, Serialize};
use warble_ui::window::Still;

use crate::app::{App, VERSION, View, commit};
use crate::model::ME;
use crate::{t, when};

/// There is one for each day on which it would look different. More than these aren't worth the wait at the end.
const MOST: usize = 4;
const DAY: i64 = 86_400_000;

#[derive(Serialize, Deserialize)]
pub struct Kept {
    /// What made it, and how times and words are written there.
    by: String,
    /// A moment that `by` has in words.
    at: i64,
    w: u32,
    h: u32,
    scale: f32,
    dark: bool,
    /// From which day on each of them counts.
    all: Vec<(i64, Vec<u8>)>,
    /// The day on which the last one doesn't count any more.
    until: i64,
}

/// What a picture depends on that isn't in the database.
fn by(at: i64) -> String {
    format!("{VERSION} {} {} {} {}", commit(), t!("Today"), when::file_day(at), when::clock(at))
}

fn today(now: i64) -> i64 {
    when::days(0, now)
}

/// Large areas have one color, so it says how often a pixel comes in a row. The highest bit tells that from pixels that
/// are all different.
fn pack(all: &[[u8; 4]]) -> Vec<u8> {
    const ROW: u16 = 1 << 15;
    const MOST: usize = ROW as usize - 1;
    let same = |i: usize| all[i..].iter().take(MOST).take_while(|p| **p == all[i]).count();
    let (mut out, mut i) = (Vec::with_capacity(all.len() / 4), 0);
    while i < all.len() {
        let n = same(i);
        if n > 2 {
            out.extend((n as u16 | ROW).to_le_bytes());
            out.extend(all[i]);
            i += n;
            continue;
        }
        let from = i;
        while i < all.len() && i - from < MOST && !matches!(all[i..], [a, b, c, ..] if a == b && b == c) {
            i += 1;
        }
        out.extend(((i - from) as u16).to_le_bytes());
        out.extend(all[from..i].as_flattened());
    }
    out
}

fn unpack(mut b: &[u8], len: usize) -> Option<Vec<[u8; 4]>> {
    let mut out = Vec::with_capacity(len);
    while let Some((n, rest)) = b.split_first_chunk() {
        let n = u16::from_le_bytes(*n);
        let (row, n) = (n >> 15 == 1, usize::from(n & 0x7fff));
        let (pixels, rest) = rest.split_at_checked(if row { 4 } else { n * 4 })?;
        if n == 0 || out.len() + n > len {
            return None;
        }
        let pixels = pixels.as_chunks().0;
        if row {
            out.resize(out.len() + n, pixels[0])
        } else {
            out.extend_from_slice(pixels)
        }
        b = rest;
    }
    (out.len() == len && b.is_empty()).then_some(out)
}

impl App {
    /// The words over the days in the chat that shows, as they are on the day of `now`.
    fn days(&self, now: i64) -> Vec<String> {
        let mut all: Vec<_> =
            self.chat(&self.cur).into_iter().flat_map(|c| &c.msgs).map(|m| when::day(m.at, now)).collect();
        all.dedup();
        all
    }

    /// Leaves only what the next start knows, too. Says whether that can be foretold.
    pub(super) fn as_started(&mut self) -> bool {
        let Some(l) = &self.live else { return false };
        // A newer version is about to start, or the next start shows something else.
        if self.again || self.view != View::App || !self.told || l.pictures.off || *self.cur != *l.kept.last {
            return false;
        }
        // Where a chat opens depends on what is new in it.
        if self.chat(&self.cur).is_none_or(|c| c.later || c.unread > 0) {
            return false;
        }
        let was = std::mem::take(self);
        let mut a = Self {
            os: was.os,
            dark_system: was.dark_system,
            buttons: was.buttons,
            told: true,
            prefs: was.prefs,
            people: was.people,
            rooms: was.rooms,
            chats: was.chats,
            dms: was.dms,
            requests: was.requests,
            me: was.me,
            mute: was.mute,
            deaf: was.deaf,
            mute_before: was.mute_before,
            mirror: was.mirror,
            rail: was.rail && !was.narrow,
            panel_width: was.panel_width,
            often: was.often,
            code_saved: was.code_saved,
            code_here: was.code_here,
            locked: was.locked,
            holder: was.holder,
            my_face: was.my_face,
            devices: was.devices,
            bots: was.bots,
            system: was.system,
            bots_folder: was.bots_folder,
            admin: was.admin,
            talk_commands: was.talk_commands,
            no_stream_sound: was.no_stream_sound,
            desk_keys: was.desk_keys,
            tops: was.tops,
            clock: was.clock,
            quit: was.quit,
            live: was.live,
            ..Self::default()
        };
        a.update.own = was.update.own;
        for (id, p) in &mut a.people {
            p.on = &**id == ME;
            (p.how, p.detail) = Default::default();
            (p.ms, p.stream) = (0, None);
            (p.talk, p.mute, p.deaf, p.lost) = Default::default();
        }
        for (_, r) in &mut a.rooms {
            r.voice.iter_mut().for_each(|(_, l)| l.clear());
            r.watchers.clear();
        }
        for c in a.chats.values_mut() {
            c.files.clear();
            (c.edit, c.new, c.jumped, c.flood) = Default::default();
            c.asked = false;
        }
        a.go(&was.cur);
        *self = a;
        true
    }

    pub(super) fn next_still(&mut self, n: usize) -> bool {
        if n == 0 {
            if let Some(l) = &mut self.live {
                l.still = None;
                // The windows are gone already, so nobody is to be heard while it is drawn.
                l.fall_silent();
            }
            return self.as_started();
        }
        let now = when::now();
        let from = today(self.clock);
        // Later than that, the dates stay as they are, except that the year comes with them.
        let next = (from + 1..=today(now) + 8).map(|d| now + (d - today(now)) * DAY);
        let shown = self.days(self.clock);
        let next = next.into_iter().find(|t| self.days(*t) != shown);
        let Some(l) = &mut self.live else { return false };
        match next {
            Some(t) if n < MOST => {
                self.clock = t;
                true
            }
            _ => {
                let until = next.map_or(today(now) + 30, today);
                if let Some(k) = l.still.take().filter(|k| !k.all.is_empty()) {
                    l.core.send(warble_core::Cmd::Still(warble_crypto::pack(&Kept { until, ..k })));
                }
                false
            }
        }
    }

    pub(super) fn keep_still(&mut self, s: &Still) {
        let (from, dark, now) = (today(self.clock), self.dark(), when::now());
        let Some(l) = &mut self.live else { return };
        let k = l.still.get_or_insert_with(|| Kept {
            by: by(now),
            at: now,
            w: s.w,
            h: s.h,
            scale: s.scale,
            dark,
            all: vec![],
            until: 0,
        });
        k.all.push((from, pack(&s.pixels)));
    }

    pub(super) fn kept_still(&mut self, w: u32, h: u32, scale: f32, dark: bool) -> Option<Vec<[u8; 4]>> {
        if !cfg!(target_os = "linux") {
            self.dark_system = dark;
        }
        let dark = self.dark();
        let l = self.live.as_mut()?;
        if let Some(b) = l.core.still() {
            l.still = warble_crypto::unpack(&b).ok();
        }
        let k = l.still.as_ref().filter(|_| !l.pictures.off)?;
        let day = today(when::now());
        if (k.w, k.h, k.dark) != (w, h, dark)
            || k.scale.to_bits() != scale.to_bits()
            || day >= k.until
            || k.by != by(k.at)
        {
            return None;
        }
        let (_, b) = k.all.iter().rev().find(|(from, _)| *from <= day)?;
        let all = unpack(b, w as usize * h as usize);
        l.still = None;
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_come_back() {
        let p = |n: u32| n.to_le_bytes();
        let long =
            [vec![p(1); 70_000], (0..70_000).map(p).collect(), vec![p(5), p(5), p(6), p(6), p(6), p(7)]].concat();
        for all in [&long[..], &long[..1], &long[69_999..70_002], &[]] {
            let b = pack(all);
            assert_eq!(unpack(&b, all.len()).as_deref(), Some(all));
            assert!(unpack(&b, all.len() + 1).is_none());
            assert!(all.is_empty() || unpack(&b[..b.len() - 1], all.len()).is_none());
        }
    }
}
