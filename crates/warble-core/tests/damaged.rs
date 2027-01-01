// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::Pc;
use warble_core::api::{Cmd, Event};
use warble_core::{Core, Fail};
use warble_sync::store::{Store, StoreError};

const PAGE: u64 = 4096;

fn garbage(dir: &Path, from: u64, len: usize) {
    let mut f = std::fs::File::options().write(true).open(dir.join("warble.db")).unwrap();
    f.seek(SeekFrom::Start(from)).unwrap();
    f.write_all(&vec![0xA5; len]).unwrap();
}

fn copy(of: &Path, name: &str) -> PathBuf {
    let to = common::folder(name);
    common::copy(of, &to);
    to
}

fn why(dir: &Path) -> Option<Fail> {
    Core::start(common::config(dir.to_owned(), "Alice")).err()
}

/// A stick, a disk or a power cut can damage the file of the database. Warble says so before it makes anything of what is
/// left, and it changes nothing about the file.
#[test]
fn a_damaged_database() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let story = |i| format!("{i}{}", " a long story".repeat(100));
    for i in 0..60 {
        alice.say(room, &story(i));
    }
    alice.reads(room, &story(59));
    let (name, dir) = alice.off();
    let size = std::fs::metadata(dir.join("warble.db")).unwrap().len();
    assert_eq!(size % PAGE, 0);

    let first = copy(&dir, "first page");
    garbage(&first, 0, 512);
    assert!(matches!(why(&first), Some(Fail::Key)), "that looks as if the key didn't fit");
    let most = copy(&dir, "all but the first page");
    garbage(&most, PAGE, (size - PAGE) as usize);
    let was = std::fs::read(most.join("warble.db")).unwrap();
    assert!(matches!(why(&most), Some(Fail::Broken)));
    assert!(std::fs::read(most.join("warble.db")).unwrap() == was, "nothing is changed about it");
    let half = copy(&dir, "half");
    std::fs::File::options().write(true).open(half.join("warble.db")).unwrap().set_len(size / 2 / PAGE * PAGE).unwrap();
    assert!(matches!(why(&half), Some(Fail::Broken)));

    // Somewhere among what was said, it only shows once that is read.
    let key = common::key(&dir);
    let later = (1..size / PAGE).rev().map(|p| {
        let d = copy(&dir, "one page");
        garbage(&d, p * PAGE, 100);
        d
    });
    let shows_later = |d: &PathBuf| {
        let s = Store::open(&d.join("warble.db"), &key).unwrap();
        s.check().is_ok() && matches!(s.check_all(), Err(StoreError::Broken))
    };
    let mut found = 0;
    for d in later.filter(shows_later).take(12) {
        // Tried with a copy, because after a start that didn't end in order, the next one looks at everything.
        if why(&copy(&d, "tried")).is_some() {
            continue;
        }
        let mut alice = Pc::at(&name, d.clone());
        let end = Instant::now() + Duration::from_secs(5);
        let (mut asked, mut told) = (false, false);
        while !told && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
            alice.see();
            told = alice.rest.iter().any(|e| matches!(e, Event::Broken));
            if alice.me.is_some() && !asked {
                asked = true;
                alice.send(Cmd::Look(Some(room)));
                alice.say(room, "one more");
            }
        }
        if told {
            alice.off();
            assert!(matches!(why(&d), Some(Fail::Broken)), "the next start knows");
            found += 1;
        }
    }
    assert!(found > 0, "damage among the messages shows");
}
