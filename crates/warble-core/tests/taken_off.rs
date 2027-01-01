// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What counts of what a device says, before and after its person took it off the list.

mod common;

use std::time::Duration;

use common::{Pc, link};
use serde::{Deserialize, Serialize};
use warble_core::{Cmd, Event};
use warble_crypto::hybrid::{Key, Public, Seed, Use};
use warble_crypto::identity::Person;
use warble_crypto::{Hash, pack, unpack_open};
use warble_net::{Event as Heard, Finder, Here, Incoming, Link, Net, Options, Peer};
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::log::{Moment, Named, Profile, What};
use warble_sync::members::Icon;
use warble_sync::store::{OpKind, Store};

/// The parts of an account, in the order they are stored.
type Account =
    (Person, Seed, Vec<u8>, [u8; 32], Signed<DeviceCard>, Signed<(Hash, Public)>, Vec<u8>, Hash, Option<Hash>);

/// What two linked devices say to each other, as far as it is needed here, each at its place.
#[derive(Deserialize, Serialize)]
enum Wire {
    Room,
    Here,
    Found,
    Unknown,
    Start,
    Call,
    Copies(Hash, Vec<u64>),
    WantCopy(Hash, u64),
    Copy,
    Keeps(Vec<(String, Moment, Option<Vec<u8>>)>),
    Hold,
    Held,
    Bot,
    Names(Hash, Vec<Signed<Named>>),
}

fn open(dir: &std::path::Path) -> Store {
    Store::open(&dir.join("warble.db"), &[7; 32]).unwrap()
}

fn pause(s: u64) {
    std::thread::sleep(Duration::from_secs(s));
}

/// The card of a device, and where it is.
fn card(p: Pc) -> (DeviceCard, Pc) {
    let (name, dir) = p.off();
    let a: Account = open(&dir).get("account").unwrap().unwrap();
    (a.4.what, Pc::at(&name, dir))
}

/// A device without the app behind it, so that a test can say anything in its place.
struct Bare {
    rt: tokio::runtime::Runtime,
    net: Net,
    incoming: Incoming,
    key: Key,
    device: Hash,
}

impl Bare {
    /// Starts with the keys of a device, and without listening to anyone.
    fn new(dir: &std::path::Path, whom: &[&DeviceCard]) -> Self {
        let s = open(dir);
        let a: Account = s.get("account").unwrap().unwrap();
        let (key, device) = (Key::from_seed(&a.1), a.4.what.id());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let o = Options { address: a.3, device, key: Key::from_seed(&a.1), port: 0, outside: false };
        let (net, incoming) = rt.block_on(Net::start(o)).unwrap();
        let peer = |c: &&DeviceCard| Peer {
            device: c.id(),
            key: c.key.clone(),
            address: c.address,
            dial: true,
            close: true,
            seen: 0,
            public: false,
            ties: Finder::new(&[1; 32], b"").ties(&c.id(), b"", None, false),
        };
        let _in = rt.enter();
        net.set_peers(whom.iter().map(peer).collect());
        for c in whom {
            let at: Here = s.get(&format!("at {}", c.id().hex())).unwrap().expect("they have met");
            net.hint(&c.id(), at);
        }
        drop(_in);
        Self { rt, net, incoming, key, device }
    }

