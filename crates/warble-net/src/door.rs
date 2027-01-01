// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Where people come in who aren't linked yet: with an invite, through a direct message link, or with a new device.
//!
//! A door has a key of its own that is in the link, never the key of a device, and a whole endpoint of its own. As long
//! as a relay can be reached it has no direct paths, so it shows nobody's IP address. The one exception is the door of
//! whoever made an invite: it says where it is, and calls back whoever can't get in (see [`crate::meet`]), so that nobody
//! depends on a relay.

use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::dns::DnsResolver;
use iroh::endpoint::{
    BindOpts, Builder, ConnectError, ConnectingError, Connection, ConnectionError, QuicTransportConfig, RecvStream,
    SendStream, TransportErrorCode, presets,
};
use iroh::{
    Endpoint, EndpointAddr, NetReportConfig, PublicKey, RelayConfig, RelayMap, RelayMode, RelayUrl, SecretKey,
    TransportAddr, Watcher,
};
use noq::congestion::CubicConfig;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;
use warble_crypto::pair::Side;

use crate::meet::{self, Soon};
use crate::names::{self, Names, Pair};
use crate::quiet::Quiet;
use crate::relay::Pins;
use crate::{
    DOOR, Error, LINK, Result, Ties, close, exporter, failed, is_quantum_safe, lan, read_rest, read_size, write_frame,
};

/// How long the local network still has to answer once the internet had nothing to say.
const NEARBY: Duration = Duration::from_secs(3);
/// How many addresses there are called at most. Anyone on that network can answer to the name of a door.
const CALLED: usize = 16;

/// How long someone who knocks waits for the DHT before they try without it.
const DHT: Duration = Duration::from_secs(3);

/// Everything about a room can be a lot for a busy relay. This many bytes a second are worth waiting for.
const SLOWEST: usize = 4096;

/// How long the way there and back may take besides.
const SLACK: Duration = Duration::from_secs(10);

/// What a connection closes with when one side doesn't understand the other.
pub(crate) const STRANGE: u32 = 3;

/// What it closes with when everything was said. This has to stay the same in all versions.
const DONE: &[u8] = b"done";

/// What leads to a door.
#[derive(Clone, Copy)]
pub struct Lead {
    pub door: [u8; 32],
    /// Something else that only those know who may come. Relays and name servers see the key of a door, and with nothing but
    /// that they can't find or read what is left in the DHT for it, not even if they could work out the key's other half.
    pub word: [u8; 32],
}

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
    /// How many bytes were said on this side.
    said: usize,
    /// Closes with the conversation.
    _own: Option<Own>,
}

/// An endpoint for a single conversation. It is closed in the background once nobody needs it any more, also when the way in
/// was given up, so that the other side and the relays hear of it at once.
struct Own(Endpoint);

impl Drop for Own {
    fn drop(&mut self) {
        let ep = self.0.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current()
            && !ep.is_closed()
        {
            rt.spawn(async move { close(&ep).await });
        }
    }
}

impl Talk {
    pub(crate) fn connection(&self) -> Connection {
        self.conn.clone()
    }

    /// Begins to speak to someone who was called.
    pub(crate) async fn begin(conn: Connection, door: [u8; 32]) -> Result<Self> {
        if !is_quantum_safe(&conn) {
            return Err(Error::Stranger);
        }
        let (send, recv) = conn.open_bi().await.map_err(failed)?;
        Ok(Self { door, side: Side::Caller, exporter: exporter(&conn)?, conn, send, recv, said: 0, _own: None })
    }

    /// Lets someone speak who has come to a door.
    pub(crate) async fn answer(conn: Connection, door: [u8; 32]) -> Result<Self> {
        if !is_quantum_safe(&conn) {
            return Err(Error::Stranger);
        }
        let (send, recv) = conn.accept_bi().await.map_err(failed)?;
        Ok(Self { door, side: Side::Answerer, exporter: exporter(&conn)?, conn, send, recv, said: 0, _own: None })
    }

    pub async fn say(&mut self, b: &[u8]) -> Result<()> {
        #[cfg(feature = "pretend")]
        if self.said > 0 && crate::pretend::is_strange() && matches!(self.side, Side::Caller) {
            return write_frame(&mut self.send, &[&[0xff][..], b].concat()).await;
        }
        self.said += b.len();
        write_frame(&mut self.send, b).await
    }

