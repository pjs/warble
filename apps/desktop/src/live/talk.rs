// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Voice, streams and clips: tells the core what changed on the screens, and shows who talks.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use warble_core::Cmd as Do;
use warble_core::api::Showing;
use warble_crypto::Hash;
use warble_embed::Video;
use warble_media::Clip;
use warble_screen::{Quality, Share};
use warble_voice::{Cleanup, Settings, Sound, Voice};

use super::out::Then;
use super::sound::{Film, Loud, Out, Phone, Screen};
use super::{Live, Wake};
use crate::app::{App, Net, dm};
use crate::dialog::Dlg;
use crate::model::{Att, Id, ME, Play, Shareable, Source, Tube};
use crate::t;
use crate::view::streams::At;

/// How often the rings around faces are looked at, in seconds.
const BEAT: f64 = 1.0 / 15.0;
/// How long it may take to get into a call.
const ENTER: f64 = 12.0;
/// How long it takes until everyone who was there already is known.
const KNOWN: f64 = 3.0;
/// Among more people than this, nobody hears who comes and goes.
const CROWD: usize = 25;

/// How well the voices arrive.
#[derive(Default)]
pub struct Health {
    next: f64,
    bad: u32,
    good: u32,
    /// It was said that it is this end.
    said: bool,
}

/// A stream that the system is still asking about.
pub struct Coming {
    no: u64,
    showing: Showing,
    /// What it told before it was known to be on.
    news: Vec<warble_screen::News>,
}

/// The smallest size that still has enough lines for a picture this tall, also where a point is one and a half pixels.
fn fitting(sizes: &[u32], tall: f32) -> u8 {
    sizes.iter().rposition(|s| *s as f32 >= tall * 1.5).unwrap_or(0) as u8
}

fn name_of(q: &str) -> Quality {
    match q {
        "Smooth" => Quality::Smooth,
        "Sharp" => Quality::Sharp,
        "Source" => Quality::Source,
        _ => Quality::Auto,
    }
}

/// How long the list of what can be shared stands before it is made anew.
const LOOK: f64 = 2.5;

/// Keeps everything where it was while someone picks from the list, or a click could share another window than the one
/// that was there a moment ago. What has closed leaves its place empty, and can't be picked any more.
fn in_place(old: &[Shareable], new: Vec<Shareable>, dlg: Option<&mut Dlg>) -> Vec<Shareable> {
    let Some(Dlg::Share { kind, at, .. }) = dlg else { return new };
    let mut new: Vec<Option<Shareable>> = new.into_iter().map(Some).collect();
    let mut out: Vec<Shareable> = Vec::with_capacity(new.len());
    for o in old {
        let still = new.iter_mut().find(|n| n.as_ref().is_some_and(|n| n.id == o.id && n.kind == o.kind));
        out.push(still.and_then(Option::take).unwrap_or_else(|| Shareable { gone: true, ..o.clone() }));
    }
    out.extend(new.into_iter().flatten());
    if out.iter().filter(|s| s.kind == *kind).nth(*at).is_some_and(|s| s.gone) {
        *at = usize::MAX;
    }
    out
}

/// Leaves out what closed while nobody looked at the list.
fn still_there(old: &mut Vec<Shareable>, new: &[Shareable], dlg: Option<&mut Dlg>) {
    let Some(Dlg::Share { kind, at, .. }) = dlg else { return };
    let picked = old.iter().filter(|s| s.kind == *kind).nth(*at).map(|s| s.id.clone());
    old.retain(|o| new.iter().any(|n| n.id == o.id && n.kind == o.kind));
    *at = old.iter().filter(|s| s.kind == *kind).position(|s| Some(&s.id) == picked.as_ref()).unwrap_or(0);
}

impl Live {
    // ---- the sound card ----

    pub fn start_sound(&mut self) {
        let (voice, news) = match Voice::start(Settings::default(), Some(crate::os::data_dir().join("turned-down.txt")))
        {
            Ok(v) => v,
            Err(e) => return log::error!("there is no sound: {e}"),
        };
        let voice = Arc::new(voice);
        let wake = self.wake.clone();
        let _ = std::thread::Builder::new().name("sound news".into()).spawn(move || {
            for n in news {
                wake.wake(Wake::Sound(n));
            }
        });
        self.phone = Some(Phone::new(self.core.media().clone(), voice.clone(), self.wake.clone()));
        self.voice = Some(voice);
    }

    pub fn set_sound(&mut self, a: &App) {
        let p = &a.prefs;
        let now = Settings {
            mic: p.mic.clone(),
            speakers: p.speakers.clone(),
            clean: Cleanup {
                echo: p.echo,
                noise: p.noise,
                gain: p.gain,
                stereo: p.stereo,
                volume: p.mic_volume as f32 / 100.0,
                gate: (!p.gate_auto).then_some(p.gate as f32 / 100.0),
                push: p.push,
                release: p.release,
            },
            volume: p.speaker_volume as f32 / 100.0,
            sounds: p.sounds,
            duck: p.duck.then_some(p.duck_by as f32 / 100.0),
            seen: a.sees_devices(),
        };
        if let Some(v) = self.voice.as_ref().filter(|_| self.said.sound.as_ref() != Some(&now)) {
            v.set(now.clone());
            self.said.sound = Some(now);
        }
    }

