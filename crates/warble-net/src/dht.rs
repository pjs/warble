// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Asking the DHT, without asking too much.
//!
//! Every node that is asked takes a place in the table of the router at home, and someone in big rooms knows hundreds of
//! devices that are away. So a lookup here asks few nodes at a time, and begins at those that were near the last time. All
//! packets count towards one limit, whatever the number of rooms, friends and invites, and nothing is sent without it.
//!
//! Only the socket comes from [`n0_mainline`]. It knows no nodes, so it asks nothing on its own.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ed25519_dalek::{Signature, VerifyingKey};
use futures_util::stream::Stream;
use n0_mainline::{DatagramHook, MutableItem};
use tokio::sync::{Notify, OnceCell, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::debug;
use warble_crypto::random;

use crate::bencode::{Dict, Write};

type Id = [u8; 20];

/// Where to begin when no node is known.
pub(crate) const HOSTS: [&str; 4] =
    ["router.bittorrent.com:6881", "dht.transmissionbt.com:6881", "dht.libtorrent.org:25401", "relay.pkarr.org:6881"];
/// How long it takes at least until their names are looked up again.
const RESOLVE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });
/// So many nodes say where they see this device, and two have to agree.
const VOTES: usize = 9;
/// How many of the nearest nodes have to answer until a lookup is done.
const NEAR: usize = 8;
/// The same for a lookup that only reads, as a record is at [`KEEP`] nodes, and for a door that looks at the same place
/// again and again.
const NEAR_TO_READ: usize = 5;
const NEAR_AT_DOOR: usize = 4;
/// How many nodes keep a record.
const KEEP: usize = 10;
/// How many are asked at once, and at a door.
const AT_ONCE: usize = 3;
const AT_ONCE_AT_DOOR: usize = 16;
/// How many packets a lookup sends at most, whatever the nodes say.
const MOST: usize = 60;
/// How long a node has to answer until another one is asked as well, and until it isn't waited for any more.
const SLOW: Duration = Duration::from_millis(600);
const GONE: Duration = Duration::from_millis(2500);
/// For how long the nodes near a name are remembered, and how long one of them takes what it gave a token for.
const REMEMBER: Duration = Duration::from_secs(60 * 60);
const TOKEN: Duration = Duration::from_secs(4 * 60);
/// How long a node that didn't answer isn't asked again, and how many of those are remembered.
const FORGET: Duration = Duration::from_secs(5 * 60);
const GONE_MOST: usize = 4000;
/// How many nodes are remembered, and the nodes near how many names.
const NODES: usize = 600;
const NAMES: usize = 1000;
/// How long one of many waits behind those who come first.
const PATIENT: Duration = Duration::from_secs(60);
/// What the numbers of our questions begin with. Those of [`n0_mainline`] are shorter.
const OURS: [u8; 2] = *b"wb";

/// How soon something has to be known.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Turn {
    /// Someone stands at a door.
    Now,
    /// A door whose link is new looks whether someone is there.
    LookNow,
    /// Any other door does.
    Look,
    /// Someone who may well be online is looked for.
    Soon,
    /// Something is left for them. Whoever was there before is found without that.
    Leave,
    /// One of very many.
    Later,
}

impl Turn {
    fn looks(self) -> bool {
        matches!(self, Self::LookNow | Self::Look)
    }

    /// How many lookups may run for this to begin. Those of doors that look only count among themselves.
    fn among(self) -> usize {
        match self {
            Self::Now => 12,
            Self::LookNow | Self::Look => 3,
            Self::Soon => 8,
            Self::Leave => 5,
            Self::Later => 2,
        }
    }

    /// How many packets have to be left over for others.
    fn keep(self) -> f32 {
        match self {
            Self::Now | Self::LookNow | Self::Look => 0.0,
            Self::Soon => 60.0,
            Self::Leave => 150.0,
            Self::Later => 250.0,
        }
    }
}

/// So many packets that are left, and how many more there are each second.
struct Store {
    left: f32,
    most: f32,
    more: f32,
    at: Instant,
}

