// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Coming in at a door behind a router. This is alone in its file because it changes the network for the whole program.
#![cfg(feature = "pretend")]

use std::time::{Duration, Instant};

use tokio::time::timeout;
use warble_crypto::hybrid::{Key, Seed};
use warble_crypto::{Hash, random};
use warble_net::{Door, Event, Here, Incoming, Lead, MemberRelay, Net, Options, pretend};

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
async fn visit(net: Net, door: Lead, at: Here, public: bool, who: &'static [u8]) -> Duration {
    let begun = Instant::now();
    let mut t = net.knock(&door, &at, public, true, false, WAIT).await.expect("the door opens");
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
async fn behind_a_router() {
    let _dht = pretend::only_dht().await;
    pretend::set_slow(1 << 30);
    let relay = MemberRelay::start(0).await.unwrap();
    pretend::set_public(relay.specs([[127, 0, 0, 1].into()]).remove(0));
    let ((a, mut inc), (b, _b), (c, _c)) = (start().await, start().await, start().await);

    // Nobody can come straight to this door, and there is no relay. It calls whoever leaves a note.
    pretend::set_shut(true);
    let word = random();
    let door = a.open_door(random(), word, &[], false, true).await.unwrap();
    door.expect();
    let (lead, at) = (Lead { door: door.key, word }, door.at());
    assert!(!at.direct.is_empty() && at.relays.is_empty());
    let (one, two) = (
        tokio::spawn(visit(b.clone(), lead, at.clone(), false, b"one")),
        tokio::spawn(visit(c, lead, at, false, b"two")),
    );
    let mut came = vec![hears(&mut inc).await, hears(&mut inc).await];
    came.sort();
    assert_eq!(came, [b"one", b"two"]);
    println!("called back after {:?}", [one.await.unwrap(), two.await.unwrap()]);
    door.close().await;

    // Nobody was given this link just now, so the door looks rarely. Someone knocks right after it has looked and gives up
    // before it looks again. Whoever keeps knocking is called at the next look.
    pretend::meet_soon();
    let door = a.open_door(random(), word, &[], false, true).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (lead, at) = (Lead { door: door.key, word }, door.at());
    let r = b.knock(&lead, &at, false, true, false, Duration::from_secs(4)).await;
    assert!(r.is_err(), "the door hasn't looked yet");
    let comes = tokio::spawn(visit(b.clone(), lead, at, false, b"patient"));
    assert_eq!(hears(&mut inc).await, b"patient");
    let took = comes.await.unwrap();
    println!("at an old link after {took:?}");
    assert!(took < Duration::from_secs(16), "{took:?}");
    door.close().await;

    // With a relay nobody waits for that.
    let door = a.open_door(random(), word, &[], true, true).await.unwrap();
    at_relay(&door).await;
    let comes = tokio::spawn(visit(b.clone(), Lead { door: door.key, word }, door.at(), true, b"three"));
    assert_eq!(hears(&mut inc).await, b"three");
    let took = comes.await.unwrap();
    println!("over the relay after {took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    door.close().await;

    // The DHT knows nothing of this one, as when it was opened a moment ago, or when looking it up takes long. Whoever comes
    // looks under the name that goes with another word here.
    let door = a.open_door(random(), word, &[], true, false).await.unwrap();
    at_relay(&door).await;
    let comes = tokio::spawn(visit(b, Lead { door: door.key, word: random() }, Here::default(), true, b"four"));
    assert_eq!(hears(&mut inc).await, b"four");
    let took = comes.await.unwrap();
    println!("without knowing where it is after {took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    door.close().await;
}
