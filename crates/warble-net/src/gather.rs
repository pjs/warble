// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The place in the DHT where the members of a big room find each other.
//!
//! Devices leave a record for each other in [`crate::names`], one for each pair. That takes minutes if many are away. So a
//! room with many devices also has one place for all of them. Whoever has no link in the room looks there, and adds
//! itself to what is there. One link is enough, because whoever is linked says who else is.
//!
//! The name of the place and the key to what is in it come from a secret that only the members have. What is there is only
//! a hint where to call. Every member can change it, so nothing rests on it, and who someone is shows on the link.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::Duration;

use ed25519_dalek::SigningKey;
use futures_util::StreamExt;
use n0_mainline::MutableItem;
use serde::{Deserialize, Serialize};
use tokio::time::timeout_at;
use tracing::debug;
use warble_crypto::{derive, pack, seal, unpack_open};

use crate::dht::{Dht, Turn};
use crate::meet::is_good;
use crate::names::{DAY, Names};
use crate::{Here, RelaySpec};

/// What is there always has the same length, which is that of the records for one other device. So it doesn't tell how many
/// are in it, or that it is for a room.
const LENGTH: usize = 512;
const ABOUT: &[u8] = b"warble gathering in the DHT";
/// How many addresses and relays of one device are there at most.
const MOST: usize = 3;
const RELAYS: usize = 1;
/// An entry that is older than this says nothing.
const OLD: Duration = Duration::from_secs(80 * 60);
/// When an entry that is still right is made anew.
const AGAIN: Duration = Duration::from_secs(25 * 60);
/// How long the DHT is waited for.
const WAIT: Duration = Duration::from_secs(6);
/// Two can write at the same moment, and then only one of them is there. So each looks again after this long.
const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 1000 });
const TRIES: u32 = 5;
/// How long after the first look it may take until this device knows where it can be reached.
const KNOWN: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 5 });
const RELAYED: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 2 });
/// How long before and after its day changes a place is looked at under both, in seconds.
const MIDNIGHT: u64 = 20 * 60;

/// The public half of a device's address key.
type Address = [u8; 32];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    device: Address,
    /// In seconds since 1970, by its own clock.
    at: u64,
    direct: Vec<SocketAddr>,
    relays: Vec<At>,
}

/// A relay, in few bytes if it is one that every copy of Warble knows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum At {
    Public([u8; 4]),
    Other(RelaySpec),
}

fn print(url: &str) -> [u8; 4] {
    derive(url.as_bytes(), b"", "warble public relay")
}

impl At {
    fn of(r: RelaySpec) -> Self {
        let public = crate::relay::address(&r.url).is_some_and(|u| crate::relay::is_public(&u));
        if public { Self::Public(print(&r.url)) } else { Self::Other(r) }
    }

    fn read(&self) -> Option<RelaySpec> {
        match self {
            Self::Public(p) => {
                let url = crate::relay::public().into_keys().map(|u| u.to_string()).find(|u| print(u) == *p)?;
                Some(RelaySpec { url, cert: None })
            }
            Self::Other(r) => Some(r.clone()),
        }
    }
}

impl Entry {
    fn here(&self) -> Here {
        Here { direct: self.direct.clone(), relays: self.relays.iter().filter_map(At::read).collect() }
    }
}

/// The place of a room on one day.
struct Spot {
    key: SigningKey,
    cover: [u8; 32],
}

impl Spot {
    fn new(secret: &[u8; 32], day: u64) -> Self {
        let of = |what| derive(secret, &day.to_be_bytes(), what);
        Self {
            key: SigningKey::from_bytes(&of("warble gathering in the dht")),
            cover: of("warble cover of a gathering in the dht"),
        }
    }

    fn name(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }

    fn read(&self, value: &[u8]) -> Vec<Entry> {
        let all = || {
            let full = seal::open(&self.cover, ABOUT, value).ok()?;
            let (n, rest) = full.split_first_chunk()?;
            unpack_open(rest.get(..usize::from(u16::from_be_bytes(*n)))?).ok()
        };
        all().unwrap_or_default()
    }

