// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Keeping a link to every device it is told about.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::address_lookup::{AddrFilter, DnsAddressLookup, PkarrPublisher};
use iroh::endpoint::{Connection, QuicTransportConfig, RecvStream, SendStream, presets};
use iroh::{
    Endpoint, EndpointAddr, PublicKey, RelayConfig, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr, Watcher,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tracing::debug;
use warble_crypto::hybrid::{Key, Public, Signature};
use warble_crypto::pair::{self, Side};
use warble_crypto::{Hash, pack, unpack};

use crate::door::{self, Door, Talk, Ways};
use crate::relay::{Pins, RelaySpec};
use crate::{
    DOOR, Error, LINK, MESSAGE, Result, VERSION, exporter, failed, is_quantum_safe, lan, read_frame, write_frame,
};

/// A device to keep a link to.
#[derive(Clone, Debug)]
pub struct Peer {
    pub device: Hash,
    pub key: Public,
    pub address: [u8; 32],
    /// Whether to look for it. Without this it only gets in when it comes by itself.
    pub dial: bool,
}

pub struct Options {
    /// The secret half of this device's address key.
    pub address: [u8; 32],
    pub device: Hash,
    pub key: Key,
    /// The port from last time, so that other people's routers and notes still fit.
    pub port: u16,
    /// Whether to look on the same network, in the DHT and at n0's name server, and to ask the router for a port. What
    /// n0's server holds names a relay and never an IP address. Tests turn all of it off.
    pub outside: bool,
}

/// Where a device can be found.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Here {
    pub direct: Vec<SocketAddr>,
    pub relays: Vec<RelaySpec>,
}

impl Here {
    pub(crate) fn of(a: &EndpointAddr) -> Self {
        let relays = a.relay_urls().map(|u| RelaySpec { url: u.to_string(), cert: None }).collect();
        Self { direct: a.ip_addrs().copied().collect(), relays }
    }

    pub(crate) fn transports(&self, direct: bool) -> Vec<TransportAddr> {
        let ips = self.direct.iter().filter(|_| direct).map(|a| TransportAddr::Ip(*a));
        let relays = self.relays.iter().filter_map(|r| Some(TransportAddr::Relay(r.url.parse().ok()?)));
        ips.chain(relays).collect()
    }

    fn merge(&mut self, other: Self) {
        for a in other.direct {
            self.direct.retain(|x| *x != a);
            self.direct.insert(0, a);
        }
        for r in other.relays {
            self.relays.retain(|x| x.url != r.url);
            self.relays.insert(0, r);
        }
        self.direct.truncate(16);
        self.relays.truncate(4);
    }
}

/// How two devices reach each other.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum Way {
    /// On the same network.
    Lan,
    #[default]
    Direct,
    /// The same, over IPv6.
    DirectV6,
    Relay,
}

pub enum Event {
    /// A device proved who it is, and the link is ready.
    Up(Link),
    Down(Hash),
    Message(Hash, Vec<u8>),
    /// A device asks for something, usually a file.
    Asked(Hash, Vec<u8>, Request),
    /// The way to a device changed.
    Way(Hash, Way),
    /// This device can be found somewhere else now.
    Here(Here),
    /// Someone came to a door.
    Knock(Talk),
}

/// Both halves of a stream that carries one question and its answer.
pub struct Request {
    pub send: SendStream,
    pub recv: RecvStream,
}

struct Inner {
    device: Hash,
    #[cfg(feature = "pretend")]
    own: Hash,
    way: Mutex<Way>,
    conn: Connection,
    dialer: [u8; 32],
    came_in: bool,
    run: u64,
    out: mpsc::UnboundedSender<Vec<u8>>,
    began: Instant,
    best: AtomicU64,
}

/// A link to a device that proved who it is.
#[derive(Clone)]
pub struct Link(Arc<Inner>);

