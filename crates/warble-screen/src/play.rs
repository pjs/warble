// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Plays what someone else shows.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{Duration, Instant};

use crate::code::{H264, decoder};
use crate::share::{Look, lines};
use crate::{Packet, Picture, Res, say};

/// Decodes one stream. It ends when this is dropped.
pub struct Player {
    to: SyncSender<Packet>,
    look: Arc<Look>,
    lost: Arc<AtomicBool>,
    rate: Arc<AtomicU32>,
    height: Arc<AtomicU32>,
}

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
        };
        let (look, lost, rate, height) = (me.look.clone(), me.lost.clone(), me.rate.clone(), me.height.clone());
        std::thread::Builder::new()
            .name("play".into())
            .spawn(move || {
                let mut dec = None;
                let (mut since, mut count) = (Instant::now(), 0);
                for p in from {
                    if p.codec != H264 || lost.load(Relaxed) && !p.key {
                        continue;
                    }
                    if dec.is_none() {
                        dec = decoder().map_err(|e| tracing::warn!("{e}")).ok();
                    }
                    let Some(d) = &mut dec else { continue };
                    let mut to = Picture::default();
                    match d.decode(&p.data, &mut to) {
                        Ok(true) => {
                            lost.store(false, Relaxed);
                            height.store(lines((to.width, to.height)), Relaxed);
                            look.put(to);
                            new();
                        }
                        Ok(false) => {}
                        Err(e) => {
                            tracing::debug!("a frame that doesn't decode: {e}");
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
        let key = p.key;
        if self.to.try_send(p).is_err() {
            // This computer is too slow for it, so the ones in between go.
            self.lost.store(true, Relaxed);
        }
        key || !self.lost.load(Relaxed)
    }

    pub fn look(&self) -> Arc<Look> {
        self.look.clone()
    }

    /// How many lines the picture has and how many of them came in a second.
    pub fn quality(&self) -> (u32, u32) {
        (self.height.load(Relaxed), self.rate.load(Relaxed))
    }
}