    /// As many of them as fit, the first ones first.
    fn write(&self, seq: i64, mut all: Vec<Entry>) -> MutableItem {
        let mut plain = pack(&all);
        while plain.len() > LENGTH - 2 {
            all.pop();
            plain = pack(&all);
        }
        let mut full = (plain.len() as u16).to_be_bytes().to_vec();
        full.append(&mut plain);
        full.resize(LENGTH, 0);
        MutableItem::new(&self.key, &seal::seal(&self.cover, ABOUT, &full), seq, None)
    }
}

/// Puts what is new into what is known. The newest entry of each device counts, and the newest come first. An entry from
/// the future is no better than one from now, because only a clock is wrong then.
fn merge(all: &mut Vec<Entry>, mut new: Vec<Entry>, now: u64) {
    for e in &mut new {
        e.at = e.at.min(now);
        // It is only a hint by someone in the room, and must not make others call just anywhere.
        e.direct.retain(is_good);
        e.direct.truncate(MOST);
        e.relays.truncate(RELAYS);
    }
    all.extend(new);
    all.sort_by_key(|e| std::cmp::Reverse(e.at));
    let mut seen = HashSet::new();
    all.retain(|e| seen.insert(e.device));
}

/// Who looks at the place of a room.
pub struct Visit {
    /// What only the members of the room have.
    pub secret: [u8; 32],
    /// Whether this device adds itself.
    pub shows: bool,
    /// Whether the room allows public relays.
    pub public: bool,
    /// It has no link in the room, and hasn't looked often yet.
    pub is_new: bool,
    /// The address keys of those who needn't be found there.
    pub linked: HashSet<Address>,
}

/// The day at a place, in seconds since 1970 by its own count. Not all rooms change at midnight.
fn time_at(secret: &[u8; 32], now: u64) -> u64 {
    let shift = u64::from_be_bytes(derive(secret, b"", "warble day of a gathering in the dht"));
    now + shift % DAY
}

/// Looks who is there, tells `found` about the others as they come in, and adds this device if it isn't there as it is
/// now. Someone who is new looks at the days around today as well, because clocks can be wrong. Returns whether it could
/// look.
pub(crate) async fn look(names: &Names, me: Address, v: &Visit, found: impl Fn(Vec<(Address, Here)>)) -> bool {
    let Some(dht) = names.dht() else { return false };
    let turn = if v.is_new { Turn::Now } else { Turn::Look };
    let begun = tokio::time::Instant::now();
    for n in 0..TRIES {
        let now = names.now().as_secs();
        let there = time_at(&v.secret, now);
        let today = there / DAY;
        let spot = Spot::new(&v.secret, today);
        let (seq, mut all) = read(&dht, &spot, turn, now, me, &found).await;
        if n == 0 {
            let near = [there.saturating_sub(MIDNIGHT) / DAY, (there + MIDNIGHT) / DAY];
            let mut others = near.to_vec();
            if v.is_new && all.is_empty() {
                others.extend([today - 1, today + 1]);
            }
            others.sort_unstable();
            others.dedup();
            for d in others.into_iter().filter(|d| *d != today) {
                let turn = if v.is_new { Turn::Soon } else { turn };
                read(&dht, &Spot::new(&v.secret, d), turn, now, me, &found).await;
            }
        }
        let useful = || {
            let mut here = names.here();
            if !v.public {
                here = here.without_public();
            }
            here.direct.retain(is_good);
            here
        };
        // Right after a start this device doesn't know yet where others can reach it, and a relay comes a little later than
        // the rest.
        let mut here = useful();
        while v.shows && begun.elapsed() < if here == Here::default() { KNOWN } else { RELAYED } {
            if !here.relays.is_empty() || !v.public && !here.direct.is_empty() {
                break;
            }
            tokio::time::sleep(KNOWN / 20).await;
            here = useful();
        }
        here.direct.truncate(MOST);
        here.relays.truncate(RELAYS);
        let is_empty = here == Here::default();
        let relays: Vec<_> = here.relays.into_iter().map(At::of).collect();
        let is_right = |e: &Entry| (&e.direct, &e.relays) == (&here.direct, &relays) && now - e.at < AGAIN.as_secs();
        if !v.shows || is_empty || all.iter().any(|e| e.device == me && is_right(e)) {
            break;
        }
        all.retain(|e| e.device != me && now - e.at < OLD.as_secs());
        // Whoever has no link to this device needs the room in there more.
        all.sort_by_key(|e| (v.linked.contains(&e.device), std::cmp::Reverse(e.at)));
        all.insert(0, Entry { device: me, at: now, direct: here.direct, relays });
        // No clock decides which one is the newest, or someone whose clock is wrong would be that all day.
        let Some(next) = seq.unwrap_or(0).checked_add(1) else { break };
        let turn = if v.is_new { turn } else { Turn::Leave };
        let done = dht.put_after(spot.write(next, all), seq.unwrap_or(0), turn).await;
        debug!("this device was added to a gathering: {done:?}");
        // Everyone who starts at the same moment would otherwise write again at the same moment.
        let more = u32::from(warble_crypto::random::<1>()[0]);
        let wait = SETTLE * more / 256;
        tokio::time::sleep(if done.is_ok() { SETTLE + wait } else { wait }).await;
    }
    true
}