    pub fn play(&self, s: Sound) {
        if let Some(v) = &self.voice {
            v.play(s);
        }
    }

    pub fn ring(&self, a: &App, on: bool) {
        let Some(v) = &self.voice else { return };
        if on && a.ringing.is_some() {
            v.play(Sound::Ring);
        } else {
            v.stop(Sound::Ring);
        }
    }

    /// The sound while you wait for someone to answer.
    pub fn calling(&self, on: bool) {
        let Some(v) = &self.voice else { return };
        if on { v.play(Sound::Calling) } else { v.stop(Sound::Calling) }
    }

    pub fn on_sound(&mut self, a: &mut App, n: warble_voice::News) {
        use warble_voice::News;
        match n {
            News::Devices { mics, speakers } => (a.mics, a.speakers) = (mics, speakers),
            News::Unplugged { mic, was, now } => {
                let list = if mic { &mut a.mics } else { &mut a.speakers };
                if let Some(i) = list.iter().position(|d| *d == now) {
                    list.swap(0, i);
                }
                if a.voice.is_some() || a.call.is_some() {
                    if now.is_empty() {
                        a.no_device(mic);
                    } else {
                        a.unplugged(&was, &now, mic);
                    }
                }
            }
            News::Back { mic, .. } => {
                a.instead[usize::from(mic)].clear();
                a.toasts.retain(|t| t.icon != Some("headphone-off"));
            }
            News::Blocked(yes) => {
                if !yes && matches!(a.dlg, Some(crate::dialog::Dlg::MicBlocked)) {
                    a.shut();
                }
                if std::mem::replace(&mut a.mic_blocked, yes) && !yes {
                    a.toast(t!("Your mic works again")).icon = Some("mic");
                }
            }
            News::Fails { mic, yes: true } if a.voice.is_some() || a.call.is_some() => a.device_fails(mic),
            News::Fails { .. } => a.toasts.retain(|t| t.icon != Some("headphone-off")),
            News::TalksMuted(yes) => {
                a.talking_muted = yes && a.mute && !a.deaf && (a.voice.is_some() || a.call.is_some());
                // Once is enough until they are muted anew.
                if a.talking_muted && !std::mem::replace(&mut self.warned, true) {
                    self.play(Sound::Muted);
                }
            }
        }
    }

    // ---- what changed on the screens ----

    /// Tells the core and the sound card what is different from what they know. Says whether the screens change by it.
    pub fn compare(&mut self, a: &mut App) -> bool {
        let mut changed = self.compare_place(a) | a.end_mic_test();
        self.compare_mates(a);
        let mute = (a.mute || a.deaf, a.deaf);
        if self.said.mute != mute {
            let was = std::mem::replace(&mut self.said.mute, mute);
            self.send(Do::Mute { mic: mute.0, sound: mute.1 });
            if let Some(v) = &self.voice {
                v.mute(mute.0, mute.1);
                if a.voice.is_some() || a.call.is_some() {
                    v.play(match (was.1, mute.1, mute.0) {
                        (false, true, _) => Sound::Deafen,
                        (true, false, _) => Sound::Undeafen,
                        (_, _, true) => Sound::Mute,
                        _ => Sound::Unmute,
                    });
                }
            }
        }
        warble_screen::code::use_card(a.prefs.hardware);
        let was = (a.card_fails, a.pointer_waits);
        a.card_fails = warble_screen::code::card_fails();
        a.pointer_waits = false;
        self.curtain.hold(a.shows_secret());
        if let Some(s) = &self.share {
            a.pointer_waits = !s.show_pointer(a.prefs.stream_cursor);
        }
        changed |= was != (a.card_fails, a.pointer_waits);
        changed |= self.compare_watched(a);
        self.compare_line(a);
        self.compare_beside(a);
        self.compare_look(a);
        if self.showing.is_some() && a.share.is_none() {
            self.stop_share();
        }
        let note = (a.me.note.clone(), a.me.clear.clone());
        if note != self.said.note && self.ids.me.is_some() {
            if note.0 != self.said.note.0 || !note.1.is_empty() && !note.1.starts_with(&t!("Until {time}", time = "")) {
                let left = match note.1.as_str() {
                    c if c == t!("30 min") => Some(30),
                    c if c == t!("1 day") => Some(24 * 60),
                    c if c == t!("Never") => None,
                    _ => Some(60),
                };
                let until = left.filter(|_| !note.0.is_empty()).map(|m| a.clock + m * 60_000);
                self.send(Do::Status { text: note.0.clone(), until });
            }
            self.said.note = note;
        }
        let clips: Vec<(Id, usize)> = self
            .clips
            .iter()
            .filter(|(k, c)| c.is_over() || !a.playing.contains_key(k))
            .map(|(k, _)| k.clone())
            .collect();
        for k in self.clips.iter().filter(|(_, c)| c.is_mute()).map(|(k, _)| k) {
            if let Some(p) = a.playing.get_mut(k)
                && !std::mem::replace(&mut p.told, true)
            {
                a.toast(t!("The sound of this video can’t be played")).icon = Some("volume-x");
                changed = true;
            }
        }
        for k in clips {
            self.clips.remove(&k);
            a.playing.remove(&k);
            changed = true;
        }
        changed
    }

