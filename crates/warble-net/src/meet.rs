// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How two devices meet of which neither can be reached from outside, with nothing but the DHT.
//!
//! A router lets in only what answers something that went out. Whoever comes to a door knows where that is, but the door
//! doesn't know who comes. So they leave a note in the DHT that says where they are, and the door looks for notes and
//! calls them. Now something has gone out on both sides, and both routers let the other one in.
//!
//! The name that a note has in the DHT comes from what leads to the door and changes every day. Whoever has the link can
//! work it out, and leave notes, too. But only the door can read them, so people with the same link don't learn each
//! other's IP address, nor under which key someone came, or they could call them, too. A door that shows no address of its
//! own looks for no notes, and nobody leaves any for it. Between people with the same link that rests on the key of the
//! door alone, which is on a curve, because all of them know the word.
//!
//! All notes for a door have the same name, and the DHT keeps only the last one. So they are left again and again until
//! someone is in.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;
use futures_util::StreamExt;
use iroh::endpoint::{Connection, IncomingAddr};
use iroh::{Endpoint, EndpointAddr, PublicKey, TransportAddr};
use n0_mainline::{Dht, MutableItem};
use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::debug;
use warble_crypto::{derive, pack, random, seal, unpack_open};

use crate::names::{Names, Pair, put};
use crate::{DOOR, Lead};

/// How often a door looks for notes while someone may come at any moment, and for how long it goes on like that.
const OFTEN: Duration = Duration::from_secs(4);
const BUSY: Duration = Duration::from_secs(15 * 60);
/// How often it looks at other times. Each look costs about 13 kB, so this is about 19 MB a day.
const SELDOM: Duration = Duration::from_secs(60);
/// How long after a note the next one is left. Someone else may have replaced it in the meantime.
const AGAIN: Duration = Duration::from_secs(3);
/// How long a door calls someone. They leave another note if they are still there after that.
const CALL: Duration = Duration::from_secs(12);
/// How many are called at once.
const AT_ONCE: usize = 8;
/// How many addresses are in a note at most, so that nobody can make a door call half the internet.
const MOST: usize = 4;
/// All notes are this long, whatever is in them.
const LENGTH: usize = 160;
const ABOUT: &[u8] = b"warble note at a door";
/// How long the nodes of the DHT have to say where they see this device.
const ASK: Duration = Duration::from_millis(1000);

/// Whether an address may be in a note. Those on the same network find each other in another way, and nobody listens on
/// the ports of well-known services, which a door must not be made to call.
fn is_good(a: &SocketAddr) -> bool {
    let ip = a.ip().to_canonical();
    a.port() >= 1024 && !ip.is_unspecified() && !ip.is_multicast() && (crate::only_dht() || !crate::is_private(ip))
}

/// Where the notes for a door are on a day.
struct Place {
    word: [u8; 32],
    key: SigningKey,
    /// Hides that a note is for this door. Whoever has the link knows this.
    cover: [u8; 32],
}

impl Place {
    fn new(lead: &Lead, day: u64) -> Self {
        let (all, day) = ([lead.door, lead.word].concat(), day.to_be_bytes());
        let key: [u8; 32] = derive(&all, &day, "warble notes at a door in the dht");
        let cover = derive(&all, &day, "warble cover of a note at a door");
        Self { word: lead.word, key: SigningKey::from_bytes(&key), cover }
    }

    fn name(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }

    /// A note from someone with this secret half of a key, which they use only for this door.
    fn write(&self, visitor: &[u8; 32], door: &[u8; 32], seq: i64, at: &[SocketAddr]) -> Option<MutableItem> {
        let at = pack(&at.iter().take(MOST).collect::<Vec<_>>());
        let mut plain = crate::address_of(visitor).to_vec();
        plain.push(u8::try_from(at.len()).ok()?);
        plain.extend(at);
        plain.resize(LENGTH, 0);
        // Everyone with the link sees this key, so it is good for this note and nothing else.
        let once = random();
        let inner = seal::seal(&Pair::new(&once, door)?.with(&self.word).note(), ABOUT, &plain);
        let whole = [&crate::address_of(&once)[..], &inner].concat();
        Some(MutableItem::new(&self.key, &seal::seal(&self.cover, ABOUT, &whole), seq, None))
    }

    /// Who left a note, and where they are. Only the door's own secret half opens it.
    fn read(&self, door: &[u8; 32], note: &[u8]) -> Option<([u8; 32], Vec<SocketAddr>)> {
        let whole = seal::open(&self.cover, ABOUT, note).ok()?;
        let (once, inner) = whole.split_first_chunk::<32>()?;
        let plain = seal::open(&Pair::new(door, once)?.with(&self.word).note(), ABOUT, inner).ok()?;
        let (visitor, rest) = plain.split_first_chunk::<32>()?;
        let (n, rest) = rest.split_first()?;
        let mut at: Vec<SocketAddr> = unpack_open(rest.get(..usize::from(*n))?).ok()?;
        at.retain(is_good);
        at.truncate(MOST);
        Some((*visitor, at)).filter(|(_, at)| !at.is_empty())
    }
}

