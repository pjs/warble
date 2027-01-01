// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Plays a sound or a clip that the helper decodes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use warble_screen::Shown;

use crate::host::Kill;
use crate::wire::{Job, Say};
use crate::{Fail, Opener, Source};

/// Where the sound of a clip goes.
pub trait Speaker: Send + Sync {
    /// Adds stereo sound at 48 kHz.
    fn push(&self, pcm: &[f32]);
    /// How many seconds are left before it runs dry.
    fn left(&self) -> f64;
    /// How many seconds were played.
    fn played(&self) -> f64;
    fn pause(&self, yes: bool);
}

#[derive(Default)]
struct State {
    frames: VecDeque<(f64, Shown)>,
    now: Option<Shown>,
    /// The sound sets the pace. Without any, this clock does.
    sound: bool,
    clock: Option<Instant>,
    before: f64,
    paused: bool,
    loaded: bool,
    /// It has sound that can't be played.
    mute: bool,
}

struct Inner {
    speaker: Box<dyn Speaker>,
    from: f64,
    state: Mutex<State>,
    serial: AtomicU64,
    stop: AtomicBool,
    kill: Arc<Kill>,
}

/// Something that plays. It stops when this is dropped.
pub struct Clip(Arc<Inner>);

impl Clip {
    /// Starts to play from this second on.
    pub fn start(by: &Opener, of: Arc<dyn Source>, from: f64, speaker: Box<dyn Speaker>) -> Result<Self, Fail> {
        let mut h = by.start()?;
        h.send(&Job::Play { size: of.size(), from: (from * 1000.0) as u32 })?;
        let me = Arc::new(Inner {
            speaker,
            from,
            state: Mutex::default(),
            serial: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            kill: h.kill.clone(),
        });
        let it = me.clone();
        std::thread::Builder::new()
            .name("clip".into())
            .spawn(move || {
                while let Ok(s) = h.next(&*of) {
                    match s {
                        Say::Sound(pcm) => {
                            it.lock().sound = true;
                            it.speaker.push(&pcm);
                        }
                        Say::Video { at, width, height, planes } => {
                            let all = (width * height) as usize;
                            let (y, c) = planes.split_at(all);
                            let (u, v) = c.split_at(all / 4);
                            let p = Shown {
                                width,
                                height,
                                planes: Arc::new([y.to_vec(), u.to_vec(), v.to_vec()]),
                                strides: [width, width / 2, width / 2],
                            };
                            it.lock().frames.push_back((f64::from(at) / 1000.0, p));
                        }
                        Say::Mute => it.lock().mute = true,
                        _ => break,
                    }
                    // It decodes a little ahead and no more. If the sound runs dry, it must go on, or both would wait
                    // for each other.
                    while !it.stop.load(Relaxed) {
                        let (frames, sound) = {
                            let s = it.lock();
                            (s.frames.len(), s.sound)
                        };
                        let dry = sound && it.speaker.left() < 0.3;
                        if frames < 20 && it.speaker.left() < 1.0 || dry && frames < 240 {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(8));
                    }
                    if it.stop.load(Relaxed) {
                        return;
                    }
                }
                it.lock().loaded = true;
            })
            .map_err(|_| Fail::Gone)?;
        Ok(Self(me))
    }

    /// Where it is, in seconds from its start.
    pub fn at(&self) -> f64 {
        self.0.from + self.0.played(&mut self.0.lock())
    }

    pub fn pause(&self, yes: bool) {
        let mut s = self.0.lock();
        if s.paused != yes {
            s.before = if s.sound { s.before } else { self.0.played(&mut s) };
            s.clock = None;
            s.paused = yes;
        }
        drop(s);
        self.0.speaker.pause(yes);
    }

    /// Whether everything was played.
    pub fn is_over(&self) -> bool {
        let s = self.0.lock();
        s.loaded && s.frames.is_empty() && self.0.speaker.left() <= 0.0
    }

    /// Whether it has sound that can't be played.
    pub fn is_mute(&self) -> bool {
        self.0.lock().mute
    }

    /// Goes up with every new picture.
    pub fn serial(&self) -> u64 {
        self.0.turn();
        self.0.serial.load(Relaxed)
    }

    pub fn picture(&self) -> Option<Shown> {
        self.0.lock().now.clone()
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn played(&self, s: &mut State) -> f64 {
        if s.sound {
            // After the sound ends the pictures may go on for a moment.
            if !s.loaded || self.speaker.left() > 0.0 {
                s.clock = None;
                s.before = self.speaker.played();
                return s.before;
            }
        }
        if s.paused || s.clock.is_none() && s.frames.is_empty() && s.now.is_none() {
            return s.before;
        }
        s.before + s.clock.get_or_insert_with(Instant::now).elapsed().as_secs_f64()
    }

    /// Moves on to the picture that is due.
    fn turn(&self) {
        let mut s = self.lock();
        let at = self.from + self.played(&mut s);
        let mut new = false;
        while s.frames.front().is_some_and(|(t, _)| *t <= at + 0.004) || s.now.is_none() && !s.frames.is_empty() {
            s.now = s.frames.pop_front().map(|(_, p)| p);
            new = true;
        }
        if new {
            self.serial.fetch_add(1, Relaxed);
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
        self.0.kill.now();
    }
}