    fn compare_place(&mut self, a: &mut App) -> bool {
        let call = a.call.as_ref().map(|c| c.with.clone());
        if self.said.voice != a.voice || self.said.call != call {
            let was = self.said.voice.is_some() || self.said.call.is_some();
            let new_call = self.said.call != call;
            self.said.asked_at = a.now;
            a.hush_all();
            match (&a.voice, &call) {
                (Some(v), _) => {
                    if let Some(room) = self.ids.hash(&v.room) {
                        if self.said.in_call != Some(room) {
                            self.said.in_call = None;
                        }
                        self.send(Do::Voice { room, side: v.side.to_string() });
                    }
                    self.play(Sound::Join);
                }
                (None, Some(u)) => {
                    self.said.in_call = None;
                    if let Some(who) = self.ids.hash(u).filter(|_| new_call) {
                        self.send(Do::Call(who));
                    }
                }
                (None, None) => {
                    self.said.in_call = None;
                    // Someone who still watches a stream stays for that, without voice.
                    self.send(Do::LeaveVoice);
                    self.said.watch.clear();
                    if was {
                        self.play(Sound::Leave);
                    }
                }
            }
            self.calling(a.call.as_ref().is_some_and(|c| c.since.is_none()));
            (self.said.voice, self.said.call) = (a.voice.clone(), call);
            return true;
        }
        // It never came to anything.
        if (a.voice.is_some() || a.call.is_some())
            && self.said.in_call.is_none()
            && a.now - self.said.asked_at > ENTER
            && a.net != Net::Off
        {
            self.play(Sound::Lost);
            self.gone_from_call(a);
            return true;
        }
        false
    }

    /// Says with a sound that someone else came into the same voice or left it.
    fn compare_mates(&mut self, a: &App) {
        let now: HashSet<Id> = a.mates().into_iter().filter(|u| &**u != ME && !a.person(u).blocked).collect();
        let was = std::mem::replace(&mut self.said.mates.0, now.clone());
        if was == now || a.voice.is_none() {
            return;
        }
        // Where many come and go it would never stop, and several at once are one sound.
        let quiet = now.len() > CROWD || a.now - self.said.asked_at < KNOWN || a.now - self.said.mates.1 < 0.5;
        self.said.mates.1 = a.now;
        if !quiet {
            self.play(if now.is_subset(&was) { Sound::Leave } else { Sound::Join });
        }
    }

    /// The core is in no call any more, and nobody here asked for that.
    pub fn gone_from_call(&mut self, a: &mut App) {
        self.calling(false);
        a.leave();
        (self.said.voice, self.said.call, self.said.in_call) = (None, None, None);
        self.said.watch.clear();
    }

    fn compare_watched(&mut self, a: &mut App) -> bool {
        // The best size, and what this computer plays.
        let mut want: HashMap<Hash, (u8, u8)> = HashMap::new();
        for u in &a.watch {
            if let Some(h) = self.ids.hash(u) {
                let plays = self.phone.as_ref().map_or(0, |p| p.plays(&h));
                want.insert(h, (self.level(a, u), plays));
            }
        }
        let mut changed = false;
        for (h, how) in &want {
            if self.said.watch.get(h) == Some(how) {
                continue;
            }
            let (level, plays) = *how;
            self.send(Do::Watch { who: *h, level, plays, on: true });
            let Some(p) = &self.phone else { continue };
            let u = self.ids.person(h);
            p.set_loud(h, a.stream_volume(&u));
            if let Some(v) = p.watch(h)
                && let Some(s) = &mut a.edit(&u).stream
                && s.video.is_none()
            {
                s.video = Some(v);
                changed = true;
            }
        }
        for h in self.said.watch.keys().filter(|h| !want.contains_key(h)) {
            self.send(Do::Watch { who: *h, level: 0, plays: 0, on: false });
            if let Some(p) = &self.phone {
                p.unwatch(h);
            }
            if let Some(s) = &mut a.edit(&self.ids.person(h)).stream {
                s.video = None;
                changed = true;
            }
        }
        self.said.watch = want;
        // Your own stream is only shown to you when you ask.
        if let Some(s) = &mut a.share {
            let on = a.mirror;
            if on != s.stream.video.is_some()
                && let Some(x) = &self.share
            {
                let look = x.look();
                look.wanted.store(on, std::sync::atomic::Ordering::Relaxed);
                s.stream.video = if on { Some(Arc::new(Screen(look))) } else { None };
                changed = true;
            }
        }
        changed
    }