// ---- where this device is ----

/// The port that an endpoint has, or 0 if it has none.
pub(crate) fn port(ep: &Endpoint) -> u16 {
    ep.bound_sockets().iter().find(|a| a.is_ipv4()).map_or(0, SocketAddr::port)
}

/// Where others see this device, if the DHT has told it. Most routers keep the port, and whether this one does shows at
/// the port that the DHT itself uses. For the others, `asked` is what came out for this very port.
pub(crate) async fn outer(dht: &Dht, port: u16, asked: Option<SocketAddrV4>) -> Option<SocketAddr> {
    let i = dht.info().await.ok()?;
    let seen = i.public_address()?;
    let at = if seen.port() == i.local_addr().port() {
        SocketAddrV4::new(*seen.ip(), port)
    } else {
        asked.filter(|a| a.ip() == seen.ip())?
    };
    Some(SocketAddr::V4(at)).filter(is_good)
}

/// Finds a free port and asks a few nodes of the DHT where they see it. An endpoint that takes the port right after this
/// is seen there, too, unless the router uses another one for everyone it talks to.
pub(crate) async fn ask(dht: &Dht) -> Option<(u16, SocketAddrV4)> {
    let nodes: Vec<SocketAddr> = dht.to_bootstrap().await.ok()?.iter().filter_map(|a| a.parse().ok()).collect();
    #[cfg(feature = "pretend")]
    let nodes = crate::pretend::only_ours(nodes);
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    let port = s.local_addr().ok()?.port();
    let id: [u8; 20] = random();
    let turn: [u8; 4] = random();
    let ping = [b"d1:ad2:id20:", &id[..], b"e1:q4:ping2:roi1e1:t4:", &turn, b"1:y1:qe"].concat();
    let from = u32::from_be_bytes(random()) as usize;
    let mut asked = HashSet::new();
    for n in nodes.iter().cycle().skip(from % nodes.len().max(1)).take(nodes.len().min(12)) {
        if s.send_to(&ping, n).await.is_ok() {
            asked.insert(*n);
        }
    }
    let mut votes: HashMap<SocketAddrV4, usize> = HashMap::new();
    let hear = async {
        let mut b = [0; 1500];
        while !asked.is_empty() {
            // Windows says here that someone wasn't there.
            let Ok((n, from)) = s.recv_from(&mut b).await else { continue };
            if let Some(a) = seen_at(&b[..n], &turn).filter(|_| asked.remove(&from)) {
                let v = votes.entry(a).or_default();
                *v += 1;
                // One alone may be wrong.
                if *v > 1 {
                    return;
                }
            }
        }
    };
    let _ = timeout(ASK, hear).await;
    let best = votes.into_iter().max_by_key(|(_, v)| *v)?.0;
    Some((port, best))
}

/// The address that a node of the DHT says it got a question from.
fn seen_at(answer: &[u8], turn: &[u8; 4]) -> Option<SocketAddrV4> {
    let after = |what: &[u8]| {
        let i = answer.windows(what.len()).position(|w| w == what)?;
        Some(&answer[i + what.len()..])
    };
    after(&[b"1:t4:", &turn[..]].concat())?;
    let (at, _) = after(b"2:ip6:")?.split_first_chunk::<6>()?;
    Some(SocketAddrV4::new([at[0], at[1], at[2], at[3]].into(), u16::from_be_bytes([at[4], at[5]])))
}

// ---- those who come ----

/// Leaves notes at a door that say where this endpoint is, for as long as this runs.
pub(crate) async fn leave_notes(
    names: &Names,
    visitor: &[u8; 32],
    lead: &Lead,
    ep: &Endpoint,
    asked: Option<SocketAddrV4>,
) {
    let mut seq = 0;
    loop {
        let mut wait = Duration::from_millis(500);
        if let Some(dht) = names.dht()
            && let Some(day) = names.day_at_door()
        {
            let mut at: Vec<SocketAddr> = outer(&dht, port(ep), asked).await.into_iter().collect();
            at.extend(asked.map(SocketAddr::V4));
            at.extend(ep.addr().ip_addrs());
            let mut seen = HashSet::new();
            at.retain(|a| is_good(a) && seen.insert(*a));
            if !at.is_empty() {
                let place = Place::new(lead, day);
                seq = (names.now().as_micros() as i64).max(seq + 1);
                let done = put(&dht, &place.name(), seq, |seq| place.write(visitor, &lead.door, seq, &at)).await;
                debug!("a note at a door: {}", done.is_some());
                // Two who come at once must not go on taking turns at the same pace.
                wait = AGAIN + Duration::from_millis(u64::from(random::<1>()[0]) * 6);
            }
        }
        tokio::time::sleep(wait).await;
    }
}