impl Store {
    fn new(most: f32, more: f32) -> Self {
        Self { left: most, most, more, at: Instant::now() }
    }

    /// How long it takes until there is one, if `keep` have to be left.
    fn wait(&mut self, now: Instant, keep: f32) -> Option<Duration> {
        self.left = (self.left + (now - self.at).as_secs_f32() * self.more).min(self.most);
        self.at = now;
        let short = keep + 1.0 - self.left;
        (short > 0.0).then(|| Duration::from_secs_f32(short / self.more) + Duration::from_millis(1))
    }
}

/// What may be sent.
struct Limit {
    /// In one second.
    now: Store,
    /// For finding others, over minutes.
    find: Store,
    /// The same for doors that look. Many open invites must not keep this device from finding anyone.
    look: Store,
}

impl Limit {
    /// Takes one packet, or says how long to wait.
    fn take(&mut self, turn: Turn, now: Instant) -> Option<Duration> {
        let long = if turn.looks() { &mut self.look } else { &mut self.find };
        // Nobody else takes the last ones from someone who waits at a door.
        let keep = if turn == Turn::Now { 0.0 } else { self.now.most / 2.0 };
        let wait = self.now.wait(now, keep).max(long.wait(now, turn.keep()));
        if wait.is_none() {
            self.now.left -= 1.0;
            long.left -= 1.0;
        }
        wait
    }
}

/// A node, and when it last answered.
#[derive(Clone, Copy)]
struct Node {
    at: SocketAddrV4,
    seen: Instant,
}

/// One that is near a name.
#[derive(Clone)]
struct Holder {
    id: Id,
    at: SocketAddrV4,
    /// What it wants to see before it keeps something, and when it said so.
    token: Option<(Vec<u8>, Instant)>,
    /// The number of the record that it had then.
    seq: Option<i64>,
}

struct Asked {
    of: SocketAddrV4,
    to: oneshot::Sender<Answer>,
}

/// What a node said.
struct Answer {
    id: Id,
    nodes: Vec<(Id, SocketAddrV4)>,
    token: Option<Vec<u8>>,
    item: Option<([u8; 32], i64, [u8; 64], Vec<u8>)>,
    error: Option<i64>,
    /// Where the node sees this device.
    seen: Option<SocketAddrV4>,
}

struct State {
    going: usize,
    /// The same for doors that look.
    looking: usize,
    /// How many wait for a place, by their turn.
    waiting: [usize; 6],
    limit: Limit,
    asked: HashMap<[u8; 6], Asked>,
    nodes: HashMap<Id, Node>,
    /// Those that didn't answer, and when. Others go on naming them for a long time.
    gone: HashMap<SocketAddrV4, Instant>,
    near: HashMap<Id, (Instant, Vec<Holder>)>,
    /// The nodes that the hosts are, and when their names were looked up.
    first: (Option<Instant>, Vec<SocketAddrV4>),
    votes: VecDeque<SocketAddrV4>,
}

struct Shared {
    dht: n0_mainline::Dht,
    hosts: Vec<String>,
    /// What this device calls itself there. It is another one each time.
    me: Id,
    state: Mutex<State>,
    free: Notify,
    hooked: OnceCell<()>,
}

/// The DHT, as far as Warble uses it.
#[derive(Clone)]
pub(crate) struct Dht(Arc<Shared>);

/// The place of a lookup that runs.
struct Place(Arc<Shared>, Turn);

impl Drop for Place {
    fn drop(&mut self) {
        *self.0.state().going(self.1) -= 1;
        self.0.free.notify_waiters();
    }
}

/// Someone who waits for a place.
struct Waits<'a>(&'a Shared, Turn);

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.state().waiting[self.1 as usize] -= 1;
        self.0.free.notify_waiters();
    }
}

/// Why something couldn't be left.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotLeft {
    /// There is something newer already.
    Old,
    Nobody,
}