    /// The next thing they say. People may have to think, so the caller sets how long to wait until it begins. How long it
    /// may take from there depends on how much it is.
    pub async fn hear(&mut self, most: usize, wait: Duration) -> Result<Vec<u8>> {
        let r = async {
            let n = timeout(wait, read_size(&mut self.recv, most)).await.map_err(|_| Error::TooSlow)??;
            let long = SLACK + Duration::from_secs((n / SLOWEST) as u64);
            timeout(long, read_rest(&mut self.recv, n)).await.map_err(|_| Error::TooSlow)?
        };
        r.await.map_err(|e| match self.conn.close_reason() {
            Some(ConnectionError::ApplicationClosed(c)) if c.error_code == STRANGE.into() => Error::Version,
            _ => e,
        })
    }

    /// Ends it because what they said makes no sense to this version. This has to stay the same in all versions.
    pub fn refuse(&self) {
        self.conn.close(STRANGE.into(), b"version");
    }

    /// Ends it once the other side has everything. If they are gone, the connection ends by itself. What this device used
    /// only for this is taken down later, because that can take seconds and nobody has to wait for it.
    pub async fn end(mut self) {
        let _ = self.send.finish();
        let _ = timeout(SLACK + Duration::from_secs((self.said / SLOWEST) as u64), self.send.stopped()).await;
        self.conn.close(0u32.into(), DONE);
    }

    /// Ends it like [`Talk::end`], once the other side has ended it, too. They only do that after hearing everything that was
    /// said, so this gives whether they did.
    pub async fn is_heard(mut self) -> bool {
        let _ = self.send.finish();
        let long = SLACK + Duration::from_secs((self.said / SLOWEST) as u64);
        let end = timeout(long, self.conn.closed()).await;
        // One that only goes away gives no reason.
        matches!(end, Ok(ConnectionError::ApplicationClosed(c)) if c.error_code == 0u32.into() && c.reason == DONE)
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
    /// None if nothing is looked for outside.
    pub dht: Option<names::Way>,
    /// Whether the public relays are among them.
    pub public: bool,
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

/// The keys and signatures that are said at a door take tens of kilobytes. By itself a connection starts with a tenth of
/// that and waits for an answer before it sends more, again and again, which over a relay takes longer than all the rest.
/// Nobody talks over this one, so nothing has to get past it.
fn transport() -> QuicTransportConfig {
    let mut c = CubicConfig::default();
    c.initial_window(64 << 10);
    QuicTransportConfig::builder().congestion_controller_factory(Arc::new(c)).build()
}

/// Takes the same port for IPv4 and IPv6, because on the local network there is room for only one next to the addresses.
/// Where there is no IPv6, it does without.
pub(crate) fn bind(b: Builder, port: u16) -> Result<Builder> {
    let b = b.bind_addr(SocketAddr::from(([0, 0, 0, 0], port))).map_err(failed)?;
    let six = SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 0], port));
    b.bind_addr_with_opts(six, BindOpts::default().set_is_required(false)).map_err(failed)
}

/// The endpoint, and what lets it into the DHT with the names it uses there. Only a door is `shown`, and stays for long.
async fn endpoint(
    key: [u8; 32],
    w: &Ways,
    direct: bool,
    shown: bool,
    names: Names,
    port: Option<u16>,
) -> Result<(Endpoint, Option<JoinHandle<()>>)> {
    let map = RelayMap::empty();
    for r in &w.relays {
        map.insert(r.url.clone(), r.clone());
    }
    let mut b = Endpoint::builder(presets::Empty)
        .crypto_provider(crate::provider())
        .secret_key(SecretKey::from_bytes(&key))
        .alpns(vec![DOOR.to_vec()])
        .transport_config(transport())
        .ca_tls_config(w.pins.trust())
        .relay_mode(RelayMode::Custom(map));
    #[cfg(feature = "pretend")]
    if let Some(at) = crate::pretend::name_server() {
        b = b.dns_resolver(iroh::dns::DnsResolver::with_nameserver(at));
    }
    let quiet =
        (shown && !direct).then(|| Quiet::new(w.relays.iter().filter_map(|r| r.url.host_str().map(str::to_owned))));
    if let Some(q) = &quiet {
        b = b.dns_resolver(DnsResolver::custom(q.clone())).net_report_config(once());
    }
    b = b.clear_ip_transports();
    // Two that met over a relay would find the way around it a moment later.
    #[cfg(feature = "pretend")]
    let direct = direct && (shown || !crate::pretend::is_apart());
    if direct {
        b = bind(b, port.unwrap_or_else(crate::free_port))?;
    }
    let ep = match b.bind().await {
        // Someone else took the port in the meantime.
        Err(_) if port != Some(0) => return Box::pin(endpoint(key, w, direct, shown, names, Some(0))).await,
        r => r.map_err(failed)?,
    };
    if let Some(q) = quiet {
        q.watch(&ep);
    }
    let dht = w.dht.clone().map(|d| tokio::spawn(d.join(ep.clone(), names)));
    Ok((ep, dht))
}

