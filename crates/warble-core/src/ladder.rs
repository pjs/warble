// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How the members of a room find each other: through whoever they both know first, and at a relay only when there is no
//! other way.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use warble_crypto::{Hash, pack};
use warble_net::{Here, MemberRelay, RelaySpec, Way};

use crate::api::Event;
use crate::node::{FEW, Node, Place, clock};
use crate::wire::Wire;

const LOOK: Duration = Duration::from_secs(5);
/// How often to see whether the relay of a room is back.
const BACK: Duration = Duration::from_secs(60);
/// For how long two who met at a door wait at a relay for each other.
const CAME: Duration = Duration::from_secs(20);
const DAY: i64 = 86_400_000;
/// So many devices tell at once where a new one is. The others do it this much later, if it still helps.
const TELLERS: usize = 4;
const LATER: Duration = Duration::from_secs(4);

#[derive(Default)]
pub struct Ladder {
    /// Someone came straight to this device over the internet since it came online.
    pub open: bool,
    relay: Option<MemberRelay>,
    /// How much went over it until when, if there is a limit.
    carried: Option<(u64, Instant)>,
    starting: bool,
    looked: Option<Instant>,
    /// Which relays this device waits at now, and whether the public ones too.
    at: (Vec<RelaySpec>, bool),
    /// Since when none of the relays that rooms have of their own let this device in.
    shut: Option<Instant>,
    /// Which ones those were, once the public relays stand in for them, and when they were last asked.
    stand_in: Option<(Vec<RelaySpec>, Instant)>,
    /// Since when this device has had no link at all.
    alone: Option<Instant>,
    /// The room that someone last came into through a door, and when. Until they are linked, both wait at a relay.
    came: Option<(Hash, Instant)>,
    /// Which device is to hear where another one is, and when, unless the two have found each other by then.
    news: HashMap<(Hash, Hash), Instant>,
}

impl Node {
    /// The relay that this device runs for its rooms, for the others.
    pub fn relay_specs(&self) -> Vec<RelaySpec> {
        let Some(r) = &self.ladder.relay else { return vec![] };
        r.specs(self.net.own_ips().into_iter().filter(|ip| !warble_net::is_private(*ip)))
    }

    /// Tells the others where this device is. Someone who was removed may still be linked, but doesn't learn it.
    pub fn say_where(&self, only: Option<&Hash>) {
        let w = Wire::Here { here: self.here(), open: self.ladder.open };
        // To someone who is called with old keys, this would be where the device is that they belonged to.
        for l in self.net.links().into_iter().filter(|l| !l.is_former()) {
            let d = l.device();
            if only.is_none_or(|o| *o == d) && self.known.get(&d).is_some_and(|k| k.dial) {
                l.send(pack(&w));
            }
        }
    }

    /// Whether two devices may know where the other one is: they have a room or a chat in common.
    fn belong(&self, a: &Hash, b: &Hash) -> bool {
        self.places.values().any(|p| {
            let l = p.room.list();
            l.device(a).is_some() && l.device(b).is_some()
        })
    }

    /// Tells a new link where everyone else is, and everyone else where it is.
    ///
    /// In a big room all the others would do the same at that moment, and most of it about devices that are linked already.
    /// So only a few do it at once, and everyone else looks later whether it is still of use.
    pub fn introduce(&mut self, d: &Hash) {
        if let Some(l) = self.net.link(d)
            && l.is_unasked()
            && matches!(l.way(), Way::Direct | Way::DirectV6)
            && !self.ladder.open
        {
            self.ladder.open = true;
            self.beat_soon();
        }
        if self.net.link(d).is_some_and(|l| l.is_relayed()) {
            self.ladder.looked = None;
        }
        self.say_where(Some(d));
        self.say_seen(d);
        for l in self.net.links() {
            let other = l.device();
            if other != *d && self.belong(d, &other) {
                self.bring_together(&other, d);
                self.bring_together(d, &other);
            }
        }
    }

    /// Tells one device soon where another is.
    fn bring_together(&mut self, to: &Hash, device: &Hash) {
        let links = self.net.links();
        if links.len() <= FEW {
            return self.point_to(to, device);
        }
        let mix = |a: &Hash| -> [u8; 32] { std::array::from_fn(|i| a.0[i] ^ device.0[i]) };
        let mine = mix(&self.me.device);
        let before = links.iter().map(warble_net::Link::device).filter(|l| l != device && mix(l) < mine).count();
        let wait = if before < TELLERS { Duration::ZERO } else { LATER };
        self.ladder.news.entry((*to, *device)).or_insert_with(|| Instant::now() + wait);
    }

