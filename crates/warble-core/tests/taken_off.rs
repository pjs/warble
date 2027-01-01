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
use warble_sync::log::{Moment, Named, Profile};
use warble_sync::members::Icon;
use warble_sync::store::Store;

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
        Event::DmLink(l) => Some(l.clone()),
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