fn far(a: &Id, b: &Id) -> Id {
    std::array::from_fn(|i| a[i] ^ b[i])
}

/// Whether a node may be asked. Anyone can name any address, and nothing at home must be called because of that.
fn may_ask(a: &SocketAddrV4) -> bool {
    let ip = *a.ip();
    let here = crate::only_dht() || cfg!(test);
    a.port() != 0
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_broadcast()
        // Providers and some private networks use these, so they may belong to someone's own devices.
        && !(ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
        && (here || !(ip.is_documentation() || crate::is_private(ip.into())))
}

fn read_address(b: &[u8; 6]) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(b[0], b[1], b[2], b[3]), u16::from_be_bytes([b[4], b[5]]))
}

fn read_nodes(b: &[u8]) -> Vec<(Id, SocketAddrV4)> {
    let (all, _) = b.as_chunks::<26>();
    let one = |n: &[u8; 26]| {
        let (id, at) = n.split_at(20);
        (id.try_into().expect("it is that long"), read_address(at.try_into().expect("so is this")))
    };
    all.iter().take(8).map(one).filter(|(_, a)| may_ask(a)).collect()
}

fn read(m: &Dict<'_>) -> Option<Answer> {
    let seen = m.array::<6>(b"ip").map(|a| read_address(&a)).filter(may_ask);
    if let Some(e) = m.first_number(b"e") {
        return Some(Answer { id: [0; 20], nodes: vec![], token: None, item: None, error: Some(e), seen });
    }
    let r = m.dict(b"r")?;
    let item = || Some((r.array(b"k")?, r.number(b"seq")?, r.array(b"sig")?, r.bytes(b"v")?.to_vec()));
    Some(Answer {
        id: r.array(b"id")?,
        nodes: r.bytes(b"nodes").map(read_nodes).unwrap_or_default(),
        token: r.bytes(b"token").filter(|t| t.len() <= 64).map(<[u8]>::to_vec),
        item: item(),
        error: None,
        seen,
    })
}

/// A record that really is under this name.
fn checked(name: &[u8; 32], (key, seq, sig, value): ([u8; 32], i64, [u8; 64], Vec<u8>)) -> Option<MutableItem> {
    if key != *name || value.len() > 1000 {
        return None;
    }
    let mut signed = format!("3:seqi{seq}e1:v{}:", value.len()).into_bytes();
    signed.extend_from_slice(&value);
    VerifyingKey::from_bytes(name).ok()?.verify_strict(&signed, &Signature::from_bytes(&sig)).ok()?;
    Some(MutableItem::new_signed_unchecked(key, sig, &value, seq, None))
}

/// Those a lookup knows of, by how far they are from the target.
struct Around {
    target: Id,
    all: BTreeMap<Id, (Holder, Is)>,
    /// One device can say that it is many nodes.
    places: HashSet<Ipv4Addr>,
    gone: HashSet<SocketAddrV4>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Is {
    New,
    Asked,
    Slow,
    Here,
    Gone,
}

impl Around {
    fn new(target: Id) -> Self {
        Self { target, all: BTreeMap::new(), places: HashSet::new(), gone: HashSet::new() }
    }

    fn add(&mut self, id: Id, at: SocketAddrV4) {
        let far = far(&id, &self.target);
        if !self.gone.contains(&at)
            && !self.all.contains_key(&far)
            && (self.places.insert(*at.ip()) || at.ip().is_loopback())
        {
            self.all.insert(far, (Holder { id, at, token: None, seq: None }, Is::New));
        }
    }

    /// The nearest ones. Many nodes are gone, so whoever is slow isn't waited for, and counts if it answers in time.
    fn nearest(&self, near: usize) -> impl Iterator<Item = (&Id, &(Holder, Is))> {
        self.all.iter().filter(|(_, n)| !matches!(n.1, Is::Gone | Is::Slow)).take(near)
    }

    /// The next one to ask, if one of the nearest wasn't yet.
    fn next(&self, near: usize) -> Option<Id> {
        self.nearest(near).find(|(_, n)| n.1 == Is::New).map(|(far, _)| *far)
    }