    /// Tells what is due, all of it together, so that it takes few packets.
    fn tell_news(&mut self) {
        let now = Instant::now();
        let mut due: Vec<(Hash, Hash)> = vec![];
        self.ladder.news.retain(|k, t| {
            let is_due = *t <= now;
            if is_due {
                due.push(*k);
            }
            !is_due
        });
        due.sort_unstable();
        for (to, device) in due {
            let is_linked = |p: &Place| p.room.has_link(&to, &device) || p.room.has_link(&device, &to);
            if self.net.link(&to).is_some()
                && self.net.link(&device).is_some()
                && self.belong(&to, &device)
                && !self.places.values().any(is_linked)
            {
                self.point_to(&to, &device);
            }
        }
    }

    /// Tells a device at which address this one sees it, as nothing else may do that.
    pub fn say_seen(&self, d: &Hash) {
        if let Some(a) = self.net.link(d).and_then(|l| l.seen_at()).filter(|a| !warble_net::is_private(a.ip())) {
            let here = Here { direct: vec![a], relays: vec![] };
            self.send(d, &Wire::Found { device: *d, here });
        }
    }

    /// Tells one device where another is, as this one sees it.
    fn point_to(&self, to: &Hash, device: &Hash) {
        let mut here = self.heard.get(device).map(|h| h.here.clone()).unwrap_or_default();
        if let Some(a) = self.net.link(device).and_then(|l| l.seen_at()) {
            here.direct.retain(|x| *x != a);
            here.direct.insert(0, a);
        }
        if !here.direct.is_empty() || !here.relays.is_empty() {
            self.send(to, &Wire::Found { device: *device, here });
        }
    }

    pub fn on_here(&mut self, d: &Hash, here: Here, open: bool) {
        let h = self.heard.entry(*d).or_default();
        h.open = open;
        if h.here == here {
            return;
        }
        h.here = here.clone();
        let _ = self.store.set(&format!("at {}", d.hex()), &here);
        self.friend_is_somewhere(d);
        self.net.hint(d, here);
        for l in self.net.links() {
            let other = l.device();
            if other != *d && self.belong(d, &other) {
                self.bring_together(&other, d);
            }
        }
    }

    pub fn on_found(&mut self, from: &Hash, device: &Hash, here: Here) {
        if *device == self.me.device {
            here.direct.first().into_iter().for_each(|a| self.net.seen_from(from, *a));
        } else if self.known.contains_key(device) && self.belong(from, device) {
            self.net.found(device, here);
        }
    }

    /// Whoever has a link to someone else is there, so this device goes on trying to reach them.
    pub fn say_who_is_about(&self) {
        let is_with_others =
            |d: &&Hash| self.net.link(d).is_none() && self.places.values().any(|p| p.room.between(d).next().is_some());
        self.net.set_wanted(self.calls.with_me());
        self.net.set_about(self.known.keys().filter(is_with_others).copied().collect());
        self.net.set_lost(self.lost_ones());
    }

    /// The devices that may know only old keys of this one, while nobody is linked who could tell them about the new ones.
    fn lost_ones(&self) -> HashSet<Hash> {
        let mut lost: HashSet<Hash> = self.net.former_devices().into_iter().collect();
        if !lost.is_empty() {
            for (_, p) in self.places.iter().filter(|(r, _)| !self.linked_in(r).is_empty()) {
                p.room.list().devices().for_each(|(d, _)| _ = lost.remove(d));
            }
        }
        lost
    }

    /// Tries the places where devices were last time.
    pub fn old_places(&self) {
        for d in self.known.keys() {
            if self.net.link(d).is_none()
                && let Ok(Some(h)) = self.store.get::<Here>(&format!("at {}", d.hex()))
            {
                self.net.hint(d, h);
            }
        }
    }

    /// Who passes things on to a device that this one has no link to, and how long it takes to reach them.
    pub fn via(&self, d: &Hash) -> Option<(Hash, u32)> {
        let mut all: Vec<Hash> = self.places.values().flat_map(|p| p.room.between(d).copied()).collect();
        all.retain(|f| self.net.link(f).is_some_and(|l| !l.is_silent()));
        // Asked once for each, because a link can change in the middle of it, and then there is no right order.
        all.sort_by_cached_key(|f| (self.net.link(f).map(|l| (l.is_relayed(), l.rtt())), *f));
        let f = all.first()?;
        let ms = self.net.link(f).map_or(0, |l| l.rtt().as_millis() as u32).max(1);
        Some((self.known.get(f)?.person, ms))
    }

    /// The relays that a room has of its own: the one in its settings, and the ones that members run.
    pub fn relays_of(&self, room: &Hash) -> Vec<RelaySpec> {
        let Some(p) = self.places.get(room) else { return vec![] };
        let set = &p.room.list().settings.relay;
        let mut out = vec![];
        if warble_net::is_address(set) {
            out.push(RelaySpec { url: set.clone(), cert: None });
        }
        out.extend(p.beats.values().flat_map(|(b, _)| b.relays.iter().cloned()));
        out.truncate(4);
        out
    }

