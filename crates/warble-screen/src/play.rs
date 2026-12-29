// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Plays what someone else shows.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{Duration, Instant};

use crate::av1::stopped;
use crate::code::{AV1, H264, PLAYS, PLAYS_AV1, Plays, decoder};
use crate::share::{Look, lines};
use crate::{Packet, Picture, Res, say};

/// Decodes one stream. It ends when this is dropped.
pub struct Player {
    to: SyncSender<Packet>,
    look: Arc<Look>,
    lost: Arc<AtomicBool>,
    rate: Arc<AtomicU32>,
    height: Arc<AtomicU32>,
    /// How much trouble AV1 has been here.
    trouble: Arc<AtomicU8>,
}

/// After this much trouble, H.264 is asked for instead of AV1. It takes less work to play.
const ENOUGH: u8 = 4;

impl Player {
    pub fn new() -> Res<Self> {
        Self::with(|| {})
    }

    /// Calls `new` from its own thread after every picture.
    pub fn with(new: impl Fn() + Send + 'static) -> Res<Self> {
        let (to, from) = sync_channel::<Packet>(40);
        let me = Self {
            to,
            look: Arc::default(),
            lost: Arc::default(),
            rate: Arc::default(),
            height: Arc::default(),
            trouble: Arc::default(),
        };
        let (look, lost, rate, height) = (me.look.clone(), me.lost.clone(), me.rate.clone(), me.height.clone());
        let trouble = me.trouble.clone();
        std::thread::Builder::new()
            .name("play".into())
            .spawn(move || {
                let mut dec = None;
                let mut codec = 0;
                let (mut since, mut count) = (Instant::now(), 0);
                for p in from {
                    if p.codec != codec {
                        // What came before in another format is no help for this one.
                        (dec, codec) = (None, p.codec);
                        if !p.key {
                            lost.store(true, Relaxed);
                        }
                    }
                    if lost.load(Relaxed) && !p.key {
                        continue;
                    }
                    if dec.is_none() {
                        dec = match decoder(codec) {
                            Some(Ok(d)) => Some(d),
                            Some(Err(e)) => {
                                tracing::warn!("{e}");
                                if codec == AV1 {
                                    trouble.store(ENOUGH, Relaxed);
                                }
                                None
                            }
                            None => None,
                        };
                    }
                    let Some(d) = &mut dec else { continue };
                    let mut to = Picture::default();
                    match d.decode(&p.data, &mut to) {
                        // Some graphics cards make AV1 a little larger than it should be.
                        Ok(true) if codec == H264 || to.cut(p.size.0.into(), p.size.1.into()) => {
                            lost.store(false, Relaxed);
                            height.store(lines((to.width, to.height)), Relaxed);
                            look.put(to);
                            new();
                        }
                        Ok(false) => {}
                        r => {
                            tracing::debug!("a frame that doesn't decode: {:?}", r.err());
                            lost.store(true, Relaxed);
                            dec = None;
                        }
                    }
                    count += 1;
                    if since.elapsed() >= Duration::from_secs(2) {
                        rate.store((f64::from(count) / since.elapsed().as_secs_f64()).round() as u32, Relaxed);
                        (since, count) = (Instant::now(), 0);
                    }
                }
            })
            .map_err(say("play"))?;
        Ok(me)
    }

    /// Takes the next picture. Says `false` when it needs one that stands by itself.
    pub fn push(&self, p: Packet) -> bool {
        let (key, codec) = (p.key, p.codec);
        if self.to.try_send(p).is_err() {
            // This computer is too slow for it, so the ones in between go.
            if !self.lost.swap(true, Relaxed) && codec == AV1 {
                self.trouble.fetch_add(1, Relaxed);
            }
        }
        key || !self.lost.load(Relaxed)
    }

    /// What this can play apart from H.264.
    pub fn plays(&self) -> Plays {
        if self.trouble.load(Relaxed) < ENOUGH && !stopped() { PLAYS } else { PLAYS & !PLAYS_AV1 }
    }

    pub fn look(&self) -> Arc<Look> {
        self.look.clone()
    }

    /// How many lines the picture has and how many of them came in a second.
    pub fn quality(&self) -> (u32, u32) {
        (self.height.load(Relaxed), self.rate.load(Relaxed))
    }
}
