// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Coming in at a door behind a router. This is alone in its file because it changes the network for the whole program.
#![cfg(feature = "pretend")]

use std::time::{Duration, Instant};

use tokio::time::timeout;
use warble_crypto::hybrid::{Key, Seed};
use warble_crypto::{Hash, random};
use warble_net::{Door, Event, Here, Incoming, MemberRelay, Net, Options, pretend};

const HELD: Duration = Duration::from_secs(12);
const WAIT: Duration = Duration::from_secs(25);

async fn start() -> (Net, Incoming) {
    let (key, device) = (Key::from_seed(&Seed::new()), Hash(random()));
    Net::start(Options { address: random(), device, key, port: 0, outside: true }).await.unwrap()
}

async fn hears(inc: &mut Incoming) -> Vec<u8> {
    let come = async {
        loop {
            if let Event::Knock(mut t) = inc.events.recv().await.expect("it is running") {
                let b = t.hear(100, WAIT).await.unwrap();
                t.say(b"come in").await.unwrap();
                t.end().await;
                return b;
            }
        }
    };
    timeout(WAIT, come).await.expect("someone comes")
}

/// Goes to a door and says who it is. Gives how long it took.
async fn visit(net: Net, door: [u8; 32], at: Here, who: &'static [u8]) -> Duration {
    let begun = Instant::now();
    let mut t = net.knock(door, &at, true, true, HELD, WAIT).await.expect("the door opens");
    let took = begun.elapsed();
    t.say(who).await.unwrap();
    assert_eq!(t.hear(100, WAIT).await.unwrap(), b"come in");
    t.end().await;
    took
}

async fn at_relay(d: &Door) {
    timeout(WAIT, async {
        while !d.is_at_relay() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the relay lets it in");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_public_relay_is_the_last_resort() {
    let _dht = pretend::only_dht().await;
    pretend::set_slow(1 << 30);
    let relay = MemberRelay::start(0).await.unwrap();
    pretend::set_public(relay.specs([[127, 0, 0, 1].into()]).remove(0));
    let ((a, mut inc), (b, _b), (c, _c)) = (start().await, start().await, start().await);

    // Nobody can come straight to this door. It calls them, and nobody needs the relay for it.
    pretend::set_shut(true);
    let door = a.open_door(random(), &[], true, true).await.unwrap();
    at_relay(&door).await;
    door.expect();
    let at = door.at();
    assert!(!at.direct.is_empty() && !at.relays.is_empty());
    let (one, two) = (
        tokio::spawn(visit(b.clone(), door.key, at.clone(), b"one")),
        tokio::spawn(visit(c.clone(), door.key, at, b"two")),
    );
    let mut came = vec![hears(&mut inc).await, hears(&mut inc).await];
    came.sort();
    assert_eq!(came, [b"one", b"two"]);
    let took = [one.await.unwrap(), two.await.unwrap()];
    println!("called back after {took:?}");
    assert!(took.iter().all(|t| *t < HELD), "{took:?}");
    door.close().await;

    // A door that hides where it is calls nobody. Only the relay leads there, once the other ways had their time.
    let door = a.open_door(random(), &[], true, false).await.unwrap();
    at_relay(&door).await;
    assert!(door.at().direct.is_empty());
    let visit = tokio::spawn(visit(b, door.key, door.at(), b"three"));
    assert_eq!(hears(&mut inc).await, b"three");
    let took = visit.await.unwrap();
    println!("over the relay after {took:?}");
    assert!(took >= HELD, "{took:?}");
    door.close().await;
}
