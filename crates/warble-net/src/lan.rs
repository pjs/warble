// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Finding members on the same network.
//!
//! A device announces itself under a name that changes every day. It is worked out from the device's address key and the
//! date, so those who know the key recognize it, and a stranger learns only that someone nearby uses Warble.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mdns_sd::{Receiver, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::{mpsc, watch};

const SERVICE: &str = "_warble._udp.local.";

/// For how many seconds the others remember a name and where it is. Shortly before that, each of them asks for it once more.
/// With the usual two minutes for the address, that is a flood in a network with many people. Someone who has another address
/// says so at once.
const LASTS: u32 = 3600;
/// Each name lasts up to this much longer, or everyone would ask for all of them in the same second.
const SPREAD: u32 = 900;

fn today() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86_400)
}

/// The name a device goes by on a day.
fn name(address: &[u8; 32], day: u64) -> String {
    let mut h = blake3::Hasher::new_derive_key("warble 2026 name on the local network");
    h.update(address).update(&day.to_be_bytes());
    h.finalize().to_hex()[..32].to_owned()
}

fn announce(daemon: &ServiceDaemon, address: &[u8; 32], port: u16, day: u64) -> Option<String> {
    let n = name(address, day);
    // The host has a name of the same kind, never the PC's own.
    let host = format!("{}.local.", &n[16..]);
    let mut s = ServiceInfo::new(SERVICE, &n[..16], &host, "", port, None::<HashMap<String, String>>).ok()?;
    // Both parts last equally long. Otherwise everyone keeps asking where someone is who is gone but still has a name.
    let lasts = LASTS + u32::from_le_bytes(warble_crypto::random()) % SPREAD;
    s.set_host_ttl(lasts).and_then(|()| s.set_other_ttl(lasts)).ok()?;
    let full = s.get_fullname().to_owned();
    daemon.register(s.enable_addr_auto()).ok()?;
    Some(full)
}

fn read(s: &ResolvedService) -> (String, Vec<SocketAddr>) {
    let n = s.get_fullname().split('.').next().unwrap_or_default().to_owned();
    let all = s.get_addresses().iter().map(mdns_sd::ScopedIp::to_ip_addr).filter(can_answer);
    (n, all.map(|ip| SocketAddr::new(ip, s.get_port())).collect())
}

/// Whether whoever is called there can answer. An IPv6 address that only counts on one cable or Wi-Fi is of no use without the
/// network card that it belongs to, and that gets lost on the way. If a call goes there first, every answer to it fails.
fn can_answer(ip: &IpAddr) -> bool {
    !matches!(ip, IpAddr::V6(a) if a.is_unicast_link_local())
}

/// Speaks on the local network for as long as this exists, and then says goodbye there.
struct Voice(ServiceDaemon);

impl Voice {
    fn new() -> Option<Self> {
        if crate::only_dht() { None } else { ServiceDaemon::new().ok().map(Self) }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

/// The doors of this program. They share a voice, because each one costs a thread and sockets of its own.
static DOORS: Mutex<Doors> = Mutex::new(Doors { by: None, open: vec![], count: 0 });

struct Doors {
    /// There while a door is open.
    by: Option<Voice>,
    open: Vec<Open>,
    count: u64,
}

struct Open {
    number: u64,
    door: [u8; 32],
    port: u16,
    name: String,
}

impl Doors {
    fn show(&mut self, door: &[u8; 32], port: u16, day: u64) -> Option<Shown> {
        if self.by.is_none() {
            self.by = Voice::new();
        }
        let name = announce(&self.by.as_ref()?.0, door, port, day)?;
        self.count += 1;
        self.open.push(Open { number: self.count, door: *door, port, name });
        Some(Shown(self.count))
    }

    /// A door that opens again does so before the old one is closed, and both go by the same name.
    fn hide(&mut self, number: u64) {
        let Some(i) = self.open.iter().position(|o| o.number == number) else { return };
        let old = self.open.remove(i);
        if let Some(by) = self.by.as_ref().filter(|_| self.open.iter().all(|o| o.name != old.name)) {
            let _ = by.0.unregister(&old.name);
        }
        if self.open.is_empty() {
            self.by = None;
        }
    }

    /// Gives all of them the names of a new day.
    fn rename(&mut self, day: u64) {
        let Some(by) = &self.by else { return };
        for o in &mut self.open {
            if o.name.starts_with(&name(&o.door, day)[..16]) {
                continue;
            }
            if let Some(new) = announce(&by.0, &o.door, o.port, day) {
                let _ = by.0.unregister(&std::mem::replace(&mut o.name, new));
            }
        }
    }
}

fn doors() -> MutexGuard<'static, Doors> {
    DOORS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A door is on the local network for as long as this exists.
pub(crate) struct Shown(u64);

impl Drop for Shown {
    fn drop(&mut self) {
        doors().hide(self.0);
    }
}

/// Announces a door, so that a code also works between two devices at home while the internet is down.
pub(crate) fn show(door: &[u8; 32], port: u16) -> Option<Shown> {
    doors().show(door, port, today())
}

/// Someone who looks for a door.
pub(crate) struct Search {
    events: Receiver<ServiceEvent>,
    names: HashMap<String, [u8; 32]>,
    _asking: Voice,
}

impl Search {
    pub fn new(door: &[u8; 32]) -> Option<Self> {
        let asking = Voice::new()?;
        let events = asking.0.browse(SERVICE).ok()?;
        Some(Self { events, names: table(&[*door], today()), _asking: asking })
    }

    /// Where the door is, as soon as anything of it is known, and again whenever there is more.
    pub async fn next(&mut self) -> Option<Vec<SocketAddr>> {
        while let Ok(e) = self.events.recv_async().await {
            if let ServiceEvent::ServiceResolved(s) = e
                && let (n, at) = read(&s)
                && self.names.contains_key(&n)
                && !at.is_empty()
            {
                return Some(at);
            }
        }
        None
    }
}

/// Announces this device and tells of every known one it finds.
pub(crate) async fn run(
    me: [u8; 32],
    port: u16,
    mut known: watch::Receiver<Vec<[u8; 32]>>,
    found: mpsc::Sender<([u8; 32], Vec<SocketAddr>)>,
) {
    let Some(voice) = Voice::new() else { return };
    let daemon = &voice.0;
    let Ok(events) = daemon.browse(SERVICE) else { return };
    let mut day = 0;
    let mut ours: Vec<String> = vec![];
    let mut names: HashMap<String, [u8; 32]> = HashMap::new();
    // What was seen before its device was known.
    let mut seen: HashMap<String, Vec<SocketAddr>> = HashMap::new();
    let mut clock = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            _ = clock.tick() => {
                if today() != day {
                    day = today();
                    for old in ours.drain(..) {
                        let _ = daemon.unregister(&old);
                    }
                    ours.extend(announce(daemon, &me, port, day));
                    doors().rename(day);
                    names = table(&known.borrow_and_update(), day);
                }
            }
            r = known.changed() => {
                if r.is_err() {
                    return;
                }
                names = table(&known.borrow_and_update(), day);
                for (n, at) in &seen {
                    if let Some(d) = names.get(n) {
                        let _ = found.send((*d, at.clone())).await;
                    }
                }
            }
            e = events.recv_async() => {
                let Ok(e) = e else { return };
                let ServiceEvent::ServiceResolved(s) = e else { continue };
                let (n, at) = read(&s);
                if at.is_empty() {
                    continue;
                }
                if let Some(d) = names.get(&n) {
                    let _ = found.send((*d, at.clone())).await;
                }
                if seen.len() < 1000 {
                    seen.insert(n, at);
                }
            }
        }
    }
}