    fn is_done(&self, near: usize) -> bool {
        self.nearest(near).all(|(_, n)| n.1 == Is::Here)
    }
}

impl State {
    fn going(&mut self, turn: Turn) -> &mut usize {
        if turn.looks() { &mut self.looking } else { &mut self.going }
    }

    /// Whether something may begin now. Nothing waits for doors that look, because there can be many of them.
    fn is_free(&mut self, turn: Turn) -> bool {
        let all = [Turn::Now, Turn::LookNow, Turn::Look, Turn::Soon, Turn::Leave];
        let first = all.iter().any(|t| *t < turn && t.looks() == turn.looks() && self.waiting[*t as usize] > 0);
        *self.going(turn) < turn.among() && !first
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("nobody panics here")
    }

    /// What a node answered to one of our questions.
    fn hear(&self, b: &[u8], from: SocketAddrV4) -> bool {
        let Some(m) = Dict::read(b) else { return false };
        let Some(turn) = m.array::<6>(b"t").filter(|t| t.starts_with(&OURS)) else { return false };
        let mut s = self.state();
        // Nobody else can end the wait for it.
        if s.asked.get(&turn).is_some_and(|a| a.of == from)
            && let Some(a) = s.asked.remove(&turn)
            && let Some(r) = read(&m)
        {
            if let Some(at) = r.seen {
                s.votes.push_back(at);
                if s.votes.len() > VOTES {
                    s.votes.pop_front();
                }
            }
            let _ = a.to.send(r);
        }
        true
    }

    async fn place(self: &Arc<Self>, turn: Turn) -> Place {
        let begun = Instant::now();
        self.state().waiting[turn as usize] += 1;
        let _waits = Waits(self, turn);
        loop {
            let free = self.free.notified();
            tokio::pin!(free);
            free.as_mut().enable();
            {
                let mut s = self.state();
                // Friends who are away for long must not keep everyone else waiting forever.
                let most = if turn.looks() { turn.among() } else { Turn::Soon.among() };
                let long = begun.elapsed() > PATIENT && *s.going(turn) < most;
                if s.is_free(turn) || long {
                    *s.going(turn) += 1;
                    return Place(self.clone(), turn);
                }
            }
            let _ = timeout(PATIENT, free).await;
        }
    }

    /// Asks a node something, once that may be sent.
    async fn ask(&self, turn: Turn, at: SocketAddrV4, what: &str, about: Write) -> Option<oneshot::Receiver<Answer>> {
        loop {
            let Some(wait) = self.state().limit.take(turn, Instant::now()) else { break };
            tokio::time::sleep(wait).await;
        }
        let number: [u8; 4] = random();
        let t: [u8; 6] = std::array::from_fn(|i| if i < 2 { OURS[i] } else { number[i - 2] });
        let (to, answer) = oneshot::channel();
        {
            let mut s = self.state();
            s.asked.retain(|_, a| !a.to.is_closed());
            s.asked.insert(t, Asked { of: at, to });
        }
        // It only asks and never answers, so nobody has to remember it.
        let m =
            Write::new().dict("a", about).bytes("q", what.as_bytes()).number("ro", 1).bytes("t", &t).bytes("y", b"q");
        self.dht.send_datagram(m.end(), at).await.ok()?;
        Some(answer)
    }

    /// The nodes to begin with.
    fn begin(&self, target: &Id) -> Around {
        let mut all = Around::new(*target);
        {
            let mut s = self.state();
            s.gone.retain(|_, t| t.elapsed() < FORGET);
            all.gone = s.gone.keys().copied().collect();
            s.near.retain(|_, n| n.0.elapsed() < REMEMBER);
            s.near.get(target).into_iter().flat_map(|n| &n.1).for_each(|h| all.add(h.id, h.at));
            let mut known: Vec<_> = s.nodes.iter().map(|(id, n)| (far(id, target), *id, n.at)).collect();
            known.sort_unstable_by_key(|n| n.0);
            known.into_iter().take(NEAR).for_each(|n| all.add(n.1, n.2));
        }
        if all.all.len() < NEAR {
            // Those come without their ids. As long as nothing is known about them, they count as far away.
            let some = self.state().first.1.clone();
            for (i, at) in some.into_iter().enumerate() {
                let mut id = target.map(|b| !b);
                id[19] ^= i as u8;
                all.add(id, at);
            }
        }
        all
    }

