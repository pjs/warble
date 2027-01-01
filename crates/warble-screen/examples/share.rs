// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Lists what can be shared, or shares one of them for a few seconds and says what came out of it.
//!
//! `cargo run -p warble-screen --example share -- [id]`

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use warble_screen::{Asked, Curtain, Kind, Line, Packet, Player, Quality, Share, What, find};
use warble_voice::{From, Kind as Sound, Level};

struct Loop {
    player: Player,
    asked: AtomicU32,
    bytes: AtomicU64,
    sounds: AtomicU64,
}

impl Line for Loop {
    fn watched(&self) -> [Asked; 3] {
        let asked = |on, key| Asked { on, key, plays: self.player.plays(), less: 0 };
        [asked(true, self.asked.swap(0, Relaxed) == 1), asked(false, false), asked(true, false)]
    }
    fn send(&self, p: Packet) {
        self.bytes.fetch_add(p.data.len() as u64, Relaxed);
        if p.level == 0 && !self.player.push(p) {
            self.asked.store(1, Relaxed);
        }
    }
}

impl warble_voice::Line for Loop {
    fn wanted(&self, _: Sound) -> [bool; 3] {
        [true, false, false]
    }
    fn send(&self, _: Sound, _: Level, _: u32, b: &[u8]) {
        self.sounds.fetch_add(b.len() as u64, Relaxed);
    }
    fn gain(&self, _: &From, _: Sound) -> Option<f32> {
        Some(1.0)
    }
}

fn main() -> Result<(), String> {
    let Some(id) = std::env::args().nth(1) else {
        for f in find::list()? {
            let still = f.still.map(|s| (s.width, s.height));
            println!("{} {:?} {:?} by {:?}, {:?}, still {still:?}", f.id, f.kind, f.title, f.app, f.size);
        }
        return Ok(());
    };
    let line = Arc::new(Loop {
        player: Player::new()?,
        asked: AtomicU32::new(0),
        bytes: AtomicU64::new(0),
        sounds: AtomicU64::new(0),
    });
    let (tx, rx) = mpsc::channel();
    let curtain = Curtain::default();
    let what =
        What { id: &id, kind: Kind::Window, quality: Quality::Smooth, sound: true, cursor: true, curtain: &curtain };
    let share = Share::start(what, line.clone(), line.clone(), tx)?;
    let look = line.player.look();
    for _ in 0..5 {
        std::thread::sleep(Duration::from_secs(1));
        println!(
            "{} pictures, {} kB of video, {} kB of sound, news {:?}",
            look.serial(),
            line.bytes.load(Relaxed) / 1000,
            line.sounds.load(Relaxed) / 1000,
            rx.try_iter().collect::<Vec<_>>()
        );
    }
    if let (Some(p), Some(to)) = (look.picture(), std::env::args().nth(2)) {
        let head = format!("P5 {} {} 255\n", p.width, p.height);
        std::fs::write(to, [head.as_bytes(), &p.planes[0]].concat()).map_err(|e| e.to_string())?;
    }
    drop(share);
    Ok(())
}