/// Clocks differ and a day ends at some point, so the names of the days before and after count too.
fn table(known: &[[u8; 32]], day: u64) -> HashMap<String, [u8; 32]> {
    // Clocks can be wrong by days, and here it costs nothing to look at all of them.
    let days = day.saturating_sub(crate::names::DAYS)..=day + crate::names::DAYS;
    days.flat_map(|d| known.iter().map(move |k| (name(k, d)[..16].to_owned(), *k))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn port(door: &[u8; 32]) -> Option<u16> {
        let mut search = Search::new(door)?;
        let at = tokio::time::timeout(Duration::from_secs(6), search.next()).await;
        at.ok().flatten().and_then(|at| at.first().map(SocketAddr::port))
    }

    #[test]
    fn where_nobody_can_answer() {
        let good = |s: &str| can_answer(&s.parse().unwrap());
        assert!(good("192.168.1.7") && good("169.254.3.4") && good("fd12::7") && good("2001:db8::7"));
        assert!(!good("fe80::1c2d:3e4f"));
    }

    /// All of it in one test, because the doors of a program share what speaks for them.
    #[tokio::test(flavor = "multi_thread")]
    async fn doors_share_a_voice() {
        let (one, two, three) = ([1; 32], [2; 32], [3; 32]);
        let Some(first) = show(&one, 4001) else { return };
        let second = show(&two, 4002).unwrap();
        // Some computers that only build have no network that carries this.
        let Some(p) = port(&one).await else { return };
        assert_eq!(p, 4001);
        assert_eq!(port(&two).await, Some(4002));
        // It opens again before the old one is closed.
        let again = show(&one, 4003).unwrap();
        drop(first);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(port(&one).await, Some(4003));
        drop(again);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!((port(&one).await, port(&two).await), (None, Some(4002)));
        // It has been open for days.
        let old = doors().show(&three, 4004, today() - 2 * crate::names::DAYS).unwrap();
        assert_eq!(port(&three).await, None);
        doors().rename(today());
        assert_eq!((port(&three).await, port(&two).await), (Some(4004), Some(4002)));
        drop((second, old));
        assert!(doors().by.is_none());
    }

    /// Whoever stops says so, and the others don't ask for them any more.
    #[tokio::test(flavor = "multi_thread")]
    async fn saying_goodbye() {
        let Some(other) = Voice::new() else { return };
        let events = other.0.browse(SERVICE).unwrap();
        let (_known, rx) = watch::channel(vec![]);
        let (to, _found) = mpsc::channel(1);
        let task = tokio::spawn(run([7; 32], 4007, rx, to));
        let ours = name(&[7; 32], today())[..16].to_owned();
        let sees = async |there: bool| {
            let wait = async {
                while let Ok(e) = events.recv_async().await {
                    match e {
                        ServiceEvent::ServiceResolved(s) if there && s.get_fullname().starts_with(&ours) => return,
                        ServiceEvent::ServiceRemoved(_, n) if !there && n.starts_with(&ours) => return,
                        _ => {}
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(6), wait).await.is_ok()
        };
        // Some computers that only build have no network that carries this.
        if !sees(true).await {
            return;
        }
        task.abort();
        assert!(sees(false).await);
    }
}