/// A door that is open for as long as this exists.
pub struct Door {
    pub key: [u8; 32],
    endpoint: Endpoint,
    tasks: Vec<JoinHandle<()>>,
    soon: Soon,
    _near: Option<lan::Shown>,
}

/// Where the DHT sees a port that is still free, for a device that says where it is. Nothing is asked if the router keeps
/// the port, because then it is known anyway.
async fn ask(w: &Ways, direct: bool) -> Option<(u16, SocketAddrV4)> {
    let dht = w.dht.as_ref().filter(|_| direct)?.now()?;
    if meet::keeps_port(&dht).await { None } else { meet::ask(&dht).await }
}

/// Lets someone speak who came to a door, or who answered when it called.
pub(crate) async fn greet(
    conn: impl Future<Output = Result<Connection>>,
    door: [u8; 32],
    to: mpsc::Sender<crate::Event>,
) {
    let talk = timeout(Duration::from_secs(15), async { Talk::answer(conn.await?, door).await });
    if let Ok(Ok(t)) = talk.await {
        let _ = to.send(crate::Event::Knock(t)).await;
    }
}

impl Door {
    pub(crate) async fn open(
        secret: [u8; 32],
        word: [u8; 32],
        w: &Ways,
        direct: bool,
        to: mpsc::Sender<crate::Event>,
    ) -> Result<Self> {
        let names = Names::door(secret, word, direct);
        // A record in the DHT goes out from the IP address of this device, and whoever has the link can work out which
        // nodes will hold it. So a door that shows none leaves none there. It is at one of the public relays, and whoever
        // knocks tries all of them.
        let mut w = w.clone();
        let hides = !direct && w.public;
        if hides {
            w.relays.retain(|r| crate::relay::is_public(&r.url) || w.pins.is_nobodys(&r.url));
        }
        let asked = ask(&w, direct).await;
        let (endpoint, dht) = endpoint(secret, &w, direct, true, names.clone(), asked.map(|a| a.0)).await?;
        let key = *endpoint.id().as_bytes();
        let port = meet::port(&endpoint);
        let mut tasks: Vec<_> = dht.into_iter().collect();
        let soon = Soon::default();
        if let Some(way) = w.dht.as_ref().filter(|_| direct) {
            // The link should have this in it already, if it is known by now.
            let at = match way.now() {
                Some(d) => meet::outer(&d, port, asked.map(|a| a.1)).await,
                None => None,
            };
            if let Some(a) = at {
                endpoint.add_external_addr(a).await;
            }
            let look = meet::Lookout { names: names.clone(), secret, word, asked: asked.map(|a| a.1), told: at };
            tasks.push(tokio::spawn(look.run(endpoint.clone(), soon.clone(), to.clone())));
        }
        if w.dht.is_none() {
            near(|n| n.insert(key, crate::Here::of(&endpoint.addr())));
        }
        if w.dht.is_some() && !hides {
            let soon = soon.clone();
            tasks.push(tokio::spawn(names.publish(move || vec![key], move || soon.is_new())));
        }
        let near = if direct && w.dht.is_some() { lan::show(&key, port) } else { None };
        let ep = endpoint.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(i) = ep.accept().await {
                #[cfg(feature = "pretend")]
                if crate::pretend::is_shut() && matches!(i.remote_addr(), iroh::endpoint::IncomingAddr::Ip(_)) {
                    i.ignore();
                    continue;
                }
                let conn = async { i.accept().map_err(failed)?.await.map_err(failed) };
                tokio::spawn(greet(conn, key, to.clone()));
            }
        }));
        Ok(Self { key, endpoint, tasks, soon, _near: near })
    }

    /// Someone has just been given the link, so they may come at any moment.
    pub fn expect(&self) {
        self.soon.expect(Duration::ZERO);
    }

    /// The same for a link that was made this long ago. The program may have been started again since.
    pub fn expect_since(&self, ago: Duration) {
        self.soon.expect(ago);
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
        self.tasks.iter().for_each(JoinHandle::abort);
        near(|n| n.remove(&self.key));
        close(&self.endpoint).await;
    }
}

