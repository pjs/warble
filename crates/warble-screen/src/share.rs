// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Encodes what is captured, at up to three sizes, each only while someone watches it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fast_image_resize::Resizer;
use warble_voice::{Kind, Sender as Voice, Sort, UNIT};

use crate::code::{Encode, H264, Plan, encoder};
use crate::picture::{Slot, Took, fit};
use crate::{Picture, Res, Shot, say};

/// How a stream looks to those who watch it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Quality {
    /// Fits each connection.
    #[default]
    Auto,
    /// For fast games.
    Smooth,
    /// For text and code.
    Sharp,
    /// Everything the screen shows.
    Source,
}

/// One encoded picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Packet {
    /// The size, from 0 for the largest to 2 for the smallest.
    pub level: u8,
    pub seq: u32,
    /// It needs none of those before it.
    pub key: bool,
    pub codec: u8,
    pub size: (u16, u16),
    /// When it was captured, in milliseconds since the stream began.
    pub at: u32,
    pub data: Vec<u8>,
}

/// The way to those who watch.
pub trait Line: Send + Sync {
    /// Which sizes someone watches, and which of them need a picture that stands by itself.
    fn watched(&self) -> [(bool, bool); 3];
    fn send(&self, p: Packet);
}

/// The newest picture of a stream, for the windows that show it.
#[derive(Default)]
pub struct Look {
    serial: AtomicU64,
    now: Mutex<Option<Shown>>,
    /// Someone here looks at it.
    pub wanted: AtomicBool,
}

/// A picture that several windows can show at once.
#[derive(Clone, Debug)]
pub struct Shown {
    pub width: u32,
    pub height: u32,
    pub planes: Arc<[Vec<u8>; 3]>,
    pub strides: [u32; 3],
}

impl Look {
    /// Changes with every picture.
    pub fn serial(&self) -> u64 {
        self.serial.load(Relaxed)
    }

    pub fn picture(&self) -> Option<Shown> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn put(&self, p: Picture) {
        let p = Shown { width: p.width, height: p.height, planes: Arc::new(p.planes), strides: p.strides };
        *self.now.lock().unwrap_or_else(PoisonError::into_inner) = Some(p);
        self.serial.fetch_add(1, Relaxed);
    }
}

/// What becomes of a share.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// The sizes there are, the largest first: width, height, pictures in a second, and kilobits in a second.
    Sizes(Vec<(u32, u32, u32, u32)>),
    /// The window was closed, or it can't be captured any more.
    Ended(String),
}

/// The three plans for a picture of this size.
pub fn plans(q: Quality, game: bool, from: (u32, u32)) -> Vec<Plan> {
    let (most, fps, bits) = match q {
        Quality::Auto if game => ((1920, 1080), 60, 0.070),
        Quality::Auto => ((2560, 1440), 30, 0.060),
        Quality::Smooth => ((1920, 1080), 60, 0.080),
        Quality::Sharp => ((3840, 2160), 20, 0.110),
        Quality::Source => ((3840, 2160), 60, 0.080),
    };
    let text = matches!(q, Quality::Sharp) || matches!(q, Quality::Auto) && !game;
    let one = |most: (u32, u32), fps: u32, bits: f64| {
        let size = fit(from, most);
        let kbps = f64::from(size.0 * size.1) * f64::from(fps) * bits / 1000.0;
        Plan { size, fps, kbps: (kbps as u32).clamp(400, 30_000), text }
    };
    let mut all = vec![one(most, fps, bits)];
    for (most, fps) in [((1280, 720), fps), ((854, 480), fps.min(30))] {
        // A size that is hardly smaller than the one before it helps nobody.
        if lines(fit(from, most)) * 10 <= lines(all[all.len() - 1].size) * 8 {
            all.push(one(most, fps, 0.055));
        }
    }
    all
}

/// The number that a size goes by, such as 1080.
pub fn lines(size: (u32, u32)) -> u32 {
    let (long, short) = (size.0.max(size.1), size.0.min(size.1));
    // A very wide screen is called by the size it was made to fit.
    short.max(long * 9 / 16)
}

