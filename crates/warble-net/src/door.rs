// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Where people come in who aren't linked yet: with an invite, through a direct message link, or with a new device.
//!
//! A door has a key of its own that is in the link, never the key of a device, and a whole endpoint of its own. As long
//! as a relay can be reached it has no direct paths, so it shows nobody's IP address.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::address_lookup::{AddrFilter, DnsAddressLookup, PkarrPublisher};
use iroh::dns::DnsResolver;
use iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream, presets};
use iroh::{
    Endpoint, EndpointAddr, NetReportConfig, PublicKey, RelayConfig, RelayMap, RelayMode, SecretKey, TransportAddr,
    Watcher,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use warble_crypto::pair::Side;

use crate::quiet::Quiet;
use crate::relay::Pins;
use crate::{DOOR, Error, Result, exporter, failed, is_quantum_safe, lan, read_frame, write_frame};

/// How long the local network still has to answer once the internet had nothing to say.
const NEARBY: Duration = Duration::from_secs(3);

/// How long someone who knocks waits for the DHT before they try without it.
const DHT: Duration = Duration::from_secs(3);

/// What a connection closes with when one side doesn't understand the other.
const STRANGE: u32 = 3;

/// A conversation with someone at a door. Whatever is said is up to the caller, who has to have it proven over
/// [`Talk::exporter`].
pub struct Talk {
    /// The key of the door they came to.
    pub door: [u8; 32],
    pub side: Side,
    pub exporter: [u8; 32],
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    /// Closes with the conversation.
    _own: Option<Endpoint>,
}

impl Talk {
    /// Lets someone speak who has come to a door.
    pub(crate) async fn answer(conn: Connection, door: [u8; 32]) -> Result<Self> {
        if !is_quantum_safe(&conn) {
            return Err(Error::Stranger);
        }
        let (send, recv) = conn.accept_bi().await.map_err(failed)?;
        Ok(Self { door, side: Side::Answerer, exporter: exporter(&conn)?, conn, send, recv, _own: None })
    }

    pub async fn say(&mut self, b: &[u8]) -> Result<()> {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_strange() && matches!(self.side, Side::Caller) {
            return write_frame(&mut self.send, &[b, b"more"].concat()).await;
        }
        write_frame(&mut self.send, b).await
    }

    /// The next thing they say. People may have to think, so the caller sets how long to wait.
    pub async fn hear(&mut self, most: usize, wait: Duration) -> Result<Vec<u8>> {
        let r = timeout(wait, read_frame(&mut self.recv, most)).await.map_err(|_| Error::TooSlow)?;
        r.map_err(|e| match self.conn.close_reason() {
            Some(ConnectionError::ApplicationClosed(c)) if c.error_code == STRANGE.into() => Error::Version,
            _ => e,
        })
    }

    /// Ends it because what they said makes no sense to this version. This has to stay the same in all versions.
    pub fn refuse(&self) {
        self.conn.close(STRANGE.into(), b"version");
    }

    /// Ends it once the other side has everything.
    pub async fn end(mut self) {
        let _ = self.send.finish();
        let _ = timeout(Duration::from_secs(5), self.send.stopped()).await;
        self.conn.close(0u32.into(), b"done");
        if let Some(ep) = self._own {
            ep.close().await;
        }
    }

    /// Completes once the other side is gone.
    pub async fn gone(&self) {
        self.conn.closed().await;
    }
}

/// What a door needs to know about the way out.
#[derive(Clone)]
pub(crate) struct Ways {
    pub relays: Vec<Arc<RelayConfig>>,
    pub pins: Pins,
    pub dht: bool,
    pub dns: bool,
}

/// Doors that aren't shown outside are found only from this very program, which is all that tests need.
static NEAR: Mutex<Option<HashMap<[u8; 32], crate::Here>>> = Mutex::new(None);

fn near<T>(f: impl FnOnce(&mut HashMap<[u8; 32], crate::Here>) -> T) -> T {
    f(NEAR.lock().expect("nobody panics here").get_or_insert_default())
}

/// What a door has to know about the network: which relay is near, and nothing else.
fn once() -> NetReportConfig {
    let mut c = NetReportConfig::default();
    c.captive_portal_check = false;
    c
}

/// The endpoint, and what lets it into the DHT. Others find it there only if it is `shown`, which nobody who knocks needs.
async fn endpoint(key: [u8; 32], w: &Ways, direct: bool, shown: bool) -> Result<(Endpoint, Option<JoinHandle<()>>)> {
    let map = RelayMap::empty();
    for r in &w.relays {
        map.insert(r.url.clone(), r.clone());
    }
    let mut b = Endpoint::builder(presets::Empty)
        .crypto_provider(crate::provider())
        .secret_key(SecretKey::from_bytes(&key))
        .alpns(vec![DOOR.to_vec()])
        .ca_tls_config(w.pins.trust())
        .relay_mode(RelayMode::Custom(map));
    let filter = if direct { AddrFilter::unfiltered() } else { AddrFilter::relay_only() };
    if w.dns {
        b = b.address_lookup(DnsAddressLookup::n0_dns()).addr_filter(filter.clone());
        if shown {
            b = b.address_lookup(PkarrPublisher::n0_dns());
        }
    }
    let quiet =
        (shown && !direct).then(|| Quiet::new(w.relays.iter().filter_map(|r| r.url.host_str().map(str::to_owned))));
    if let Some(q) = &quiet {
        b = b.dns_resolver(DnsResolver::custom(q.clone())).net_report_config(once());
    }
    b = if direct {
        b.bind_addr(SocketAddr::from(([0, 0, 0, 0], 0))).map_err(failed)?
    } else {
        b.clear_ip_transports()
    };
    let ep = b.bind().await.map_err(failed)?;
    if let Some(q) = quiet {
        q.watch(&ep);
    }
    let dht = w.dht.then(|| crate::join_dht(&ep, filter, shown));
    Ok((ep, dht))
}

/// A door that is open for as long as this exists.
pub struct Door {
    pub key: [u8; 32],
    endpoint: Endpoint,
    task: JoinHandle<()>,
    _near: Option<lan::Shown>,
}

impl Door {
    pub(crate) async fn open(secret: [u8; 32], w: &Ways, direct: bool, to: mpsc::Sender<crate::Event>) -> Result<Self> {
        let (endpoint, _) = endpoint(secret, w, direct, true).await?;
        let key = *endpoint.id().as_bytes();
        if !w.dht {
            near(|n| n.insert(key, crate::Here::of(&endpoint.addr())));
        }
        let port = endpoint.bound_sockets().iter().find(|a| a.is_ipv4()).map(SocketAddr::port);
        let near = port.filter(|_| direct && w.dht).and_then(|p| lan::show(&key, p));
        let ep = endpoint.clone();
        let task = tokio::spawn(async move {
            while let Some(i) = ep.accept().await {
                let to = to.clone();
                tokio::spawn(async move {
                    let talk = timeout(Duration::from_secs(15), async {
                        let conn = i.accept().map_err(failed)?.await.map_err(failed)?;
                        Talk::answer(conn, key).await
                    });
                    if let Ok(Ok(t)) = talk.await {
                        let _ = to.send(crate::Event::Knock(t)).await;
                    }
                });
            }
        });
        Ok(Self { key, endpoint, task, _near: near })
    }

    /// Where it can be found right now.
    pub fn at(&self) -> crate::Here {
        crate::Here::of(&self.endpoint.addr())
    }

    /// Whether a relay has let it in, so that others can come to it there.
    pub fn is_at_relay(&self) -> bool {
        self.endpoint.home_relay_status().get().iter().any(iroh::endpoint::RelayStatus::is_connected)
    }

    pub async fn close(self) {
        self.task.abort();
        near(|n| n.remove(&self.key));
        self.endpoint.close().await;
    }
}

/// Knocks at a door that has no address but its key, before anyone is signed in on this device.
pub async fn knock_early(door: [u8; 32], outside: bool, wait: Duration) -> Result<Talk> {
    let relays = if outside { crate::relay::public().into_values().collect() } else { vec![] };
    let w = Ways { relays, pins: Pins::default(), dht: outside, dns: outside };
    knock(door, &crate::Here::default(), &w, true, wait).await
}

/// Knocks at a door, with a key that is used only this once.
pub(crate) async fn knock(door: [u8; 32], at: &crate::Here, w: &Ways, direct: bool, wait: Duration) -> Result<Talk> {
    let (ep, dht) = endpoint(warble_crypto::random(), w, direct, false).await?;
    let id = PublicKey::from_bytes(&door).map_err(|_| Error::Nonsense)?;
    let at = if w.dht { None } else { near(|n| n.get(&door).cloned()) }.unwrap_or_else(|| at.clone());
    let addr = EndpointAddr::from_parts(id, at.transports(direct));
    let r = timeout(wait, async {
        let far = async {
            if let Some(d) = dht {
                let _ = timeout(DHT, d).await;
            }
            ep.connect(addr, DOOR).await
        };
        let lan = direct && w.dht;
        let near = async {
            if let Some(at) = lan::find(&door).await
                && let Ok(c) =
                    ep.connect(EndpointAddr::from_parts(id, at.into_iter().map(TransportAddr::Ip)), DOOR).await
            {
                return c;
            }
            std::future::pending().await
        };
        tokio::pin!(near);
        let conn = tokio::select! {
            c = &mut near, if lan => c,
            r = far => match r {
                Ok(c) => c,
                Err(e) if !lan => return Err(failed(e)),
                Err(e) => timeout(NEARBY, near).await.map_err(|_| failed(e))?,
            },
        };
        if !is_quantum_safe(&conn) {
            return Err(Error::Stranger);
        }
        let (send, recv) = conn.open_bi().await.map_err(failed)?;
        let exporter = exporter(&conn)?;
        Ok(Talk { door, side: Side::Caller, exporter, conn, send, recv, _own: Some(ep.clone()) })
    });
    match r.await {
        Ok(Ok(t)) => Ok(t),
        other => {
            ep.close().await;
            other.map_err(|_| Error::TooSlow)?
        }
    }
}
