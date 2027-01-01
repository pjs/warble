// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a bot hears, sees and plays while it is in voice.
//!
//! It has no microphone and no speakers, so a clock of its own hands out and takes in 10 ms at a time.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use warble_crypto::Hash;
use warble_voice::jitter::Incoming;
use warble_voice::{From, Kind, Level, Line, Sender, Sort, UNIT};

use super::Bytes;
use super::messages::{Event, Person, SoundEvent, VideoEvent};
use super::run::Pipe;
use crate::media::{self, Frame, Hub, Sink};

/// One unit in both channels.
const STEP: usize = UNIT * 2;
/// Someone who plays gets to go on once no more than this is left.
const ENOUGH: usize = 48_000;
/// Nobody plays more than this at once: ten minutes.
const MOST: usize = 48_000 * 2 * 600;

struct Out(Arc<Hub>);

impl Line for Out {
    fn wanted(&self, _: Kind) -> [bool; 3] {
        self.0.wanted(media::Kind::Voice)
    }

    fn send(&self, _: Kind, level: Level, seq: u32, packet: &[u8]) {
        self.0.send_sound(media::Kind::Voice, level as u8, seq, packet);
    }

    fn gain(&self, _: &From, _: Kind) -> Option<f32> {
        Some(1.0)
    }
}

#[derive(Default)]
struct State {
    listens: bool,
    from: HashMap<(Hash, bool), Incoming>,
    /// Who is behind a device, by the names they have in the room.
    people: HashMap<Hash, Person>,
    plays: VecDeque<f32>,
    /// Actions that are done once enough has been played.
    after: Vec<i64>,
    rate: u32,
}

struct Ears {
    state: Mutex<State>,
    pipe: Mutex<Option<Pipe>>,
    hub: Arc<Hub>,
    began: Instant,
}

/// Is there while the bot is in voice.
pub struct Sound {
    hub: Arc<Hub>,
    ears: Arc<Ears>,
    clock: tokio::task::JoinHandle<()>,
}

impl Ears {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pipe(&self) -> Option<Pipe> {
        self.pipe.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn now(&self) -> f64 {
        self.began.elapsed().as_secs_f64() * 1000.0
    }
}

impl Sink for Ears {
    fn sound(&self, from: &Hash, kind: media::Kind, _: u8, seq: u32, data: &[u8]) {
        let now = self.now();
        let mut s = self.state();
        if !s.listens || !s.people.contains_key(from) {
            return;
        }
        let who = (*from, kind == media::Kind::Sound);
        if !s.from.contains_key(&who)
            && let Some(i) = Incoming::new()
        {
            s.from.insert(who, i);
        }
        if let Some(i) = s.from.get_mut(&who) {
            i.put(seq, data, now);
        }
    }

    fn video(&self, from: &Hash, f: Frame) {
        if f.codec != crate::media::H264 {
            return;
        }
        let Some(person) = self.state().people.get(from).cloned() else { return };
        let Some(p) = self.pipe() else { return };
        let e = VideoEvent {
            person,
            at: i64::from(f.at),
            key: f.key,
            codec: "h264".into(),
            width: i64::from(f.size.0),
            height: i64::from(f.size.1),
            data: Bytes(f.data),
        };
        // Nothing after a picture that was left out can be decoded, up to the next one that stands by itself.
        if !p.quick(&Event::Video(e)) {
            self.hub.broken(from);
        }
    }

    fn call(&self, who: &[Hash]) {
        let who: HashSet<&Hash> = who.iter().collect();
        self.state().from.retain(|(d, _), _| who.contains(d));
    }
}

impl Sound {
    /// `done` hears the numbers of the actions that have played.
    pub fn start(hub: Arc<Hub>, rate: u32, listens: bool, done: impl Fn(i64) + Send + 'static) -> Self {
        let state = Mutex::new(State { rate, listens, ..State::default() });
        let ears = Arc::new(Ears { state, pipe: Mutex::default(), hub: hub.clone(), began: Instant::now() });
        hub.listen(Some(ears.clone()));
        let (e, h) = (ears.clone(), hub.clone());
        let clock = tokio::spawn(async move {
            let line = Out(h);
            let mut out = Sender::new(Kind::Voice, Sort::Music, 2, rate);
            let mut clock = tokio::time::interval(Duration::from_millis(10));
            for seq in 0..=u32::MAX {
                clock.tick().await;
                step(&e, &line, &mut out, seq, &done);
            }
        });
        Self { hub, ears, clock }
    }

    pub fn set_pipe(&self, p: Option<Pipe>) {
        *self.ears.pipe.lock().unwrap_or_else(PoisonError::into_inner) = p;
    }

    pub fn set_people(&self, people: HashMap<Hash, Person>, rate: u32) {
        let mut s = self.ears.state();
        s.people = people;
        s.rate = rate;
    }

    pub fn listen(&self, on: bool) {
        let mut s = self.ears.state();
        s.listens = on;
        if !on {
            s.from.clear();
        }
    }

    /// Plays this after what is still waiting. The number comes back when there is room for more.
    pub fn play(&self, pcm: &[u8], n: Option<i64>) -> Result<(), &'static str> {
        let (all, rest) = pcm.as_chunks::<2>();
        if !rest.is_empty() || !all.len().is_multiple_of(2) {
            return Err("sound has to be 16-bit samples in two channels");
        }
        let mut s = self.ears.state();
        if s.plays.len() + all.len() > MOST {
            return Err("that is more than ten minutes at once");
        }
        s.plays.extend(all.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0));
        s.after.extend(n);
        Ok(())
    }

    /// Gives the numbers of the actions that won't play any more.
    pub fn quiet(&self) -> Vec<i64> {
        let mut s = self.ears.state();
        s.plays.clear();
        std::mem::take(&mut s.after)
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.clock.abort();
        self.hub.listen(None);
    }
}

fn step(e: &Ears, line: &dyn Line, out: &mut Sender, seq: u32, done: &impl Fn(i64)) {
    let now = e.now();
    let mut heard: Vec<(Person, bool, Vec<f32>)> = vec![];
    let (mut unit, mut over) = (None, vec![]);
    {
        let mut s = e.state();
        let s = &mut *s;
        for ((d, stream), i) in &mut s.from {
            let mut pcm = vec![0.0; STEP];
            if i.take(&mut pcm, now)
                && let Some(p) = s.people.get(d)
            {
                heard.push((p.clone(), *stream, pcm));
            }
        }
        out.set(2, s.rate);
        if !s.plays.is_empty() {
            let n = s.plays.len().min(STEP);
            let mut pcm: Vec<f32> = s.plays.drain(..n).collect();
            pcm.resize(STEP, 0.0);
            unit = Some((pcm, s.plays.is_empty()));
        }
        if s.plays.len() <= ENOUGH {
            over = std::mem::take(&mut s.after);
        }
    }
    if let Some((pcm, last)) = unit {
        out.push(line, seq, &pcm, last);
    } else if out.is_live() {
        out.push(line, seq, &[0.0; STEP], true);
    }
    over.into_iter().for_each(done);
    if heard.is_empty() {
        return;
    }
    let Some(p) = e.pipe() else { return };
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    for (person, stream, pcm) in heard {
        let pcm = pcm.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
        p.quick(&Event::Sound(SoundEvent { person, stream, at, pcm: Bytes(pcm) }));
    }
}