    /// Which size of a stream is worth getting: the one that was picked, or one that fits how large it is shown.
    fn level(&self, a: &App, u: &Id) -> u8 {
        let Some(sizes) = self.sizes(u) else { return 0 };
        let last = sizes.len().saturating_sub(1).min(2) as u8;
        let picked = a.watch_quality.get(u).and_then(|q| q.split('p').next()?.trim().parse::<u32>().ok());
        if let Some(l) = picked {
            let at = sizes.iter().position(|s| *s <= l).unwrap_or(usize::from(last));
            return (at as u8).min(last);
        }
        if a.full.as_ref() == Some(u) {
            return 0;
        }
        let popped = a.pops.iter().any(|(p, _)| p == u);
        let places = [(At::Pop, popped), (At::Window, a.grid.is_some()), (At::Panel, a.panel && !popped)];
        let tall = |(at, there): (At, bool)| there.then(|| a.tiles.get(&(u.clone(), at)).copied()).flatten();
        let Some(tall) = places.into_iter().filter_map(tall).reduce(f32::max) else { return 0 };
        fitting(&sizes, tall).min(last)
    }

    /// The numbers of lines a stream comes in, the most first.
    pub fn sizes(&self, u: &Id) -> Option<Vec<u32>> {
        let h = self.ids.hash(u)?;
        let rooms = self.views.rooms.values().flat_map(|r| &r.voice).flat_map(|(_, l)| l);
        let mut all = rooms.chain(self.views.direct.values().flatten());
        let s = all.find(|t| t.who == h && t.shows.is_some())?.shows.as_ref()?;
        Some(s.layers.iter().map(|l| warble_screen::share::lines((l.0, l.1))).collect())
    }

    /// The speakers and the microphone run only while there is something for them.
    fn compare_line(&mut self, a: &App) {
        let rate = a.voice.as_ref().and_then(|v| a.room(&v.room)).map_or(128, |r| r.rate);
        let talks = a.voice.is_some() || a.call.is_some();
        let line = (talks || !self.said.watch.is_empty()).then_some(rate);
        let now = (line, talks);
        if self.said.line == Some(now) {
            return;
        }
        self.said.line = Some(now);
        if let (Some(v), Some(p)) = (&self.voice, &self.phone) {
            v.call(line.map(|r| (p.clone() as Arc<dyn warble_voice::Line>, r)), talks);
        }
    }

    /// Who is in the same call, but in another part of the room.
    fn compare_beside(&mut self, a: &App) {
        let mut who = HashSet::new();
        if let Some((v, r)) = a.voice.as_ref().and_then(|v| Some((v, a.room(&v.room)?))) {
            for (_, l) in r.voice.iter().filter(|(n, _)| *n != v.side) {
                who.extend(l.iter().filter_map(|u| self.ids.hash(u)));
            }
        }
        let now = (who, if a.prefs.under { a.prefs.under_by } else { 0 });
        if self.said.under.as_ref() != Some(&now) {
            if let Some(p) = &self.phone {
                p.set_beside(now.0.clone(), now.1);
            }
            self.said.under = Some(now);
        }
    }

    /// Which chat you look at, and what you write in it.
    fn compare_look(&mut self, a: &mut App) {
        let front = !a.hidden && self.in_front() && a.view == crate::app::View::App && !a.wide;
        let look = (front && a.dlg.is_none()).then_some(&a.cur).and_then(|c| self.ids.hash(c));
        if look != self.said.look {
            self.said.look = look;
            if look.is_some() {
                self.system.read(&a.cur);
            }
            self.send(Do::Look(look));
        }
        if a.cur != self.said.open {
            self.said.open = a.cur.clone();
            // The pictures are only opened for this one. Whoever looks at it gets it anew by that.
            if look.is_none() {
                self.show_chat(a, &a.cur.clone());
            }
        }
        let stay = (a.far > 0).then_some(&a.cur).and_then(|c| self.ids.hash(c));
        if stay != self.said.stay {
            self.said.stay = stay;
            self.send(Do::Stay(stay));
        }
        for (id, c) in &a.chats {
            let known = self.said.drafts.get(id);
            if known.is_some_and(|k| k.0 == c.draft && k.1 == c.reply)
                || known.is_none() && c.draft.is_empty() && c.reply.is_none()
            {
                continue;
            }
            let Some(chat) = self.ids.hash(id) else { continue };
            let re = c.reply.as_ref().and_then(|r| self.ids.hash(r));
            self.said.drafts.insert(id.clone(), (c.draft.clone(), c.reply.clone()));
            self.core.send(Do::Draft { chat, text: c.draft.clone(), re });
        }
    }