/// Reads one place, and gives the highest number there and all entries, the newest first.
async fn read(
    dht: &Dht,
    spot: &Spot,
    turn: Turn,
    now: u64,
    me: Address,
    found: &impl Fn(Vec<(Address, Here)>),
) -> (Option<i64>, Vec<Entry>) {
    let (mut seq, mut all) = (None, vec![]);
    let until = tokio::time::Instant::now() + WAIT;
    let Ok(Some(mut items)) = timeout_at(until, dht.get(&spot.name(), turn)).await else { return (seq, all) };
    while let Ok(Some(i)) = timeout_at(until, items.next()).await {
        let before = all.clone();
        seq = seq.max(Some(i.seq()));
        merge(&mut all, spot.read(i.value()), now);
        let fresh = all.iter().filter(|e| e.device != me && !before.contains(e));
        let fresh: Vec<_> = fresh.map(|e| (e.device, e.here())).collect();
        if !fresh.is_empty() {
            found(fresh);
        }
    }
    debug!("{} are at a gathering", all.len());
    (seq, all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: u8, at: u64) -> Entry {
        Entry { device: [n; 32], at, direct: vec![([9, 9, 9, n], 7000).into()], relays: vec![] }
    }

    #[test]
    fn only_members_read_it_and_the_newest_fit() {
        let spot = Spot::new(&[1; 32], 20_000);
        let now = 20_000 * DAY;
        let mut all = vec![];
        merge(&mut all, (0..200).map(|n| entry(n, now - u64::from(n))).collect(), now);
        merge(&mut all, vec![entry(7, now + 1000), entry(8, now - 3 * 3600)], now);
        assert_eq!((all.len(), all[0].clone()), (200, entry(0, now)));
        assert_eq!(all[1], entry(7, now), "no better for being from the future");
        let item = spot.write(1, all.clone());
        let back = spot.read(item.value());
        assert!(back.len() >= 10, "{}", back.len());
        assert_eq!(back[..], all[..back.len()]);
        assert_eq!(spot.write(2, vec![]).value().len(), item.value().len());
        // Nobody can send the others to what runs at home, or to a well-known service.
        let mut bad = vec![];
        let at = |ip, port| Entry { direct: vec![(ip, port).into()], ..entry(1, now) };
        merge(&mut bad, vec![at([192, 168, 1, 1], 7000), Entry { device: [2; 32], ..at([9, 9, 9, 9], 53) }], now);
        assert!(bad.iter().all(|e| e.direct.is_empty()));
        // Another day or another secret is another place.
        for other in [Spot::new(&[1; 32], 20_001), Spot::new(&[2; 32], 20_000)] {
            assert_ne!(other.name(), spot.name());
            assert!(other.read(item.value()).is_empty());
        }
    }
}
