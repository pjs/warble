// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Everyone at once.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::dsp::{Bands, Limiter};
use crate::jitter::{Health, Incoming};
use crate::send::{From, Kind, Line};

/// How long a ring stays lit after the last sound, in milliseconds. It bridges the gaps between words.
const HOLD: f64 = 350.0;
/// How loud something has to be to count as talking.
const TALK: f32 = 0.012;

struct Person {
    sound: Incoming,
    talked: f64,
    gain: f32,
}

#[derive(Default)]
struct State {
    all: HashMap<(From, Kind), Person>,
    clips: Vec<Clip>,
    bands: Bands,
    limiter: Limiter,
    /// How loud everything is, and whether anything is heard at all.
    volume: f32,
    deaf: bool,
}

/// Sound that this app makes itself: a signal, or a file someone plays.
struct Clip {
    pcm: Arc<Mutex<Tape>>,
    loud: f32,
    /// Is heard even when nothing from the call is.
    always: bool,
}

#[derive(Default)]
struct Tape {
    pcm: VecDeque<f32>,
    paused: bool,
    /// Nothing more is coming.
    over: bool,
    /// How many stereo samples were played.
    played: u64,
}

/// The way to feed a longer sound bit by bit. It stops once this is gone.
pub struct Feed {
    tape: Arc<Mutex<Tape>>,
    /// Tells whoever runs the speakers that it goes on after a pause. They may be off by then.
    wake: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Feed {
    fn tape(&self) -> MutexGuard<'_, Tape> {
        self.tape.lock().expect("nobody panics here")
    }

    #[cfg(feature = "devices")]
    pub(crate) fn waking(mut self, wake: impl Fn() + Send + Sync + 'static) -> Self {
        self.wake = Some(Box::new(wake));
        self
    }

    /// Adds stereo sound at the end.
    pub fn push(&self, pcm: &[f32]) {
        self.tape().pcm.extend(pcm);
    }

    /// How many seconds are left before it runs dry.
    pub fn left(&self) -> f64 {
        self.tape().pcm.len() as f64 / 96_000.0
    }

    /// How many seconds were played.
    pub fn played(&self) -> f64 {
        self.tape().played as f64 / 48_000.0
    }

    pub fn pause(&self, yes: bool) {
        let was = std::mem::replace(&mut self.tape().paused, yes);
        if let Some(w) = self.wake.as_ref().filter(|_| was && !yes) {
            w();
        }
    }

    /// Forgets what wasn't played yet, as when someone jumps to another place.
    pub fn clear(&self) {
        self.tape().pcm.clear();
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let mut t = self.tape();
        t.pcm.clear();
        // What nobody can go on with would wait for ever.
        (t.over, t.paused) = (true, false);
    }
}

pub struct Mixer {
    s: Mutex<State>,
    start: Instant,
}

impl Default for Mixer {
    fn default() -> Self {
        Self { s: Mutex::new(State { volume: 1.0, ..State::default() }), start: Instant::now() }
    }
}