/// Waits until the door calls. It only ever does so straight. Whoever comes through a relay is someone else, and once a
/// connection stands, iroh would tell them the IP addresses of this device.
pub(crate) async fn called_by(ep: &Endpoint, door: PublicKey) -> Connection {
    let mut calls = JoinSet::new();
    loop {
        tokio::select! {
            i = ep.accept() => match i {
                Some(i) if !matches!(i.remote_addr(), IncomingAddr::Ip(_)) => i.ignore(),
                Some(i) => _ = calls.spawn(async move { i.accept().ok()?.await.ok() }),
                None => std::future::pending().await,
            },
            // One that fails must not end the wait for the others, as the same call can come in twice.
            Some(r) = calls.join_next() => if let Ok(Some(c)) = r
                && c.remote_id() == door
            {
                return c;
            },
        }
    }
}

// ---- the door ----

/// Until when someone may come at any moment.
#[derive(Clone, Default)]
pub(crate) struct Soon(Arc<(Mutex<Option<Instant>>, Notify)>);

impl Soon {
    pub fn expect(&self) {
        self.go_on();
        self.0.1.notify_one();
    }

    fn go_on(&self) {
        *self.0.0.lock().expect("nobody panics here") = Some(Instant::now() + BUSY);
    }

    fn is_now(&self) -> bool {
        self.0.0.lock().expect("nobody panics here").is_some_and(|t| t > Instant::now())
    }
}

/// Looks for notes at a door and calls whoever left them. It also keeps the door's own address right, which others need to
/// come to it.
pub(crate) struct Lookout {
    pub names: Names,
    pub secret: [u8; 32],
    /// That of the [`Lead`] to the door.
    pub word: [u8; 32],
    /// Where the DHT saw the port before the door had it.
    pub asked: Option<SocketAddrV4>,
    /// What the endpoint was told about where others see it.
    pub told: Option<SocketAddr>,
}