/// Knocks at a door that has no address but its key, before anyone is signed in on this device.
pub async fn knock_early(door: &Lead, outside: bool, wait: Duration) -> Result<Talk> {
    let relays = if outside { crate::relay::public().into_values().collect() } else { vec![] };
    let w = Ways { relays, pins: Pins::default(), dht: outside.then(names::Way::default), public: outside };
    knock(door, &crate::Here::default(), &w, true, false, wait).await
}

/// Where to call a device.
pub(crate) enum To {
    /// Through this relay and nothing else, so that they don't learn an IP address.
    Relay(RelayUrl),
    /// Wherever they were, and wherever they can be found, also with an old address key of this device.
    Anywhere { at: crate::Here, names: Names },
}

/// Calls a device under another key than this one's own, and lets `f` go on with the connection until it ends.
pub(crate) async fn call<F: Future<Output = Result<()>>>(
    key: [u8; 32],
    who: [u8; 32],
    to: To,
    pins: Pins,
    f: impl FnOnce(Connection) -> F,
) -> Result<()> {
    let id = PublicKey::from_bytes(&who).map_err(|_| Error::Nonsense)?;
    let mut b = Endpoint::builder(presets::Empty)
        .crypto_provider(crate::provider())
        .secret_key(SecretKey::from_bytes(&key))
        .transport_config(crate::net::transport(Default::default()))
        .ca_tls_config(pins.trust());
    #[cfg(feature = "pretend")]
    if let Some(at) = crate::pretend::name_server() {
        b = b.dns_resolver(iroh::dns::DnsResolver::with_nameserver(at));
    }
    let at = match to {
        To::Relay(r) => {
            b = b.clear_ip_transports().relay_mode(RelayMode::Custom(RelayMap::from_iter([r.clone()])));
            vec![TransportAddr::Relay(r)]
        }
        To::Anywhere { at, names } => {
            b = b.relay_mode(RelayMode::Custom(RelayMap::empty())).address_lookup(names);
            at.transports(true)
        }
    };
    let ep = b.bind().await.map_err(failed)?;
    let r = timeout(Duration::from_secs(20), async {
        let conn = ep.connect(EndpointAddr::from_parts(id, at), LINK).await.map_err(failed)?;
        f(conn.clone()).await?;
        Ok(conn)
    });
    let r = match r.await {
        Ok(Ok(conn)) => {
            conn.closed().await;
            Ok(())
        }
        other => other.map_err(|_| Error::TooSlow).flatten().map(drop),
    };
    close(&ep).await;
    r
}

/// Calls a door while `known` tries it where it is known to be. It can take a while until it is known at which relay a door
/// is, above all when that was opened only just now. But there are few relays that everyone uses, and it is at one of them.
pub(crate) async fn or_anywhere(
    ep: &Endpoint,
    id: PublicKey,
    w: &Ways,
    known: impl Future<Output = Result<Connection>>,
) -> Result<Connection> {
    let anywhere = async {
        let all: Vec<_> = w.relays.iter().map(|r| TransportAddr::Relay(r.url.clone())).collect();
        if all.is_empty() {
            return Err(Error::Closed);
        }
        tokio::time::sleep(ANYWHERE).await;
        ep.connect(EndpointAddr::from_parts(id, all), DOOR).await.map_err(why)
    };
    tokio::pin!(known, anywhere);
    tokio::select! {
        r = &mut known => match r {
            Err(e) if !matches!(e, Error::Version) => anywhere.await.map_err(|_| e),
            r => r,
        },
        r = &mut anywhere => match r {
            Err(e) if !matches!(e, Error::Version) => known.await,
            r => r,
        },
    }
}

