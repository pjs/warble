// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Finding members on the same network.
//!
//! A device announces itself under a name that changes every day. It is worked out from the device's address key and the
//! date, so those who know the key recognize it, and a stranger learns only that someone nearby uses Warble.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::{mpsc, watch};

const SERVICE: &str = "_warble._udp.local.";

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
    let s = ServiceInfo::new(SERVICE, &n[..16], &host, "", port, None::<HashMap<String, String>>).ok()?;
    let full = s.get_fullname().to_owned();
    daemon.register(s.enable_addr_auto()).ok()?;
    Some(full)
}

fn read(s: &ResolvedService) -> (String, Vec<SocketAddr>) {
    let n = s.get_fullname().split('.').next().unwrap_or_default().to_owned();
    (n, s.get_addresses().iter().map(|ip| SocketAddr::new(ip.to_ip_addr(), s.get_port())).collect())
}

/// Something that is on the local network for as long as this exists.
pub(crate) struct Shown(ServiceDaemon);

impl Drop for Shown {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

fn daemon() -> Option<ServiceDaemon> {
    if crate::only_dht() { None } else { ServiceDaemon::new().ok() }
}

/// Announces a door, so that a code also works between two devices at home while the internet is down.
pub(crate) fn show(door: &[u8; 32], port: u16) -> Option<Shown> {
    let shown = Shown(daemon()?);
    announce(&shown.0, door, port, today())?;
    Some(shown)
}

/// Waits until a door is found.
pub(crate) async fn find(door: &[u8; 32]) -> Option<Vec<SocketAddr>> {
    let asking = Shown(daemon()?);
    let events = asking.0.browse(SERVICE).ok()?;
    let names = table(&[*door], today());
    while let Ok(e) = events.recv_async().await {
        if let ServiceEvent::ServiceResolved(s) = e
            && let (n, at) = read(&s)
            && names.contains_key(&n)
        {
            return Some(at);
        }
    }
    None
}

/// Announces this device and tells of every known one it finds.
pub(crate) async fn run(
    me: [u8; 32],
    port: u16,
    mut known: watch::Receiver<Vec<[u8; 32]>>,
    found: mpsc::Sender<([u8; 32], Vec<SocketAddr>)>,
) {
    let Some(daemon) = daemon() else { return };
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
                    ours.extend(announce(&daemon, &me, port, day));
                    names = table(&known.borrow_and_update(), day);
                }
            }
            r = known.changed() => {
                if r.is_err() {
                    let _ = daemon.shutdown();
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
