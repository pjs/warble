// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

use std::time::Duration;

use tokio::runtime::Handle;
use warble_crypto::hybrid::{Key, Seed};
use warble_crypto::{Hash, random};
use warble_net::{Event, Here, Lead, Net, Options, address_of, pretend};

/// Doors are found with nothing but their key, and leave nothing behind once they are closed. This is alone in its file
/// because nobody in the same program has another way than the DHT after this.
#[test]
fn doors_come_and_go() {
    let far = tokio::runtime::Runtime::new().unwrap();
    let _dht = far.block_on(pretend::only_dht());
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let start = || {
            let (key, device) = (Key::from_seed(&Seed::new()), Hash(random()));
            Net::start(Options { address: random(), device, key, port: 0, outside: true })
        };
        let (a, mut inc) = start().await.unwrap();
        let (b, _others) = start().await.unwrap();
        let mut visit = async || {
            let (secret, word): ([u8; 32], _) = (random(), random());
            let door = a.open_door(secret, word, &[], false, true).await.unwrap();
            assert_eq!(door.key, address_of(&secret));
            let wait = Duration::from_secs(20);
            // The door may not have left its record yet.
            let mut talk = loop {
                match b.knock(&Lead { door: door.key, word }, &Here::default(), false, true, false, wait).await {
                    Ok(t) => break t,
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            };
            talk.say(b"hello").await.unwrap();
            let come = async {
                loop {
                    if let Event::Knock(t) = inc.events.recv().await.expect("it is running") {
                        break t;
                    }
                }
            };
            let mut t = tokio::time::timeout(wait, come).await.expect("someone comes");
            assert_eq!(t.hear(100, wait).await.unwrap(), b"hello");
            drop(t);
            talk.end().await;
            door.close().await;
        };
        let alive = || Handle::current().metrics().num_alive_tasks();
        // The first one also finds the way into the DHT, which stays.
        visit().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let before = alive();
        for _ in 0..5 {
            visit().await;
        }
        for _ in 0..100 {
            if alive() <= before {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{} tasks are left, and there were {before}", alive());
    });
}
