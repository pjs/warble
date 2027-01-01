// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How much a device sends into the internet while it looks for many others who are away.
//!
//! The DHT here is one socket that plays twenty thousand nodes, each with an address of its own. Only Linux takes what is
//! sent to any address that begins with 127.
#![cfg(target_os = "linux")]

use std::collections::{HashMap, HashSet};
use std::io::IoSliceMut;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noq_udp::{RecvMeta, Transmit, UdpSocketState};
use tokio::io::Interest;
use tokio::sync::mpsc;
use tokio::time::timeout;
use warble_crypto::hybrid::{Key, Seed};
use warble_crypto::{Hash, random};
use warble_net::{Event, Net, Options, Peer};

const NODES: u32 = 20_000;

/// One after the other, because which nodes there are is said for all.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

type Id = [u8; 20];

/// What the nodes were sent: when, and which one.
type Sent = Arc<Mutex<Vec<(Instant, Ipv4Addr)>>>;

struct Nodes {
    /// In the order of their ids.
    all: Vec<(Id, Ipv4Addr)>,
    port: u16,
    /// What each of them keeps, by name.
    kept: Mutex<HashMap<(Ipv4Addr, Id), [Vec<u8>; 3]>>,
}

fn id_of(ip: Ipv4Addr) -> Id {
    Hash::of("a node", &[&ip.octets()]).0[..20].try_into().unwrap()
}

fn same_bits(a: &Id, b: &Id) -> u32 {
    let i = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    i as u32 * 8 + a.get(i).map_or(0, |x| (x ^ b[i]).leading_zeros())
}

/// What comes right after `key` in a message.
fn after<'a>(m: &'a [u8], key: &[u8], n: usize) -> Option<&'a [u8]> {
    let i = m.windows(key.len()).position(|w| w == key)? + key.len();
    m.get(i..i + n)
}

impl Nodes {
    fn new(port: u16) -> Self {
        let mut all: Vec<_> = (1..=NODES).map(|i| Ipv4Addr::from(0x7f01_0000 + i)).map(|ip| (id_of(ip), ip)).collect();
        all.sort_unstable();
        Self { all, port, kept: Mutex::default() }
    }

    /// Eight that are a good deal closer to the target than the one who answers, as real nodes know them.
    fn closer(&self, me: &Id, target: &Id) -> Vec<u8> {
        let mut bits = same_bits(me, target) + 3;
        let near = loop {
            let from = self.all.partition_point(|(i, _)| i < target && same_bits(i, target) < bits);
            let near = self.all[from..].iter().take_while(|(i, _)| same_bits(i, target) >= bits).count();
            if near >= 8 || bits == 0 {
                break &self.all[from..from + near];
            }
            bits -= 1;
        };
        let skip = usize::from(me[19]) * 31;
        let some = near.iter().cycle().skip(skip % near.len()).step_by((near.len() / 8).max(1)).take(8);
        some.flat_map(|(i, ip)| [&i[..], &ip.octets(), &self.port.to_be_bytes()].concat()).collect()
    }

