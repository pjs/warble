// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Links between PCs.
//!
//! [`Net`] keeps a link to every device it is told about, by whatever way works: on the same network, straight over the
//! internet, or through a relay. Before anything else crosses a link, both sides prove with their device keys who they
//! are, over a value that only this connection has. A device that isn't expected gets no further than that.

mod door;
mod lan;
mod names;
mod net;
mod place;
mod relay;

pub use door::{Door, Talk, knock_early};
pub use net::{Event, Here, Incoming, Link, Net, Options, Peer, Request, Way, is_private};
pub use place::Place;
pub use relay::{MemberRelay, RelaySpec, is_address};

use std::sync::Arc;

use iroh::Endpoint;
use iroh::address_lookup::AddrFilter;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh_mainline_address_lookup::DhtAddressLookup;
use rustls::NamedGroup;
use rustls::crypto::CryptoProvider;

/// The version of what devices say to each other. This build also speaks the one before, once there is one.
pub const VERSION: u16 = 1;

const LINK: &[u8] = b"warble/1";
const DOOR: &[u8] = b"warble/door/1";

/// The most one message may take.
pub const MESSAGE: usize = 8 << 20;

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

/// Whether a test left nothing but the DHT.
fn only_dht() -> bool {
    #[cfg(feature = "pretend")]
    return pretend::dht().is_some();
    #[cfg(not(feature = "pretend"))]
    false
}

/// How to get into the DHT.
fn dht() -> n0_mainline::DhtBuilder {
    #[allow(unused_mut)]
    let mut b = n0_mainline::Dht::builder();
    #[cfg(feature = "pretend")]
    if let Some(nodes) = pretend::dht() {
        b.bootstrap(&nodes);
    }
    b
}

/// Lets a door be found in the DHT under its own key, and find others that way. This looks up a few names first, which takes half a minute
/// when no name server answers, and nothing at home may wait for that.
fn join_dht(ep: &Endpoint, filter: AddrFilter) -> tokio::task::JoinHandle<()> {
    let ep = ep.clone();
    tokio::spawn(async move {
        let b = DhtAddressLookup::builder().secret_key(ep.secret_key().clone()).dht_builder(dht()).addr_filter(filter);
        match tokio::task::spawn_blocking(move || b.build()).await {
            Ok(Ok(dht)) => {
                if let Ok(l) = ep.address_lookup() {
                    l.add(dht);
                }
            }
            e => tracing::warn!("the DHT can't be used: {:?}", e.map(|r| r.err())),
        }
    })
}

/// A value that only the two ends of this connection know.
fn exporter(c: &Connection) -> Result<[u8; 32]> {
    let mut out = [0; 32];
    c.export_keying_material(&mut out, b"EXPORTER-warble", b"").map_err(|_| Error::Closed)?;
    Ok(out)
}

async fn write_frame(s: &mut SendStream, b: &[u8]) -> Result<()> {
    s.write_all(&(b.len() as u32).to_be_bytes()).await.map_err(failed)?;
    s.write_all(b).await.map_err(failed)
}

async fn read_frame(r: &mut RecvStream, most: usize) -> Result<Vec<u8>> {
    let mut n = [0; 4];
    r.read_exact(&mut n).await.map_err(|_| Error::Closed)?;
    let n = u32::from_be_bytes(n) as usize;
    if n > most {
        return Err(Error::Nonsense);
    }
    let mut b = vec![0; n];
    r.read_exact(&mut b).await.map_err(|_| Error::Closed)?;
    Ok(b)
}

/// The public half of an address key, which is what others find a device by.
pub fn address_of(secret: &[u8; 32]) -> [u8; 32] {
    *iroh::SecretKey::from_bytes(secret).public().as_bytes()
}

/// For tests, where all devices are on one computer: links that look as if they went over a public relay, that take
/// longer, or that are cut.
#[cfg(feature = "pretend")]
pub mod pretend {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use warble_crypto::Hash;

    static FAR: Mutex<BTreeSet<[Hash; 2]>> = Mutex::new(BTreeSet::new());
    static CUT: Mutex<BTreeSet<[Hash; 2]>> = Mutex::new(BTreeSet::new());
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

    static DHT: Mutex<Option<Vec<String>>> = Mutex::new(None);

    /// A DHT on this computer, for as long as this exists.
    pub struct Dht(#[allow(dead_code)] n0_mainline::Testnet);

    /// From now on, everyone in this program who looks outside has nothing but a DHT of their own: no relays, no name
    /// server and nobody in the same network.
    pub async fn only_dht() -> Dht {
        let net = n0_mainline::Testnet::new(10).await.expect("a DHT");
        *DHT.lock().expect("nobody panics here") = Some(net.bootstrap.clone());
        Dht(net)
    }

    pub(crate) fn dht() -> Option<Vec<String>> {
        DHT.lock().expect("nobody panics here").clone()
    }

    static STRANGE: AtomicBool = AtomicBool::new(false);

    /// Whoever comes to a door says things that this version doesn't understand.
    pub fn set_strange(yes: bool) {
        STRANGE.store(yes, Ordering::Relaxed);
    }

    pub(crate) fn is_strange() -> bool {
        STRANGE.load(Ordering::Relaxed)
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
