// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Messages as earlier versions wrote them. Every later version has to read them, and to read them with more behind them,
//! as a version that comes after it may send.
//!
//! They are in `old.txt`, one in each line, and those lines never change. If one can't be read any more, a type has changed
//! that older versions still use. See `warble_crypto::unpack_open` for how to add something. A new message gets a line of
//! its own: put a sample below, and run this with `WARBLE_WRITE=1`.

use std::fmt::Write;

use warble_crypto::hybrid::{Public, Seed};
use warble_crypto::unpack;
use warble_sync::log::What;
use warble_sync::members::{Act, Change, Icon, Kind};
use warble_sync::room::{Hello, Msg};

use super::*;
use crate::parts::{Item, Part, Parts, Shows};
use crate::wire::{Beat, InVoice, Signal};

const KEPT: &str = include_str!("old.txt");

/// Bytes with a long run of the same one written as `00*4627`.
fn short(b: &[u8]) -> String {
    let mut out = String::new();
    for run in b.chunk_by(|a, b| a == b) {
        match run.len() {
            n @ 0..5 => (0..n).for_each(|_| _ = write!(out, "{:02x}", run[0])),
            n => _ = write!(out, "{:02x}*{n} ", run[0]),
        }
    }
    out.trim_end().into()
}

fn long(s: &str) -> Vec<u8> {
    let mut out = vec![];
    for part in s.split(' ') {
        let (hex, n) = part.split_once('*').map_or((part, 1), |(h, n)| (h, n.parse().unwrap()));
        let mut all: Vec<u8> =
            (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        let last = all.pop().unwrap();
        out.append(&mut all);
        out.extend(std::iter::repeat_n(last, n));
    }
    out
}

/// Something of these lengths, without any real key in it.
fn blank<T: DeserializeOwned>(lengths: &[usize]) -> T {
    unpack(&lengths.iter().flat_map(|n| pack(&vec![0u8; *n])).collect::<Vec<_>>()).unwrap()
}

fn sig() -> Signature {
    blank(&[96, 4627])
}

fn key() -> Public {
    blank(&[97, 2592])
}

fn person() -> Person {
    Person { identity: key(), recovery: blank(&[97, 2592, 64]) }
}

fn signed<T>(what: T) -> Signed<T> {
    Signed { what, sig: sig() }
}

const ID: Hash = Hash([7; 48]);

fn here() -> Here {
    let direct =
        vec![([192, 0, 2, 1], 4000).into(), ("2001:db8::1".parse::<std::net::Ipv6Addr>().unwrap(), 4001).into()];
    Here {
        direct,
        relays: vec![warble_net::RelaySpec { url: "https://relay.example.org/".into(), cert: Some([1; 32]) }],
    }
}

fn card() -> Signed<DeviceCard> {
    let (there, inbox) = (vec![2; 64], vec![3; 1568]);
    signed(DeviceCard { person: ID, key: key(), address: [4; 32], there, inbox, made: 1_800_000_000_000, version: 1 })
}

fn named() -> Signed<Named> {
    let profile = Profile { name: "Alice".into(), face: Icon::Preset("cat".into()), nick: true };
    signed(Named { room: ID, by: ID, at: Moment { ms: 1_800_000_000_000, tick: 1 }, profile })
}

fn newcomer() -> Newcomer {
    Newcomer { person: person(), device: card(), invite: ID, made: 5, ticket: vec![5; 4627], consent: sig() }
}

fn changes() -> Vec<SignedChange> {
    let change = |act| {
        let (after, past) = (vec![ID], vec![]);
        let c = Change { room: ID, by: ID, after, epoch: ID, time: 5, ahead: 1, past, salt: [6; 16], act };
        SignedChange { change: Arc::new(c), sig: sig() }
    };
    let make = Act::Make { kind: Kind::Room, by: person(), device: card() };
    vec![change(make), change(Act::Join(Box::new(newcomer()))), change(Act::LetIn { who: ID, yes: true })]
}

fn welcome() -> Welcome {
    Welcome { changes: changes(), near: vec![(ID, here())], names: vec![named()] }
}

fn known() -> Known {
    Known { person: person(), card: card(), here: here() }
}

fn samples() -> Vec<(&'static str, Vec<u8>)> {
    let back = Back { person: person(), card: card(), proof: sig(), rooms: vec![ID], here: here() };
    let shows = Shows { invite: ID, device: ID, joined: changes(), proof: sig() };
    let greeting = Greeting::Room { state: State::Good, key: vec![8; 2592], proof: vec![9; 4627] };
    let asks = Asks {
        joining: Box::new(newcomer()),
        here: here(),
        not: Some((5, sig())),
        name: Some(Box::new(named())),
        proof: sig(),
    };
    let items = vec![Item::Change(ID, ID), Item::Name(ID)];
    let prove = Prove { person: person(), badge: signed(Badge { person: ID, key: key() }), proof: sig() };
    let secrets = Secrets { identity: Seed([0; 32]), backup: [0; 32], master: None };
    let bundle = Bundle { secrets, person: person(), copy: vec![10; 9], own: welcome() };
    let bot = BotAsks { machine: "Shelf".into(), person: person(), card: card(), yes: sig() };
    let gets = BotGets {
        name: "Bot".into(),
        owner: person(),
        card: signed(BotCard { owner: ID, bot: ID, made: 5 }),
        rooms: vec![welcome()],
        devices: vec![known()],
    };
    let hello = Hello {
        heads: vec![ID],
        line: vec![ID],
        was: vec![],
        links: vec![ID],
        rest: Some((ID, false)),
        notes: ID,
        first: true,
        asks: false,
        time: 5,
    };
    let voice = InVoice { call: ID, size: 2, side: "Side".into(), mute: true, since: 5, ..InVoice::default() };
    let beat = Beat { time: 5, status: "Hi".into(), voice: Some(voice), host: Some(ID), ..Beat::default() };
    let text = What::Say { text: "Hi".into(), re: Some(ID), files: vec![], preview: None, ask: None };
    let room_link = RoomLink {
        room: ID,
        name: "Lounge".into(),
        by: "Alice".into(),
        secret: [1; 32],
        until: 5,
        answer: [2; 32],
        here: here(),
        doors: vec![[3; 32]],
    };
    let dm_link = DmLink { who: ID, name: "Alice".into(), door: [3; 32], here: here() };
    vec![
        ("knock with an invite", pack(&Knock::Invite(ID))),
        ("knock with a message link", pack(&Knock::Person)),
        ("knock of a new device", pack(&Knock::Back(Box::new(back)))),
        ("knock with a code", pack(&Knock::Code)),
        ("knock for parts later", pack(&Knock::Able(ID))),
        ("knock for parts", pack(&Knock::Parts(Box::new(shows)))),
        ("greeting to nobody", pack(&Greeting::Unknown)),
        ("greeting", pack(&greeting)),
        ("asks", pack(&asks)),
        ("changes known", pack::<KnownChanges>(&vec![ID])),
        ("reply in", pack(&Reply::In(welcome()))),
        ("reply waits", pack(&Reply::Waits(vec!["Alice".into()]))),
        ("reply no", pack(&Reply::No(State::Expired))),
        ("reply parts", pack(&Reply::Parts(Box::new(Parts { items: items.clone(), newest: welcome() })))),
        ("wanted parts", pack(&items)),
        ("part", pack(&Part { changes: changes(), names: vec![named()], lacks: vec![ID] })),
        ("proof", pack(&prove)),
        ("letter", pack(&(prove, "Alice", "Hi"))),
        ("verdict waits", pack(&Verdict::Waits)),
        ("verdict full", pack(&Verdict::Full)),
        ("verdict yes", pack(&Verdict::Yes(Box::new(known())))),
        ("known", pack(&known())),
        ("rooms", pack(&vec![welcome()])),
        ("bundle", pack(&bundle)),
        ("new device", pack(&(card(), here(), "Shelf"))),
        ("bot asks", pack(&bot)),
        ("bot gets", pack(&gets)),
        ("wire hello", pack(&Wire::Room { room: ID, msg: Msg::Hello(hello) })),
        ("wire here", pack(&Wire::Here { here: here(), open: true })),
        ("wire found", pack(&Wire::Found { device: ID, here: here() })),
        ("wire start", pack(&Wire::Start(changes()))),
        ("wire tag", pack(&Wire::Tag([12; 32]))),
        ("wire has tag", pack(&Wire::HasTag)),
        ("wire names", pack(&Wire::NamesKnown(ID, vec![(5, Moment { ms: 5, tick: 1 })]))),
        ("signal beat", pack(&Signal::Beat(beat))),
        ("signal far", pack(&Signal::Far(vec![ID]))),
        ("link to a room", pack(&room_link)),
        ("link to a person", pack(&dm_link)),
        ("body", [&[11; 16][..], &pack(&text)].concat()),
    ]
}

/// Reads something as this version does, and gives what that comes to.
fn read(name: &str, b: &[u8]) -> Option<Vec<u8>> {
    fn of<T: Serialize + DeserializeOwned>(b: &[u8]) -> Option<Vec<u8>> {
        unpack_open::<T>(b).ok().map(|t| pack(&t))
    }
    match name.split(' ').next().unwrap() {
        "knock" => of::<Knock>(b),
        "greeting" => of::<Greeting>(b),
        "asks" => of::<Asks>(b),
        "changes" => of::<KnownChanges>(b),
        "reply" => of::<Reply>(b),
        "wanted" => of::<Vec<Item>>(b),
        "part" => of::<Part>(b),
        "proof" => of::<Prove>(b),
        "letter" => of::<(Prove, String, String)>(b),
        "verdict" => of::<Verdict>(b),
        "known" => of::<Known>(b),
        "rooms" => of::<Vec<Welcome>>(b),
        "bundle" => of::<Bundle>(b),
        "new" => of::<(Signed<DeviceCard>, Here, String)>(b),
        "bot" if name == "bot asks" => of::<BotAsks>(b),
        "bot" => of::<BotGets>(b),
        "wire" => of::<Wire>(b),
        "signal" => of::<Signal>(b),
        "link" if name == "link to a room" => of::<RoomLink>(b),
        "link" => of::<DmLink>(b),
        "body" => warble_sync::log::read_body(b).map(|w| [&b[..16], &pack(&w)].concat()),
        other => panic!("nobody reads {other}"),
    }
}

#[test]
fn messages_of_other_versions() {
    let kept: Vec<(&str, Vec<u8>)> =
        KEPT.lines().filter_map(|l| l.split_once(": ")).map(|(n, b)| (n, long(b))).collect();
    let new: Vec<_> = samples().into_iter().filter(|(n, _)| kept.iter().all(|(k, _)| k != n)).collect();
    if std::env::var_os("WARBLE_WRITE").is_some() {
        let new: String = new.iter().map(|(n, b)| format!("{n}: {}\n", short(b))).collect();
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doors/old.txt"), format!("{KEPT}{new}")).unwrap();
        return;
    }
    assert!(new.is_empty(), "{:?} isn't kept yet", new.iter().map(|n| n.0).collect::<Vec<_>>());
    for (name, b) in kept {
        assert!(read(name, &b).as_ref() == Some(&b), "an older version's {name:?} can't be read any more");
        let more = [&b[..], b"something new"].concat();
        assert!(read(name, &more).as_ref() == Some(&b), "a newer version's {name:?} can't be read");
        assert!(b.len() < 3 || read(name, &b[..b.len() - 1]).is_none(), "half of {name:?} counts");
    }
}