    /// Asks nodes that are closer and closer to a name. Records go `to` whoever wants them. Gives those that are near.
    async fn seek(
        self: &Arc<Self>,
        name: &[u8; 32],
        target: Id,
        turn: Turn,
        to: &mpsc::UnboundedSender<MutableItem>,
    ) -> Vec<Holder> {
        let mut all = self.begin(&target);
        let (near, at_once) = match turn {
            Turn::LookNow | Turn::Look => (NEAR_AT_DOOR, AT_ONCE),
            Turn::Now => (NEAR, AT_ONCE_AT_DOOR),
            Turn::Soon => (NEAR_TO_READ, AT_ONCE),
            _ => (NEAR, AT_ONCE),
        };
        let (mut sent, mut quick, mut gone, mut asked) = (0, 0, vec![], HashMap::new());
        let mut going: JoinSet<(Id, Option<Answer>)> = JoinSet::new();
        let (slow, mut is_slow) = mpsc::unbounded_channel();
        loop {
            while quick < at_once
                && sent < MOST
                && let Some(far) = all.next(near)
            {
                let n = all.all.get_mut(&far).expect("it was just found");
                n.1 = Is::Asked;
                (sent, quick) = (sent + 1, quick + 1);
                let (me, at, slow) = (self.clone(), n.0.at, slow.clone());
                asked.insert(far, at);
                going.spawn(async move {
                    let about = Write::new().bytes("id", &me.me).bytes("target", &target);
                    let Some(answer) = me.ask(turn, at, "get", about).await else { return (far, None) };
                    tokio::pin!(answer);
                    if let Ok(a) = timeout(SLOW, &mut answer).await {
                        return (far, a.ok());
                    }
                    let _ = slow.send(far);
                    (far, timeout(GONE - SLOW, answer).await.ok().and_then(Result::ok))
                });
            }
            if all.is_done(near) {
                break;
            }
            tokio::select! {
                Some(far) = is_slow.recv() => {
                    if let Some(n) = all.all.get_mut(&far).filter(|n| n.1 == Is::Asked) {
                        n.1 = Is::Slow;
                        quick -= 1;
                    }
                }
                r = going.join_next() => {
                    let Some(Ok((far, answer))) = r else { break };
                    let n = all.all.get_mut(&far).expect("nobody is taken out");
                    quick -= usize::from(n.1 == Is::Asked);
                    let Some(a) = answer.filter(|a| a.error.is_none()) else {
                        n.1 = Is::Gone;
                        gone.push(n.0.at);
                        let id = n.0.id;
                        self.state().nodes.remove(&id);
                        continue;
                    };
                    let at = n.0.at;
                    let real = self::far(&a.id, &target);
                    if real != far {
                        // It was one without an id, or it has another one now.
                        all.all.remove(&far);
                    }
                    let token = a.token.map(|t| (t, Instant::now()));
                    let item = a.item.and_then(|i| checked(name, i));
                    let seq = item.as_ref().map(MutableItem::seq);
                    all.all.insert(real, (Holder { id: a.id, at, token, seq }, Is::Here));
                    self.met(a.id, at);
                    for (id, at) in a.nodes {
                        all.add(id, at);
                    }
                    if let Some(i) = item {
                        let _ = to.send(i);
                    }
                }
            }
        }
        let near: Vec<_> = all.all.into_values().filter(|n| n.1 == Is::Here).map(|n| n.0).take(KEEP + 4).collect();
        debug!("a lookup in the DHT asked {sent} nodes, and {} near it answered", near.len());
        if !near.is_empty() {
            let mut s = self.state();
            if s.near.len() >= NAMES
                && let Some(old) = s.near.iter().min_by_key(|n| n.1.0).map(|n| *n.0)
            {
                s.near.remove(&old);
            }
            s.near.insert(target, (Instant::now(), near.clone()));
            drop(s);
            // If nobody had answered, it would only say that this device is offline. Some still have time to.
            let me = self.clone();
            tokio::spawn(async move {
                while let Some(r) = going.join_next().await {
                    if let Ok((far, None)) = r {
                        gone.extend(asked.get(&far));
                    }
                }
                let mut s = me.state();
                for at in gone {
                    if s.gone.len() < GONE_MOST {
                        s.gone.insert(at, Instant::now());
                    }
                }
            });
        } else if sent > 0 {
            // A network with a sign-in page gives its own address for every name until someone has signed in.
            self.state().first.1.clear();
        }
        near
    }