    fn link(&self, d: &Hash) -> Link {
        for _ in 0..200 {
            if let Some(l) = self.net.link(d) {
                return l;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("there is no link");
    }

    fn say(&self, to: &Hash, w: &Wire) {
        self.link(to).send(pack(w));
    }

    /// Everything that a device says within a few seconds, by the number of its kind.
    fn hears(&mut self, from: &Hash) -> Vec<Vec<u8>> {
        let Self { rt, incoming, .. } = self;
        let mut all = vec![];
        rt.block_on(async {
            let end = tokio::time::sleep(Duration::from_secs(4));
            tokio::pin!(end);
            loop {
                tokio::select! {
                    () = &mut end => return,
                    e = incoming.events.recv() => match e {
                        Some(Heard::Message(d, b)) if d == *from => all.push(b),
                        Some(_) => {}
                        None => return,
                    },
                }
            }
        });
        all
    }
}

fn later() -> Moment {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    Moment { ms: now, tick: 0 }
}

#[test]
fn a_device_that_was_taken_off_changes_nothing() {
    common::log();
    let (mut ann, mut ben) = (Pc::person("Ann"), Pc::person("Ben"));
    let room = ann.make_room("Lounge");
    ben.join(&ann.invite(room, true));
    let mut laptop = link(&mut ann, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    let (friend, id, device) = (ben.id(), ann.id(), laptop.me.as_ref().unwrap().device);
    laptop.until("it knows him", |p| p.people.get(&friend).is_some_and(|b| b.online));
    let (pc, mut ann) = card(ann);
    let (his, mut ben) = card(ben);
    laptop.until("both are back", |p| p.people.get(&friend).is_some_and(|b| b.online));
    pause(3);
    let (_, dir) = laptop.off();
    ann.send(Cmd::RemoveDevice(device));
    ann.until("one device is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    ann.say(room, "without the laptop");
    ben.reads(room, "without the laptop");
    pause(2);

    let mut bare = Bare::new(&dir, &[&pc, &his]);
    assert_eq!(bare.device, device);
    bare.link(&his.id());
    bare.link(&pc.id());
    let offers = bare.hears(&his.id());
    assert!(!offers.iter().any(|b| matches!(unpack_open::<Wire>(b), Ok(Wire::Copies(..)))), "he offers no copies");
    let me = pack(&("Another", Icon::Letter));
    let keeps = vec![
        ("me".to_owned(), later(), Some(me)),
        (format!("left/{}", room.hex()), later(), Some(pack(&later().ms))),
        (format!("block/{}", friend.hex()), later(), Some(pack(&true))),
    ];
    bare.say(&pc.id(), &Wire::Keeps(keeps));
    let n = Named {
        room,
        by: device,
        at: later(),
        profile: Profile { name: "Another".into(), face: Icon::Letter, nick: false },
    };
    let names = vec![Signed::new(&bare.key, Use::Name, n)];
    bare.say(&his.id(), &Wire::Names(room, names.clone()));
    bare.say(&pc.id(), &Wire::Names(room, names));
    let (name, folder) = ann.off();
    let number: u64 = open(&folder).get("copy number").unwrap().unwrap();
    let mut ann = Pc::at(&name, folder);
    bare.say(&his.id(), &Wire::WantCopy(id, number));
    let got = bare.hears(&his.id());
    assert!(!got.iter().any(|b| b.first() == Some(&8)), "he gives no copy");

    ann.until("the room is still there", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    ann.say(room, "still me");
    ben.reads(room, "still me");
    ann.see();
    assert_eq!(ann.me.as_ref().unwrap().name, "Ann");
    assert!(!ann.people[&friend].blocked);
    assert_eq!(ben.people[&id].name, "Ann");
}

/// It isn't let in anywhere else either, as far as the one at the door knows that it was taken off.
#[test]
fn a_device_that_was_taken_off_finds_no_open_door() {
    common::log();
    let (mut ann, mut ben) = (Pc::person("Ann"), Pc::person("Ben"));
    let room = ann.make_room("Lounge");
    ben.join(&ann.invite(room, true));
    let laptop = link(&mut ann, "Laptop");
    let device = laptop.me.as_ref().unwrap().device;
    let (_, dir) = laptop.off();
    ann.send(Cmd::RemoveDevice(device));
    ann.until("one device is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    ann.say(room, "without the laptop");
    ben.reads(room, "without the laptop");
    let den = ben.make_room("Den");
    let invite = ben.invite(den, true);
    ben.send(Cmd::MyLink);
    let to_him = ben.hear("his link", |e| match e {
        Event::DmLink(l) => l.clone(),
        _ => None,
    });
    drop(ann.off());

    // Without the room they share, nobody tells it that it was taken off.
    let s = open(&dir);
    let (n, _) = s.rooms().unwrap().into_iter().find(|(_, id)| *id == room).unwrap();
    s.drop_room(n).unwrap();
    drop(s);
    let laptop = Pc::at("Laptop", dir);
    laptop.send(Cmd::Join { link: invite, name: None });
    laptop.send(Cmd::Knock { link: to_him, text: "hello".into() });
    pause(10);
    ben.see();
    assert_eq!(ben.rooms[&den].members.len(), 1);
    assert!(ben.requests.is_empty());
}

/// The same, but it isn't someone else who uses the old key. An old copy of the files is simply opened once more.
#[test]
fn an_old_copy_of_a_device_that_was_taken_off_stays_out() {
    common::log();
    let (mut ann, mut ben) = (Pc::person("Ann"), Pc::person("Ben"));
    let room = ann.make_room("Lounge");
    ben.join(&ann.invite(room, true));
    let mut laptop = link(&mut ann, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.say(room, "one");
    ann.reads(room, "one");
    pause(3);
    let first = laptop.me.as_ref().unwrap().device;
    let (name, dir) = laptop.off();
    let copies = ["first", "second"].map(common::folder);
    copies.iter().for_each(|c| common::copy(&dir, c));
    let [then, later] = copies;
    let laptop = Pc::at(&name, dir);
    laptop.say(room, "two");
    for p in [&mut ann, &mut ben] {
        p.reads(room, "two");
    }
    drop(laptop.off());
    let mut laptop = Pc::at(&name, then);
    laptop.within(60, "it has a new key", |p| p.me.as_ref().is_some_and(|m| m.device != first));
    let second = laptop.me.as_ref().unwrap().device;
    let has = |p: &Pc, d| p.me.as_ref().unwrap().devices.iter().any(|x| x.id == d);
    ann.within(30, "only the new one is there", |p| has(p, second) && !has(p, first));
    drop(laptop.off());
    ann.send(Cmd::RemoveDevice(second));
    ann.until("one device is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    pause(2);

    let mut laptop = Pc::at(&name, later);
    laptop.within(60, "it is signed out", |p| p.fresh);
    ann.say(room, "without the laptop");
    ben.reads(room, "without the laptop");
    pause(3);
    ann.see();
    laptop.see();
    assert!(laptop.msg(room, "without the laptop").is_none());
    assert_eq!(ann.me.as_ref().unwrap().devices.len(), 1);
}

/// A device that hasn't heard yet that another one was taken off believes it. Nothing is lost by that, and once it hears of
/// it, the room is back.
#[test]
fn a_room_deleted_by_a_device_that_was_taken_off_comes_back() {
    common::log();
    let (mut ann, mut ben) = (Pc::person("Ann"), Pc::person("Ben"));
    let room = ann.make_room("Lounge");
    ben.join(&ann.invite(room, true));
    ben.say(room, "an old story");
    let mut tower = link(&mut ann, "Tower");
    let words = {
        ann.send(Cmd::LinkOther);
        ann.hear("a code", |e| match e {
            Event::Linking(warble_core::api::Linking::Code { words, .. }) => Some(words.join(" ")),
            _ => None,
        })
    };
    let laptop = link_third(&mut ann, &words);
    let device = laptop.me.as_ref().unwrap().device;
    tower.reads(room, "an old story");
    tower.until("all three are there", |p| p.me.as_ref().unwrap().devices.len() == 3);
    pause(3);
    let (his, mut tower) = card(tower);
    tower.until("it is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    pause(5);
    let (_, dir) = laptop.off();
    let tower = tower.off();

    ann.send(Cmd::RemoveDevice(device));
    ann.until("two devices are left", |p| p.me.as_ref().unwrap().devices.len() == 2);
    ann.say(room, "without the laptop");
    ben.reads(room, "without the laptop");
    pause(3);
    let (ann, ben) = (ann.off(), ben.off());

    let mut tower = Pc::at(&tower.0, tower.1);
    let bare = Bare::new(&dir, &[&his]);
    bare.link(&his.id());
    pause(2);
    let left = vec![(format!("left/{}", room.hex()), later(), Some(pack(&later().ms)))];
    bare.say(&his.id(), &Wire::Keeps(left));
    tower.until("the room is gone", |p| !p.rooms.contains_key(&room));
    drop(bare);

    let mut ann = Pc::at(&ann.0, ann.1);
    tower.within(100, "the room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    tower.reads(room, "an old story");
    let mut ben = Pc::at(&ben.0, ben.1);
    tower.say(room, "nothing happened");
    ben.reads(room, "nothing happened");
    // The other one may have heard of it from here, and has it back as well.
    ann.within(30, "it has the room", |p| p.msg(room, "nothing happened").is_some());
    ann.reads(room, "an old story");
    let (_, folder) = tower.off();
    assert!(!folder.join("put-away").read_dir().is_ok_and(|mut d| d.next().is_some()), "nothing is left of it");
}

/// The key that a person's devices share, as far as one of them knows.
fn ring(dir: &std::path::Path) -> Vec<u8> {
    let s = open(dir);
    let a: Account = s.get("account").unwrap().unwrap();
    let (n, _) = s.rooms().unwrap().into_iter().find(|(_, id)| *id == a.7).unwrap();
    let all = s.of_kind(n, OpKind::Keep).unwrap().into_iter();
    let rings = all.filter_map(|o| match o.what {
        Some(What::Keep { name, value: Some(v) }) if name == "ring" => Some((o.link.at, v)),
        _ => None,
    });
    rings.max().expect("there is one").1
}

/// What is left of a room that an own device deleted: where it is, its key, by whom, where they said so, when, and whether it
/// comes back.
type Away = (String, [u8; 32], Hash, Option<u64>, i64, bool);

/// A person's devices share a new key once one of them is off, also if Warble is closed right away. And what the device
/// deleted while it still belonged stays deleted.
#[test]
fn what_a_device_did_before_it_was_taken_off_counts() {
    common::log();
    let mut ann = Pc::person("Ann");
    let (room, other) = (ann.make_room("Lounge"), ann.make_room("Den"));
    let mut laptop = link(&mut ann, "Laptop");
    laptop.until("it has both", |p| [room, other].iter().all(|r| p.rooms.get(r).is_some_and(|r| r.ready)));
    laptop.send(Cmd::DeleteRoom(room));
    ann.until("it is gone here, too", |p| !p.rooms.contains_key(&room));
    pause(3);
    let device = laptop.me.as_ref().unwrap().device;
    let (_, dir) = laptop.off();
    ann.send(Cmd::RemoveDevice(device));
    ann.until("one device is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    let mut ann = ann.again();
    ann.until("the other room is there", |p| p.rooms.get(&other).is_some_and(|r| r.ready));
    pause(5);
    ann.see();
    assert!(!ann.rooms.contains_key(&room));
    let (name, folder) = ann.off();
    assert_ne!(ring(&dir), ring(&folder));

    // A week later, nothing is left.
    let s = open(&folder);
    let (key, mut a) = s.all::<Away>("put away ").unwrap().into_iter().next().expect("it is put away");
    a.4 -= 8 * 86_400_000;
    s.set(&format!("put away {}", key.trim_start_matches("put away ")), &a).unwrap();
    drop(s);
    let mut ann = Pc::at(&name, folder);
    ann.until("the other room is there", |p| p.rooms.get(&other).is_some_and(|r| r.ready));
    pause(3);
    ann.see();
    assert!(!ann.rooms.contains_key(&room));
    let (_, folder) = ann.off();
    assert!(open(&folder).all::<Away>("put away ").unwrap().is_empty());
    assert!(!folder.join("put-away").join(a.0).exists());
}

/// Links a third device. The helper for two counts them.
fn link_third(old: &mut Pc, words: &str) -> Pc {
    use warble_core::api::Linking;
    let mut new = Pc::new("Laptop");
    new.until("nobody is here", |p| p.fresh);
    new.send(Cmd::LinkHere(words.to_owned()));
    let digits = new.hear("six digits", |e| match e {
        Event::Linking(Linking::Show(d)) => Some(d.clone()),
        _ => None,
    });
    old.hear("the other device is there", |e| matches!(e, Event::Linking(Linking::Digits)).then_some(()));
    old.send(Cmd::LinkDigits(digits));
    old.hear("it is linked", |e| matches!(e, Event::Linking(Linking::Done(_))).then_some(()));
    new.until("all three are there", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 3));
    new
}

/// A device can go on with a new key by itself. If it is taken off after that, its old key says nothing any more either.
#[test]
fn the_old_key_of_a_device_that_was_taken_off_changes_nothing() {
    common::log();
    let (mut ann, mut ben) = (Pc::person("Ann"), Pc::person("Ben"));
    let room = ann.make_room("Lounge");
    ben.join(&ann.invite(room, true));
    let mut laptop = link(&mut ann, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    let (pc, mut ann) = card(ann);
    laptop.say(room, "one");
    ann.reads(room, "one");
    pause(3);
    // An old copy of its files is put back, so it goes on with a new key.
    let first = laptop.me.as_ref().unwrap().device;
    let (name, dir) = laptop.off();
    let old = common::folder("old");
    common::copy(&dir, &old);
    let laptop = Pc::at(&name, dir.clone());
    laptop.say(room, "two");
    ann.reads(room, "two");
    ben.reads(room, "two");
    drop(laptop.off());
    let mut laptop = Pc::at(&name, old);
    laptop.within(60, "it has a new key", |p| p.me.as_ref().is_some_and(|m| m.device != first));
    let second = laptop.me.as_ref().unwrap().device;
    let has = |p: &Pc, d| p.me.as_ref().unwrap().devices.iter().any(|x| x.id == d);
    ann.within(30, "only the new one is there", |p| has(p, second) && !has(p, first));
    drop(laptop.off());
    ann.send(Cmd::RemoveDevice(second));
    ann.until("one device is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    pause(2);

    let bare = Bare::new(&dir, &[&pc]);
    assert_eq!(bare.device, first);
    bare.link(&pc.id());
    let keeps = vec![
        ("me".to_owned(), later(), Some(pack(&("Another", Icon::Letter)))),
        (format!("left/{}", room.hex()), later(), Some(pack(&later().ms))),
    ];
    bare.say(&pc.id(), &Wire::Keeps(keeps));
    pause(5);
    ann.see();
    assert!(ann.rooms.contains_key(&room));
    assert_eq!(ann.me.as_ref().unwrap().name, "Ann");
}