struct Set {
    quality: Quality,
    sound: bool,
}

/// A stream from this computer. It ends when this is dropped.
pub struct Share {
    slot: Arc<Slot>,
    look: Arc<Look>,
    set: Arc<Mutex<Set>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// The capture, which ends before the slot it fills.
    capture: Option<Box<dyn Send>>,
}

impl Share {
    /// Encodes what comes into `slot` until `capture` ends or this is dropped.
    pub fn new(slot: Arc<Slot>, game: bool, quality: Quality, line: Arc<dyn Line>, news: Sender<News>) -> Res<Self> {
        let look = Arc::new(Look::default());
        let set = Arc::new(Mutex::new(Set { quality, sound: true }));
        let stop = Arc::new(AtomicBool::new(false));
        let mut work = Work {
            slot: slot.clone(),
            look: look.clone(),
            set: set.clone(),
            line,
            news,
            game,
            began: Instant::now(),
            shot: None,
            whole: Picture::default(),
            fresh: false,
            changed: Instant::now(),
            levels: vec![],
            made_for: None,
            told: vec![],
            by: Resizer::new(),
            slow: 0,
            busy: 0.0,
            calm: Instant::now(),
            next_look: Instant::now(),
        };
        let end = stop.clone();
        let thread = std::thread::Builder::new()
            .name("share".into())
            .spawn(move || {
                let why = work.run(&end);
                if let Some(why) = why {
                    let _ = work.news.send(News::Ended(why));
                }
            })
            .map_err(say("share"))?;
        Ok(Self { slot, look, set, stop, thread: Some(thread), capture: None })
    }

    /// Keeps the capture for as long as the share runs.
    pub fn keep(&mut self, capture: Box<dyn Send>) {
        self.capture = Some(capture);
    }

    pub fn set(&self, quality: Quality, sound: bool) {
        *self.set.lock().unwrap_or_else(PoisonError::into_inner) = Set { quality, sound };
    }

    /// What it shows, for the one who shares.
    pub fn look(&self) -> Arc<Look> {
        self.look.clone()
    }