/// Knocks at a door, with a key that is used only this once. Every way is tried at the same time, and the first one that
/// works counts. Whoever comes `again` first finds out where their port is seen, which takes a moment.
pub(crate) async fn knock(
    lead: &Lead,
    at: &crate::Here,
    w: &Ways,
    direct: bool,
    again: bool,
    wait: Duration,
) -> Result<Talk> {
    let Lead { door, word } = *lead;
    let key = warble_crypto::random();
    let meets = direct && w.dht.is_some();
    let names = Names::door(key, word, false);
    if meets && !at.direct.is_empty() {
        names.is_shown();
    }
    let asked = ask(w, again && meets).await;
    let (ep, dht) = endpoint(key, w, direct, false, names.clone(), asked.map(|a| a.0)).await?;
    let id = PublicKey::from_bytes(&door).map_err(|_| Error::Nonsense)?;
    let addr = EndpointAddr::from_parts(id, known(&door, at, w).transports(direct));
    let far = async {
        if let Some(d) = dht {
            let _ = timeout(DHT, d).await;
        }
        let looked_up = async {
            loop {
                match ep.connect(addr.clone(), DOOR).await {
                    // The door may still call.
                    Err(e) if meets && !is_other_version(&e) && names.day_at_door().is_some() => {
                        tokio::time::sleep(ONCE_MORE).await;
                    }
                    r => return r.map_err(why),
                }
            }
        };
        tokio::select! {
            r = or_anywhere(&ep, id, w, looked_up) => r,
            c = meet::called_by(&ep, id), if meets => Ok(c),
            () = meet::leave_notes(&names, &key, lead, &ep, asked.map(|a| a.1), &at.direct), if meets => Err(Error::Closed),
        }
    };
    begin(door, &ep, w, direct, far, wait).await
}

/// Whether they turned this device away because they speak another version. That comes before anything else is said.
fn is_other_version(e: &ConnectError) -> bool {
    let e = match e {
        ConnectError::Connection { source, .. } => source,
        ConnectError::Connecting { source: ConnectingError::ConnectionError { source, .. }, .. } => source,
        _ => return false,
    };
    let code = match e {
        ConnectionError::ConnectionClosed(c) => c.error_code,
        ConnectionError::TransportError(t) => t.code,
        _ => return false,
    };
    // TLS calls this "no application protocol".
    code == TransportErrorCode::crypto(120)
}

/// Why there is no connection.
fn why(e: ConnectError) -> Error {
    if is_other_version(&e) { Error::Version } else { failed(e) }
}

/// How long to wait before a door is tried once more.
const ONCE_MORE: Duration = Duration::from_secs(1);

/// How long looking up a door may take before every relay is asked for it.
const ANYWHERE: Duration = Duration::from_millis(500);

/// Where a door is, as the link has it. Without the outside, this program may know better.
fn known(door: &[u8; 32], at: &crate::Here, w: &Ways) -> crate::Here {
    let near_by = if w.dht.is_some() { None } else { near(|n| n.get(door).cloned()) };
    near_by.filter(|h| !h.direct.is_empty()).unwrap_or_else(|| at.clone())
}

/// Knocks at the front door of a member, or does so in the name of an old device whose address key is still there.
pub(crate) async fn knock_as(
    old: Option<([u8; 32], Ties)>,
    door: [u8; 32],
    at: &crate::Here,
    w: &Ways,
    direct: bool,
    wait: Duration,
) -> Result<Talk> {
    let pair = old.and_then(|(o, t)| Some((o, t, Pair::new(&o, &door)?)));
    let key = pair.map_or_else(warble_crypto::random, |(o, _, p)| p.caller(&crate::address_of(&o)));
    // A member leaves no record in the DHT that everyone could find, so whoever looks for one needs what the old device
    // that it was left for was found by.
    let names = pair.map_or_else(|| Names::door(key, key, false), |(o, ..)| Names::new(o));
    if let Some((_, t, _)) = pair {
        names.set_ties(HashMap::from([(door, t)]));
    }
    let (ep, dht) = endpoint(key, w, direct, false, names, None).await?;
    let id = PublicKey::from_bytes(&door).map_err(|_| Error::Nonsense)?;
    let addr = EndpointAddr::from_parts(id, known(&door, at, w).transports(direct));
    let far = async {
        if let Some(d) = dht {
            let _ = timeout(DHT, d).await;
        }
        ep.connect(addr, DOOR).await.map_err(why)
    };
    begin(door, &ep, w, direct, far, wait).await
}