    fn answer(&self, m: &[u8], from: SocketAddr, ip: Ipv4Addr) -> Option<Vec<u8>> {
        // Some are always gone.
        if ip.octets()[3].is_multiple_of(4) {
            return None;
        }
        let me = id_of(ip);
        // Those of Warble are longer than those of the library.
        let turn = after(m, b"1:t4:", 4).map(|t| [b"4:", t].concat());
        let turn = turn.or_else(|| after(m, b"1:t6:", 6).map(|t| [b"6:", t].concat()))?;
        if let Some(k) = after(m, b"1:k32:", 32) {
            let name = n0_mainline::MutableItem::target_from_key(k.try_into().unwrap(), None);
            let from = |key: &[u8]| m.windows(key.len()).position(|w| w == key);
            // An answer has the same parts, with the nodes and the token between them.
            let (k, seq, token, v) = (from(b"1:k32:")?, from(b"3:seqi")?, from(b"5:token")?, from(b"1:v5")?);
            let parts = [&m[k..seq], &m[seq..token], &m[v..from(b"e1:q3:put")?]].map(<[u8]>::to_vec);
            self.kept.lock().unwrap().insert((ip, *name.as_bytes()), parts);
        }
        let to = after(m, b"6:target20:", 20).or_else(|| after(m, b"2:id20:", 20))?;
        let nodes = self.closer(&me, to.try_into().unwrap());
        let [k, seq, v] = self.kept.lock().unwrap().get(&(ip, to.try_into().unwrap())).cloned().unwrap_or_default();
        let nodes = [format!("5:nodes{}:", nodes.len()).as_bytes(), &nodes].concat();
        let IpAddr::V4(at) = from.ip() else { return None };
        let seen = [b"d2:ip6:", &at.octets()[..], &from.port().to_be_bytes()].concat();
        let all =
            [&seen[..], b"1:rd2:id20:", &me[..], &k, &nodes, &seq, b"5:token4:abcd", &v, b"e1:t", &turn, b"1:y1:re"];
        Some(all.concat())
    }
}

/// Runs them, and gives the names of some and what they get.
async fn nodes() -> (Vec<String>, Sent) {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    let (port, state) = (s.local_addr().unwrap().port(), UdpSocketState::new((&s).into()).unwrap());
    let (s, all, sent) =
        (Arc::new((tokio::net::UdpSocket::from_std(s).unwrap(), state)), Nodes::new(port), Sent::default());
    let first = all.all.iter().filter(|(_, ip)| !ip.octets()[3].is_multiple_of(4)).take(4);
    let first = first.map(|(_, ip)| format!("{ip}:{port}")).collect();
    let got = sent.clone();
    tokio::spawn(async move {
        let mut b = vec![0; 65_536];
        loop {
            let (sock, state) = &*s;
            sock.readable().await.unwrap();
            let mut meta = [RecvMeta::default()];
            let r =
                sock.try_io(Interest::READABLE, || state.recv(sock.into(), &mut [IoSliceMut::new(&mut b)], &mut meta));
            let (Ok(1), Some(IpAddr::V4(to))) = (r, meta[0].dst_ip) else { continue };
            for m in b[..meta[0].len].chunks(meta[0].stride.max(1)) {
                got.lock().unwrap().push((Instant::now(), to));
                let Some(a) = all.answer(m, meta[0].addr, to) else { continue };
                let (s, from) = (s.clone(), meta[0].addr);
                tokio::spawn(async move {
                    // As if it came from far away.
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    let t = Transmit {
                        destination: from,
                        ecn: None,
                        contents: &a,
                        segment_size: None,
                        src_ip: Some(to.into()),
                    };
                    let _ = s.0.writable().await;
                    let _ = s.0.try_io(Interest::WRITABLE, || s.1.try_send((&s.0).into(), &t));
                });
            }
        }
    });
    (first, sent)
}

/// So many others who are all away, and the first of them are friends.
fn away(secret: &[u8; 32], n: usize, friends: usize) -> Vec<Peer> {
    let one = |i| {
        let device = Hash(random());
        let address = *iroh::SecretKey::from_bytes(&random()).public().as_bytes();
        let ties = warble_net::Finder::new(secret, b"").ties(&device, &address, None, true);
        let key = Key::from_seed(&Seed::new()).public().clone();
        Peer { device, key, address, dial: true, close: i < friends, public: true, seen: 0, ties }
    };
    (0..n).map(one).collect()
}

