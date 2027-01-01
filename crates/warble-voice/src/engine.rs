// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Keeps the microphone and the speakers running while they are needed, and carries on when one of them goes away.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};

use crate::card::{self, Listening, Speakers};
use crate::codec::{Sort, UNIT};
use crate::duck::Others;
use crate::mic::{Cleanup, Gate, Mic};
use crate::mix::{Feed, Mixer};
use crate::send::{From, Kind, Line, Sender};
use crate::sounds::Sound;

/// What the user picked.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The names of the devices, or nothing for whatever the system would pick.
    pub mic: String,
    pub speakers: String,
    pub clean: Cleanup,
    pub volume: f32,
    /// Whether the app makes sounds of its own. Calls and messages are heard anyway.
    pub sounds: bool,
    /// How much of their loudness other apps lose while someone talks, from 0 to 1.
    pub duck: Option<f32>,
    /// Whether someone looks at the list of devices, so what changes there has to show soon.
    pub seen: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mic: String::new(),
            speakers: String::new(),
            clean: Cleanup::default(),
            volume: 1.0,
            sounds: true,
            duck: None,
            seen: false,
        }
    }
}

/// What happened to the sound card.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    Devices {
        mics: Vec<String>,
        speakers: Vec<String>,
    },
    /// A device that was picked or in use is gone, and another one is used for now. The microphone comes first. Without
    /// a name, there is none.
    Unplugged {
        mic: bool,
        was: String,
        now: String,
    },
    /// It is back in use.
    Back {
        mic: bool,
        now: String,
    },
    /// The system doesn't let the app use the microphone, or does again.
    Blocked(bool),
    /// There is a device, but it can't be opened, or can again. Another program may have it to itself.
    Fails {
        mic: bool,
        yes: bool,
    },
    /// They talk, but nobody hears it, or they have stopped.
    TalksMuted(bool),
}

enum Msg {
    Set(Settings),
    /// Whether there is a call, and whether the microphone is part of it.
    Call(bool, bool),
    Test,
    Play(Sound),
    Stop(Sound),
    Look,
    /// A longer sound goes on after a pause.
    Go,
    /// A device stopped working.
    Broken {
        mic: bool,
        denied: bool,
    },
    /// What a device of the system's choice plays goes to another one now.
    Moved {
        mic: bool,
    },
}

struct Shared {
    mixer: Mixer,
    mute: AtomicBool,
    /// When they were last unmuted, in microseconds after `began`. What was said before that isn't sent.
    unmuted: AtomicU64,
    /// The same for when each of the two keys went down.
    pressed: [AtomicU64; 2],
    began: Instant,
    deaf: AtomicBool,
    /// The talk key, and the one for talking to the room.
    key: AtomicBool,
    room_key: AtomicBool,
    line: RwLock<Option<Arc<dyn Line>>>,
    /// What the room allows, in kbps.
    rate: AtomicU32,
    clean: Mutex<Cleanup>,
    test: AtomicBool,
    level: AtomicU32,
    open: AtomicBool,
    /// Counts how often other speakers began to play.
    moves: AtomicU32,
    /// Something the speakers have to run for.
    news: mpsc::Sender<News>,
}

