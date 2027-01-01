// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Between the calls of the core and the sound card and the screens.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use warble_core::media::{Frame, Hub, Kind as Sort, Sink};
use warble_crypto::Hash;
use warble_media::Speaker;
use warble_screen::code::{PLAYS, PLAYS_AV1, Plays};
use warble_screen::{Asked, Look, Packet, Player, Shown};
use warble_ui::el::{self, Video};
use warble_ui::window::Waker;
use warble_voice::{Feed, From, Kind, Level, Line, Voice};

use super::Wake;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Everything that goes out to a call and comes in from it.
pub struct Phone {
    hub: Arc<Hub>,
    voice: Arc<Voice>,
    wake: Waker<Wake>,
    players: Mutex<HashMap<Hash, Player>>,
    /// Whose AV1 has stopped a decoder. They only get asked for H.264 until Warble starts again.
    refused: Mutex<HashSet<Hash>>,
    /// How loud the streams of people are.
    loud: Mutex<HashMap<Hash, f32>>,
    /// The people who are elsewhere in the same room, and how loud they are.
    beside: Mutex<HashSet<Hash>>,
    under: AtomicU32,
    /// The devices in the call.
    inside: Mutex<Vec<Hash>>,
}

fn sort(k: Kind) -> Sort {
    match k {
        Kind::Voice => Sort::Voice,
        Kind::Room => Sort::Room,
        Kind::Screen => Sort::Sound,
    }
}

impl Phone {
    pub fn new(hub: Arc<Hub>, voice: Arc<Voice>, wake: Waker<Wake>) -> Arc<Self> {
        let me = Self {
            hub,
            voice,
            wake,
            players: Mutex::default(),
            refused: Mutex::default(),
            loud: Mutex::default(),
            beside: Mutex::default(),
            under: AtomicU32::new(0),
            inside: Mutex::default(),
        };
        let me = Arc::new(me);
        me.hub.listen(Some(me.clone()));
        me
    }

    /// Starts to take someone's stream.
    pub fn watch(&self, who: &Hash) -> Option<Arc<dyn Video>> {
        let mut l = lock(&self.players);
        if let Some(p) = l.get(who) {
            return Some(Arc::new(Screen(p.look())));
        }
        let (wake, first) = (self.wake.clone(), AtomicBool::new(true));
        // With the first picture, what stood in its place goes as well.
        let new =
            move || if first.swap(false, Relaxed) { wake.wake(Wake::Do(Box::new(|_, _| ()))) } else { wake.paint() };
        let p = Player::with(new).map_err(|e| log::warn!("a stream can't be shown: {e}")).ok()?;
        if lock(&self.refused).contains(who) {
            p.refuse();
        }
        let look = p.look();
        l.insert(*who, p);
        Some(Arc::new(Screen(look)))
    }

    /// The formats this computer can play apart from H.264. It learns while it plays which ones are too much for it.
    pub fn plays(&self, who: &Hash) -> Plays {
        let refused = || if lock(&self.refused).contains(who) { PLAYS & !PLAYS_AV1 } else { PLAYS };
        lock(&self.players).get(who).map_or_else(refused, Player::plays)
    }

    pub fn unwatch(&self, who: &Hash) {
        if lock(&self.players).remove(who).is_some_and(|p| p.refuses()) {
            lock(&self.refused).insert(*who);
        }
    }

    pub fn set_loud(&self, who: &Hash, percent: u32) {
        lock(&self.loud).insert(*who, percent as f32 / 100.0);
    }

    /// Who talks in another part of the room, and how loud that is here in percent.
    pub fn set_beside(&self, who: HashSet<Hash>, percent: u32) {
        *lock(&self.beside) = who;
        self.under.store(percent, Relaxed);
    }

    /// The people who are heard right now.
    pub fn talking(&self) -> HashSet<Hash> {
        let all = lock(&self.inside).clone();
        all.iter().filter(|d| self.voice.mixer().is_talking(&d.0)).filter_map(|d| self.hub.person(d)).collect()
    }
}