impl Link {
    pub fn device(&self) -> Hash {
        self.0.device
    }

    pub fn way(&self) -> Way {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_far(&self.0.own, &self.0.device) {
            return Way::Relay;
        }
        *self.0.way.lock().expect("nobody panics here")
    }

    pub fn is_relayed(&self) -> bool {
        self.way() == Way::Relay
    }

    /// How many bytes this device has sent over it.
    pub fn sent(&self) -> u64 {
        self.0.conn.stats().udp_tx.bytes
    }

    /// Whether it goes over one of the public relays, and not over one that belongs to a room.
    pub fn is_public(&self) -> bool {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_far(&self.0.own, &self.0.device) {
            return true;
        }
        let paths = self.0.conn.paths();
        let p = paths.iter().find(|p| p.is_selected());
        p.is_some_and(|p| matches!(p.remote_addr(), TransportAddr::Relay(u) if crate::relay::is_public(u)))
    }

    /// Whether the other device started it.
    pub fn came_in(&self) -> bool {
        self.0.came_in
    }

    pub fn age(&self) -> Duration {
        self.0.began.elapsed()
    }

    /// Sends a message. They arrive in order.
    pub fn send(&self, b: Vec<u8>) {
        let _ = self.0.out.send(b);
    }

    /// Sends a packet that may get lost, ahead of everything else.
    pub fn packet(&self, b: Bytes) {
        let _ = self.0.conn.send_datagram(b);
    }

    pub fn packet_size(&self) -> usize {
        self.0.conn.max_datagram_size().unwrap_or(1100)
    }

    /// Opens a stream that starts with a few bytes about what it is. The higher the priority, the sooner it goes.
    pub async fn stream(&self, about: &[u8], priority: i32) -> Result<SendStream> {
        let mut s = self.0.conn.open_uni().await.map_err(failed)?;
        let _ = s.set_priority(priority);
        write_frame(&mut s, about).await?;
        Ok(s)
    }

    /// Asks for something.
    pub async fn ask(&self, what: &[u8], priority: i32) -> Result<Request> {
        let (mut send, recv) = self.0.conn.open_bi().await.map_err(failed)?;
        let _ = send.set_priority(priority);
        write_frame(&mut send, what).await?;
        Ok(Request { send, recv })
    }

    /// The time to the other device and back.
    pub fn rtt(&self) -> Duration {
        let paths = self.0.conn.paths();
        let all = || paths.iter();
        let rtt = all().find(|p| p.is_selected()).or_else(|| all().next()).map_or(Duration::ZERO, |p| p.rtt());
        self.0.best.fetch_min((rtt.as_micros() as u64).max(1), Ordering::Relaxed);
        rtt
    }

    /// How much longer packets take now than at best, because something fills the line.
    pub fn delay(&self) -> Duration {
        let now = self.rtt();
        now.saturating_sub(Duration::from_micros(self.0.best.load(Ordering::Relaxed)))
    }

    /// The address this device sees the other one at, if there is a straight way.
    pub fn seen_at(&self) -> Option<SocketAddr> {
        let paths = self.0.conn.paths();
        paths.iter().find_map(|p| match p.remote_addr() {
            TransportAddr::Ip(a) => Some(*a),
            _ => None,
        })
    }

