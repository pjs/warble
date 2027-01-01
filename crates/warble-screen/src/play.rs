// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Plays what someone else shows.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};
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
    /// No AV1 is taken from whoever this is any more.
    refuses: Arc<AtomicBool>,
    /// How many bytes wait to be decoded.
    waits: Arc<AtomicUsize>,
}

/// This many bytes may wait. Forty pictures of a good stream are a tenth of it.
const WAITS: usize = 32 << 20;
/// So many decoders may start in this time. Each one takes time and memory, and someone may send nothing but bad frames.
const STARTS: (usize, Duration) = (10, Duration::from_secs(3));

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
            refuses: Arc::default(),
            waits: Arc::default(),
        };
        let (look, lost, rate, height) = (me.look.clone(), me.lost.clone(), me.rate.clone(), me.height.clone());
        let (trouble, refuses, waits) = (me.trouble.clone(), me.refuses.clone(), me.waits.clone());
        std::thread::Builder::new()
            .name("play".into())
            .spawn(move || {
                let mut dec = None;
                let mut codec = 0;
                let (mut since, mut count) = (Instant::now(), 0);
                let mut starts = VecDeque::new();
                for p in from {
                    waits.fetch_sub(p.data.len(), Relaxed);
                    if p.codec == AV1 && refuses.load(Relaxed) {
                        lost.store(true, Relaxed);
                        continue;
                    }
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
                        starts.retain(|t: &Instant| t.elapsed() < STARTS.1);
                        if starts.len() >= STARTS.0 {
                            lost.store(true, Relaxed);
                            continue;
                        }
                        starts.push_back(Instant::now());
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
                            if d.is_stopped() {
                                refuses.store(true, Relaxed);
                            }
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
        let (key, codec, len) = (p.key, p.codec, p.data.len());
        // A single picture gets through at any size.
        let waits = self.waits.fetch_add(len, Relaxed);
        if waits > 0 && waits + len > WAITS || self.to.try_send(p).is_err() {
            self.waits.fetch_sub(len, Relaxed);
            // This computer is too slow for it, so the ones in between go.
            if !self.lost.swap(true, Relaxed) && codec == AV1 {
                self.trouble.fetch_add(1, Relaxed);
            }
        }
        key || !self.lost.load(Relaxed)
    }

    /// Whether AV1 from whoever this is has stopped a decoder, or `refuse` was called.
    pub fn refuses(&self) -> bool {
        self.refuses.load(Relaxed)
    }

    /// Takes no AV1 from now on, because what came from them before stopped a decoder.
    pub fn refuse(&self) {
        self.refuses.store(true, Relaxed);
    }

    /// What this can play apart from H.264.
    pub fn plays(&self) -> Plays {
        if self.trouble.load(Relaxed) < ENOUGH && !self.refuses() && !stopped() { PLAYS } else { PLAYS & !PLAYS_AV1 }
    }

    pub fn look(&self) -> Arc<Look> {
        self.look.clone()
    }

    /// How many lines the picture has and how many of them came in a second.
    pub fn quality(&self) -> (u32, u32) {
        (self.height.load(Relaxed), self.rate.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::av1::{ball, breaks};
    use crate::code::{Encode, Encoder, Plan};

    fn until(what: &str, mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn av1(data: Vec<u8>, seq: u32, key: bool) -> Packet {
        Packet { level: 0, seq, key, codec: AV1, size: (320, 180), at: seq * 33, data }
    }

    /// Someone sends whole pictures that are none, as fast as they can.
    #[test]
    fn nothing_but_bad_frames() {
        let plan = Plan { size: (320, 180), fps: 30, kbps: 500, text: false };
        let mut e = Encoder::new(plan).unwrap();
        let mut good = || e.encode(&Picture::new(320, 180), true, 0).unwrap().unwrap().1;
        let p = Player::new().unwrap();
        let bad = |data| Packet { codec: H264, ..av1(data, 0, true) };
        let start = Instant::now();
        let mut taken = 0;
        // A busy computer needs longer for as many.
        while start.elapsed() < Duration::from_secs(2) || taken <= 500 {
            p.push(bad(vec![7; 30]));
            taken += 1;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(p.look().serial(), 0);
        // All the starts are used up, so a good one has to wait a moment before it is shown.
        until("it goes on", || {
            p.push(bad(good()));
            p.look().serial() > 0
        });
        let took = start.elapsed();
        assert!(took > Duration::from_millis(2500) && took < Duration::from_secs(8), "{took:?}");
    }

    /// What can't be decoded fast enough doesn't pile up.
    #[test]
    fn what_waits_to_be_decoded_has_a_limit() {
        // Nothing gets decoded while the first picture is being shown.
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = std::sync::Mutex::new(wait);
        let p = Player::with(move || _ = wait.lock().unwrap().recv()).unwrap();
        p.push(av1(ball()[0].to_vec(), 0, true));
        until("the first one shows", || p.look().serial() > 0);
        for _ in 0..40 {
            p.push(Packet { codec: H264, ..av1(vec![7; 4 << 20], 1, true) });
        }
        assert_eq!(p.waits.load(Relaxed), WAITS);
        drop(go);
        until("all are gone", || p.waits.load(Relaxed) == 0);
        // One that is larger than all of it still gets its turn.
        p.push(Packet { codec: H264, ..av1(vec![7; WAITS + 1], 1, true) });
        assert!(p.waits.load(Relaxed) > WAITS || p.waits.load(Relaxed) == 0);
    }

    /// The tests can't end once a thread stopped in the middle of a panic, so this one runs in a process of its own.
    #[test]
    #[ignore = "another test runs it"]
    fn one_bad_frame() {
        // It ends the process also when something is wrong, which would wait forever otherwise.
        let fine = std::thread::spawn(one_bad_frame_and_others).join().is_ok();
        std::process::exit(if fine { 77 } else { 1 });
    }

    fn one_bad_frame_and_others() {
        let (bad, good) = (Player::new().unwrap(), Player::new().unwrap());
        // It goes on with AV1 after the first stop, however often it comes.
        for seq in 0..20 {
            bad.push(av1(breaks(), seq, true));
        }
        until("it stops", || bad.refuses());
        std::thread::sleep(Duration::from_millis(200));
        assert!(!stopped() && bad.plays() & PLAYS_AV1 == 0 && good.plays() == PLAYS);
        // The streams of others go on in AV1, and theirs does in H.264.
        for (i, b) in ball().iter().enumerate() {
            good.push(av1(b.to_vec(), i as u32, i == 0));
        }
        until("the other one shows", || good.look().serial() > 0);
        let plan = Plan { size: (320, 180), fps: 30, kbps: 500, text: false };
        let (_, data) = Encoder::new(plan).unwrap().encode(&Picture::new(320, 180), true, 0).unwrap().unwrap();
        bad.push(Packet { codec: H264, ..av1(data, 20, true) });
        until("it goes on", || bad.look().serial() > 0);
        // Only when it happens again and again is there no AV1 from anyone.
        for _ in 0..2 {
            let p = Player::new().unwrap();
            p.push(av1(breaks(), 0, true));
            until("it stops", || p.refuses());
        }
        assert!(stopped() && good.plays() & PLAYS_AV1 == 0);
    }

    #[test]
    fn one_bad_frame_stops_only_one_stream() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "play::tests::one_bad_frame", "--ignored", "--nocapture"])
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].map(|b| String::from_utf8_lossy(&b).into_owned()).concat();
        assert_eq!(out.status.code(), Some(77), "{text}");
    }
}