impl Shared {
    /// Notes when a key goes down. Systems say again and again that it is down while it is held.
    fn press(&self, key: &AtomicBool, pressed: &AtomicU64, down: bool) {
        if down && !key.load(Ordering::Relaxed) {
            pressed.store(self.began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        key.store(down, Ordering::Release);
    }

    /// Whether a key was down already when something was said.
    fn is_pressed(&self, key: &AtomicBool, pressed: &AtomicU64, said: u64) -> bool {
        key.load(Ordering::Acquire) && said >= pressed.load(Ordering::Relaxed)
    }

    fn line(&self) -> Option<Arc<dyn Line>> {
        self.line.read().expect("nobody panics here").clone()
    }
}

/// The app's sound. Everything returns at once, and a thread does the work.
pub struct Voice {
    to: mpsc::Sender<Msg>,
    s: Arc<Shared>,
}

impl Voice {
    /// `keep` is a file for how loud other apps were, while they are turned down.
    pub fn start(set: Settings, keep: Option<PathBuf>) -> std::io::Result<(Self, mpsc::Receiver<News>)> {
        let (to, todo) = mpsc::channel();
        let (news, out) = mpsc::channel();
        let s = Arc::new(Shared {
            mixer: Mixer::default(),
            mute: AtomicBool::new(false),
            unmuted: AtomicU64::new(0),
            pressed: Default::default(),
            began: Instant::now(),
            deaf: AtomicBool::new(false),
            key: AtomicBool::new(false),
            room_key: AtomicBool::new(false),
            line: RwLock::new(None),
            rate: AtomicU32::new(128),
            clean: Mutex::new(set.clean),
            test: AtomicBool::new(false),
            level: AtomicU32::new(0),
            open: AtomicBool::new(false),
            moves: AtomicU32::new(0),
            news,
        });
        let (shared, back) = (s.clone(), to.clone());
        // Some systems only let the thread that opened a device close it, so one thread does both.
        std::thread::Builder::new()
            .name("warble-sound".into())
            .spawn(move || Keeper::new(shared, set, back, keep).run(&todo))?;
        Ok((Self { to, s }, out))
    }

    fn send(&self, m: Msg) {
        let _ = self.to.send(m);
    }

    pub fn set(&self, set: Settings) {
        *self.s.clean.lock().expect("nobody panics here") = set.clean;
        self.send(Msg::Set(set));
    }

    /// Joins a call whose room allows this many kbps, or leaves.
    /// Without `mic` it only plays, for someone who watches a stream and isn't in voice.
    pub fn call(&self, line: Option<(Arc<dyn Line>, u32)>, mic: bool) {
        *self.s.line.write().expect("nobody panics here") = line.as_ref().map(|l| l.0.clone());
        if let Some((_, rate)) = &line {
            self.s.rate.store(*rate, Ordering::Relaxed);
        } else {
            self.s.mixer.keep(&[]);
        }
        self.send(Msg::Call(line.is_some(), mic));
    }

    pub fn mute(&self, mic: bool, sound: bool) {
        let mute = mic || sound;
        if !mute && self.s.mute.load(Ordering::Relaxed) {
            self.s.unmuted.store(self.s.began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        self.s.mute.store(mute, Ordering::Release);
        self.s.deaf.store(sound, Ordering::Relaxed);
    }

    /// The talk key went down or up.
    pub fn talk(&self, down: bool) {
        self.s.press(&self.s.key, &self.s.pressed[0], down);
    }

    /// The key for talking to the room from a side room went down or up.
    pub fn talk_to_room(&self, down: bool) {
        self.s.press(&self.s.room_key, &self.s.pressed[1], down);
    }

    /// Plays back what the microphone hears, so that people can check it.
    pub fn test(&self, on: bool) {
        self.s.test.store(on, Ordering::Relaxed);
        self.send(Msg::Test);
    }

    pub fn play(&self, s: Sound) {
        self.send(Msg::Play(s));
    }

    /// Ends a sound that goes on until someone answers.
    pub fn stop(&self, s: Sound) {
        self.send(Msg::Stop(s));
    }

    /// Looks again which devices there are.
    pub fn look(&self) {
        self.send(Msg::Look);
    }

    /// Plays something longer, such as a file.
    pub fn feed(&self) -> Feed {
        self.send(Msg::Look);
        let to = self.to.clone();
        self.s.mixer.feed(1.0).waking(move || {
            let _ = to.send(Msg::Go);
        })
    }

    pub fn mixer(&self) -> &Mixer {
        &self.s.mixer
    }

    /// How loud the microphone is, from 0 to 1 as a meter shows it.
    pub fn level(&self) -> f32 {
        crate::dsp::meter(f32::from_bits(self.s.level.load(Ordering::Relaxed)))
    }

    /// Whether the others hear this person right now.
    pub fn is_talking(&self) -> bool {
        self.s.open.load(Ordering::Relaxed)
    }
}

impl Settings {
    /// Calls and messages are heard even without the app's other sounds: whether those ring is decided elsewhere.
    fn plays(&self, s: Sound) -> bool {
        self.sounds || matches!(s, Sound::Ring | Sound::Calling | Sound::Message)
    }
}

struct Keeper {
    s: Arc<Shared>,
    set: Settings,
    back: mpsc::Sender<Msg>,
    host: cpal::Host,
    in_call: bool,
    /// The microphone is part of the call.
    hears: bool,
    mic: Option<Listening>,
    speakers: Option<Speakers>,
    /// What the speakers play, for taking it out of what the microphone hears.
    heard: Arc<Mutex<Option<rtrb::Producer<f32>>>>,
    names: (Vec<String>, Vec<String>),
    looked: Option<Instant>,
    retry: Option<Instant>,
    /// The speakers stay on for a moment after the last sound.
    needed: Instant,
    rings: Vec<(Sound, Instant)>,
    blocked: bool,
    /// Whether the microphone in use delivers anything.
    pulse: Pulse,
    /// How often in a row the microphone couldn't be opened.
    failed: [u8; 2],
    /// How often the others were told that it is quiet since there was a microphone.
    quiet: u8,
    used: [Used; 2],
    /// It is the device itself and not the system's stand-in, so it doesn't follow when the system picks another one.
    fixed: [bool; 2],
    /// The system moved on to another microphone or other speakers by itself.
    moved: [bool; 2],
    others: Others,
    /// The last speakers that played.
    played_on: String,
    /// It plays to nothing at all, because there are no speakers.
    unheard: bool,
}

/// A microphone that can't be opened this often in a row is worth a word.
const FAILS: u8 = 3;

/// The microphone or the speakers that are in use.
#[derive(Default)]
struct Used {
    now: String,
    /// The one that should be in use, and what is used instead.
    gone: Option<(String, String)>,
    /// How often in a row there was none at all.
    none: u8,
    /// The one that the system just moved on from although it was still listed.
    left: Option<(String, Instant)>,
}

/// So long after the system moved on from a device, it may still be listed though it is gone.
const LISTED: Duration = Duration::from_secs(5);

impl Used {
    /// Notes which device is in use, and tells if it isn't the right one. That is the one that was picked, or without a
    /// choice the one that was in use before, unless it is still there.
    fn note(&mut self, mic: bool, want: &str, all: &[String], now: &str) -> Option<News> {
        self.none = if now.is_empty() { self.none.saturating_add(1) } else { 0 };
        if self.none == 1 {
            // For a moment there may be none while one takes over from another.
            return None;
        }
        let is_missed = |d: &String| !d.is_empty() && *d != now && !all.contains(d);
        let was = if want.is_empty() {
            let last = self.gone.as_ref().map_or(&self.now, |(was, _)| was);
            Some(last).filter(|d| is_missed(d)).cloned()
        } else {
            (want != now).then(|| want.to_owned())
        };
        let was = was.or_else(|| now.is_empty().then(String::new));
        if was.is_none() && want.is_empty() && !self.now.is_empty() && self.now != now {
            self.left = Some((self.now.clone(), Instant::now()));
        }
        if !now.is_empty() {
            now.clone_into(&mut self.now);
        }
        let gone = was.map(|was| (was, now.to_owned()));
        if self.gone == gone {
            return None;
        }
        self.gone = gone;
        Some(match self.gone.clone() {
            Some((was, now)) => News::Unplugged { mic, was, now },
            None => News::Back { mic, now: now.to_owned() },
        })
    }

    /// The system moved on by itself, and only now it turns out that it had to.
    fn look_back(&mut self, mic: bool, all: &[String]) -> Option<News> {
        let (was, since) = self.left.take()?;
        if since.elapsed() > LISTED || was == self.now || self.gone.is_some() {
            return None;
        }
        if all.contains(&was) {
            self.left = Some((was, since));
            return None;
        }
        self.gone = Some((was.clone(), self.now.clone()));
        Some(News::Unplugged { mic, was, now: self.now.clone() })
    }
}

/// Notices when a microphone is open but delivers nothing, because another program or the system has stopped it. Nothing
/// else tells.
#[derive(Default)]
struct Pulse {
    units: u32,
    /// For how long nothing has come.
    still: Duration,
    looked: Option<Instant>,
}

#[derive(Debug, PartialEq)]
enum Beat {
    /// Something came since the last look.
    Comes,
    Waits,
    /// Nobody can be heard with it right now.
    Still,
    /// It doesn't come back by itself.
    Dead,
}

impl Pulse {
    const STILL: Duration = Duration::from_millis(300);
    const DEAD: Duration = Duration::from_secs(3);
    /// A wireless headset takes a while until it delivers anything at all.
    const FIRST: Duration = Duration::from_secs(8);
    /// A longer time between two looks means that this program or the whole computer stood still, and not the microphone.
    const LOOK: Duration = Duration::from_millis(200);

    fn look(&mut self, units: u32, now: Instant) -> Beat {
        let since = self.looked.replace(now).map_or(Duration::ZERO, |l| now.saturating_duration_since(l));
        if units != self.units {
            (self.units, self.still) = (units, Duration::ZERO);
            return Beat::Comes;
        }
        self.still += since.min(Self::LOOK);
        match self.still {
            t if t >= if units == 0 { Self::FIRST } else { Self::DEAD } => Beat::Dead,
            t if t >= Self::STILL => Beat::Still,
            _ => Beat::Waits,
        }
    }
}

impl Keeper {
    fn new(s: Arc<Shared>, set: Settings, back: mpsc::Sender<Msg>, keep: Option<PathBuf>) -> Self {
        Self {
            s,
            set,
            back,
            host: card::host(),
            in_call: false,
            hears: false,
            mic: None,
            speakers: None,
            heard: Arc::default(),
            names: (vec![], vec![]),
            looked: None,
            retry: None,
            needed: Instant::now(),
            rings: vec![],
            blocked: false,
            pulse: Pulse::default(),
            failed: [0; 2],
            quiet: 2,
            fixed: [false; 2],
            used: Default::default(),
            moved: [false; 2],
            others: Others::new(keep),
            played_on: String::new(),
            unheard: false,
        }
    }

    fn tell(&self, n: News) {
        let _ = self.s.news.send(n);
    }

    fn run(mut self, todo: &mpsc::Receiver<Msg>) {
        loop {
            let busy = self.in_call || self.speakers.is_some();
            let wait = Duration::from_millis(if busy { 100 } else { 1000 });
            match todo.recv_timeout(wait) {
                Ok(m) => self.take(m),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.keep_going();
        }
        self.others.duck(None);
    }

    fn take(&mut self, m: Msg) {
        match m {
            Msg::Set(set) => {
                if set.mic != self.set.mic {
                    (self.mic, self.used[0]) = (None, Used::default());
                    self.set_failing(true, false);
                }
                if set.speakers != self.set.speakers {
                    (self.speakers, self.used[1]) = (None, Used::default());
                    self.set_failing(false, false);
                }
                if set.seen && !self.set.seen {
                    self.looked = None;
                }
                self.set = set;
                self.retry = None;
            }
            Msg::Call(yes, mic) => {
                if yes && !self.in_call {
                    // Without any device, every call says so.
                    self.used.iter_mut().filter(|u| u.none > 0).for_each(|u| *u = Used::default());
                }
                (self.in_call, self.hears) = (yes, yes && mic);
                self.retry = None;
            }
            Msg::Test => self.retry = None,
            Msg::Play(s) => {
                if self.set.plays(s) {
                    self.s.mixer.play(s.pcm(), 1.0);
                    if s.again().is_some() {
                        self.rings.retain(|(r, _)| *r != s);
                        self.rings.push((s, Instant::now()));
                    }
                }
            }
            Msg::Stop(s) => self.rings.retain(|(r, _)| *r != s),
            Msg::Look => self.looked = None,
            Msg::Go => self.retry = None,
            Msg::Moved { mic } => (self.moved[usize::from(!mic)], self.looked) = (true, None),
            Msg::Broken { mic, denied } => {
                if mic {
                    self.mic = None;
                    self.set_blocked(denied);
                } else {
                    self.speakers = None;
                }
                // A device that was just pulled out may still be listed for a moment.
                self.retry = Some(Instant::now() + Duration::from_millis(300));
                self.looked = None;
            }
        }
    }

    fn set_blocked(&mut self, yes: bool) {
        if self.blocked != yes {
            self.blocked = yes;
            self.tell(News::Blocked(yes));
        }
    }

    fn set_failing(&mut self, mic: bool, yes: bool) {
        let failed = &mut self.failed[usize::from(!mic)];
        let was = *failed >= FAILS;
        *failed = if yes { failed.saturating_add(1) } else { 0 };
        if was != (*failed >= FAILS) {
            self.tell(News::Fails { mic, yes: !was });
        }
    }

    fn keep_going(&mut self) {
        for (s, at) in &mut self.rings {
            if s.again().is_some_and(|a| at.elapsed().as_secs_f32() > a) {
                *at = Instant::now();
                self.s.mixer.play(s.pcm(), 1.0);
            }
        }
        let active = self.hears || self.s.test.load(Ordering::Relaxed);
        if active || self.in_call || self.s.mixer.has_clips() || !self.rings.is_empty() {
            self.needed = Instant::now();
        }
        let often = active || self.in_call || self.set.seen;
        let left = self.used.iter().any(|u| u.left.is_some());
        let every = Duration::from_millis(if left {
            500
        } else if often {
            3000
        } else {
            30_000
        });
        if self.looked.is_none_or(|t| t.elapsed() > every) {
            self.look();
        }
        self.s.mixer.set(self.set.volume, self.s.deaf.load(Ordering::Relaxed));

        if self.retry.is_none_or(|t| t <= Instant::now()) {
            self.retry = None;
            if active && self.mic.is_none() {
                self.open_mic();
            }
            if self.needed.elapsed() < Duration::from_secs(4) && self.speakers.is_none() {
                self.open_speakers();
            }
        }
        if !active {
            self.mic = None;
            self.set_failing(true, false);
        }
        self.feel_pulse();
        if self.mic.is_some() {
            self.quiet = 0;
        } else if self.quiet < 2 {
            // Nothing else says that it is quiet now, least of all a microphone that was pulled out. The second time is
            // for a sound that was still on its way.
            self.quiet += 1;
            self.s.level.store(0, Ordering::Relaxed);
            self.s.open.store(false, Ordering::Relaxed);
        }
        if self.needed.elapsed() > Duration::from_secs(5) {
            self.speakers = None;
            self.set_failing(false, false);
        }
        let duck = self.set.duck.filter(|_| self.in_call && self.s.mixer.is_anyone_talking());
        self.others.duck(duck);
    }

    fn feel_pulse(&mut self) {
        let Some(m) = &self.mic else { return };
        match self.pulse.look(m.units(), Instant::now()) {
            Beat::Comes => self.set_failing(true, false),
            Beat::Waits => {}
            Beat::Still => {
                self.s.level.store(0, Ordering::Relaxed);
                self.s.open.store(false, Ordering::Relaxed);
            }
            Beat::Dead => {
                tracing::info!("the microphone delivers nothing");
                self.mic = None;
                // It was tried for long enough to say so.
                self.failed[0] = self.failed[0].max(FAILS - 1);
                self.set_failing(true, true);
            }
        }
    }

    fn look(&mut self) {
        self.looked = Some(Instant::now());
        let mut names = card::all(&self.host);
        let blind = |h: &cpal::Host| card::find(h, "", false).is_none();
        if names.0.is_empty() && names.1.is_empty() || blind(&self.host) {
            // The system's sound service may have started again, and what is left of the old one finds nothing any more, or
            // still lists what there is without knowing which speakers are the usual ones.
            let h = card::host();
            if !blind(&h) || names.0.is_empty() && names.1.is_empty() {
                self.host = h;
                names = card::all(&self.host);
            }
        } else if let Some(h) = card::better(&self.host) {
            (self.host, self.mic, self.speakers) = (h, None, None);
            names = card::all(&self.host);
        }
        if names != self.names {
            tracing::debug!("there are {} microphones and {} speakers now", names.0.len(), names.1.len());
            // Windows says nothing to those who use a device that was switched off, and there is only silence.
            let is_gone = |now: &str, old: &[String], new: &[String]| {
                let has = |l: &[String]| l.iter().any(|d| d == now);
                has(old) && !has(new)
            };
            if self.mic.as_ref().is_some_and(|m| is_gone(&m.name, &self.names.0, &names.0)) {
                tracing::debug!("the microphone in use is gone");
                (self.mic, self.retry) = (None, None);
            }
            if self.speakers.as_ref().is_some_and(|p| is_gone(&p.name, &self.names.1, &names.1)) {
                (self.speakers, self.retry) = (None, None);
            }
            self.tell(News::Devices { mics: names.0.clone(), speakers: names.1.clone() });
            self.names = names;
        }
        // Whatever was picked goes back to work as soon as it is there again.
        if self.used[0].gone.is_some() && self.names.0.contains(&self.set.mic) {
            self.mic = None;
        }
        if self.used[1].gone.is_some() && self.names.1.contains(&self.set.speakers) {
            self.speakers = None;
        }
        // Nobody heard anything until now.
        if self.unheard && !self.names.1.is_empty() {
            (self.speakers, self.unheard) = (None, false);
        }
        for (i, mic) in [true, false].into_iter().enumerate() {
            let used = if mic { self.mic.as_ref().map(|m| &m.name) } else { self.speakers.as_ref().map(|p| &p.name) };
            if self.fixed[i]
                && let Some(used) = used
                && card::find(&self.host, "", mic).is_some_and(|d| card::name(&d) != *used)
            {
                if mic { self.mic = None } else { self.speakers = None }
            }
            if std::mem::take(&mut self.moved[i])
                && let Some(d) = card::find(&self.host, "", mic)
            {
                let name = if card::is_nothing(&d) { String::new() } else { card::name(&d) };
                self.note(mic, &name);
            }
            let all = if mic { &self.names.0 } else { &self.names.1 };
            let news = self.used[i].look_back(mic, all);
            self.report(mic, news);
        }
    }

    fn note(&mut self, mic: bool, now: &str) {
        let (want, all) = if mic { (&self.set.mic, &self.names.0) } else { (&self.set.speakers, &self.names.1) };
        let news = self.used[usize::from(!mic)].note(mic, want, all, now);
        self.report(mic, news);
    }

    fn report(&self, mic: bool, news: Option<News>) {
        if let Some(n) = news {
            let what = if mic { "microphone" } else { "speakers" };
            match &n {
                News::Unplugged { now, .. } if now.is_empty() => tracing::info!("there is no {what} left"),
                News::Unplugged { .. } => tracing::info!("another {what} has to do for the one that is gone"),
                _ => tracing::info!("the {what} is back"),
            }
            self.tell(n);
        }
    }

    fn trouble(&self, mic: bool) -> card::Trouble {
        let back = self.back.clone();
        Box::new(move |e| {
            let denied = card::denied(&e);
            if matches!(
                e.kind(),
                cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied | cpal::ErrorKind::DeviceChanged
            ) {
                tracing::trace!("sound card: {e}");
                if e.kind() == cpal::ErrorKind::DeviceChanged {
                    let _ = back.send(Msg::Moved { mic });
                }
                return;
            }
            tracing::debug!("the sound card stopped: {e}");
            let _ = back.send(Msg::Broken { mic, denied });
        })
    }

    fn open_mic(&mut self) {
        let Some(d) = card::find(&self.host, &self.set.mic, true) else {
            self.note(true, "");
            self.set_failing(true, false);
            self.retry = Some(Instant::now() + Duration::from_secs(2));
            return;
        };
        let mut got = self.listen(&d);
        self.fixed[0] = false;
        if let Err(e) = &got
            && !card::denied(e)
            && card::name(&d) != self.set.mic
            && let Some(d) = card::itself(&self.host, true)
        {
            tracing::debug!("the microphone itself has to do: {e}");
            (got, self.fixed[0]) = (self.listen(&d), true);
        }
        match got {
            Ok(l) => {
                tracing::debug!("the microphone listens");
                self.set_blocked(false);
                // Whether it works shows when something comes from it.
                self.pulse = Pulse::default();
                self.note(true, &l.name);
                self.mic = Some(l);
            }
            Err(e) => {
                tracing::debug!("no microphone: {e}");
                let denied = card::denied(&e);
                self.set_blocked(denied);
                self.set_failing(true, !denied);
                self.retry = Some(Instant::now() + Duration::from_secs(2));
            }
        }
    }

    fn listen(&self, d: &cpal::Device) -> Result<Listening, cpal::Error> {
        // Half a second of what the speakers play.
        let (tx, rx) = rtrb::RingBuffer::new(UNIT * 50);
        *self.heard.lock().expect("nobody panics here") = Some(tx);
        let mut ear = Ear::new(self.s.clone(), rx);
        card::listen(d, move |unit, age| ear.hear(unit, age), self.trouble(true))
    }

    fn open_speakers(&mut self) {
        let Some(d) = card::find(&self.host, &self.set.speakers, false) else {
            self.note(false, "");
            self.set_failing(false, false);
            self.retry = Some(Instant::now() + Duration::from_secs(2));
            return;
        };
        let mut got = self.play(&d);
        self.fixed[1] = false;
        if let Err(e) = &got
            && card::name(&d) != self.set.speakers
            && let Some(d) = card::itself(&self.host, false)
        {
            tracing::debug!("the speakers themselves have to do: {e}");
            (got, self.fixed[1]) = (self.play(&d), true);
        }
        match got {
            Ok(p) => {
                self.set_failing(false, false);
                self.unheard = card::is_nothing(&d);
                self.note(false, if self.unheard { "" } else { &p.name });
                if p.name != self.played_on {
                    p.name.clone_into(&mut self.played_on);
                    self.s.moves.fetch_add(1, Ordering::Relaxed);
                }
                self.speakers = Some(p);
            }
            Err(e) => {
                tracing::debug!("no speakers: {e}");
                self.set_failing(false, true);
                self.retry = Some(Instant::now() + Duration::from_secs(2));
            }
        }
    }

    fn play(&self, d: &cpal::Device) -> Result<Speakers, cpal::Error> {
        let (s, heard) = (self.s.clone(), self.heard.clone());
        let mix = move |turn, bit: &mut [f32]| {
            let line = s.line();
            s.mixer.mix(line.as_deref(), turn, bit, |_, _, _| {});
            if let Some(h) = heard.lock().expect("nobody panics here").as_mut() {
                for c in bit.chunks_exact(2) {
                    let _ = h.push((c[0] + c[1]) * 0.5);
                }
            }
        };
        card::play(d, mix, self.trouble(false))
    }
}

/// Everything that happens to one unit of sound from the microphone.
struct Ear {
    s: Arc<Shared>,
    speakers: rtrb::Consumer<f32>,
    mic: Mic,
    voice: Sender,
    room: Sender,
    to_room: bool,
    /// Counts all units, also those nobody hears, so that the others know how long a pause was.
    unit: u32,
    /// How often other speakers had begun to play when it last looked.
    moves: u32,
    loop_back: Option<Feed>,
    wasted: Wasted,
}

impl Ear {
    fn new(s: Arc<Shared>, speakers: rtrb::Consumer<f32>) -> Self {
        let set = *s.clean.lock().expect("nobody panics here");
        let rate = s.rate.load(Ordering::Relaxed);
        let sender = |k| Sender::new(k, Sort::Speech, 1, rate);
        Self {
            s,
            speakers,
            mic: Mic::new(set),
            voice: sender(Kind::Voice),
            room: sender(Kind::Room),
            to_room: false,
            unit: 0,
            moves: 0,
            loop_back: None,
            wasted: Wasted::default(),
        }
    }

    /// `age` is how long ago it may have been said.
    fn hear(&mut self, unit: &mut [f32], age: Duration) {
        let set = *self.s.clean.lock().expect("nobody panics here");
        self.mic.set(set);
        let moves = self.s.moves.load(Ordering::Relaxed);
        if moves != std::mem::replace(&mut self.moves, moves) {
            self.mic.has_new_speakers();
        }
        while self.speakers.slots() >= UNIT {
            let mut heard = [0.0; UNIT];
            heard.iter_mut().for_each(|h| *h = self.speakers.pop().unwrap_or(0.0));
            self.mic.hears_speakers(&heard);
        }
        let ch = self.mic.channels();
        let mut pcm: Vec<f32> = if ch == 2 { unit.to_vec() } else { to_mono(unit) };
        // A system that stood still hands over late what was said before they were unmuted or pressed a key. What is only as
        // late as usual counts for a key, or the beginning of each first word would be missing.
        let now = self.s.began.elapsed();
        let late = if age > card::USUAL * 2 { age - card::USUAL } else { Duration::ZERO };
        let when = now.saturating_sub(late).as_micros() as u64;
        let key = self.s.is_pressed(&self.s.key, &self.s.pressed[0], when);
        let to_room = self.s.is_pressed(&self.s.room_key, &self.s.pressed[1], when);
        // The key for the room opens the microphone also for those who otherwise just talk.
        let gate = self.mic.run(&mut pcm, key || to_room);
        self.s.level.store(self.mic.level.to_bits(), Ordering::Relaxed);
        self.unit = self.unit.wrapping_add(1);
        self.play_back(&pcm, ch);

        let line = self.s.line();
        let muted = self.s.mute.load(Ordering::Acquire);
        if let Some(yes) = self.wasted.hear(muted && line.is_some() && !set.push, self.mic.speech) {
            let _ = self.s.news.send(News::TalksMuted(yes));
        }
        let said = now.saturating_sub(age).as_micros() as u64;
        let muted = muted || said < self.s.unmuted.load(Ordering::Relaxed);
        let open = gate != Gate::Shut && !muted && line.is_some();
        self.s.open.store(open, Ordering::Relaxed);
        let Some(line) = line else { return };
        let rate = self.s.rate.load(Ordering::Relaxed);
        self.voice.set(ch, rate);
        self.room.set(ch, rate);
        if muted {
            // What is said now isn't kept for the first word after it either.
            self.mic.forget_before();
        }
        if to_room != self.to_room || !open {
            // Whoever heard the voice until now has to know that it goes on elsewhere or not at all. This unit is none of
            // their business any more.
            let was = if self.to_room { &mut self.room } else { &mut self.voice };
            if was.is_live() {
                was.push(&*line, self.unit, &vec![0.0; UNIT * ch], true);
            }
            self.to_room = to_room;
        }
        if !open {
            return;
        }
        let to = if to_room { &mut self.room } else { &mut self.voice };
        if gate == Gate::Opens {
            let before = self.mic.before();
            let first = self.unit.wrapping_sub(before.len() as u32);
            for (i, b) in before.iter().enumerate().filter(|(_, b)| b.len() == UNIT * ch) {
                to.push(&*line, first.wrapping_add(i as u32), b, false);
            }
        }
        to.push(&*line, self.unit, &pcm, gate == Gate::Last);
        let both: Vec<f32> = if ch == 2 { pcm } else { pcm.iter().flat_map(|s| [*s, *s]).collect() };
        self.s.mixer.show(&both);
    }

    fn play_back(&mut self, pcm: &[f32], ch: usize) {
        if !self.s.test.load(Ordering::Relaxed) {
            self.loop_back = None;
            return;
        }
        let f = self.loop_back.get_or_insert_with(|| self.s.mixer.feed(1.0));
        if f.left() > 0.5 {
            f.clear();
        }
        let both: Vec<f32> = if ch == 2 { pcm.to_vec() } else { pcm.iter().flat_map(|s| [*s, *s]).collect() };
        f.push(&both);
    }
}

/// Notices when someone talks for a while without being heard.
#[derive(Default)]
struct Wasted {
    talked: u32,
    quiet: u32,
    told: bool,
}

impl Wasted {
    /// How much speech it takes, and how long it has to be quiet after that, in pieces of 10 ms.
    const TALK: u32 = 60;
    const REST: u32 = 150;

    /// Takes the next 10 ms. Says when it begins and when it is over.
    fn hear(&mut self, muted: bool, speech: bool) -> Option<bool> {
        if muted && speech {
            (self.talked, self.quiet) = (self.talked + 1, 0);
        } else {
            (self.talked, self.quiet) = (self.talked.saturating_sub(1), self.quiet.saturating_add(1));
        }
        let told = if self.told { muted && self.quiet < Self::REST } else { self.talked > Self::TALK };
        if told != self.told {
            (self.talked, self.told) = (0, told);
            return Some(told);
        }
        None
    }
}

/// Both sides together, or the louder one if the other hears next to nothing, as with a microphone on one side only.
fn to_mono(pcm: &[f32]) -> Vec<f32> {
    let power = |s: usize| pcm.iter().skip(s).step_by(2).map(|x| x * x).sum::<f32>();
    let (l, r) = (power(0), power(1));
    let mix = |c: &[f32]| match () {
        () if l > r * 30.0 => c[0],
        () if r > l * 30.0 => c[1],
        () => (c[0] + c[1]) * 0.5,
    };
    pcm.chunks_exact(2).map(mix).collect()
}

impl Mixer {
    /// Whether this device is one of those that are heard.
    pub fn knows(&self, from: &From) -> bool {
        self.health().iter().any(|(f, _)| f == from)
    }
}

#[cfg(test)]
mod tough;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Level;
    use crate::codec::tests::{hum, power};

    #[test]
    fn the_reminder_of_being_muted_ends() {
        let mut w = Wasted::default();
        let mut run =
            |n: u32, muted: bool, speech: bool| -> Vec<bool> { (0..n).filter_map(|_| w.hear(muted, speech)).collect() };
        assert!(run(40, true, true).is_empty(), "a cough is nothing");
        assert_eq!(run(40, true, true), [true]);
        // A break between two sentences isn't the end.
        assert!(run(100, true, false).is_empty() && run(300, true, true).is_empty());
        assert_eq!(run(1000, true, false), [false]);
        assert_eq!(run(100, true, true), [true]);
        assert_eq!(run(1, false, true), [false], "they are heard again");
        assert!(run(1000, false, true).is_empty());
    }

    /// Hands everything that is sent straight to a second mixer.
    struct Wire(Mixer);

    impl Line for Wire {
        fn wanted(&self, kind: Kind) -> [bool; 3] {
            [kind == Kind::Voice, false, false]
        }

        fn send(&self, kind: Kind, _: Level, seq: u32, packet: &[u8]) {
            self.0.put(&[1; 48], kind, seq, packet);
        }

        fn gain(&self, _: &From, _: Kind) -> Option<f32> {
            Some(1.0)
        }
    }

    #[test]
    fn a_microphone_that_stops_is_noticed() {
        let (mut p, mut now) = (Pulse::default(), Instant::now());
        let mut run = |units: u32, ms: u64, times: u32| {
            (0..times).fold(Beat::Waits, |_, _| {
                now += Duration::from_millis(ms);
                p.look(units, now)
            })
        };
        // A headset takes its time at first.
        assert_eq!(run(0, 100, 70), Beat::Still);
        assert_eq!((run(5, 100, 1), run(5, 100, 2), run(6, 100, 1)), (Beat::Comes, Beat::Waits, Beat::Comes));
        // The computer slept for an hour.
        assert_eq!((run(6, 3_600_000, 1), run(7, 100, 1)), (Beat::Waits, Beat::Comes));
        assert_eq!((run(7, 100, 20), run(7, 100, 10)), (Beat::Still, Beat::Dead));
    }

    #[test]
    fn says_what_is_used_instead() {
        let all = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let gone = |was: &str, now: &str| Some(News::Unplugged { mic: true, was: was.into(), now: now.into() });
        let back = |now: &str| Some(News::Back { mic: true, now: now.into() });
        let both = all(&["Headset", "Laptop"]);

        // Someone picked the headset.
        let mut u = Used::default();
        assert_eq!(u.note(true, "Headset", &both, "Headset"), None);
        assert_eq!(u.note(true, "Headset", &both[1..], "Laptop"), gone("Headset", "Laptop"));
        assert_eq!(u.note(true, "Headset", &both[1..], "Laptop"), None);
        assert_eq!(u.note(true, "Headset", &both, "Headset"), back("Headset"));

        // Nobody picked anything, so the system does.
        let mut u = Used::default();
        assert_eq!(u.note(true, "", &both, "Laptop"), None);
        assert_eq!(u.note(true, "", &both, "Headset"), None, "the system's settings were changed");
        assert_eq!(u.note(true, "", &both[1..], "Laptop"), gone("Headset", "Laptop"));
        assert_eq!(u.note(true, "", &both, "Headset"), back("Headset"));

        // It is still listed for a moment after the system has moved on.
        let mut u = Used::default();
        assert_eq!(u.note(true, "", &both, "Headset"), None);
        assert_eq!((u.note(true, "", &both, "Laptop"), u.look_back(true, &both)), (None, None));
        assert_eq!(u.look_back(true, &both[1..]), gone("Headset", "Laptop"));
        assert_eq!(u.look_back(true, &both[1..]), None);
        assert_eq!(u.note(true, "", &both, "Headset"), back("Headset"));

        // There is no other one.
        assert_eq!(u.note(true, "", &[], ""), None, "it may only take a moment");
        assert_eq!(u.note(true, "", &[], ""), gone("Headset", ""));
        assert_eq!(u.note(true, "", &[], ""), None);
        assert_eq!(u.note(true, "", &both[..1], "Headset"), back("Headset"));
        let mut u = Used::default();
        assert_eq!((u.note(true, "", &[], ""), u.note(true, "", &[], "")), (None, gone("", "")));
    }

    #[test]
    fn calls_and_messages_sound_without_the_other_sounds() {
        let quiet = Settings { sounds: false, ..Settings::default() };
        for s in [Sound::Ring, Sound::Calling, Sound::Message] {
            assert!(quiet.plays(s), "{s:?}");
        }
        for s in [Sound::Join, Sound::Leave, Sound::Mute, Sound::Deafen, Sound::Muted] {
            assert!(!quiet.plays(s), "{s:?}");
            assert!(Settings::default().plays(s), "{s:?}");
        }
    }

    #[test]
    fn a_voice_gets_through() {
        let (v, _news) = Voice::start(Settings { sounds: false, ..Settings::default() }, None).unwrap();
        let clean = Cleanup { noise: false, echo: false, gain: false, push: true, ..Cleanup::default() };
        v.set(Settings { clean, sounds: false, ..Settings::default() });
        let wire = Arc::new(Wire(Mixer::default()));
        *v.s.line.write().unwrap() = Some(wire.clone());
        let (_tx, rx) = rtrb::RingBuffer::new(480);
        let mut ear = Ear::new(v.s.clone(), rx);
        v.talk(true);
        let said = hum(100, 2);
        let mut heard = vec![];
        for (i, c) in said.chunks(UNIT * 2).enumerate() {
            if i == 60 {
                v.mute(true, false);
            }
            ear.hear(&mut c.to_vec(), Duration::ZERO);
            let mut out = [0.0; UNIT * 2];
            wire.0.mix(None, crate::jitter::Turn::whole(UNIT), &mut out, |_, _, _| {});
            heard.extend(out);
            assert_eq!(v.is_talking(), i < 60);
            std::thread::sleep(Duration::from_millis(10));
        }
        let r = power(&heard[20 * 960..50 * 960]) / power(&said[20 * 960..50 * 960]);
        assert!((0.5..1.5).contains(&r), "it is {r} as loud");
        assert_eq!(power(&heard[80 * 960..]), 0.0);
        assert!(v.level() > 0.5);
    }

    /// Needs a sound server, so it only runs when it is asked for.
    #[test]
    #[ignore = "needs a sound card"]
    fn real_devices() {
        let (v, news) = Voice::start(Settings::default(), None).unwrap();
        v.test(true);
        std::thread::sleep(Duration::from_secs(2));
        println!("{:?}", news.try_iter().collect::<Vec<_>>());
        println!("level {}", v.level());
        v.play(Sound::Join);
        std::thread::sleep(Duration::from_secs(1));
    }
}