impl Lookout {
    pub async fn run(self, ep: Endpoint, soon: Soon, to: mpsc::Sender<crate::Event>) {
        let Self { names, secret, word, asked, mut told } = self;
        let door = crate::address_of(&secret);
        let port = port(&ep);
        // The last note of each, and who is being called.
        let mut seen: HashMap<[u8; 32], i64> = HashMap::new();
        let mut busy: HashSet<[u8; 32]> = HashSet::new();
        let mut calls: JoinSet<[u8; 32]> = JoinSet::new();
        loop {
            let begun = Instant::now();
            if let Some(dht) = names.dht() {
                let at = outer(&dht, port, asked).await;
                if at != told {
                    if let Some(old) = told {
                        ep.remove_external_addr(&old).await;
                    }
                    if let Some(new) = at {
                        ep.add_external_addr(new).await;
                    }
                    told = at;
                }
                for day in names.today() {
                    let place = Place::new(&Lead { door, word }, day);
                    let Ok(mut all) = dht.get_mutable(&place.name(), None, None).await else { continue };
                    while let Some(i) = all.next().await {
                        let Some((who, at)) = place.read(&secret, i.value()) else { continue };
                        let is_new = seen.get(&who).is_none_or(|s| *s < i.seq());
                        if !is_new || busy.contains(&who) || busy.len() >= AT_ONCE {
                            continue;
                        }
                        if seen.len() > 1000 {
                            seen.clear();
                        }
                        seen.insert(who, i.seq());
                        let Ok(id) = PublicKey::from_bytes(&who) else { continue };
                        #[cfg(feature = "pretend")]
                        if crate::pretend::is_apart() {
                            continue;
                        }
                        debug!("someone at a door is called");
                        busy.insert(who);
                        let (ep, to, soon) = (ep.clone(), to.clone(), soon.clone());
                        calls.spawn(async move {
                            let at = EndpointAddr::from_parts(id, at.into_iter().map(TransportAddr::Ip));
                            // Even if nothing comes of this, their router lets them in now.
                            if let Ok(Ok(c)) = timeout(CALL, ep.connect(at, DOOR)).await {
                                // A note alone can come from anyone with the link, and must not keep the door busy.
                                soon.go_on();
                                tokio::spawn(crate::door::greet(async { Ok(c) }, door, to));
                            }
                            who
                        });
                    }
                }
            }
            let wait = if names.dht().is_none() {
                Duration::from_millis(500)
            } else if soon.is_now() {
                OFTEN
            } else {
                SELDOM
            };
            let wait = tokio::time::sleep(wait.saturating_sub(begun.elapsed()));
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    () = &mut wait => break,
                    () = soon.0.1.notified() => break,
                    Some(r) = calls.join_next() => match r {
                        Ok(who) => _ = busy.remove(&who),
                        Err(_) => return,
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_door_reads_a_note() {
        let [door, visitor, other]: [[u8; 32]; 3] = [random(), random(), random()];
        let (key, who) = (crate::address_of(&door), crate::address_of(&visitor));
        let lead = Lead { door: key, word: random() };
        let place = Place::new(&lead, 20_000);
        let at: Vec<SocketAddr> = ["198.51.100.7:4000", "[2001:db8::7]:4001"].map(|a| a.parse().unwrap()).into();
        let note = place.write(&visitor, &key, 5, &at).unwrap();
        assert_eq!(*note.key(), place.name());
        assert_eq!(place.read(&door, note.value()), Some((who, at.clone())));
        // Someone else with the link finds it, and learns nothing but that it is there.
        assert_eq!(place.read(&other, note.value()), None);
        let whole = seal::open(&place.cover, ABOUT, note.value()).unwrap();
        assert!(!whole.windows(32).any(|w| w == who));
        for a in [&[198, 51, 100, 7][..], &[0x20, 0x01, 0x0d, 0xb8]] {
            assert!(!whole.windows(4).any(|w| w == a));
        }
        // Someone without it doesn't even see that two notes are for the same door.
        assert_ne!(Place::new(&lead, 20_001).name(), place.name());
        // Nor does someone who knows only the key of the door, or even its other half.
        let part = Place::new(&Lead { word: random(), ..lead }, 20_000);
        assert_ne!(part.name(), place.name());
        assert_eq!(part.read(&door, note.value()), None);
        assert_eq!(Place { cover: place.cover, ..part }.read(&door, note.value()), None);
        assert!(!note.value().windows(32).any(|w| w == who || w == key));
        // The length says nothing, and more than a few addresses don't get in.
        let much: Vec<SocketAddr> = (0..100).map(|n| ([198, 51, 100, n], 4000).into()).collect();
        let long = place.write(&visitor, &key, 5, &much).unwrap();
        assert_eq!(long.value().len(), note.value().len());
        assert_eq!(place.read(&door, long.value()).unwrap().1, much[..MOST]);
        let six = vec![SocketAddr::from(([0xffff; 8], 65535)); MOST];
        assert_eq!(place.write(&visitor, &key, 5, &six).unwrap().value().len(), note.value().len());
    }

    #[test]
    fn a_door_calls_only_what_can_be_someone() {
        let (door, visitor): ([u8; 32], [u8; 32]) = (random(), random());
        let key = crate::address_of(&door);
        let place = Place::new(&Lead { door: key, word: random() }, 20_000);
        let bad = ["192.168.1.1:4000", "127.0.0.1:4000", "198.51.100.7:53", "224.0.0.1:4000", "[::ffff:10.0.0.1]:4000"];
        for a in bad.map(|a| a.parse::<SocketAddr>().unwrap()) {
            assert!(!is_good(&a), "{a}");
            assert_eq!(place.read(&door, place.write(&visitor, &key, 1, &[a]).unwrap().value()), None);
        }
        for junk in [&[][..], &[0; 12], &[7; 400]] {
            assert_eq!(place.read(&door, junk), None);
        }
    }

    #[test]
    fn what_a_node_of_the_dht_sees() {
        let of = |turn: &[u8]| {
            [b"d2:ip6:\xc6\x33\x64\x07\x0f\xa01:rd2:id20:", &[1; 20][..], b"e1:t4:", turn, b"1:y1:re"].concat()
        };
        assert_eq!(seen_at(&of(b"abcd"), b"abcd"), Some("198.51.100.7:4000".parse().unwrap()));
        assert_eq!(seen_at(&of(b"abcx"), b"abcd"), None);
        assert_eq!(seen_at(b"d2:ip6:\xc6\x33", b"abcd"), None);
        assert_eq!(seen_at(b"1:t4:abcd2:ip6:\xc6\x33", b"abcd"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_dht_says_where_a_port_is() {
        let net = n0_mainline::Testnet::new(10).await.unwrap();
        let dht = Dht::builder().port(0).bootstrap(&net.bootstrap).build().unwrap();
        dht.bootstrapped().await.unwrap();
        let (port, at) = ask(&dht).await.expect("an answer");
        assert_eq!((port, *at.ip()), (at.port(), Ipv4Addr::LOCALHOST));
        // It is free again.
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).await.unwrap();
    }
}