    pub fn close(&self) {
        self.0.conn.close(0u32.into(), b"bye");
    }

    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The first thing each side says.
#[derive(Serialize, Deserialize)]
struct Hello {
    version: u16,
    device: Hash,
    /// A random number for as long as the app runs, to tell a restarted device from one that has two links.
    run: u64,
    sig: Signature,
}

#[cfg(fuzzing)]
pub(crate) fn junk(b: &[u8]) {
    let _ = unpack::<Hello>(b);
    if let Ok(h) = unpack::<Here>(b) {
        h.transports(true);
    }
}

#[derive(Default)]
struct State {
    peers: HashMap<[u8; 32], Peer>,
    dials: HashMap<[u8; 32], (JoinHandle<()>, Arc<Notify>)>,
    links: HashMap<Hash, Link>,
    hints: HashMap<[u8; 32], Here>,
    relays: BTreeSet<String>,
    here: Here,
}

struct Shared {
    endpoint: Endpoint,
    key: Key,
    device: Hash,
    address: [u8; 32],
    run: u64,
    pins: Pins,
    outside: bool,
    state: Mutex<State>,
    events: mpsc::Sender<Event>,
    packets: mpsc::Sender<(Hash, Bytes)>,
    streams: mpsc::Sender<(Hash, Vec<u8>, RecvStream)>,
    known: watch::Sender<Vec<[u8; 32]>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// Keeps the router's port open.
    router: Mutex<Option<JoinHandle<()>>>,
}

/// What comes in, sorted by how much it hurries.
pub struct Incoming {
    pub events: mpsc::Receiver<Event>,
    pub packets: mpsc::Receiver<(Hash, Bytes)>,
    pub streams: mpsc::Receiver<(Hash, Vec<u8>, RecvStream)>,
}

/// All links of this device.
#[derive(Clone)]
pub struct Net(Arc<Shared>);

fn transport() -> QuicTransportConfig {
    QuicTransportConfig::builder()
        // Someone whose connection dies shows as reconnecting, and drops off after about 10 seconds.
        .max_idle_timeout(Some(Duration::from_secs(12).try_into().expect("this is a valid time")))
        .keep_alive_interval(Duration::from_secs(3))
        .datagram_receive_buffer_size(Some(1 << 20))
        // A few frames of voice, no more. What is late is worth nothing.
        .datagram_send_buffer_size(64 << 10)
        .max_concurrent_uni_streams(1024u32.into())
        .build()
}

/// Whether an address is one that only the same network can use.
pub fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => {
            a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00 || (a.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

impl Net {
    pub async fn start(o: Options) -> Result<(Self, Incoming)> {
        let pins = Pins::default();
        let secret = SecretKey::from_bytes(&o.address);
        let make = |port: u16| -> Result<iroh::endpoint::Builder> {
            let mut b = Endpoint::builder(presets::Empty)
                .crypto_provider(crate::provider())
                .secret_key(secret.clone())
                .alpns(vec![LINK.to_vec(), DOOR.to_vec()])
                .transport_config(transport())
                .ca_tls_config(pins.trust())
                .relay_mode(RelayMode::Custom(RelayMap::empty()));
            if port != 0 {
                b = b.clear_ip_transports();
                b = b.bind_addr(SocketAddr::from(([0, 0, 0, 0], port))).map_err(failed)?;
                let six = SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 0], port));
                b = b
                    .bind_addr_with_opts(six, iroh::endpoint::BindOpts::default().set_is_required(false))
                    .map_err(failed)?;
            }
            if o.outside {
                // n0 never learns an IP address from the record there. It holds only a relay, and only while there is one.
                b = b.address_lookup(PkarrPublisher::n0_dns().addr_filter(AddrFilter::relay_only()));
                b = b.address_lookup(DnsAddressLookup::n0_dns());
            }
            Ok(b)
        };
        let endpoint = match make(o.port)?.bind().await {
            Ok(e) => e,
            Err(e) if o.port != 0 => {
                debug!("the usual port is taken: {e}");
                make(0)?.bind().await.map_err(failed)?
            }
            Err(e) => return Err(failed(e)),
        };
        let (events, r1) = mpsc::channel(1024);
        let (packets, r2) = mpsc::channel(4096);
        let (streams, r3) = mpsc::channel(256);
        let known = watch::Sender::new(vec![]);
        let shared = Shared {
            endpoint,
            router: Mutex::default(),
            address: *secret.public().as_bytes(),
            key: o.key,
            device: o.device,
            run: u64::from_be_bytes(warble_crypto::random()),
            pins,
            outside: o.outside,
            state: Mutex::default(),
            events,
            packets,
            streams,
            known,
            tasks: Mutex::default(),
        };
        let net = Self(Arc::new(shared));
        let mut tasks = vec![tokio::spawn(net.clone().accept()), tokio::spawn(net.clone().watch_here())];
        if o.outside {
            tasks.push(tokio::spawn(net.clone().look_around()));
            // Only those who know the address key can look it up, and only members do.
            tasks.push(crate::join_dht(&net.0.endpoint, AddrFilter::unfiltered()));
        }
        *net.0.tasks.lock().expect("nobody panics here") = tasks;
        Ok((net, Incoming { events: r1, packets: r2, streams: r3 }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().expect("nobody panics here")
    }

    /// The port this device listens on.
    pub fn port(&self) -> u16 {
        let all = self.0.endpoint.bound_sockets();
        all.iter().find(|a| a.is_ipv4()).or(all.first()).map_or(0, SocketAddr::port)
    }

    pub fn here(&self) -> Here {
        self.state().here.clone()
    }

    pub fn link(&self, device: &Hash) -> Option<Link> {
        self.state().links.get(device).cloned()
    }

    pub fn links(&self) -> Vec<Link> {
        self.state().links.values().cloned().collect()
    }

    /// Says which devices to keep links to. Links to any others are closed.
    pub fn set_peers(&self, peers: Vec<Peer>) {
        let mut s = self.state();
        let new: HashMap<_, _> =
            peers.into_iter().filter(|p| p.device != self.0.device).map(|p| (p.address, p)).collect();
        let gone: Vec<_> = s.peers.keys().filter(|a| new.get(*a).is_none_or(|p| !p.dial)).copied().collect();
        for a in gone {
            if let Some((t, _)) = s.dials.remove(&a) {
                t.abort();
            }
            if !new.contains_key(&a)
                && let Some(l) = s.peers.get(&a).and_then(|p| s.links.get(&p.device))
            {
                l.close();
            }
        }
        for (a, p) in &new {
            if p.dial && !s.dials.contains_key(a) {
                let wake = Arc::new(Notify::new());
                let task = tokio::spawn(self.clone().keep_linked(p.clone(), wake.clone()));
                s.dials.insert(*a, (task, wake));
            }
        }
        let known = new.keys().copied().collect();
        s.peers = new;
        drop(s);
        self.0.known.send_replace(known);
    }

    /// Someone says where a device can be found. If there is no link to it, it is tried at once.
    pub fn hint(&self, device: &Hash, at: Here) {
        let mut s = self.state();
        let Some(a) = s.peers.values().find(|p| p.device == *device).map(|p| p.address) else { return };
        self.hint_at(&mut s, a, at);
    }

    fn hint_at(&self, s: &mut State, address: [u8; 32], at: Here) {
        at.relays.iter().for_each(|r| self.0.pins.add(r));
        let old = s.hints.entry(address).or_default();
        let was = old.clone();
        old.merge(at);
        let news =
            old.direct.iter().any(|a| !was.direct.contains(a)) || old.relays.iter().any(|r| !was.relays.contains(r));
        if news && let Some((_, wake)) = s.dials.get(&address) {
            wake.notify_one();
        }
    }

    /// Everyone is tried again at once, as after the PC wakes up or the network changes.
    pub async fn wake(&self) {
        self.0.endpoint.network_change().await;
        for (_, wake) in self.state().dials.values() {
            wake.notify_one();
        }
    }

    /// Which relays to wait at. None of them learns what crosses it, only who waits there.
    pub async fn wait_at(&self, specs: &[RelaySpec], public: bool) {
        let mut want: HashMap<RelayUrl, Arc<RelayConfig>> =
            if public { crate::relay::public() } else { HashMap::new() };
        for s in specs {
            self.0.pins.add(s);
            if let Ok(u) = s.url.parse::<RelayUrl>() {
                want.insert(u.clone(), Arc::new(RelayConfig::new(u, None)));
            }
        }
        let names: BTreeSet<String> = want.keys().map(ToString::to_string).collect();
        let was = std::mem::replace(&mut self.state().relays, names.clone());
        for (u, c) in want {
            if !was.contains(&u.to_string()) {
                self.0.endpoint.insert_relay(u, c).await;
            }
        }
        for u in was.difference(&names).filter_map(|u| u.parse().ok()) {
            self.0.endpoint.remove_relay(&u).await;
        }
    }

    /// Opens a door that strangers can find with its key. It shows no IP address unless `direct`.
    pub async fn open_door(&self, secret: [u8; 32], relays: &[RelaySpec], public: bool, direct: bool) -> Result<Door> {
        Door::open(secret, &self.ways(relays, public), direct, self.0.events.clone()).await
    }

    /// Knocks at a door, without saying who this is.
    pub async fn knock(&self, door: [u8; 32], at: &Here, public: bool, direct: bool, wait: Duration) -> Result<Talk> {
        door::knock(door, at, &self.ways(&at.relays, public), direct, wait).await
    }

    fn ways(&self, specs: &[RelaySpec], public: bool) -> Ways {
        specs.iter().for_each(|s| self.0.pins.add(s));
        let mut relays: Vec<_> = if public { crate::relay::public().into_values().collect() } else { vec![] };
        let own = specs.iter().filter_map(|s| s.url.parse::<RelayUrl>().ok());
        relays.extend(own.map(|u| Arc::new(RelayConfig::new(u, None))));
        Ways { relays, pins: self.0.pins.clone(), dht: self.0.outside, dns: self.0.outside && public }
    }

    pub async fn stop(&self) {
        self.open_port(false);
        for t in self.0.tasks.lock().expect("nobody panics here").drain(..) {
            t.abort();
        }
        self.set_peers(vec![]);
        self.0.endpoint.close().await;
    }

    // ---- what runs by itself ----

    async fn accept(self) {
        while let Some(i) = self.0.endpoint.accept().await {
            let net = self.clone();
            tokio::spawn(async move {
                let r = async {
                    let conn = i.accept().map_err(failed)?.await.map_err(failed)?;
                    if conn.alpn() == DOOR {
                        let talk = Talk::answer(conn, net.0.address).await?;
                        let _ = net.0.events.send(Event::Knock(talk)).await;
                        return Ok(());
                    }
                    net.greet(conn, Side::Answerer).await
                };
                match timeout(Duration::from_secs(20), r).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => debug!("someone didn't get in: {e}"),
                    Err(_) => debug!("someone took too long"),
                }
            });
        }
    }

    async fn keep_linked(self, peer: Peer, wake: Arc<Notify>) {
        let mut wait = 0.0f32;
        let Ok(id) = PublicKey::from_bytes(&peer.address) else { return };
        // The one with the lower address starts, so that two links at once stay rare.
        if self.0.address > peer.address {
            let _ = timeout(Duration::from_millis(1500), wake.notified()).await;
        }
        loop {
            let link = self.link(&peer.device);
            if let Some(l) = link {
                l.0.conn.closed().await;
                wait = 0.0;
                tokio::time::sleep(Duration::from_millis(if self.0.address > peer.address { 1500 } else { 200 })).await;
                continue;
            }
            let at = self.state().hints.get(&peer.address).cloned().unwrap_or_default();
            let addr = EndpointAddr::from_parts(id, at.transports(true));
            let r = timeout(Duration::from_secs(20), async {
                let conn = self.0.endpoint.connect(addr, LINK).await.map_err(failed)?;
                self.greet(conn, Side::Caller).await
            });
            match r.await {
                Ok(Ok(())) => continue,
                Ok(Err(e)) => debug!("no link yet: {e}"),
                Err(_) => debug!("no link yet: it took too long"),
            }
            wait = (wait * 1.7).clamp(1.0, 120.0);
            if timeout(Duration::from_secs_f32(wait), wake.notified()).await.is_ok() {
                wait = 0.0;
            }
        }
    }

    /// Both sides prove who they are.
    async fn greet(&self, conn: Connection, side: Side) -> Result<()> {
        if !is_quantum_safe(&conn) {
            conn.close(1u32.into(), b"key exchange");
            return Err(Error::Stranger);
        }
        let exporter = exporter(&conn)?;
        let (mut send, mut recv) = match side {
            Side::Caller => conn.open_bi().await.map_err(failed)?,
            Side::Answerer => conn.accept_bi().await.map_err(failed)?,
        };
        let _ = send.set_priority(10);
        let sig = pair::prove(&self.0.key, &exporter, side);
        let hello = Hello { version: VERSION, device: self.0.device, run: self.0.run, sig };
        write_frame(&mut send, &pack(&hello)).await?;
        let theirs: Hello = unpack(&read_frame(&mut recv, 64 << 10).await?).map_err(|_| Error::Nonsense)?;
        let peer = self.state().peers.get(conn.remote_id().as_bytes()).cloned();
        let Some(peer) = peer.filter(|p| p.device == theirs.device) else {
            conn.close(2u32.into(), b"unknown");
            return Err(Error::Stranger);
        };
        if theirs.version == 0 || pair::check(&peer.key, &exporter, side.other(), &theirs.sig).is_err() {
            conn.close(2u32.into(), b"unknown");
            return Err(Error::Stranger);
        }
        let (out, queue) = mpsc::unbounded_channel();
        let dialer = if side == Side::Caller { self.0.address } else { peer.address };
        let link = Link(Arc::new(Inner {
            device: peer.device,
            #[cfg(feature = "pretend")]
            own: self.0.device,
            way: Mutex::new(way(&conn).unwrap_or_default()),
            conn,
            dialer,
            came_in: side == Side::Answerer,
            run: theirs.run,
            out,
            began: Instant::now(),
            best: AtomicU64::new(u64::MAX),
        }));
        let old = {
            let mut s = self.state();
            let old = s.links.get(&peer.device).cloned();
            // If both dialed at once, both keep the one from the lower address.
            let keep = old.as_ref().is_some_and(|o| {
                o.0.conn.close_reason().is_none() && o.0.run == theirs.run && o.0.dialer < link.0.dialer
            });
            if keep {
                drop(s);
                link.0.conn.close(3u32.into(), b"double");
                return Ok(());
            }
            s.links.insert(peer.device, link.clone());
            old
        };
        if let Some(o) = old {
            o.0.conn.close(3u32.into(), b"double");
            let _ = self.0.events.send(Event::Down(peer.device)).await;
        }
        let _ = self.0.events.send(Event::Up(link.clone())).await;
        tokio::spawn(write(send, queue));
        tokio::spawn(self.clone().serve(link, recv));
        Ok(())
    }

    /// Takes in what a link brings until it ends.
    async fn serve(self, link: Link, mut recv: RecvStream) {
        let (me, device, conn) = (&self.0, link.device(), link.0.conn.clone());
        let messages = async {
            while let Ok(b) = read_frame(&mut recv, MESSAGE).await {
                if me.events.send(Event::Message(device, b)).await.is_err() {
                    break;
                }
            }
        };
        let packets = async {
            while let Ok(b) = conn.read_datagram().await {
                // Whoever can't keep up loses some, which is better than hearing it late.
                let _ = me.packets.try_send((device, b));
            }
        };
        let streams = async {
            while let Ok(mut r) = conn.accept_uni().await {
                let to = me.streams.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(about)) = timeout(Duration::from_secs(10), read_frame(&mut r, 64 << 10)).await {
                        let _ = to.send((device, about, r)).await;
                    }
                });
            }
        };
        let asked = async {
            while let Ok((send, mut recv)) = conn.accept_bi().await {
                let to = me.events.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(what)) = timeout(Duration::from_secs(10), read_frame(&mut recv, 64 << 10)).await {
                        let _ = to.send(Event::Asked(device, what, Request { send, recv })).await;
                    }
                });
            }
        };
        let ways = async {
            let mut clock = tokio::time::interval(Duration::from_millis(700));
            loop {
                clock.tick().await;
                let _ = link.rtt();
                if let Some(w) = way(&conn)
                    && std::mem::replace(&mut *link.0.way.lock().expect("nobody panics here"), w) != w
                {
                    let _ = me.events.send(Event::Way(device, w)).await;
                }
            }
        };
        tokio::select! {
            _ = conn.closed() => {}
            _ = messages => {}
            _ = packets => {}
            _ = streams => {}
            _ = asked => {}
            () = ways => {}
        }
        conn.close(0u32.into(), b"bye");
        let was = {
            let mut s = self.state();
            let ours = s.links.get(&device).is_some_and(|l| l.is(&link));
            if ours {
                s.links.remove(&device);
            }
            ours
        };
        if was {
            let _ = me.events.send(Event::Down(device)).await;
        }
    }

    async fn watch_here(self) {
        let mut w = self.0.endpoint.watch_addr();
        loop {
            let here = Here::of(&w.get());
            let new = {
                let mut s = self.state();
                let new = s.here != here;
                s.here = here.clone();
                new
            };
            if new {
                let _ = self.0.events.send(Event::Here(here)).await;
            }
            if w.updated().await.is_err() {
                return;
            }
        }
    }

    /// Whether the router is asked to let others in. The port closes by itself some time after nobody asks any more.
    pub fn open_port(&self, yes: bool) {
        let mut r = self.0.router.lock().expect("nobody panics here");
        if yes && r.is_none() && self.0.outside {
            *r = Some(tokio::spawn(self.clone().ask_router()));
        } else if !yes && let Some(t) = r.take() {
            t.abort();
        }
    }

    /// Without a relay, iroh doesn't do this.
    async fn ask_router(self) {
        let client = portmapper::Client::default();
        let Some(port) = NonZeroU16::new(self.port()) else { return };
        client.update_local_port(port);
        client.procure_mapping();
        let mut at = client.watch_external_address();
        let mut old: Option<SocketAddr> = None;
        loop {
            let new = at.borrow_and_update().map(SocketAddr::V4);
            if new != old {
                if let Some(o) = old {
                    self.0.endpoint.remove_external_addr(&o).await;
                }
                if let Some(n) = new {
                    self.0.endpoint.add_external_addr(n).await;
                }
                old = new;
            }
            if at.changed().await.is_err() {
                return;
            }
        }
    }

    async fn look_around(self) {
        let (to, mut found) = mpsc::channel(64);
        let task = tokio::spawn(lan::run(self.0.address, self.port(), self.0.known.subscribe(), to));
        while let Some((address, direct)) = found.recv().await {
            let mut s = self.state();
            self.hint_at(&mut s, address, Here { direct, relays: vec![] });
        }
        task.abort();
    }
}

fn way(c: &Connection) -> Option<Way> {
    let paths = c.paths();
    let p = paths.iter().find(|p| p.is_selected())?;
    Some(match p.remote_addr() {
        TransportAddr::Ip(a) if is_private(a.ip()) => Way::Lan,
        TransportAddr::Relay(_) => Way::Relay,
        TransportAddr::Ip(a) if a.is_ipv6() => Way::DirectV6,
        _ => Way::Direct,
    })
}

async fn write(mut s: SendStream, mut queue: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(b) = queue.recv().await {
        if write_frame(&mut s, &b).await.is_err() {
            return;
        }
    }
}
