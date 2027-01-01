// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Links between PCs.
//!
//! [`Net`] keeps a link to every device it is told about, by whatever way works: on the same network, straight over the
//! internet, or through a relay. Before anything else crosses a link, both sides prove with their device keys who they
//! are, over a value that only this connection has. A device that isn't expected gets no further than that.

mod bencode;
mod dht;
mod door;
mod gap;
mod gate;
mod gather;
mod lan;
mod line;
mod meet;
mod names;
mod net;
mod place;
mod quiet;
mod relay;
mod ties;

pub use door::{Door, Lead, Talk, knock_early};
pub use gather::Visit;
pub use net::{Event, Former, Here, Incoming, Link, Net, Options, Peer, Request, Way, is_private};
pub use place::Place;
pub use relay::{MemberRelay, RelaySpec, is_address};
pub use ties::{Finder, Ties};

use std::sync::Arc;

use iroh::endpoint::{Connection, RecvStream, SendStream};
use rustls::NamedGroup;
use rustls::crypto::CryptoProvider;

/// The version of what devices say to each other. This build also speaks the one before, once there is one.
pub const VERSION: u16 = 2;

const LINK: &[u8] = b"warble/2";
const DOOR: &[u8] = b"warble/door/2";

/// The most one message may take. The longest one is a whole list of members with all its changes, for a new device.
pub const MESSAGE: usize = 32 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the connection failed: {0}")]
    Connection(String),
    #[error("the connection closed")]
    Closed,
    #[error("the other side sent something that makes no sense")]
    Nonsense,
    #[error("the other side couldn't prove who it is")]
    Stranger,
    #[error("the other side uses a version of Warble that doesn't fit this one")]
    Version,
    #[error("it took too long")]
    TooSlow,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn failed(e: impl std::fmt::Display) -> Error {
    Error::Connection(e.to_string())
}

/// The key exchanges this build offers. Links between devices use nothing but the first, and [`is_quantum_safe`] makes
/// sure of it. The second is there only for relays, which see nothing but encrypted links and may not know the first.
fn provider() -> Arc<CryptoProvider> {
    let mut p = (*iroh_relay::tls::default_provider()).clone();
    p.kx_groups.retain(|g| [NamedGroup::X25519MLKEM768, NamedGroup::X25519].contains(&g.name()));
    p.kx_groups.sort_by_key(|g| g.name() != NamedGroup::X25519MLKEM768);
    Arc::new(p)
}

/// Whether a connection was set up with X25519MLKEM768. An attacker who records it today can't open it with a quantum
/// computer later.
fn is_quantum_safe(c: &Connection) -> bool {
    let data = c.handshake_data().and_then(|d| d.downcast::<noq::crypto::rustls::HandshakeData>().ok());
    data.and_then(|d| d.negotiated_key_exchange_group) == Some(NamedGroup::X25519MLKEM768)
}

/// Closes an endpoint. It waits until the others have heard of it, which takes minutes where a line is jammed, so it gives
/// up after a moment. Whoever hasn't heard it by then notices that nothing comes any more.
async fn close(ep: &iroh::Endpoint) {
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), ep.close()).await;
}

/// Whether a test left nothing but the DHT.
fn only_dht() -> bool {
    #[cfg(feature = "pretend")]
    return pretend::dht().is_some();
    #[cfg(not(feature = "pretend"))]
    false
}

/// A port that nobody uses right now, or 0 if there is none.
fn free_port() -> u16 {
    let s = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0));
    s.and_then(|s| s.local_addr()).map_or(0, |a| a.port())
}

/// A value that only the two ends of this connection know, for proving who they are.
fn exporter(c: &Connection) -> Result<[u8; 32]> {
    let mut out = [0; 32];
    c.export_keying_material(&mut out, b"EXPORTER-warble", b"").map_err(|_| Error::Closed)?;
    Ok(out)
}

/// Another one, which voices between the two are sealed with.
fn voices(c: &Connection) -> Result<[u8; 32]> {
    let mut out = [0; 32];
    c.export_keying_material(&mut out, b"EXPORTER-warble-voices", b"").map_err(|_| Error::Closed)?;
    Ok(out)
}

async fn write_frame(s: &mut SendStream, b: &[u8]) -> Result<()> {
    s.write_all(&(b.len() as u32).to_be_bytes()).await.map_err(failed)?;
    s.write_all(b).await.map_err(failed)
}

async fn read_frame(r: &mut RecvStream, most: usize) -> Result<Vec<u8>> {
    let n = read_size(r, most).await?;
    read_rest(r, n).await
}

async fn read_size(r: &mut RecvStream, most: usize) -> Result<usize> {
    let mut n = [0; 4];
    r.read_exact(&mut n).await.map_err(|_| Error::Closed)?;
    let n = u32::from_be_bytes(n) as usize;
    if n > most { Err(Error::Nonsense) } else { Ok(n) }
}