    // ---- who talks ----

    pub fn next_beat(&self, a: &App) -> f64 {
        let plays = |p: &Play| !p.paused || p.jump.is_some_and(|(_, since)| since.is_finite());
        if a.voice.is_some() || a.call.is_some() || a.mic_test.is_some() || a.playing.values().any(plays) {
            self.beat
        } else {
            f64::INFINITY
        }
    }

    /// Looks at the voices and the meters. Says whether the screens change by it.
    pub fn listen(&mut self, a: &mut App) -> bool {
        if a.now < self.beat || !self.next_beat(a).is_finite() {
            return false;
        }
        self.beat = a.now + BEAT;
        self.warned &= a.mute;
        let lasted = a.call.as_ref().and_then(|c| c.since).map(|since| (a.now - since) as i64);
        let mut changed = std::mem::replace(&mut self.lasted, lasted) != lasted;
        let mut jumps = vec![];
        for (k, c) in &self.clips {
            if let Some(p) = a.playing.get_mut(k) {
                if let Some((to, since)) = p.jump {
                    // The slider has to rest for a moment, because every jump starts anew.
                    if a.now - since > 0.15 {
                        p.jump = Some((to, f64::INFINITY));
                        c.pause(true);
                        jumps.push((k.clone(), p.chat.clone(), to));
                    }
                    continue;
                }
                let at = c.at();
                changed |= (at * 4.0) as i64 != (p.at * 4.0) as i64;
                p.at = at;
            }
        }
        for ((msg, at), chat, to) in jumps {
            self.start_clip(a, &chat, &msg, at, to);
        }
        let (Some(voice), Some(phone)) = (&self.voice, &self.phone) else { return changed };
        let level = voice.level();
        if a.mic_test.is_some() {
            // Some microphones crackle when they start, and a single bang isn't a voice.
            let gone = (a.now - self.loud.0).clamp(0.0, 0.1);
            let loud =
                if a.now - a.mic_since < 0.4 { 0.0 } else { self.loud.1 + if level > 0.25 { gone } else { 0.0 } };
            self.loud = (a.now, loud);
            a.mic_heard |= loud > 0.4;
            changed |= a.mic_test.is_some_and(|l| (l - level).abs() > 0.01);
            a.mic_test = Some(level);
            let silent = a.mic_silent().is_some();
            changed |= std::mem::replace(&mut self.silent, silent) != silent;
        }
        a.mic_level = level;
        if a.voice.is_none() && a.call.is_none() {
            return changed;
        }
        let talking = phone.talking();
        for u in a.mates() {
            let on =
                if &*u == ME { voice.is_talking() } else { self.ids.hash(&u).is_some_and(|h| talking.contains(&h)) };
            let p = a.edit(&u);
            changed |= p.talk != on;
            p.talk = on;
        }
        // People in other parts of the room can be heard, too, and those who talk to the whole room always are.
        let beside: Vec<Id> = self.said.under.iter().flat_map(|u| &u.0).map(|h| self.ids.person(h)).collect();
        for u in beside {
            let on = self.ids.hash(&u).is_some_and(|h| talking.contains(&h));
            let p = a.edit(&u);
            changed |= p.talk != on;
            p.talk = on;
        }
        let bands = voice.mixer().bands();
        if a.anyone_talking() || a.bands.iter().any(|b| *b > 0.02) {
            changed |= a.bands != bands;
            a.bands = bands;
        }
        if a.now >= self.health.next {
            self.health.next = a.now + 4.0;
            changed |= a.still_struggling();
            let all: Vec<_> = voice.mixer().health().into_iter().filter(|(_, h)| h.came + h.lost > 60).collect();
            let poor = |h: &warble_voice::jitter::Health| f64::from(h.lost) > f64::from(h.came + h.lost) * 0.12;
            let mut all: Vec<(Hash, bool)> = all.into_iter().map(|(d, h)| (Hash(d), poor(&h))).collect();
            for d in self.core.media().late() {
                all.retain(|(o, _)| *o != d);
                all.push((d, true));
            }
            // One of them alone may have a poor line themselves.
            if !all.is_empty() && all.iter().filter(|(_, bad)| *bad).count() * 2 > all.len() {
                (self.health.bad, self.health.good) = (self.health.bad + 1, 0);
            } else {
                (self.health.bad, self.health.good) = (0, self.health.good + 1);
            }
            if self.health.bad >= 3 {
                changed |= !a.slow;
                a.slow = true;
                if !self.health.said && self.core.media().is_own_line(&all) {
                    self.health.said = true;
                    a.struggling();
                    changed = true;
                }
            }
            if self.health.good >= 5 {
                self.health.said = false;
            }
            if self.health.good >= 5 && a.slow {
                a.slow = false;
                a.toasts.retain(|t| t.icon != Some("signal"));
                changed = true;
            }
        }
        changed
    }