    /// The relays for someone who isn't in the room yet, besides the public ones. Those that members run let in nobody but
    /// members.
    pub fn relays_for_strangers(&self, room: &Hash) -> Vec<RelaySpec> {
        let set = self.list(room).map(|l| l.settings.relay.clone()).unwrap_or_default();
        if warble_net::is_address(&set) { vec![RelaySpec { url: set, cert: None }] } else { vec![] }
    }

    /// Tries a relay that someone typed in the settings of a room.
    pub fn test_relay(&self, url: String) {
        let (net, out) = (self.net.clone(), self.out.clone());
        tokio::spawn(async move {
            let works = net.answers(RelaySpec { url, cert: None }).await;
            let _ = out.send(Event::RelayWorks(works));
        });
    }

    /// Whether a room lets its members use the public relays. A direct message always does.
    pub fn may_use_public(&self, room: &Hash) -> bool {
        self.outside && self.list(room).is_some_and(|l| l.is_direct() || l.settings.relays)
    }

    pub fn ladder_tick(&mut self) {
        self.tell_news();
        if self.ladder.looked.is_some_and(|t| t.elapsed() < LOOK) {
            return;
        }
        self.ladder.looked = Some(Instant::now());
        self.run_relay();
        let want = self.where_to_wait();
        self.look_for_own();
        if want != self.ladder.at {
            self.ladder.at = want.clone();
            let net = self.net.clone();
            let jobs = self.jobs.clone();
            tokio::spawn(async move {
                net.wait_at(&want.0, want.1).await;
                jobs.run(|n| n.say_where(None));
            });
        }
    }

    /// Someone has just come into a room through a door. Neither of the two knows yet whether there is a straight way to the
    /// other one, so they meet at a relay at once, if the room allows that.
    pub fn meet_at_relay(&mut self, room: &Hash) {
        self.ladder.came = Some((*room, Instant::now()));
        self.ladder.looked = None;
        self.ladder_tick();
    }

    /// Someone has to wait at a relay only while nobody in a room can be reached from outside, so that whoever comes
    /// online finds the way in.
    fn where_to_wait(&mut self) -> (Vec<RelaySpec>, bool) {
        let links: HashSet<Hash> = self.net.links().iter().map(warble_net::Link::device).collect();
        let near: HashSet<Hash> = links.iter().filter(|d| !self.is_beside(d)).copied().collect();
        if near.is_empty() {
            self.ladder.alone.get_or_insert_with(Instant::now);
        } else {
            self.ladder.alone = None;
        }
        // A few seconds, because the local network and the last known addresses are faster than any relay.
        let alone = self.ladder.alone.is_some_and(|t| t.elapsed() > Duration::from_secs(4));
        let mut specs: Vec<RelaySpec> = vec![];
        let came = self.ladder.came.filter(|(_, t)| t.elapsed() < CAME).map(|(r, _)| r);
        let (mut public, mut spare) = (false, false);
        for (id, p) in &self.places {
            let list = p.room.list();
            let others = list.devices().filter(|(d, _)| **d != self.me.device && !self.is_beside(d)).count();
            // Whoever is on their way into a direct chat isn't listed there yet.
            if others == 0 && !list.is_direct() || !p.room.is_member(&self.me) {
                continue;
            }
            // A device without any link stays where the next friend looks for it.
            if came != Some(*id) && !(near.is_empty() && alone || !near.is_empty() && self.is_my_turn(id, &near)) {
                continue;
            }
            let own = self.relays_of(id);
            let may = self.may_use_public(id);
            public |= own.is_empty() && may;
            spare |= !own.is_empty() && may;
            for r in own {
                if !specs.contains(&r) {
                    specs.push(r);
                }
            }
        }
        public |= self.needs_public(spare, &specs);
        // Someone who is linked only over a relay needs it to stay.
        public |= self.ladder.at.1 && self.net.links().iter().any(warble_net::Link::is_relayed);
        // Both wait there, whoever's turn it is, because it tells them their addresses outside. As long as one of the two
        // doesn't know its own, they get no straight link.
        for r in self.net.relays_in_use() {
            if !specs.contains(&r) {
                specs.push(r);
            }
        }
        specs.sort_by(|a, b| a.url.cmp(&b.url));
        (specs, public)
    }