impl Line for Phone {
    fn wanted(&self, kind: Kind) -> [bool; 3] {
        self.hub.wanted(sort(kind))
    }

    fn send(&self, kind: Kind, level: Level, seq: u32, packet: &[u8]) {
        self.hub.send_sound(sort(kind), level as u8, seq, packet);
    }

    fn gain(&self, from: &From, kind: Kind) -> Option<f32> {
        let d = Hash(*from);
        let (who, of) = self.hub.gain(&d)?;
        let who = who.unwrap_or(d);
        Some(match kind {
            // Someone you muted may still show something worth hearing.
            Kind::Screen => self.loud.try_lock().ok()?.get(&who).copied().unwrap_or(0.7),
            Kind::Voice if self.beside.try_lock().ok()?.contains(&who) => of * self.under.load(Relaxed) as f32 / 100.0,
            Kind::Voice | Kind::Room => of,
        })
    }
}

impl Sink for Phone {
    fn sound(&self, from: &Hash, kind: Sort, _: u8, seq: u32, data: &[u8]) {
        let kind = match kind {
            Sort::Voice => Kind::Voice,
            Sort::Room => Kind::Room,
            Sort::Sound => Kind::Screen,
            Sort::Video => return,
        };
        self.voice.mixer().put(&from.0, kind, seq, data);
    }

    fn video(&self, from: &Hash, f: Frame) {
        let Some(who) = self.hub.person(from) else { return };
        let Frame { level, seq, key, codec, size, at, data } = f;
        let fine = match lock(&self.players).get(&who) {
            Some(p) => p.push(Packet { level, seq, key, codec, size, at, data }),
            None => true,
        };
        if !fine {
            self.hub.broken(from);
        }
    }

    fn call(&self, who: &[Hash]) {
        *lock(&self.inside) = who.to_vec();
        let who: Vec<From> = who.iter().map(|h| h.0).collect();
        self.voice.mixer().keep(&who);
    }
}

/// What someone shares goes out this way.
pub struct Out {
    pub hub: Arc<Hub>,
    /// It waits until the stream before it has ended.
    pub on: Arc<AtomicBool>,
}

impl warble_screen::Line for Out {
    fn watched(&self) -> [Asked; 3] {
        if !self.on.load(Relaxed) {
            return Default::default();
        }
        self.hub.watched().map(|w| Asked { on: w.on, key: w.key, plays: w.plays, less: w.less })
    }

    fn send(&self, p: Packet) {
        let Packet { level, seq, key, codec, size, at, data } = p;
        if self.on.load(Relaxed) {
            self.hub.send_video(&Frame { level, seq, key, codec, size, at, data });
        }
    }
}

fn frame(s: Shown) -> el::Frame {
    el::Frame { width: s.width, height: s.height, planes: s.planes, strides: s.strides }
}

/// A stream in a window.
pub struct Screen(pub Arc<Look>);

impl Video for Screen {
    fn serial(&self) -> u64 {
        self.0.serial()
    }
    fn frame(&self) -> Option<el::Frame> {
        self.0.picture().map(frame)
    }
}

/// A clip in the chat.
pub struct Film(pub Arc<warble_media::Clip>);

impl Video for Film {
    fn serial(&self) -> u64 {
        self.0.serial()
    }
    fn frame(&self) -> Option<el::Frame> {
        self.0.picture().map(frame)
    }
}

/// The sound of a clip.
pub struct Loud(pub Feed);

impl Speaker for Loud {
    fn push(&self, pcm: &[f32]) {
        self.0.push(pcm);
    }
    fn left(&self) -> f64 {
        self.0.left()
    }
    fn played(&self) -> f64 {
        self.0.played()
    }
    fn pause(&self, yes: bool) {
        self.0.pause(yes);
    }
}