async fn read_rest(r: &mut RecvStream, n: usize) -> Result<Vec<u8>> {
    let mut b = vec![0; n];
    r.read_exact(&mut b).await.map_err(|_| Error::Closed)?;
    Ok(b)
}

/// The public half of an address key, which is what others find a device by.
pub fn address_of(secret: &[u8; 32]) -> [u8; 32] {
    *iroh::SecretKey::from_bytes(secret).public().as_bytes()
}

/// How long something takes, and how long in tests that don't want to wait for it.
#[cfg_attr(not(feature = "pretend"), allow(unused_variables))]
fn sooner(usual: std::time::Duration, in_tests: std::time::Duration) -> std::time::Duration {
    #[cfg(feature = "pretend")]
    if pretend::is_soon() {
        return in_tests;
    }
    usual
}

/// For tests, where all devices are on one computer: links that look as if they went over a public relay, that take
/// longer, or that are cut.
#[cfg(feature = "pretend")]
pub mod pretend {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;

    use warble_crypto::Hash;

    use crate::RelaySpec;

    static FAR: Mutex<BTreeSet<[Hash; 2]>> = Mutex::new(BTreeSet::new());
    static CUT: Mutex<BTreeSet<[Hash; 2]>> = Mutex::new(BTreeSet::new());
    static SMALL: Mutex<BTreeSet<[Hash; 2]>> = Mutex::new(BTreeSet::new());
    static DELAY: Mutex<BTreeMap<[Hash; 2], Duration>> = Mutex::new(BTreeMap::new());

    fn both(a: Hash, b: Hash) -> [[Hash; 2]; 2] {
        [[a, b], [b, a]]
    }

    fn set(all: &Mutex<BTreeSet<[Hash; 2]>>, a: Hash, b: Hash, yes: bool) {
        let mut all = all.lock().expect("nobody panics here");
        for pair in both(a, b) {
            if yes {
                all.insert(pair)
            } else {
                all.remove(&pair)
            };
        }
    }

    pub fn set_far(a: Hash, b: Hash, yes: bool) {
        set(&FAR, a, b, yes);
    }

    /// The link between them ends, and no new one comes about.
    pub fn set_cut(a: Hash, b: Hash, yes: bool) {
        set(&CUT, a, b, yes);
    }

    static SILENT: Mutex<BTreeSet<[Hash; 2]>> = Mutex::new(BTreeSet::new());

    /// The link between them stays, but messages get lost, and both find that nothing comes back over it.
    pub fn set_silent(a: Hash, b: Hash, yes: bool) {
        set(&SILENT, a, b, yes);
    }

    pub(crate) fn is_silent(a: &Hash, b: &Hash) -> bool {
        SILENT.lock().expect("nobody panics here").contains(&[*a, *b])
    }

    /// Big messages between them get lost.
    pub fn set_small(a: Hash, b: Hash, yes: bool) {
        set(&SMALL, a, b, yes);
    }

    pub(crate) fn is_small(a: &Hash, b: &Hash) -> bool {
        SMALL.lock().expect("nobody panics here").contains(&[*a, *b])
    }

    static HELD: Mutex<BTreeSet<Hash>> = Mutex::new(BTreeSet::new());

    /// Big messages from a device don't get on their way until this is over, and what is behind them waits as well.
    pub fn set_held(a: Hash, yes: bool) {
        let mut all = HELD.lock().expect("nobody panics here");
        if yes {
            all.insert(a)
        } else {
            all.remove(&a)
        };
    }