    // ---- sharing the screen ----

    pub fn find_sources(&mut self) {
        // Without leave to see the screen, a Mac says that there is nothing, and asks for it once.
        let list = || warble_screen::find::list().map_err(|e| (e, !warble_screen::find::allowed()));
        self.away(list, |live, a, r| {
            let l = match r {
                Ok(l) => l,
                Err((e, blocked)) => {
                    log::warn!("nothing can be shared: {e}");
                    if blocked && matches!(a.dlg, Some(Dlg::Share { .. })) {
                        a.shut();
                        return a.wishes.push(crate::app::act(App::screen_refused));
                    }
                    vec![]
                }
            };
            // Where the desktop shows its own list, there is nothing to look for again.
            if l.iter().any(|f| f.id != warble_screen::find::PICK) {
                live.sources_at = a.now + LOOK;
            }
            let was: Vec<crate::model::Source> = a.sources.iter().map(|s| s.kind).collect();
            let mut screens = 0;
            let new: Vec<Shareable> = l
                .into_iter()
                .map(|f| {
                    screens += usize::from(f.kind == warble_screen::Kind::Screen);
                    let pick = f.id == warble_screen::find::PICK;
                    let size = if f.size.0 > 0 { format!("{} × {}", f.size.0, f.size.1) } else { String::new() };
                    Shareable {
                        id: f.id,
                        kind: match f.kind {
                            warble_screen::Kind::Game => Source::Game,
                            warble_screen::Kind::Window => Source::Window,
                            warble_screen::Kind::Screen => Source::Screen,
                        },
                        about: if f.app.is_empty() || f.app == f.title { size } else { f.app },
                        title: match f.kind {
                            _ if pick => t!("Screen"),
                            warble_screen::Kind::Screen => t!("Screen {n}", n = screens),
                            _ => f.title,
                        },
                        still: f.still.and_then(|s| {
                            let mut p = warble_screen::Picture::new(s.width, s.height);
                            p.read(&s).ok()?;
                            Some(warble_ui::Picture::pixels(p.width, p.height, p.rgba().ok()?))
                        }),
                        gone: false,
                    }
                })
                .collect();
            if std::mem::take(&mut a.sources_old) {
                still_there(&mut a.sources, &new, a.dlg.as_mut());
            }
            a.sources = in_place(&a.sources, new, a.dlg.as_mut());
            // The first list opens where there is something to pick.
            if was.is_empty()
                && let Some(Dlg::Share { kind, .. }) = &mut a.dlg
                && !a.sources.iter().any(|s| s.kind == *kind)
                && let Some(s) = a.sources.first()
            {
                *kind = s.kind;
            }
        });
    }

    pub fn start_share(&mut self, a: &App, id: String, sound: bool, quality: &str) {
        let of = a.sources.iter().find(|s| s.id == id);
        let kind = match of.map(|s| s.kind) {
            Some(Source::Game) => warble_screen::Kind::Game,
            Some(Source::Screen) => warble_screen::Kind::Screen,
            _ => warble_screen::Kind::Window,
        };
        let (title, game) = of.map_or((String::new(), false), |s| (s.title.clone(), s.kind == Source::Game));
        let Some(phone) = self.phone.clone() else { return };
        let no = self.coming.as_ref().map_or(self.shared, |c| c.no) + 1;
        let plain = match kind {
            warble_screen::Kind::Game => t!("Game"),
            warble_screen::Kind::Screen => t!("Screen"),
            warble_screen::Kind::Window => t!("Window"),
        };
        let showing = Showing { title, plain, game, sound, ..Showing::default() };
        self.coming = Some(Coming { no, showing, news: vec![] });
        let on = Arc::new(AtomicBool::new(false));
        let out = Arc::new(Out { hub: self.core.media().clone(), on: on.clone() });
        let (quality, cursor) = (name_of(quality), a.prefs.stream_cursor);
        // Before the capture begins, so that not even its first picture shows a secret.
        self.curtain.hold(a.shows_secret());
        let curtain = self.curtain.clone();
        let (news, heard) = std::sync::mpsc::channel();
        let wake = self.wake.clone();
        let _ = std::thread::Builder::new().name("share news".into()).spawn(move || {
            for n in heard {
                wake.wake(Wake::Share(no, n));
            }
        });
        // The system may ask for permission, or let the person pick, so this can take a while.
        self.away(
            move || {
                if !warble_screen::find::allowed() {
                    return Err(None);
                }
                let w = warble_screen::What { id: &id, kind, quality, sound, cursor, curtain: &curtain };
                Share::start(w, out, phone, news).map_err(|e| Some(e.to_string()))
            },
            move |l, a, r| {
                // Something else was picked since then.
                let Some(c) = l.coming.take_if(|c| c.no == no) else { return };
                match r {
                    Ok(s) => {
                        if let Some(stream) = a.next_share.take() {
                            a.share = Some(crate::app::Share { stream, asking: false });
                        }
                        let Some(of) = &mut a.share else { return };
                        of.asking = false;
                        // The one before ends first, so that the two never go out together.
                        l.share = None;
                        (l.share, l.shared, l.showing) = (Some(s), no, Some(c.showing));
                        on.store(true, Relaxed);
                        c.news.into_iter().for_each(|n| l.on_share(a, no, n));
                    }
                    Err(why) => {
                        if let Some(w) = why {
                            log::warn!("the screen can't be shared: {w}");
                        }
                        // What was shared before still is.
                        if a.next_share.take().is_none() {
                            a.wishes.push(crate::app::act(App::screen_refused));
                        }
                    }
                }
            },
        );
    }