    fn met(&self, id: Id, at: SocketAddrV4) {
        let mut s = self.state();
        s.nodes.insert(id, Node { at, seen: Instant::now() });
        if s.nodes.len() > NODES
            && let Some(old) = s.nodes.iter().min_by_key(|n| n.1.seen).map(|n| *n.0)
        {
            s.nodes.remove(&old);
        }
    }

    /// Those near a name that take something without being asked again.
    fn ready(&self, target: &Id) -> Vec<Holder> {
        let s = self.state();
        let all = s.near.get(target).into_iter().flat_map(|n| &n.1);
        all.filter(|h| h.token.as_ref().is_some_and(|t| t.1.elapsed() < TOKEN)).cloned().collect()
    }

    async fn leave(self: &Arc<Self>, item: &MutableItem, after: Option<i64>, turn: Turn) -> Result<(), NotLeft> {
        let target = *item.target().as_bytes();
        let mut near = self.ready(&target);
        if near.len() < NEAR {
            let (to, mut found) = mpsc::unbounded_channel();
            near = self.seek(item.key(), target, turn, &to).await;
            drop(to);
            while let Some(i) = found.recv().await {
                if i.seq() > item.seq() {
                    return Err(NotLeft::Old);
                }
            }
        }
        let mut going = JoinSet::new();
        for h in near.into_iter().filter(|h| h.token.is_some()).take(KEEP) {
            let (me, item) = (self.clone(), item.clone());
            going.spawn(async move {
                let token = h.token.map(|t| t.0).unwrap_or_default();
                // Not all of them have the same one. One that is newer than what was read must stay.
                let last = after.and_then(|n| Some(h.seq?.min(n)));
                let about = last.map_or_else(Write::new, |n| Write::new().number("cas", n));
                let about = about
                    .bytes("id", &me.me)
                    .bytes("k", item.key())
                    .number("seq", item.seq())
                    .bytes("sig", item.signature())
                    .bytes("token", &token)
                    .bytes("v", item.value());
                let answer = me.ask(turn, h.at, "put", about).await?;
                timeout(GONE, answer).await.ok()?.ok()
            });
        }
        let (mut done, mut old) = (0, 0);
        while let Some(r) = going.join_next().await {
            match r.ok().flatten().map(|a| a.error) {
                Some(None) => done += 1,
                Some(Some(301 | 302)) => old += 1,
                _ => {}
            }
        }
        if old > done {
            return Err(NotLeft::Old);
        }
        if done == 0 {
            // They may have forgotten the token, or be gone.
            self.state().near.remove(&target);
            return Err(NotLeft::Nobody);
        }
        Ok(())
    }
}

impl Dht {
    /// Begins at these hosts.
    pub fn new(hosts: Vec<String>) -> std::io::Result<Self> {
        Self::with(
            hosts,
            Limit { now: Store::new(20.0, 110.0), find: Store::new(700.0, 8.0), look: Store::new(60.0, 3.0) },
        )
    }