impl Mixer {
    fn state(&self) -> MutexGuard<'_, State> {
        self.s.lock().expect("nobody panics here")
    }

    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    /// Takes a packet that has just come.
    pub fn put(&self, from: &From, kind: Kind, seq: u32, packet: &[u8]) {
        let now = self.now();
        let mut s = self.state();
        if let std::collections::hash_map::Entry::Vacant(e) = s.all.entry((*from, kind)) {
            let Some(sound) = Incoming::new() else { return };
            e.insert(Person { sound, talked: f64::MIN, gain: 1.0 });
        }
        if let Some(p) = s.all.get_mut(&(*from, kind)) {
            p.sound.put(seq, packet, now);
        }
    }

    /// Forgets whoever isn't in the call any more.
    pub fn keep(&self, who: &[From]) {
        self.state().all.retain(|(f, _), _| who.contains(f));
    }

    /// How the sound of each of them has been arriving.
    pub fn health(&self) -> Vec<(From, Health)> {
        let mut s = self.state();
        s.all.iter_mut().filter(|((_, k), _)| *k != Kind::Screen).map(|((f, _), p)| (*f, p.sound.health())).collect()
    }

    pub fn is_talking(&self, from: &From) -> bool {
        let now = self.now();
        let s = self.state();
        [Kind::Voice, Kind::Room].iter().any(|k| s.all.get(&(*from, *k)).is_some_and(|p| now - p.talked < HOLD))
    }

    /// Whether anyone else is heard right now.
    pub fn is_anyone_talking(&self) -> bool {
        let now = self.now();
        self.state().all.iter().any(|((_, k), p)| *k != Kind::Screen && p.gain > 0.0 && now - p.talked < HOLD)
    }

    pub fn bands(&self) -> [f32; 5] {
        self.state().bands.levels()
    }

    /// Shows the bars something that isn't played here, which is this person's own voice.
    pub fn show(&self, pcm: &[f32]) {
        self.state().bands.feed(pcm);
    }

    pub fn set(&self, volume: f32, deaf: bool) {
        let mut s = self.state();
        (s.volume, s.deaf) = (volume, deaf);
    }

    /// Plays a short sound.
    pub fn play(&self, pcm: Vec<f32>, loud: f32) {
        let pcm = pcm.into_iter().flat_map(|x| [x, x]).collect();
        let tape = Tape { pcm, over: true, ..Tape::default() };
        self.state().clips.push(Clip { pcm: Arc::new(Mutex::new(tape)), loud, always: true });
    }

    /// Plays something longer.
    pub fn feed(&self, loud: f32) -> Feed {
        let tape = Arc::new(Mutex::new(Tape::default()));
        self.state().clips.push(Clip { pcm: tape.clone(), loud, always: false });
        Feed { tape, wake: None }
    }

    /// Whether a sound of this app's own is on. One that waits in a pause doesn't need the speakers.
    pub fn has_clips(&self) -> bool {
        self.state().clips.iter().any(|c| !c.pcm.lock().expect("nobody panics here").paused)
    }

    /// Fills `out` with stereo sound. `each` gets the sound of everyone by themselves before it is mixed.
    pub fn mix(&self, line: Option<&dyn Line>, out: &mut [f32], mut each: impl FnMut(&From, Kind, &[f32])) {
        out.fill(0.0);
        let now = self.now();
        let mut one = vec![0.0; out.len()];
        let mut s = self.state();
        let State { all, clips, bands, limiter, volume, deaf } = &mut *s;
        for ((from, kind), p) in all.iter_mut() {
            if !p.sound.take(&mut one, now) {
                continue;
            }
            if p.sound.loud() > TALK {
                p.talked = now;
            }
            each(from, *kind, &one);
            let want = if *deaf { 0.0 } else { line.map_or(1.0, |l| l.gain(from, *kind)) };
            // Changes come gradually, or they would click.
            let step = (want - p.gain) / (out.len() / 2) as f32;
            for (o, i) in out.chunks_exact_mut(2).zip(one.chunks_exact(2)) {
                p.gain += step;
                o[0] += i[0] * p.gain;
                o[1] += i[1] * p.gain;
            }
            p.gain = want;
        }
        bands.feed(out);
        clips.retain(|c| {
            let mut t = c.pcm.lock().expect("nobody panics here");
            if t.paused || (*deaf && !c.always) {
                return !(t.over && t.pcm.is_empty());
            }
            let n = t.pcm.len().min(out.len());
            for (o, i) in out.iter_mut().zip(t.pcm.drain(..n)) {
                *o += i * c.loud;
            }
            t.played += n as u64 / 2;
            !(t.over && t.pcm.is_empty())
        });
        out.iter_mut().for_each(|o| *o *= *volume);
        limiter.run(out);
    }
}