    pub fn set_share(&mut self, sound: bool, quality: &str) {
        if let Some(s) = &self.share {
            s.set(name_of(quality), sound);
        }
        if let Some(s) = &mut self.showing {
            s.sound = sound;
            let s = s.clone();
            if !s.layers.is_empty() {
                self.send(Do::Show(Some(s)));
            }
        }
    }

    pub fn stop_share(&mut self) {
        self.share = None;
        if self.showing.take().is_some() {
            self.send(Do::Show(None));
        }
    }

    pub fn on_share(&mut self, a: &mut App, no: u64, n: warble_screen::News) {
        if let Some(c) = self.coming.as_mut().filter(|c| c.no == no) {
            return c.news.push(n);
        }
        if no != self.shared {
            return;
        }
        match n {
            warble_screen::News::Sizes(l) => {
                let Some(s) = &mut self.showing else { return };
                let Some(top) = l.first() else { return };
                s.quality = format!("{}p{}", warble_screen::share::lines((top.0, top.1)), top.2);
                s.layers = l;
                let s = s.clone();
                self.send(Do::Show(Some(s)));
            }
            warble_screen::News::Small(small) => {
                if let Some(s) = &mut a.share {
                    s.stream.small = small;
                }
                let Some(s) = &mut self.showing else { return };
                s.small = small;
                let s = s.clone();
                if !s.layers.is_empty() {
                    self.send(Do::Show(Some(s)));
                }
            }
            warble_screen::News::Window => {
                if let Some(s) = &mut a.share {
                    s.stream.title = t!("Window");
                }
                let Some(s) = &mut self.showing else { return };
                (s.title, s.plain) = (t!("Window"), t!("Window"));
                let s = s.clone();
                if !s.layers.is_empty() {
                    self.send(Do::Show(Some(s)));
                }
            }
            warble_screen::News::Ended(why) => {
                log::info!("the share ended: {why}");
                if let Some(stream) = a.next_share.take() {
                    a.share = Some(crate::app::Share { stream, asking: true });
                } else if a.share.is_some() {
                    a.stop_share();
                    a.toast(t!("Your screen isn’t shared any more")).icon = Some("monitor-x");
                }
                self.stop_share();
            }
        }
    }

    // ---- clips and sounds in the chat ----

    pub fn play_clip(&mut self, a: &mut App, chat: &Id, msg: &Id, at: usize, on: bool) {
        let key = (msg.clone(), at);
        if let Some(c) = self.clips.get(&key) {
            return c.pause(!on);
        }
        if on {
            self.start_clip(a, chat, msg, at, 0.0);
        }
    }

    fn start_clip(&mut self, a: &mut App, chat: &Id, msg: &Id, at: usize, from: f64) {
        let key = (msg.clone(), at);
        let Some((_, f, have)) = self.file_ref(chat, msg, at) else {
            a.playing.remove(&key);
            // A link with a video plays in its site's own player.
            return self.play_link(a, chat, msg, at);
        };
        if have != warble_core::api::Have::Here {
            a.playing.remove(&key);
            self.when_here(chat, &f, Then::Play(msg.clone(), at));
            return;
        }
        let Some(voice) = self.voice.clone() else { return };
        let (dir, opener, wake) = (self.core.dir().to_owned(), self.pictures.opener.clone(), self.wake.clone());
        self.away(
            move || {
                let r = warble_core::Reader::open(&dir, &f).map_err(|e| log::warn!("a clip is gone: {e}")).ok()?;
                let of = Arc::new(super::pictures::Sealed(r));
                let c = Clip::start(&opener, of, from, Box::new(Loud(voice.feed())));
                let c = Arc::new(c.map_err(|e| log::warn!("a clip can't be played: {e:?}")).ok()?);
                let weak = Arc::downgrade(&c);
                let _ = std::thread::Builder::new().name("clip".into()).spawn(move || {
                    let mut seen = 0;
                    while let Some(c) = weak.upgrade() {
                        let now = c.serial();
                        drop(c);
                        if std::mem::replace(&mut seen, now) != now {
                            wake.paint();
                        }
                        std::thread::sleep(std::time::Duration::from_millis(12));
                    }
                });
                Some(c)
            },
            move |l, a, c| {
                let Some(c) = c else {
                    a.playing.remove(&key);
                    a.fault(t!("This file can’t be played"));
                    return;
                };
                if let Some(p) = a.playing.get_mut(&key) {
                    c.pause(p.paused);
                    // The slider may have moved again since then.
                    p.jump.take_if(|(_, since)| since.is_infinite());
                    p.video = Some(Arc::new(Film(c.clone())));
                    l.clips.insert(key, c);
                }
            },
        );
    }