    /// Whether the public relays have to stand in for those that rooms have of their own, because none of them has let this
    /// device in for a while. Only rooms that allow the public ones count, which `spare` says.
    fn needs_public(&mut self, spare: bool, own: &[RelaySpec]) -> bool {
        let mut own = own.to_vec();
        own.sort_by(|a, b| a.url.cmp(&b.url));
        // Others are tried first again.
        self.ladder.stand_in.take_if(|(was, _)| !spare || *was != own);
        if self.ladder.stand_in.is_some() {
            return true;
        }
        if !spare || self.net.is_at_relay() {
            self.ladder.shut = None;
            return false;
        }
        let now = Instant::now();
        let since = *self.ladder.shut.get_or_insert(self.ladder.looked.unwrap_or(now));
        if since.elapsed() < LOOK {
            return false;
        }
        tracing::info!("no relay of a room answers, so the public ones stand in");
        self.ladder.stand_in = Some((own, now));
        true
    }

    /// Goes back to the relays of the rooms once one of them answers. Those that members run don't let in someone under
    /// another name, but they are gone from the list soon after such a member is.
    fn look_for_own(&mut self) {
        let Some((own, asked)) = self.ladder.stand_in.as_mut().filter(|(_, t)| t.elapsed() >= BACK) else { return };
        *asked = Instant::now();
        for r in own.iter().filter(|r| r.cert.is_none()).cloned() {
            let (net, jobs) = (self.net.clone(), self.jobs.clone());
            tokio::spawn(async move {
                if net.answers(r).await {
                    jobs.run(|n| (n.ladder.stand_in, n.ladder.shut) = (None, None));
                }
            });
        }
    }

    /// Every app works out the same order from the member list and the date, so nobody holds on to the job.
    fn is_my_turn(&self, room: &Hash, near: &HashSet<Hash>) -> bool {
        let p = &self.places[room];
        let list = p.room.list();
        let around: Vec<Hash> = list.devices().map(|(d, _)| *d).filter(|d| near.contains(d)).collect();
        if around.is_empty() {
            // The others of this room are all away, so it is this device that they will look for.
            return true;
        }
        if self.ladder.open || around.iter().any(|d| self.heard.get(d).is_some_and(|h| h.open)) {
            return false;
        }
        let day = clock().div_euclid(DAY);
        let turn = |d: &Hash| Hash::of("warble turn", &[&room.0, &d.0, &day.to_be_bytes()]);
        let mine = turn(&self.me.device);
        let before = around.iter().filter(|d| turn(d) < mine).count();
        before < if list.members.len() > 2 { 2 } else { 1 }
    }

    /// A device that can be reached from outside runs a relay for its rooms.
    fn run_relay(&mut self) {
        let global = self.net.own_ips().into_iter().any(|ip| !warble_net::is_private(ip));
        let bot_alone = self.account.bot.is_some() && !self.bots.hosted;
        let on = !self.is_asleep();
        let want = on && self.outside && self.helps.forward && global && (self.ladder.open || bot_alone);
        let most = Some(self.helps.most).filter(|m| *m > 0);
        // One without a limit can't get one later, and the other way round.
        let fits = self.ladder.relay.as_ref().is_none_or(|r| r.is_limited() == most.is_some());
        if want && self.ladder.relay.is_none() && !self.ladder.starting {
            self.ladder.starting = true;
            // Where the port for links is set by hand, it is the only one that others can reach, so the relay takes the
            // same number. The one is for UDP and the other for TCP.
            let last = || self.store.get("relay port").ok().flatten().unwrap_or(0);
            let port = if self.port == 0 { last() } else { self.port };
            let jobs = self.jobs.clone();
            tokio::spawn(async move {
                let r = MemberRelay::start_with(port, most).await;
                jobs.run(|n| {
                    n.ladder.starting = false;
                    match r {
                        Ok(r) => {
                            let _ = n.store.set("relay port", &r.port);
                            n.ladder.relay = Some(r);
                            n.beat_soon();
                        }
                        Err(e) => tracing::warn!("the relay for friends couldn't start: {e}"),
                    }
                });
            });
        } else if !(want && fits)
            && let Some(r) = self.ladder.relay.take()
        {
            tokio::spawn(r.stop());
            self.beat_soon();
        }
        if let Some(r) = &self.ladder.relay {
            r.allow(self.known.values().filter(|k| !k.shut).map(|k| k.card.address));
        }
    }

    /// Sets how much the relay may send to others, in kbps. Returns how much it was since the last time.
    pub fn limit_relay(&mut self, most: u32) -> u32 {
        let Some(r) = self.ladder.relay.as_ref().filter(|r| r.is_limited()) else {
            self.ladder.carried = None;
            return 0;
        };
        r.set_most(most);
        let (sent, now) = (r.sent(), Instant::now());
        let (before, since) = self.ladder.carried.replace((sent, now)).unwrap_or((sent, now));
        (sent.saturating_sub(before) * 8 / (now.duration_since(since).as_millis() as u64).max(1)) as u32
    }

    pub async fn stop_relay(&mut self) {
        if let Some(r) = self.ladder.relay.take() {
            r.stop().await;
        }
    }
}