    /// Without a limit, for tests that ask much at once.
    #[cfg(test)]
    pub fn free(hosts: Vec<String>) -> Self {
        let much = || Store::new(1e6, 1e6);
        Self::with(hosts, Limit { now: much(), find: much(), look: much() }).unwrap()
    }

    fn with(hosts: Vec<String>, limit: Limit) -> std::io::Result<Self> {
        // Any free port. By itself it takes one that is known for BitTorrent, which some networks block.
        let dht = n0_mainline::Dht::builder().no_bootstrap().port(0).build()?;
        let state = State {
            going: 0,
            looking: 0,
            waiting: [0; 6],
            limit,
            asked: HashMap::new(),
            nodes: HashMap::new(),
            gone: HashMap::new(),
            near: HashMap::new(),
            first: (None, vec![]),
            votes: VecDeque::new(),
        };
        let (state, free) = (Mutex::new(state), Notify::new());
        let s = Self(Arc::new(Shared { dht, hosts, me: random(), state, free, hooked: OnceCell::new() }));
        // Whoever is near this device's own name tells where it is seen, and is a good start for the first lookups.
        let weak = Arc::downgrade(&s.0);
        tokio::spawn(async move {
            let Some(me) = weak.upgrade() else { return };
            if Self(me.clone()).ready().await.is_some() {
                let place = me.place(Turn::Now).await;
                me.seek(&[0; 32], me.me, Turn::Now, &mpsc::unbounded_channel().0).await;
                drop(place);
            }
        });
        Ok(s)
    }