    /// Takes the sound that goes with it.
    pub fn hear(&self, line: Arc<dyn warble_voice::Line>) -> Hear {
        Hear { line, set: self.set.clone(), voice: Voice::new(Kind::Screen, Sort::Music, 2, 128), ..Hear::blank() }
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        self.capture = None;
        self.slot.end("stopped");
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Size {
    plan: Plan,
    enc: Option<Box<dyn Encode>>,
    small: Picture,
    seq: u32,
    due: Instant,
    /// The last picture was taken when this one was already encoded.
    seen: u64,
    key: bool,
    failed: u32,
}

struct Work {
    slot: Arc<Slot>,
    look: Arc<Look>,
    set: Arc<Mutex<Set>>,
    line: Arc<dyn Line>,
    news: Sender<News>,
    game: bool,
    began: Instant,
    shot: Option<Shot>,
    /// The shot with its colours apart, once someone needs it.
    whole: Picture,
    fresh: bool,
    changed: Instant,
    levels: Vec<Size>,
    made_for: Option<(Quality, (u32, u32))>,
    told: Vec<(u32, u32, u32, u32)>,
    by: Resizer,
    /// How many times the pictures became fewer, because this computer can't keep up.
    slow: u32,
    busy: f64,
    calm: Instant,
    next_look: Instant,
}

/// A still picture gets a little better with every frame, for this long.
const SETTLE: Duration = Duration::from_millis(700);

impl Work {
    fn run(&mut self, stop: &AtomicBool) -> Option<String> {
        let mut shots = 0u64;
        while !stop.load(Relaxed) {
            let now = Instant::now();
            let due = self.levels.iter().filter(|l| l.enc.is_some()).map(|l| l.due).min();
            let wait = due.map_or(Duration::from_millis(40), |d| d.saturating_duration_since(now));
            match self.slot.take(wait.min(Duration::from_millis(40))) {
                Took::Shot(s) => {
                    if let Some(old) = self.shot.replace(s) {
                        self.slot.give_back(old);
                    }
                    (self.fresh, self.changed) = (true, Instant::now());
                    shots += 1;
                }
                Took::Nothing => {}
                Took::End(why) => return (!stop.load(Relaxed)).then_some(why),
            }
            let Some(s) = &self.shot else { continue };
            let from = (s.width, s.height);
            if from.0 < 16 || from.1 < 16 {
                continue;
            }
            self.plan(from);
            let began = Instant::now();
            if let Err(e) = self.round(shots) {
                tracing::warn!("the stream: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
            self.pace(began.elapsed());
        }
        None
    }

    /// Makes the sizes new after the picture's size or the quality changed.
    fn plan(&mut self, from: (u32, u32)) {
        let quality = self.set.lock().unwrap_or_else(PoisonError::into_inner).quality;
        if self.made_for == Some((quality, from)) {
            return;
        }
        self.made_for = Some((quality, from));
        let old: Vec<u32> = self.levels.iter().map(|l| l.seq).collect();
        let size = |(i, plan): (usize, Plan)| Size {
            plan,
            enc: None,
            small: Picture::default(),
            seq: old.get(i).copied().unwrap_or(0),
            due: Instant::now(),
            seen: 0,
            key: true,
            failed: 0,
        };
        self.levels = plans(quality, self.game, from).into_iter().enumerate().map(size).collect();
        self.tell();
    }

    fn tell(&mut self) {
        let one = |p: &Plan| (p.size.0, p.size.1, slower(p.fps, self.slow), p.kbps);
        let now: Vec<_> = self.levels.iter().map(|l| one(&l.plan)).collect();
        if self.told != now {
            self.told.clone_from(&now);
            let _ = self.news.send(News::Sizes(now));
        }
    }

    fn round(&mut self, shots: u64) -> Res<()> {
        let now = Instant::now();
        let asked = self.line.watched();
        let mut watched = asked;
        // A picture that has fewer sizes sends its smallest to those who want a smaller one.
        for i in (self.levels.len()..3).rev() {
            let (w, k) = watched[i];
            watched[i - 1].0 |= w;
            watched[i - 1].1 |= k;
        }
        let settle = now - self.changed < SETTLE;
        let count = self.levels.len();
        for i in 0..count {
            let l = &mut self.levels[i];
            if !watched[i].0 {
                l.enc = None;
                continue;
            }
            l.key |= watched[i].1 || l.enc.is_none();
            if l.enc.is_none() {
                l.due = now;
            }
            if now + Duration::from_millis(1) < l.due || !(l.key || l.seen != shots || settle) {
                continue;
            }
            let step = Duration::from_secs(1) / slower(l.plan.fps, self.slow);
            l.due = if now > l.due + step { now + step } else { l.due + step };
            l.seen = shots;
            if self.fresh {
                self.whole.read(self.shot.as_ref().ok_or("no picture")?)?;
                self.fresh = false;
            }
            let l = &mut self.levels[i];
            let p = if l.plan.size == (self.whole.width, self.whole.height) {
                &self.whole
            } else {
                self.whole.scale_to(&mut l.small, l.plan.size.0, l.plan.size.1, &mut self.by)?;
                &l.small
            };
            if l.enc.is_none() {
                let e = encoder(l.plan, l.failed > 0)?;
                tracing::info!("{} makes {:?}", e.name(), l.plan);
                l.enc = Some(e);
            }
            let Some(e) = &mut l.enc else { continue };
            let at = (now - self.began).as_millis() as u32;
            let made = match e.encode(p, l.key, at) {
                Ok(m) => m,
                Err(e) => {
                    // It starts again with a new encoder, and gives up only when that never helps.
                    (l.enc, l.failed) = (None, l.failed + 1);
                    if l.failed > 20 {
                        return Err(e);
                    }
                    continue;
                }
            };
            let Some((key, data)) = made else { continue };
            l.key &= !key;
            l.failed = 0;
            let size = (p.width as u16, p.height as u16);
            // The levels that this picture has no size for get the same one.
            for level in (i..3).filter(|n| asked[*n].0 && (*n == i || i + 1 == count)) {
                let p = Packet { level: level as u8, seq: l.seq, key, codec: H264, size, at, data: data.clone() };
                self.line.send(p);
            }
            l.seq += 1;
        }
        if self.look.wanted.load(Relaxed) && self.next_look <= now {
            if self.fresh {
                self.whole.read(self.shot.as_ref().ok_or("no picture")?)?;
                self.fresh = false;
            } else if self.look.serial() > 0 && now - self.changed > SETTLE {
                return Ok(());
            }
            let l = &self.levels[0];
            let mut p = Picture::default();
            if l.plan.size == (self.whole.width, self.whole.height) {
                p.clone_from(&self.whole);
            } else {
                self.whole.scale_to(&mut p, l.plan.size.0, l.plan.size.1, &mut self.by)?;
            }
            self.look.put(p);
            // The one who shares sees the real thing already.
            self.next_look = now + Duration::from_millis(33);
        }
        Ok(())
    }

    /// Sends fewer pictures when this computer has no time for them, so that a game keeps its own.
    fn pace(&mut self, took: Duration) {
        let Some(l) = self.levels.iter().find(|l| l.enc.is_some()) else { return };
        let step = 1.0 / f64::from(slower(l.plan.fps, self.slow));
        if took > Duration::from_millis(1) {
            self.busy += (took.as_secs_f64() / step - self.busy) * 0.05;
        }
        if self.busy > 0.85 && self.slow < 3 {
            (self.slow, self.busy, self.calm) = (self.slow + 1, 0.5, Instant::now());
            self.tell();
        } else if self.busy > 0.4 {
            self.calm = Instant::now();
        } else if self.slow > 0 && self.calm.elapsed() > Duration::from_secs(20) {
            (self.slow, self.calm) = (self.slow - 1, Instant::now());
            self.tell();
        }
    }
}

fn slower(fps: u32, times: u32) -> u32 {
    match times {
        0 => fps,
        1 => (fps * 3 / 4).max(10),
        2 => (fps / 2).max(10),
        _ => (fps / 3).max(8),
    }
}

/// Sends the sound of what is shared, once it is cut into units.
pub struct Hear {
    line: Arc<dyn warble_voice::Line>,
    set: Arc<Mutex<Set>>,
    voice: Voice,
    pcm: Vec<f32>,
    seq: u32,
    quiet: u32,
}

impl Hear {
    fn blank() -> Self {
        struct Nobody;
        impl warble_voice::Line for Nobody {
            fn wanted(&self, _: Kind) -> [bool; 3] {
                [false; 3]
            }
            fn send(&self, _: Kind, _: warble_voice::Level, _: u32, _: &[u8]) {}
            fn gain(&self, _: &warble_voice::From, _: Kind) -> f32 {
                0.0
            }
        }
        Self {
            line: Arc::new(Nobody),
            set: Arc::new(Mutex::new(Set { quality: Quality::Auto, sound: true })),
            voice: Voice::new(Kind::Screen, Sort::Music, 2, 128),
            pcm: vec![],
            seq: 0,
            quiet: 0,
        }
    }

    /// Takes sound in stereo, 48,000 times a second. Any amount will do.
    pub fn push(&mut self, pcm: &[f32]) {
        self.pcm.extend_from_slice(pcm);
        let on = self.set.lock().unwrap_or_else(PoisonError::into_inner).sound;
        let mut from = 0;
        while self.pcm.len() - from >= UNIT * 2 {
            let unit = &self.pcm[from..from + UNIT * 2];
            from += UNIT * 2;
            self.seq += 1;
            let silent = !on || unit.iter().all(|s| s.abs() < 1e-5);
            self.quiet = if silent { self.quiet + 1 } else { 0 };
            // Half a second of silence, then nothing is sent until there is sound again.
            let last = !on || self.quiet > 50;
            if !last || self.voice.is_live() {
                let zero;
                let unit = if on {
                    unit
                } else {
                    zero = [0.0; UNIT * 2];
                    &zero
                };
                self.voice.push(&*self.line, self.seq, unit, last);
            }
        }
        self.pcm.drain(..from);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::Player;
    use crate::code::drawn;

    #[test]
    fn plans_fit_the_screen() {
        let of = |q, game, from| plans(q, game, from).iter().map(|p| (p.size, p.fps)).collect::<Vec<_>>();
        assert_eq!(of(Quality::Auto, true, (2560, 1440)), [((1920, 1080), 60), ((1280, 720), 60), ((852, 480), 30)]);
        assert_eq!(of(Quality::Source, true, (2560, 1440))[0], ((2560, 1440), 60));
        assert_eq!(of(Quality::Auto, false, (900, 500)), [((900, 500), 30)]);
        assert_eq!(lines((1920, 804)), 1080);
        assert_eq!(lines((1920, 1080)), 1080);
        let top = plans(Quality::Auto, true, (1920, 1080))[0].kbps;
        assert!((7000..10_000).contains(&top), "{top}");
    }

    #[derive(Default)]
    struct Pretend {
        watched: Mutex<[(bool, bool); 3]>,
        sent: Mutex<Vec<Packet>>,
    }

    impl Line for Pretend {
        fn watched(&self) -> [(bool, bool); 3] {
            let mut w = self.watched.lock().unwrap();
            let now = *w;
            w.iter_mut().for_each(|w| w.1 = false);
            now
        }
        fn send(&self, p: Packet) {
            self.sent.lock().unwrap().push(p);
        }
    }

    #[test]
    fn it_shares_only_what_is_watched() {
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let (tx, rx) = channel();
        let share = Share::new(slot.clone(), true, Quality::Auto, line.clone(), tx).unwrap();
        let feed = |n: u32| {
            for t in 0..n {
                slot.put(|s| *s = drawn(1280, 720, t));
                std::thread::sleep(Duration::from_millis(16));
            }
        };
        feed(8);
        assert!(line.sent.lock().unwrap().is_empty());
        let News::Sizes(sizes) = rx.recv_timeout(Duration::from_secs(1)).unwrap() else { panic!("no sizes") };
        assert_eq!((sizes[0].1, sizes[0].2), (720, 60));
        *line.watched.lock().unwrap() = [(true, true), (false, false), (true, true)];
        feed(30);
        std::thread::sleep(Duration::from_millis(100));
        let sent = std::mem::take(&mut *line.sent.lock().unwrap());
        // The lines for 480 come as well, and nobody asked for the ones between.
        let of = |l: u8| sent.iter().filter(|p| p.level == l).collect::<Vec<_>>();
        assert!(of(0).len() > 8 && of(1).is_empty() && of(2).len() > 5, "{} {}", of(0).len(), of(2).len());
        assert_eq!(of(0)[0].size, (1280, 720));
        assert!(of(0)[0].key && !of(0)[1].key);

        let player = Player::new().unwrap();
        let look = player.look();
        let until = Instant::now() + Duration::from_secs(5);
        for (i, p) in of(0).into_iter().enumerate() {
            // They come one after another, not all at once.
            while look.serial() + 8 < i as u64 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(player.push(p.clone()), "number {i} of {}", of(0).len());
        }
        while look.serial() < of(0).len() as u64 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(look.serial(), of(0).len() as u64);
        assert_eq!(look.picture().map(|p| (p.width, p.height)), Some((1280, 720)));

        slot.end("closed");
        let end = rx.iter().find(|n| matches!(n, News::Ended(_)));
        assert_eq!(end, Some(News::Ended("closed".into())));
        drop(share);
    }
}
