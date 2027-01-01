// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What happens when a line is dead for a few seconds, but not long enough for the link to end.
#![cfg(feature = "pretend")]

use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use warble_crypto::hybrid::{Key, Seed};
use warble_crypto::{Hash, random};
use warble_net::{Event, Here, Incoming, MemberRelay, Net, Options, Peer};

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

/// Hands on what goes to a port, but nothing at all while the line is dead. Gives its own port.
async fn line(to: u16, dead: watch::Receiver<bool>) -> u16 {
    let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((near, _)) = l.accept().await {
            let Ok(far) = TcpStream::connect(("127.0.0.1", to)).await else { continue };
            let ((nr, nw), (fr, fw)) = (near.into_split(), far.into_split());
            for (r, w) in [(nr, fw), (fr, nw)] {
                let mut dead = dead.clone();
                tokio::spawn(async move {
                    let mut b = vec![0; 16 << 10];
                    loop {
                        if dead.wait_for(|d| !d).await.is_err() || r.readable().await.is_err() {
                            return;
                        }
                        if *dead.borrow() {
                            continue;
                        }
                        let n = match r.try_read(&mut b) {
                            Ok(0) => return,
                            Ok(n) => n,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                            Err(_) => return,
                        };
                        let mut left = &b[..n];
                        while !left.is_empty() {
                            if w.writable().await.is_err() {
                                return;
                            }
                            match w.try_write(left) {
                                Ok(n) => left = &left[n..],
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                                Err(_) => return,
                            }
                        }
                    }
                });
            }
        }
    });
    port
}

/// Hands on what goes to a port at this many bytes a second. Gives its own port.
async fn narrow(to: u16, rate: usize) -> u16 {
    let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((near, _)) = l.accept().await {
            let Ok(far) = TcpStream::connect(("127.0.0.1", to)).await else { continue };
            let ((nr, nw), (fr, fw)) = (near.into_split(), far.into_split());
            for (mut r, mut w) in [(nr, fw), (fr, nw)] {
                tokio::spawn(async move {
                    let (mut b, mut free) = (vec![0; 2048], Instant::now());
                    while let Ok(n @ 1..) = r.read(&mut b).await {
                        free = free.max(Instant::now()) + Duration::from_secs_f64(n as f64 / rate as f64);
                        sleep(free.saturating_duration_since(Instant::now())).await;
                        if w.write_all(&b[..n]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        }
    });
    port
}

/// The keys of a large room take longer on a slow line than a link may be stuck. They get there all the same, over the link
/// that there is.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_line_is_not_stuck() {
    warble_net::pretend::set_slow(10_000_000);
    let (mut a, mut b) = (dev().await, dev().await);
    let relay = MemberRelay::start(0).await.unwrap();
    relay.allow([a.peer.address, b.peer.address]);
    let mut specs = relay.specs([[127, 0, 0, 1].into()]);
    for s in &mut specs {
        let old = s.url.trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap();
        s.url = s.url.replace(&format!(":{old}"), &format!(":{}", narrow(old, 16_000).await));
    }
    a.net.wait_at(&specs, false).await;
    b.net.wait_at(&specs, false).await;
    a.net.set_peers(vec![b.peer.clone()]);
    b.net.set_peers(vec![a.peer.clone()]);
    a.net.hint(&b.peer.device, Here { direct: vec![], relays: specs.clone() });
    b.net.hint(&a.peer.device, Here { direct: vec![], relays: specs.clone() });
    let _ = (a.next("link", up).await, b.next("link", up).await);
    // A young link isn't given up anyway.
    sleep(Duration::from_secs(16)).await;
    while b.inc.events.try_recv().is_ok() {}
    let keys = vec![7; 250_000];
    a.net.link(&b.peer.device).expect("a link").send_keys(keys.clone());
    let got = async {
        loop {
            match b.inc.events.recv().await.expect("it is running") {
                Event::Message(_, m) => return m,
                Event::Up(_) => panic!("the link began again"),
                _ => {}
            }
        }
    };
    assert!(timeout(Duration::from_secs(40), got).await.expect("the keys arrive") == keys);
}

/// What was said meanwhile may be stuck on the old link for half a minute. So there is a new one soon after the gap, and
/// nobody is told that the other one left. While everything gets through, the link stays the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_begins_again_after_a_gap() {
    // Nobody finds a way around the relay then.
    warble_net::pretend::set_slow(10_000_000);
    let (mut a, mut b) = (dev().await, dev().await);
    let relay = MemberRelay::start(0).await.unwrap();
    relay.allow([a.peer.address, b.peer.address]);
    let mut specs = relay.specs([[127, 0, 0, 1].into()]);
    let (dead, is_dead) = watch::channel(false);
    for s in &mut specs {
        let old = s.url.trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap();
        s.url = s.url.replace(&format!(":{old}"), &format!(":{}", line(old, is_dead.clone()).await));
    }
    a.net.wait_at(&specs, false).await;
    b.net.wait_at(&specs, false).await;
    a.net.set_peers(vec![b.peer.clone()]);
    b.net.set_peers(vec![a.peer.clone()]);
    a.net.hint(&b.peer.device, Here { direct: vec![], relays: specs.clone() });
    b.net.hint(&a.peer.device, Here { direct: vec![], relays: specs.clone() });
    let (la, _) = (a.next("link", up).await, b.next("link", up).await);
    // If both called, one of the two links goes away again.
    sleep(Duration::from_secs(3)).await;
    let first = a.net.link(&b.peer.device).expect("a link").age();
    for _ in 0..14 {
        a.net.link(&b.peer.device).expect("a link").send(b"all is well".to_vec());
        sleep(Duration::from_millis(500)).await;
    }
    assert!(a.net.link(&b.peer.device).expect("the same link").age() >= first + Duration::from_secs(7));
    while a.inc.events.try_recv().is_ok() {}
    while b.inc.events.try_recv().is_ok() {}
    let la = a.net.link(&b.peer.device).unwrap_or(la);

    dead.send_replace(true);
    sleep(Duration::from_secs(1)).await;
    la.send(b"said in the gap".to_vec());
    sleep(Duration::from_secs(8)).await;
    dead.send_replace(false);
    let over = Instant::now();

    let left = |e: &Event| matches!(e, Event::Down(_, true));
    let new = a.next("new link", |e| {
        assert!(!left(&e));
        up(e)
    });
    let new = new.await;
    b.next("new link", |e| {
        assert!(!left(&e));
        up(e)
    })
    .await;
    new.send(b"after it".to_vec());
    let mut got = vec![];
    while got.last().is_none_or(|m: &Vec<u8>| m != b"after it") {
        got.push(b.next("message", |e| if let Event::Message(_, m) = e { Some(m) } else { None }).await);
    }
    println!("it took {:?}", over.elapsed());
    assert!(over.elapsed() < Duration::from_secs(6), "after {:?}", over.elapsed());
}