/// Starts someone who has nodes of their own, or those of someone else.
async fn start(secret: [u8; 32], first: &[String]) -> (Net, Peer, mpsc::UnboundedReceiver<()>) {
    let (device, key) = (Hash(random()), Key::from_seed(&Seed::new()));
    let address = *iroh::SecretKey::from_bytes(&secret).public().as_bytes();
    let ties = warble_net::Finder::new(&secret, b"").ties(&device, b"", None, false);
    let peer =
        Peer { device, key: key.public().clone(), address, dial: true, close: true, public: true, seen: 0, ties };
    let one = ONE.lock().await;
    warble_net::pretend::only_dht_at(first.to_vec());
    let (net, mut inc) = Net::start(Options { address: secret, device, key, port: 0, outside: true }).await.unwrap();
    // It has read them by then.
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(one);
    let (to, up) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(e) = inc.events.recv().await {
            if let Event::Up(_) = e {
                let _ = to.send(());
            }
        }
    });
    (net, peer, up)
}

/// Two friends find each other, in less than `most` seconds. One is there `ahead` of the other one, and the other one has had
/// this many old invites open for a while by then.
async fn meet(ahead: u64, doors: usize, open_for: u64, most: u64) {
    let [one, two]: [[u8; 32]; 2] = [random(), random()];
    let (first, _) = nodes().await;
    let ((a, pa, _up), (b, pb, mut up)) = (start(one, &first).await, start(two, &first).await);
    a.set_peers([vec![pb], away(&one, 100, 5)].concat());
    tokio::time::sleep(Duration::from_secs(ahead)).await;
    let mut open = vec![];
    for _ in 0..doors {
        let d = b.open_door(random(), random(), &[], false, true).await.unwrap();
        d.expect_since(Duration::from_secs(24 * 60 * 60));
        open.push(d);
    }
    tokio::time::sleep(Duration::from_secs(open_for)).await;
    let begun = Instant::now();
    b.set_peers([vec![pa], away(&two, 100, 5)].concat());
    timeout(Duration::from_secs(60), up.recv()).await.expect("they find each other");
    let took = begun.elapsed().as_secs_f32();
    println!("{ahead} s apart, {doors} invites for {open_for} s: they found each other after {took:.1} s");
    assert!(took < most as f32, "that is too long");
    drop(open);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn many_who_are_away_cost_little() {
    // Two friends find each other although each of them also looks for many others: one who comes when the other one has
    // been there for a while, and two who start at the same moment. Many open invites aren't in the way of that either,
    // neither right after a start nor later on.
    tokio::join!(
        meet(15, 0, 0, 10),
        meet(0, 0, 0, 30),
        meet(8, 40, 0, 10),
        meet(8, 40, 20, 10),
        // A few friends, a room of 300, and a hundred small rooms.
        alone(3, 3, 1),
        alone(300, 20, 20),
        alone(100, 100, 60),
    );
}

/// Someone starts with so many others who are all away, and so many open invites. Everything this PC sends counts.
async fn alone(others: usize, friends: usize, doors: usize) {
    let secret: [u8; 32] = random();
    let (first, sent) = nodes().await;
    let (net, _, _up) = start(secret, &first).await;
    net.set_peers(away(&secret, others, friends));
    let mut open = vec![];
    for _ in 0..doors {
        open.push(net.open_door(random(), random(), &[], false, true).await.unwrap());
    }
    tokio::time::sleep(Duration::from_secs(26)).await;
    let all = std::mem::take(&mut *sent.lock().unwrap());
    drop(open);
    net.stop().await;
    // The most in any second.
    let most = (0..all.len()).map(|i| all[i..].partition_point(|a| a.0 < all[i].0 + Duration::from_secs(1))).max();
    let (n, most) = (all.len(), most.unwrap_or_default());
    let places: HashSet<_> = all.iter().map(|(_, ip)| *ip).collect();
    println!(
        "{others} away, {doors} invites: {n} packets in all, at most {most} in a second, to {} nodes",
        places.len()
    );
    // Without a limit it was 3,300 and 31,000 in a room of 300.
    assert!(most <= 160 && n < 2_000, "that is too much for a router at home");
}