/// Begins a conversation over the first connection there is, whether from afar or on the same network.
async fn begin(
    door: [u8; 32],
    ep: &Endpoint,
    w: &Ways,
    direct: bool,
    far: impl Future<Output = Result<Connection>>,
    wait: Duration,
) -> Result<Talk> {
    let own = Own(ep.clone());
    let id = PublicKey::from_bytes(&door).map_err(|_| Error::Nonsense)?;
    let r = timeout(wait, async {
        let lan = direct && w.dht.is_some();
        let near = async {
            let Some(mut search) = lan::Search::new(&door) else { return std::future::pending().await };
            let (mut tries, mut tried) = (JoinSet::new(), HashSet::new());
            loop {
                tokio::select! {
                    Some(at) = search.next() => {
                        let new: Vec<_> = at.into_iter().filter(|a| tried.len() < CALLED && tried.insert(*a)).map(TransportAddr::Ip).collect();
                        if !new.is_empty() {
                            let ep = ep.clone();
                            tries.spawn(async move { ep.connect(EndpointAddr::from_parts(id, new), DOOR).await });
                        }
                    }
                    Some(Ok(r)) = tries.join_next() => match r {
                        Ok(c) => return Ok(c),
                        Err(e) if is_other_version(&e) => return Err(Error::Version),
                        Err(_) => {}
                    },
                    else => return std::future::pending().await,
                }
            }
        };
        tokio::pin!(near);
        let conn = tokio::select! {
            c = &mut near, if lan => c?,
            r = far => match r {
                Ok(c) => c,
                Err(e @ Error::Version) => return Err(e),
                Err(e) if !lan => return Err(e),
                Err(e) => timeout(NEARBY, near).await.map_err(|_| e)??,
            },
        };
        Talk::begin(conn, door).await
    });
    match r.await {
        Ok(Ok(t)) => Ok(Talk { _own: Some(own), ..t }),
        other => {
            close(ep).await;
            other.map_err(|_| Error::TooSlow)?
        }
    }
}

#[cfg(test)]
mod tests {
    use warble_crypto::random;

    use super::*;
    use crate::MemberRelay;

    #[tokio::test]
    async fn a_door_has_one_port() {
        let w = Ways { relays: vec![], pins: Pins::default(), dht: None, public: false };
        for _ in 0..10 {
            let names = Names::door(random(), random(), false);
            let (ep, _) = endpoint(random(), &w, true, false, names, None).await.unwrap();
            let port = meet::port(&ep);
            assert_ne!(port, 0);
            assert!(ep.bound_sockets().iter().all(|a| a.port() == port), "{:?}", ep.bound_sockets());
        }
    }

    /// Whoever knocks takes a call from the door, but only one that comes straight. Someone who learns under which key they
    /// came could otherwise call them through a relay, and would be told their IP addresses.
    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_calls_a_visitor_through_a_relay() {
        let relay = MemberRelay::start(0).await.unwrap();
        let spec = relay.specs([[127, 0, 0, 1].into()]).remove(0);
        let url = crate::relay::address(&spec.url).unwrap();
        let w = Ways {
            relays: vec![Arc::new(RelayConfig::new(url.clone(), None))],
            pins: Pins::default(),
            dht: None,
            public: false,
        };
        w.pins.add(&spec);
        let (visitor, door): ([u8; 32], [u8; 32]) = (random(), random());
        relay.allow([visitor, door].map(|s| crate::address_of(&s)));
        let start = async |s| endpoint(s, &w, true, false, Names::door(s, random(), false), None).await.unwrap().0;
        let (visitor, door) = (start(visitor).await, start(door).await);
        timeout(Duration::from_secs(20), async {
            while !visitor.home_relay_status().get().iter().any(iroh::endpoint::RelayStatus::is_connected) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the relay lets them in");
        let (ep, who) = (visitor.clone(), door.id());
        let called = tokio::spawn(async move { meet::called_by(&ep, who).await.remote_id() });
        let far = EndpointAddr::from_parts(visitor.id(), [TransportAddr::Relay(url)]);
        assert!(!matches!(timeout(Duration::from_secs(3), door.connect(far, DOOR)).await, Ok(Ok(_))));
        assert!(!called.is_finished());
        let at = SocketAddr::from(([127, 0, 0, 1], meet::port(&visitor)));
        let near = EndpointAddr::from_parts(visitor.id(), [TransportAddr::Ip(at)]);
        let soon = Duration::from_secs(20);
        let _conn = timeout(soon, door.connect(near, DOOR)).await.expect("it gets there").unwrap();
        assert_eq!(timeout(soon, called).await.expect("the visitor takes it").unwrap(), door.id());
    }
}
