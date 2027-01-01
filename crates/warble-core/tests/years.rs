// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What years of messages and files must not do. It measures the whole process, so nothing else runs beside it.

mod common;

use std::time::{Duration, Instant};

use common::Pc;
use warble_core::api::{Cmd, Event};
use warble_sync::log::{FileKind, FileRef};
use warble_sync::store::Store;

/// Opens the database of someone who isn't running.
fn store(dir: &std::path::Path) -> Store {
    Store::open(&dir.join("warble.db"), &[7; 32]).unwrap()
}

/// How long the processor worked for this process so far.
#[cfg(target_os = "linux")]
fn cpu() -> Duration {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap();
    let v: Vec<u64> = s.rsplit(')').next().unwrap().split_whitespace().filter_map(|n| n.parse().ok()).collect();
    // The state before them is a letter.
    Duration::from_millis((v[10] + v[11]) * 10)
}

#[test]
fn years_of_use() {
    common::log();
    let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, true);
    bob.join(&link);
    alice.send(Cmd::Words);
    alice.hear("24 words", |e| matches!(e, Event::Words(_)).then_some(()));
    alice.send(Cmd::WordsSaved(None));
    alice.until("they are saved", |p| p.me.as_ref().unwrap().code_saved);
    let (by, name) = (alice.id(), bob.name.clone());
    let (_, dir) = bob.off();
    {
        // Thousands of files were sent while his PC was off, and nobody has them any more.
        let s = store(&dir);
        let (n, _) = s.rooms().unwrap().into_iter().find(|(_, r)| *r == room).unwrap();
        s.together(|| {
            for i in 0..12_000u32 {
                let mut id = [9; 32];
                id[..4].copy_from_slice(&i.to_le_bytes());
                let f = FileRef { id, key: [1; 32], size: 2_000_000, name: "a.png".into(), kind: FileKind::Other };
                s.save_file(&f, &by, n, 0)?;
                s.set(&format!("want {}", warble_crypto::hex(&id)), &(by, room, false))?;
            }
            Ok::<_, warble_sync::store::StoreError>(())
        })
        .unwrap();
    }
    let mut bob = Pc::at(&name, dir);
    bob.until("he is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    alice.say(room, "hello again");
    bob.reads(room, "hello again");
    #[cfg(target_os = "linux")]
    {
        // Everyone is asked once for each of them.
        let end = Instant::now() + Duration::from_secs(45);
        loop {
            let was = cpu();
            std::thread::sleep(Duration::from_secs(3));
            let used = cpu() - was;
            if used < Duration::from_millis(600) {
                break;
            }
            assert!(Instant::now() < end, "it still looks for what nobody has: {used:?} in three seconds");
        }
    }

    // A backup of many messages takes a while. Meanwhile everything else goes on.
    let (name, dir) = alice.off();
    {
        let s = store(&dir);
        let some = vec![5u8; 200];
        s.together(|| (0..60_000).try_for_each(|n| s.set(&format!("test {n}"), &some))).unwrap();
    }
    let mut alice = Pc::at(&name, dir);
    alice.until("she is back", |p| p.rooms.contains_key(&room));
    let file = std::env::temp_dir().join(format!("warble-years-{:x}", common::rand()));
    let began = Instant::now();
    alice.send(Cmd::Export { path: file.clone(), history: true, pass: Some(common::secret("a long enough one")) });
    alice.send(Cmd::Weigh);
    alice.hear("an answer", |e| matches!(e, Event::Weighed(_)).then_some(()));
    let answer = began.elapsed();
    assert!(alice.hear("it is written", |e| if let Event::Exported(ok) = e { Some(ok.is_ok()) } else { None }));
    let all = began.elapsed();
    assert!(answer * 4 < all, "it stood still for {answer:?} of {all:?}");
    std::fs::remove_file(file).unwrap();
}
