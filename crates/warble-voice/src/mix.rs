// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Everyone at once.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::Instant;

use crate::dsp::{Bands, Limiter};
use crate::jitter::{Health, Incoming, Turn};
use crate::send::{From, Kind, Line};

/// How long a ring stays lit after the last sound, in milliseconds. It bridges the gaps between words.
const HOLD: f64 = 350.0;
/// How loud something has to be to count as talking.
const TALK: f32 = 0.012;

/// How many packets may wait to be looked at while nothing is played.
const PILE: usize = 64;

/// A packet and when it came.
struct Came {
    from: From,
    kind: Kind,
    seq: u32,
    packet: Vec<u8>,
    at: f64,
    /// What their sound is decoded with, if they weren't heard before. It takes a while to make, so the sound card gets it
    /// ready.
    fresh: Option<Incoming>,
}

struct Person {
    sound: Incoming,
    talked: f64,
    /// Nothing until someone said how loud they are to be. Nobody hears them before that.
    gain: Option<f32>,
}

struct State {
    came: mpsc::Receiver<Came>,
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

impl State {
    /// Puts what came where it belongs.
    fn sort(&mut self) {
        while let Ok(c) = self.came.try_recv() {
            if let std::collections::hash_map::Entry::Vacant(e) = self.all.entry((c.from, c.kind)) {
                let Some(sound) = c.fresh.or_else(Incoming::new) else { continue };
                e.insert(Person { sound, talked: f64::MIN, gain: None });
            }
            if let Some(p) = self.all.get_mut(&(c.from, c.kind)) {
                p.sound.put(c.seq, &c.packet, c.at);
            }
        }
    }
}

pub struct Mixer {
    s: Mutex<State>,
    /// What comes takes this way, so that the sound card never has to wait for the network, which a busy game may have
    /// stopped in the middle of its work.
    to: mpsc::Sender<Came>,
    pile: AtomicUsize,
    /// Who has something here to decode their sound with.
    known: Mutex<HashSet<(From, Kind)>>,
    start: Instant,
}

impl Default for Mixer {
    fn default() -> Self {
        let (to, came) = mpsc::channel();
        let s = State {
            came,
            all: HashMap::new(),
            clips: vec![],
            bands: Bands::default(),
            limiter: Limiter::default(),
            volume: 1.0,
            deaf: false,
        };
        Self { s: Mutex::new(s), to, pile: AtomicUsize::new(0), known: Mutex::default(), start: Instant::now() }
    }
}

impl Mixer {
    fn state(&self) -> MutexGuard<'_, State> {
        self.s.lock().expect("nobody panics here")
    }

    /// The same with everything in it that has come.
    fn sorted(&self) -> MutexGuard<'_, State> {
        let mut s = self.state();
        self.pile.store(0, Ordering::Relaxed);
        s.sort();
        s
    }

    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    /// Takes a packet that has just come.
    pub fn put(&self, from: &From, kind: Kind, seq: u32, packet: &[u8]) {
        let at = self.now();
        let is_new = self.known.lock().expect("nobody panics here").insert((*from, kind));
        let fresh = if is_new { Incoming::new() } else { None };
        let _ = self.to.send(Came { from: *from, kind, seq, packet: packet.to_vec(), at, fresh });
        if self.pile.fetch_add(1, Ordering::Relaxed) > PILE {
            drop(self.sorted());
        }
    }

    /// Forgets whoever isn't in the call any more.
    pub fn keep(&self, who: &[From]) {
        self.known.lock().expect("nobody panics here").retain(|(f, _)| who.contains(f));
        self.sorted().all.retain(|(f, _), _| who.contains(f));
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
        self.state()
            .all
            .iter()
            .any(|((_, k), p)| *k != Kind::Screen && p.gain.is_some_and(|g| g > 0.0) && now - p.talked < HOLD)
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
    pub fn mix(&self, line: Option<&dyn Line>, turn: Turn, out: &mut [f32], mut each: impl FnMut(&From, Kind, &[f32])) {
        out.fill(0.0);
        let now = self.now();
        let mut one = vec![0.0; out.len()];
        let mut s = self.sorted();
        let State { all, clips, bands, limiter, volume, deaf, .. } = &mut *s;
        for ((from, kind), p) in all.iter_mut() {
            if !p.sound.take_in(turn, &mut one, now) {
                continue;
            }
            if p.sound.loud() > TALK {
                p.talked = now;
            }
            each(from, *kind, &one);
            let want = if *deaf { Some(0.0) } else { line.map_or(Some(1.0), |l| l.gain(from, *kind)) };
            let Some(want) = want.or(p.gain) else { continue };
            let mut gain = p.gain.replace(want).unwrap_or(want);
            // Changes come gradually, or they would click.
            let step = (want - gain) / (out.len() / 2) as f32;
            for (o, i) in out.chunks_exact_mut(2).zip(one.chunks_exact(2)) {
                gain += step;
                o[0] += i[0] * gain;
                o[1] += i[1] * gain;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sound_card_gets_all_it_needs_for_someone_new() {
        let (m, a, b) = (Mixer::default(), [1; 48], [2; 48]);
        let fresh = |who: &[From]| {
            who.iter().for_each(|f| m.put(f, Kind::Voice, 0, &[0, 0]));
            let s = m.state();
            s.came.try_iter().map(|c| c.fresh.is_some()).collect::<Vec<_>>()
        };
        assert_eq!(fresh(&[a, a, b, a]), [true, false, true, false]);
        m.keep(&[b]);
        assert_eq!(fresh(&[a, b]), [true, false], "who comes back is new");
    }
}