    fn play_link(&mut self, a: &mut App, chat: &Id, msg: &Id, at: usize) {
        let m = a.chat(chat).and_then(|c| c.msg(msg));
        let url = m.and_then(|m| match m.files.get(at)? {
            Att::Link(l) => Some(l.url.clone()),
            _ => None,
        });
        a.tube = None;
        let Some(u) = url else { return };
        if a.prefs.embeds
            && warble_embed::works()
            && let Some(v) = Video::read(&u)
        {
            self.tube = Some(super::tube::Playing { video: v, link: u, player: None });
            a.tube = Some(Tube { chat: chat.clone(), key: (msg.clone(), at), ready: false, full: false });
        } else {
            a.asks.push(warble_ui::Ask::Open(u));
        }
    }

    // ---- calls ----

    pub fn on_missed(&mut self, a: &mut App, who: &Hash, out: bool) {
        let u = self.ids.person(who);
        if out {
            if a.call.as_ref().is_some_and(|c| c.with == u) {
                self.gone_from_call(a);
            }
            if a.cur != dm(&u) || a.hidden {
                let v = u.clone();
                let t = a.toast(t!("{name} didn’t answer", name = a.name(&u)));
                t.icon = Some("phone-missed");
                t.button = Some((t!("Call again"), crate::app::act(move |a, c| a.ask_call(c, &v))));
            }
        } else {
            self.tell_missed(a, &u);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_pictures_come_in_small_sizes() {
        let sizes = [1080, 720, 360];
        assert_eq!([210.0, 248.0, 480.0, 700.0, 1400.0].map(|h| fitting(&sizes, h)), [2, 1, 1, 0, 0]);
        assert_eq!(fitting(&[720], 100.0), 0);
        assert_eq!(fitting(&[], 100.0), 0);
    }

    #[test]
    fn what_was_picked_stays_picked() {
        let list = |ids: &[&str]| -> Vec<Shareable> {
            let one = |id: &&str| Shareable {
                id: (*id).into(),
                kind: Source::Window,
                about: String::new(),
                title: (*id).into(),
                still: None,
                gone: false,
            };
            ids.iter().map(one).collect()
        };
        let mut dlg = Dlg::Share { kind: Source::Window, at: 1, sound: false, quality: 0 };
        let mut now = list(&["a", "b"]);
        let mut after = |new: &[&str]| {
            now = in_place(&now, list(new), Some(&mut dlg));
            let Dlg::Share { at, .. } = &dlg else { unreachable!() };
            let show = |s: &Shareable| if s.gone { format!("({})", s.id) } else { s.id.clone() };
            (now.iter().map(show).collect::<Vec<_>>().join(" "), now.get(*at).map(show))
        };
        assert_eq!(after(&["c", "b", "a"]), ("a b c".into(), Some("b".into())));
        // Nothing moves up when something before it closes.
        assert_eq!(after(&["b", "d", "c"]), ("(a) b c d".into(), Some("b".into())));
        // Nothing else is picked when what was picked closes.
        assert_eq!(after(&["d", "c"]), ("(a) (b) c d".into(), None));
        assert_eq!(after(&["d", "c", "e", "a"]), ("a (b) c d e".into(), None));
        // What closed until the list opens again isn't in it any more.
        let mut old = list(&["a", "b", "c"]);
        dlg = Dlg::Share { kind: Source::Window, at: 1, sound: false, quality: 0 };
        still_there(&mut old, &list(&["c", "b"]), Some(&mut dlg));
        assert!(old.iter().map(|s| &*s.id).eq(["b", "c"]) && matches!(dlg, Dlg::Share { at: 0, .. }));
        dlg = Dlg::Share { kind: Source::Window, at: 0, sound: false, quality: 0 };
        still_there(&mut old, &list(&["c"]), Some(&mut dlg));
        assert!(old.iter().map(|s| &*s.id).eq(["c"]) && matches!(dlg, Dlg::Share { at: 0, .. }));
        // The next time, the list starts anew.
        assert!(in_place(&now, list(&["e", "d"]), None).iter().map(|s| &*s.id).eq(["e", "d"]));
    }
}
