// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Links between several devices on this computer, without anything from outside.

use std::time::Duration;

use bytes::Bytes;
use tokio::time::timeout;
use warble_crypto::hybrid::{Key, Seed};
use warble_crypto::{Hash, random};
use warble_net::{Event, Here, Incoming, Lead, Link, MemberRelay, Net, Options, Peer, Talk, Way};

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

    fn here(&self) -> Here {
        let port = self.net.port();
        Here { direct: vec![([127, 0, 0, 1], port).into()], relays: vec![] }
    }
}

fn up(e: Event) -> Option<warble_net::Link> {
    if let Event::Up(l) = e { Some(l) } else { None }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_talk() {
    let (mut a, mut b) = (dev().await, dev().await);
    a.net.set_peers(vec![b.peer.clone()]);
    b.net.set_peers(vec![a.peer.clone()]);
    a.net.hint(&b.peer.device, b.here());
    let (la, lb) = (a.next("link", up).await, b.next("link", up).await);
    assert_eq!((la.device(), lb.device()), (b.peer.device, a.peer.device));
    la.send(b"one".to_vec());
    la.send(b"two".to_vec());
    for want in [b"one", b"two"] {
        let got = b.next("message", |e| if let Event::Message(_, m) = e { Some(m) } else { None }).await;
        assert_eq!(got, want);
    }
    lb.packet(Bytes::from_static(b"voice"));
    assert_eq!(a.inc.packets.recv().await.unwrap().1, "voice");
    let come = async {
        let (_, about, mut r) = a.inc.streams.recv().await.unwrap();
        (about, r.read_to_end(100).await.unwrap())
    };
    let (there, got) = tokio::join!(lb.fleeting(b"about", b"picture", 20, Duration::from_secs(10)), come);
    assert_eq!((there, got), (true, (b"about".to_vec(), b"picture".to_vec())));
    // Nobody takes this one in, and it doesn't wait for that longer than it is worth something.
    let much = vec![0; 100_000_000];
    assert!(!lb.fleeting(b"late", &much, 20, Duration::from_millis(200)).await);
    let (_, about, mut r) = a.inc.streams.recv().await.unwrap();
    assert_eq!(about, b"late");
    assert!(r.read_to_end(much.len()).await.is_err(), "the rest of it never comes");
    let mut q = la.ask(b"file?", 0).await.unwrap();
    let mut there = b.next("question", |e| if let Event::Asked(_, w, r) = e { Some((w, r)) } else { None }).await;
    assert_eq!(there.0, b"file?");
    there.1.send.write_all(b"yes").await.unwrap();
    there.1.send.finish().unwrap();
    assert_eq!(q.recv.read_to_end(10).await.unwrap(), b"yes");
    assert_eq!(la.way(), Way::Lan);
    // One goes offline, and the other notices.
    b.net.stop().await;
    a.next("end", |e| matches!(e, Event::Down(_, true)).then_some(())).await;
}

/// Packets wait in one queue, whoever sent them. One who sends without end doesn't keep the others from being heard.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_leaves_room_for_others() {
    let (mut me, mut bad, mut good) = (dev().await, dev().await, dev().await);
    me.net.set_peers(vec![bad.peer.clone(), good.peer.clone()]);
    for d in [&mut bad, &mut good] {
        d.net.set_peers(vec![me.peer.clone()]);
        d.net.hint(&me.peer.device, me.here());
        me.next("link", up).await;
    }
    let links = [bad.next("link", up).await, good.next("link", up).await];
    // Nobody takes them out for a while. That has to be as long everywhere, and a short break lasts five times as long on
    // Windows.
    let send = async |link: &Link, what: &'static [u8], all: u128, over: u128| {
        let (began, mut sent) = (std::time::Instant::now(), 0);
        while sent < all {
            while sent < all && sent <= began.elapsed().as_millis() * all / over {
                link.packet(Bytes::from_static(what));
                sent += 1;
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    };
    send(&links[0], b"junk", 10_000, 600).await;
    send(&links[1], b"voice", 100, 300).await;
    let (mut junk, mut voice) = (0, 0);
    while let Ok(Some((_, b))) = timeout(Duration::from_millis(300), me.inc.packets.recv()).await {
        *if b == "voice" { &mut voice } else { &mut junk } += 1;
    }
    assert!(junk > 2000 && voice >= 95, "{junk} and {voice}");
}

/// What a router made of this device's address, only the others can tell.
#[tokio::test(flavor = "multi_thread")]
async fn others_say_where_they_see_this_device() {
    let (mut a, mut b) = (dev().await, dev().await);
    let (out, other): (std::net::SocketAddr, std::net::SocketAddr) =
        ("203.0.113.7:4100".parse().unwrap(), "203.0.113.7:4200".parse().unwrap());
    a.net.seen_from(&b.peer.device, out);
    a.net.set_peers(vec![b.peer.clone()]);
    b.net.set_peers(vec![a.peer.clone()]);
    a.net.found(&b.peer.device, b.here());
    a.next("link", up).await;
    b.next("link", up).await;
    assert!(!a.net.here().direct.contains(&out), "nobody was linked when that was said");
    for at in [out, other] {
        a.net.seen_from(&b.peer.device, at);
        a.next("address", |e| matches!(e, Event::Here(h) if h.direct.contains(&at)).then_some(())).await;
        a.net.seen_from(&b.peer.device, "10.0.0.3:4100".parse().unwrap());
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let here = a.net.here().direct;
    assert!(here.contains(&other) && !here.contains(&out) && here.iter().all(|x| x.port() != 4100), "{here:?}");
    assert!(!a.net.own_ips().contains(&other.ip()), "it has no such address itself");
}

/// Both dial at the same moment, again and again, and each time they settle on one link.
#[tokio::test(flavor = "multi_thread")]
async fn two_calls_at_once() {
    let (mut a, mut b) = (dev().await, dev().await);
    a.net.hint(&b.peer.device, b.here());
    for i in 0..5u8 {
        a.net.set_peers(vec![b.peer.clone()]);
        b.net.set_peers(vec![a.peer.clone()]);
        a.net.hint(&b.peer.device, b.here());
        b.net.hint(&a.peer.device, a.here());
        a.next("link", up).await;
        b.next("link", up).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        a.net.link(&b.peer.device).expect("one is left").send(vec![i]);
        let got = b.next("message", |e| if let Event::Message(_, m) = e { Some(m) } else { None }).await;
        assert_eq!(got, [i]);
        a.net.set_peers(vec![]);
        b.net.set_peers(vec![]);
        tokio::time::sleep(Duration::from_millis(200)).await;
        while a.inc.events.try_recv().is_ok() {}
        while b.inc.events.try_recv().is_ok() {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_get_nothing() {
    let (mut a, b) = (dev().await, dev().await);
    // B thinks they know A, but A has never heard of B.
    b.net.set_peers(vec![a.peer.clone()]);
    b.net.hint(&a.peer.device, a.here());
    let waited = timeout(Duration::from_secs(3), async { while up(a.inc.events.recv().await.unwrap()).is_none() {} });
    assert!(waited.await.is_err());
    assert!(b.net.link(&a.peer.device).is_none());
    // Nor does it help to have the right address key with another device's name.
    let mut fake = b.peer.clone();
    fake.device = Hash(random());
    a.net.set_peers(vec![fake]);
    let waited = timeout(Duration::from_secs(3), async { while up(a.inc.events.recv().await.unwrap()).is_none() {} });
    assert!(waited.await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn through_a_member() {
    through(MemberRelay::start(0).await.unwrap()).await;
    let limited = MemberRelay::start_with(0, Some(5000)).await.unwrap();
    assert!(limited.is_limited());
    through(limited).await;
}

async fn through(relay: MemberRelay) {
    let (mut a, mut b) = (dev().await, dev().await);
    relay.allow([a.peer.address, b.peer.address]);
    let specs = relay.specs([[127, 0, 0, 1].into()]);
    a.net.wait_at(&specs, false).await;
    b.net.wait_at(&specs, false).await;
    a.net.set_peers(vec![b.peer.clone()]);
    b.net.set_peers(vec![a.peer.clone()]);
    a.net.hint(&b.peer.device, Here { direct: vec![], relays: specs.clone() });
    let (la, _) = (a.next("link through the relay", up).await, b.next("link through the relay", up).await);
    la.send(b"hello".to_vec());
    let got = b.next("message", |e| if let Event::Message(_, m) = e { Some(m) } else { None }).await;
    assert_eq!(got, b"hello");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_turns_strangers_away() {
    let (mut a, b) = (dev().await, dev().await);
    let relay = MemberRelay::start(0).await.unwrap();
    relay.allow([a.peer.address]);
    let specs = relay.specs([[127, 0, 0, 1].into()]);
    a.net.wait_at(&specs, false).await;
    b.net.set_peers(vec![a.peer.clone()]);
    a.net.set_peers(vec![b.peer.clone()]);
    b.net.hint(&a.peer.device, Here { direct: vec![], relays: specs });
    let waited = timeout(Duration::from_secs(4), async { while up(a.inc.events.recv().await.unwrap()).is_none() {} });
    assert!(waited.await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_knocks() {
    let (mut a, b) = (dev().await, dev().await);
    let relay = MemberRelay::start(0).await.unwrap();
    let (secret, word): ([u8; 32], _) = (random(), random());
    let specs = relay.specs([[127, 0, 0, 1].into()]);
    let direct = a.net.open_door(secret, word, &[], false, true).await.unwrap();
    let ask = |n: Net, door, at| async move {
        n.knock(&Lead { door, word }, &at, false, true, false, Duration::from_secs(10)).await
    };
    let port = loop {
        if let Some(p) = direct.at().direct.first().map(|a| a.port()) {
            break p;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let at = Here { direct: vec![([127, 0, 0, 1], port).into()], relays: vec![] };
    let mut t: Talk = ask(b.net.clone(), direct.key, at).await.unwrap();
    t.say(b"knock").await.unwrap();
    let mut there = a.next("knock", |e| if let Event::Knock(t) = e { Some(t) } else { None }).await;
    assert_eq!(there.hear(100, Duration::from_secs(5)).await.unwrap(), b"knock");
    assert_eq!((there.door, there.exporter), (direct.key, t.exporter));
    there.say(b"come in").await.unwrap();
    assert_eq!(t.hear(100, Duration::from_secs(5)).await.unwrap(), b"come in");
    t.end().await;
    direct.close().await;
    // A door that shows no address can be found only through a relay.
    let hidden = a.net.open_door(secret, word, &specs, false, false).await.unwrap();
    assert!(hidden.at().direct.is_empty());
    // This one belongs to a member, so it lets in nobody who isn't on its list.
    let is_in = async |most: u64| {
        let t = async {
            while !hidden.is_at_relay() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(Duration::from_secs(most), t).await.is_ok()
    };
    assert!(!is_in(3).await);
    relay.allow([hidden.key]);
    assert!(is_in(20).await);
    assert!(hidden.at().direct.is_empty());
    hidden.close().await;
}