    pub(crate) async fn hold(a: Option<&Hash>, bytes: usize) {
        while bytes > 10_000 && a.is_some_and(|a| HELD.lock().expect("nobody panics here").contains(a)) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    static OLD: Mutex<BTreeSet<Hash>> = Mutex::new(BTreeSet::new());

    /// From its next link on, a device is one with version 1 of what devices say to each other.
    pub fn set_old(a: Hash) {
        OLD.lock().expect("nobody panics here").insert(a);
    }

    pub(crate) fn is_old(a: &Hash) -> bool {
        OLD.lock().expect("nobody panics here").contains(a)
    }

    static DHT: Mutex<Option<Vec<String>>> = Mutex::new(None);

    /// A DHT on this computer, for as long as this exists.
    pub struct Dht(n0_mainline::Testnet);

    impl Dht {
        /// From now on nobody answers there, for as long as what this gives back exists. Otherwise another program could
        /// get one of the ports, and one of its own DHTs would answer in place of this one.
        pub async fn hush(self) -> Vec<std::net::UdpSocket> {
            let all = self.0.bootstrap.clone();
            drop(self);
            let mut held = vec![];
            for a in all {
                let port = a.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()).expect("a port");
                // They end a moment later.
                for _ in 0..200 {
                    if let Ok(s) = std::net::UdpSocket::bind(("0.0.0.0", port)) {
                        held.push(s);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            held
        }
    }

    /// From now on, everyone in this program who looks outside has nothing but a DHT of their own: no relays, no name
    /// server and nobody in the same network.
    pub async fn only_dht() -> Dht {
        let net = n0_mainline::Testnet::new(10).await.expect("a DHT");
        *DHT.lock().expect("nobody panics here") = Some(net.bootstrap.clone());
        Dht(net)
    }

    /// The same with a DHT that runs somewhere else. These are some of its nodes.
    pub fn only_dht_at(nodes: Vec<String>) {
        *DHT.lock().expect("nobody panics here") = Some(nodes);
    }

    pub fn dht() -> Option<Vec<String>> {
        DHT.lock().expect("nobody panics here").clone()
    }

    /// Leaves out the nodes of other programs, which may have come in under a port that was one of ours before.
    pub(crate) fn only_ours(nodes: Vec<std::net::SocketAddr>) -> Vec<std::net::SocketAddr> {
        let Some(ours) = dht() else { return nodes };
        nodes.into_iter().filter(|n| ours.contains(&n.to_string())).collect()
    }

    static NAME_SERVER: Mutex<Option<std::net::SocketAddr>> = Mutex::new(None);

    /// Whatever is looked up by name is asked here.
    pub fn set_name_server(at: std::net::SocketAddr) {
        *NAME_SERVER.lock().expect("nobody panics here") = Some(at);
    }

    pub(crate) fn name_server() -> Option<std::net::SocketAddr> {
        *NAME_SERVER.lock().expect("nobody panics here")
    }

    static SOON: AtomicBool = AtomicBool::new(false);

    /// Two who may have lost each other meet every few seconds and not every few minutes.
    pub fn meet_soon() {
        SOON.store(true, Ordering::Relaxed);
    }

    pub(crate) fn is_soon() -> bool {
        SOON.load(Ordering::Relaxed)
    }

    static SHUT: AtomicBool = AtomicBool::new(false);

    /// Nobody gets in at a door by coming straight to it, as behind a router. The doors can still call others.
    pub fn set_shut(yes: bool) {
        SHUT.store(yes, Ordering::Relaxed);
    }

    pub(crate) fn is_shut() -> bool {
        SHUT.load(Ordering::Relaxed)
    }

    static APART: AtomicBool = AtomicBool::new(false);

    /// The doors don't call anyone, and whoever knocks from now on has only a relay.
    pub fn set_apart(yes: bool) {
        APART.store(yes, Ordering::Relaxed);
    }

    pub(crate) fn is_apart() -> bool {
        APART.load(Ordering::Relaxed)
    }

    static STRANGE: AtomicBool = AtomicBool::new(false);

    /// Whoever comes to a door and has knocked says things that this version doesn't understand.
    pub fn set_strange(yes: bool) {
        STRANGE.store(yes, Ordering::Relaxed);
    }

    pub(crate) fn is_strange() -> bool {
        STRANGE.load(Ordering::Relaxed)
    }

    static SLOW: AtomicU32 = AtomicU32::new(0);

    static PUBLIC: Mutex<Option<RelaySpec>> = Mutex::new(None);

    /// The only public relay that there is.
    pub fn set_public(r: RelaySpec) {
        *PUBLIC.lock().expect("nobody panics here") = Some(r);
    }

    pub(crate) fn public() -> Option<RelaySpec> {
        PUBLIC.lock().expect("nobody panics here").clone()
    }

    /// Relays that start from now on are open to everyone, but take only this many bytes each second from a device.
    /// Whoever starts from now on has no way around them.
    pub fn set_slow(bytes: u32) {
        SLOW.store(bytes, Ordering::Relaxed);
    }

    pub(crate) fn slow() -> Option<std::num::NonZeroU32> {
        std::num::NonZeroU32::new(SLOW.load(Ordering::Relaxed))
    }

    /// How much longer it seems to take between them.
    pub fn set_delay(a: Hash, b: Hash, much: Duration) {
        DELAY.lock().expect("nobody panics here").extend(both(a, b).map(|p| (p, much)));
    }

    pub(crate) fn is_far(a: &Hash, b: &Hash) -> bool {
        FAR.lock().expect("nobody panics here").contains(&[*a, *b])
    }

    pub(crate) fn is_cut(a: &Hash, b: &Hash) -> bool {
        CUT.lock().expect("nobody panics here").contains(&[*a, *b])
    }

    pub(crate) fn delay(a: &Hash, b: &Hash) -> Duration {
        DELAY.lock().expect("nobody panics here").get(&[*a, *b]).copied().unwrap_or_default()
    }
}

/// Where `fuzz/` puts its junk in.
#[cfg(fuzzing)]
pub mod junk {
    pub fn hello(b: &[u8]) {
        crate::net::junk(b);
    }
}