    /// Waits until it can be asked.
    async fn ready(&self) -> Option<()> {
        let s = &self.0;
        let hook = async || {
            let me = Arc::downgrade(s);
            let hook = DatagramHook::new(move |b, from| me.upgrade().is_some_and(|s| s.hear(b, from)));
            s.dht.set_datagram_hook(Some(hook)).await
        };
        s.hooked.get_or_try_init(hook).await.ok()?;
        for _ in 0..200 {
            let again = {
                let mut all = s.state();
                if all.nodes.len() >= NEAR || !all.first.1.is_empty() {
                    return Some(());
                }
                let again = all.first.0.is_none_or(|t| t.elapsed() > RESOLVE);
                if again {
                    all.first.0 = Some(Instant::now());
                }
                again
            };
            if again {
                // This takes half a minute when no name server answers.
                for h in s.hosts.clone() {
                    let me = s.clone();
                    tokio::spawn(async move {
                        let Ok(at) = tokio::net::lookup_host(h).await else { return };
                        let at = at.filter_map(|a| if let SocketAddr::V4(a) = a { Some(a) } else { None });
                        me.state().first.1.extend(at.filter(may_ask).take(2));
                    });
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        None
    }

    /// What is there under a name, as it comes in. Nothing is asked before its turn, or if this is dropped by then.
    pub async fn get(&self, name: &[u8; 32], turn: Turn) -> Option<impl Stream<Item = MutableItem> + Send + use<>> {
        self.ready().await?;
        let place = self.0.place(turn).await;
        let (to, mut all) = mpsc::unbounded_channel();
        let (me, name) = (self.0.clone(), *name);
        let target = *MutableItem::target_from_key(&name, None).as_bytes();
        // What it learns on the way is of use even if nobody waits for it any more.
        tokio::spawn(async move {
            me.seek(&name, target, turn, &to).await;
            drop(place);
        });
        Some(futures_util::stream::poll_fn(move |cx| all.poll_recv(cx)))
    }

    /// Leaves something there.
    pub async fn put(&self, item: MutableItem, turn: Turn) -> Result<(), NotLeft> {
        self.put_over(item, None, turn).await
    }

    /// The same, but only where the one that is there has this number. So nothing gets lost that someone else has left since.
    pub async fn put_after(&self, item: MutableItem, after: i64, turn: Turn) -> Result<(), NotLeft> {
        self.put_over(item, Some(after), turn).await
    }

    async fn put_over(&self, item: MutableItem, after: Option<i64>, turn: Turn) -> Result<(), NotLeft> {
        self.ready().await.ok_or(NotLeft::Nobody)?;
        let place = self.0.place(turn).await;
        let me = self.0.clone();
        let done = tokio::spawn(async move {
            let r = me.leave(&item, after, turn).await;
            drop(place);
            r
        });
        done.await.unwrap_or(Err(NotLeft::Nobody))
    }

    /// Waits until something else may be sent to a node, because that counts as well.
    pub async fn may_send(&self) {
        loop {
            let Some(wait) = self.0.state().limit.take(Turn::Now, Instant::now()) else { return };
            tokio::time::sleep(wait).await;
        }
    }

    /// The port that the DHT uses here, and where its nodes see that.
    pub async fn seen(&self) -> Option<(u16, SocketAddrV4)> {
        let own = self.0.dht.info().await.ok()?.local_addr().port();
        let s = self.0.state();
        // One alone may be wrong, and after a change of networks the newest count.
        let agree = |a: &&SocketAddrV4| s.votes.iter().filter(|b| b == a).count() > s.votes.len() / 3;
        let at = s.votes.iter().rev().filter(agree).find(|a| s.votes.iter().filter(|b| b == a).count() > 1)?;
        Some((own, *at))
    }

    /// Nodes that answered lately.
    pub fn nodes(&self) -> Vec<SocketAddrV4> {
        self.0.state().nodes.values().map(|n| n.at).collect()
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;

    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_hosts_are_forgotten() {
        let net = n0_mainline::Testnet::new(10).await.unwrap();
        let dht = Dht::free(net.bootstrap.clone());
        // As if the names had led to a sign-in page.
        let nobody = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        {
            let mut s = dht.0.state();
            s.first = (Some(Instant::now()), vec![SocketAddrV4::new([127, 0, 0, 1].into(), nobody)]);
            s.nodes.clear();
        }
        let found = async {
            while dht.nodes().len() < 5 {
                if let Some(all) = dht.get(&random(), Turn::Soon).await {
                    all.collect::<Vec<_>>().await;
                }
            }
        };
        timeout(Duration::from_secs(20), found).await.expect("the right ones are asked again");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn whoever_is_gone_is_asked_once() {
        let net = n0_mainline::Testnet::new(10).await.unwrap();
        let dht = Dht::free(net.bootstrap.clone());
        let nobody = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        nobody.set_nonblocking(true).unwrap();
        let SocketAddr::V4(at) = nobody.local_addr().unwrap() else { unreachable!() };
        let name = random();
        let id = *MutableItem::target_from_key(&name, None).as_bytes();
        let look = async || dht.get(&name, Turn::Look).await.unwrap().collect::<Vec<_>>().await;
        look().await;
        let asked = || std::iter::from_fn(|| nobody.recv(&mut [0; 1500]).ok()).count();
        // Everyone says that it is the nearest one.
        let say = || _ = dht.0.state().nodes.insert(id, Node { at, seen: Instant::now() });
        say();
        look().await;
        tokio::time::sleep(GONE).await;
        assert!(asked() > 0);
        say();
        look().await;
        assert_eq!(asked(), 0);
    }

    #[test]
    fn doors_that_look_hold_nobody_up() {
        let mut s = State {
            going: 0,
            looking: Turn::Look.among(),
            waiting: [0, 1, 40, 0, 0, 0],
            limit: Limit { now: Store::new(1.0, 1.0), find: Store::new(1.0, 1.0), look: Store::new(1.0, 1.0) },
            asked: HashMap::new(),
            nodes: HashMap::new(),
            gone: HashMap::new(),
            near: HashMap::new(),
            first: (None, vec![]),
            votes: VecDeque::new(),
        };
        assert!(s.is_free(Turn::Soon) && !s.is_free(Turn::Look));
        s.looking = 0;
        assert!(s.is_free(Turn::LookNow) && !s.is_free(Turn::Look), "new links come first");
    }
}
