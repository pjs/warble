// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What happens when much less fits through than is said.
#![cfg(feature = "pretend")]

use std::time::{Duration, Instant};

use tokio::time::timeout;
use warble_crypto::hybrid::{Key, Seed};
use warble_crypto::{Hash, random};
use warble_net::{Event, Here, Incoming, Lead, MemberRelay, Net, Options, Peer};

struct Dev {
    net: Net,
    inc: Incoming,
    peer: Peer,
}

async fn dev() -> Dev {
    let secret: [u8; 32] = random();
    let key = Key::from_seed(&Seed::new());
    let device = Hash(random());
    let address = *iroh::SecretKey::from_bytes(&secret).public().as_bytes();
    let ties = warble_net::Finder::new(&secret, b"").ties(&device, b"", None, false);
    let peer =
        Peer { device, key: key.public().clone(), address, dial: true, close: true, public: true, seen: 0, ties };
    let (net, inc) = Net::start(Options { address: secret, device, key, port: 0, outside: false }).await.unwrap();
    Dev { net, inc, peer }
}

impl Dev {
    async fn next<T>(&mut self, what: &str, mut f: impl FnMut(Event) -> Option<T>) -> T {
        let r = timeout(Duration::from_secs(20), async {
            loop {
                let e = self.inc.events.recv().await.expect("it is running");
                if let Some(t) = f(e) {
                    return t;
                }
            }
        });
        r.await.unwrap_or_else(|_| panic!("no {what}"))
    }
}

fn up(e: Event) -> Option<warble_net::Link> {
    if let Event::Up(l) = e { Some(l) } else { None }
}

/// A relay that takes less than what is said. Some of it is missing then, but after a moment what comes isn't very late, and
/// once there is less to say, everything comes through again.
#[tokio::test(flavor = "multi_thread")]
async fn through_a_slow_relay() {
    warble_net::pretend::set_slow(16_000);
    let (mut a, mut b) = (dev().await, dev().await);
    let relay = MemberRelay::start(0).await.unwrap();
    relay.allow([a.peer.address, b.peer.address]);
    let specs = relay.specs([[127, 0, 0, 1].into()]);
    a.net.wait_at(&specs, false).await;
    b.net.wait_at(&specs, false).await;
    a.net.set_peers(vec![b.peer.clone()]);
    // If both called, one of the two links would go away again.
    b.net.set_peers(vec![Peer { dial: false, ..a.peer.clone() }]);
    a.net.hint(&b.peer.device, Here { direct: vec![], relays: specs.clone() });
    let (la, _lb) = (a.next("link through the relay", up).await, b.next("link through the relay", up).await);
    let begun = Instant::now();
    let hear = tokio::spawn(async move {
        let mut all = vec![];
        while let Ok(Some((_, p))) = timeout(Duration::from_secs(3), b.inc.packets.recv()).await {
            if let Some(at) = p.first_chunk::<8>() {
                let said = begun + Duration::from_millis(u64::from_le_bytes(*at));
                all.push((said, said.elapsed()));
            }
        }
        all
    });
    let say = |every: u64, size: usize, long: u64| {
        let la = la.clone();
        async move {
            let until = Instant::now() + Duration::from_secs(long);
            while Instant::now() < until {
                let mut p = vec![0; size];
                p[..8].copy_from_slice(&(begun.elapsed().as_millis() as u64).to_le_bytes());
                la.sound(p.into());
                tokio::time::sleep(Duration::from_millis(every)).await;
            }
        }
    };
    say(10, 300, 8).await;
    let calm = Instant::now();
    say(40, 160, 10).await;
    let all = hear.await.unwrap();
    let most = all.iter().map(|(_, late)| *late).max().unwrap();
    let busy = begun + Duration::from_secs(4)..calm;
    let then = all.iter().filter(|(said, _)| busy.contains(said)).map(|(_, late)| *late).max().unwrap();
    let last: Vec<_> =
        all.iter().filter(|(said, _)| *said > calm + Duration::from_secs(5)).map(|(_, late)| *late).collect();
    let late = last.iter().max().unwrap();
    println!("{} came, the latest after {most:?}, then {then:?}, in the end {} after {late:?}", all.len(), last.len());
    assert!(all.len() > 500 && most < Duration::from_secs(3), "{} after {most:?}", all.len());
    assert!(then < Duration::from_millis(1600), "after {then:?}");
    assert!(last.len() > 100 && *late < Duration::from_millis(300), "{} after {late:?}", last.len());
}

/// Everything about a room takes a while over a busy relay. Whoever comes in gets all of it all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_welcome_through_a_slow_relay() {
    warble_net::pretend::set_slow(16_000);
    let (mut a, b) = (dev().await, dev().await);
    let relay = MemberRelay::start(0).await.unwrap();
    let specs = relay.specs([[127, 0, 0, 1].into()]);
    let word = random();
    let door = a.net.open_door(random(), word, &specs, false, false).await.unwrap();
    while !door.is_at_relay() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (net, key, at) = (b.net.clone(), Lead { door: door.key, word }, Here { direct: vec![], relays: specs });
    let all: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    let want = all.clone();
    let come = tokio::spawn(async move {
        let mut t = net.knock(&key, &at, false, false, false, Duration::from_secs(10)).await.unwrap();
        t.say(b"knock").await.unwrap();
        let begun = Instant::now();
        let got = t.hear(1 << 20, Duration::from_secs(5)).await.unwrap();
        t.end().await;
        (got, begun.elapsed())
    });
    let mut t = a.next("knock", |e| if let Event::Knock(t) = e { Some(t) } else { None }).await;
    t.hear(100, Duration::from_secs(5)).await.unwrap();
    t.say(&all).await.unwrap();
    t.end().await;
    let (got, long) = come.await.unwrap();
    println!("it took {long:?}");
    assert!(got == want && long > Duration::from_secs(6), "{} after {long:?}", got.len());
}
