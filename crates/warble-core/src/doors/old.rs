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
use warble_sync::call::CallMsg;
use warble_sync::cards::DeviceGone;
use warble_sync::log::{Ask, Contact, Field, FieldKind, FileKind, FileRef, Given, Item as Op, Link, Preview, What};
use warble_sync::members::{Act, Change, Icon, InviteCard, Kind, Last, Reset, Role, Setting};
use warble_sync::room::{Commit, Hello, History, Live, Msg, Note, Stretch};

use super::*;
use crate::api::Command;
use crate::bots::Far;
use crate::files::Wanted;
use crate::hold::{Copy, HeldBag};
use crate::media::{self, About};
use crate::papers::Paper;
use crate::parts::{Helpers, Item, Part, Parts, Shows};
use crate::spots::Met;
use crate::wire::{Aside, Beat, InVoice, Signal};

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

const AT: Moment = Moment { ms: 1_800_000_000_000, tick: 1 };

fn file(kind: FileKind) -> FileRef {
    FileRef { id: [1; 32], key: [2; 32], size: 70_000, name: "cat.png".into(), kind }
}

fn link() -> Link {
    Link { room: ID, by: ID, place: 3, prev: ID, epoch: ID, at: AT, ahead: 1, body: ID }
}

fn op() -> Op {
    Op { link: link(), body: Some(Arc::new(vec![1; 9])) }
}

/// Something with fields that nobody else can fill in.
fn closed<T: DeserializeOwned>(fields: impl Serialize) -> T {
    unpack(&pack(&fields)).unwrap()
}

fn backup() -> warble_crypto::identity::RecoverySignature {
    closed((sig(), vec![7u8; 49]))
}

/// What devices say about a room.
fn of_rooms() -> Vec<(&'static str, Vec<u8>)> {
    let commit = Commit { from: ID, to: ID, heads: vec![ID], at: 5, bytes: vec![1; 9] };
    let note = Note { room: ID, epoch: ID, time: 5, device: ID };
    let package = Package { room: ID, device: ID, time: 5, package: vec![1; 9] };
    let run =
        |sig| Stretch { device: ID, items: vec![op(), Op { link: link(), body: None }], sig, floor: true, top: 4 };
    vec![
        ("msg changes", pack(&Msg::Changes(changes().into()))),
        ("msg commits", pack(&Msg::Commits(vec![commit]))),
        ("msg notes", pack(&Msg::Notes(vec![signed(note)]))),
        ("msg package", pack(&Msg::Package(Box::new(signed(package))))),
        ("msg welcome", pack(&Msg::Welcome { to: ID, line: vec![(ID, vec![ID])], bytes: vec![1; 9] })),
        ("msg live", pack(&Msg::Live { epoch: ID, by: ID, bytes: vec![1; 9] })),
        ("msg blip", pack(&Msg::Blip { epoch: ID, by: ID, bytes: vec![1; 9] })),
        ("msg history", pack(&Msg::History { epoch: ID, bytes: vec![1; 9] })),
        ("msg got", pack(&Msg::Got { device: ID, place: 3 })),
        ("msg noted", pack(&Msg::Noted(vec![(ID, 5)]))),
        ("msg echo", pack(&Msg::Echo(true))),
        ("msg pass", pack(&Msg::Pass { to: vec![ID], msg: Box::new(Msg::Echo(false)) })),
        ("live op", pack(&Live::Op { item: op(), sig: sig() })),
        ("live signal", pack(&Live::Signal(vec![1; 9]))),
        ("history have", pack(&History::Have { tops: vec![(ID, 3, ID)], holes: vec![ID] })),
        ("history want", pack(&History::Want(vec![(ID, 1, 3)]))),
        ("history run", pack(&History::Run(Box::new(run(Some(sig())))))),
        ("history run without a signature", pack(&History::Run(Box::new(run(None))))),
        ("history bodies", pack(&History::Bodies(vec![(ID, Arc::new(vec![1; 9]))]))),
        ("history sum", pack(&History::Sum(ID))),
        ("history which", pack(&History::Which(ID))),
    ]
}

/// What someone says in a room.
fn of_logs() -> Vec<(&'static str, Vec<u8>)> {
    let text = || String::from("Hi");
    let preview = Preview {
        url: "https://example.org/".into(),
        site: text(),
        title: text(),
        text: text(),
        still: vec![1; 9],
        ms: 5,
    };
    let kinds = [
        FieldKind::Text,
        FieldKind::Number { min: -1, max: 9 },
        FieldKind::Pick,
        FieldKind::Switch,
        FieldKind::Person,
        FieldKind::File,
        FieldKind::When,
    ];
    let field = |kind| Field { name: text(), kind, options: vec![text()], suggests: true, ..Field::default() };
    let ask = Ask {
        title: text(),
        text: text(),
        picture: Some(file(FileKind::Other)),
        choices: vec![text()],
        fields: kinds.into_iter().map(field).collect(),
        only: vec![ID],
        open: true,
        closed: Some(text()),
        won: Some(1),
        voice: true,
        stream: Some(ID),
    };
    let files = vec![
        file(FileKind::Other),
        file(FileKind::Picture { w: 640, h: 480 }),
        file(FileKind::Sound { ms: 5 }),
        file(FileKind::Clip { w: 640, h: 480, ms: 5, still: vec![1; 9] }),
    ];
    let values = || vec![Given::Text(text()), Given::Person(ID), Given::File(file(FileKind::Other)), Given::Time(5)];
    let contacts = || vec![Contact { device: ID, address: [4; 32] }];
    let all = Some(Box::new(preview));
    let says = What::Say { text: text(), re: None, files, preview: all.clone(), ask: Some(Box::new(ask.clone())) };
    vec![
        ("what says", pack(&says)),
        ("what edits", pack(&What::Edit { of: ID, text: text() })),
        ("what edits a question", pack(&What::EditAsk { of: ID, ask: Box::new(ask) })),
        ("what previews", pack(&What::Preview { of: ID, preview: all })),
        ("what deletes", pack(&What::Delete { of: vec![ID] })),
        ("what reacts", pack(&What::React { of: ID, emoji: "👍".into(), on: true })),
        ("what names", pack(&What::Profile(Box::new(named())))),
        ("what called", pack(&What::Call { ms: Some(5) })),
        ("what answers", pack(&What::Answer { of: ID, choice: Some(1), values: values() })),
        (
            "what commands",
            pack(&What::Command { bot: ID, name: text(), values: values().into_iter().map(|v| (text(), v)).collect() }),
        ),
        ("what seals", pack(&What::Sealed { to: vec![(ID, vec![1; 9])], body: vec![2; 9] })),
        ("what keeps", pack(&What::Keep { name: text(), value: Some(vec![1; 9]) })),
        (
            "what has the keys of an invite",
            pack(&What::InviteKeys { id: ID, answer: vec![1; 9], contacts: contacts() }),
        ),
        ("what has spare doors", pack(&What::Spares(contacts()))),
        ("what hung up", pack(&What::HungUp)),
        ("what later", pack(&What::Later { kind: 300, what: vec![7; 3] })),
    ]
}

/// What changes the member list.
fn of_lists() -> Vec<(&'static str, Vec<u8>)> {
    let last = || Last { device: ID, place: 3, hash: ID };
    let gone = signed(DeviceGone { person: ID, key: ID, made: 5 });
    let invite = InviteCard { key: vec![1; 9], answer: vec![2; 9], until: 5, history: true, once: true };
    let reset = Reset { old: ID, new: person(), sig: backup() };
    let bot = signed(BotCard { owner: ID, bot: ID, made: 5 });
    vec![
        ("act make a direct chat", {
            pack(&Act::Make { kind: Kind::Direct(Box::new(person())), by: person(), device: card() })
        }),
        ("act make a list of one's own", pack(&Act::Make { kind: Kind::Own, by: person(), device: card() })),
        ("act device", pack(&Act::Device(Box::new(card())))),
        ("act device gone", pack(&Act::DeviceGone { card: gone, last: Some(last()) })),
        ("act remove", pack(&Act::Remove { who: vec![ID], last: vec![last()], since: Some(5) })),
        ("act leave", pack(&Act::Leave)),
        ("act role member", pack(&Act::Role { who: ID, role: Role::Member })),
        ("act role admin", pack(&Act::Role { who: ID, role: Role::Admin })),
        ("act role owner", pack(&Act::Role { who: ID, role: Role::Owner })),
        ("act hand over", pack(&Act::HandOver { to: ID, sig: Box::new(backup()) })),
        ("act take over", pack(&Act::TakeOver { offer: ID, yes: true })),
        ("act name", pack(&Act::Set(Setting::Name("Lounge".into())))),
        ("act letter", pack(&Act::Set(Setting::Icon(Icon::Letter)))),
        ("act icon", pack(&Act::Set(Setting::Icon(Icon::File(file(FileKind::Other)))))),
        ("act rate", pack(&Act::Set(Setting::Rate(64)))),
        ("act relays", pack(&Act::Set(Setting::Relays(true)))),
        ("act relay", pack(&Act::Set(Setting::Relay("https://relay.example.org/".into())))),
        ("act history", pack(&Act::Set(Setting::History(true)))),
        ("act limit", pack(&Act::Set(Setting::Limit(9)))),
        ("act approve", pack(&Act::Set(Setting::Approve(true)))),
        ("act invite", pack(&Act::Invite(invite))),
        ("act turn off", pack(&Act::TurnOff(ID))),
        ("act unlock", pack(&Act::Unlock { who: ID, from: 5 })),
        ("act emoji", pack(&Act::Emoji { name: "cat".into(), file: file(FileKind::Other) })),
        ("act no emoji", pack(&Act::NoEmoji("cat".into()))),
        ("act formats", pack(&Act::Formats(vec![1, 2]))),
        ("act format", pack(&Act::Format(2))),
        ("act later", pack(&Act::Later { kind: 300, what: vec![7; 3] })),
        ("act later icon", pack(&Act::Set(Setting::Icon(Icon::Later { kind: 300, what: vec![7; 3] })))),
        (
            "act later file",
            pack(&Act::Set(Setting::Icon(Icon::File(file(FileKind::Later { kind: 300, what: vec![7; 3] }))))),
        ),
        ("act take back", pack(&Act::TakeBack { who: ID, device: ID, made: 5, sig: sig() })),
        ("act reset", { pack(&Act::Reset { reset: Box::new(reset), device: Box::new(card()), yes: Box::new(sig()) }) }),
        ("act bot", {
            let (card, device) = (Box::new(bot), Box::new(card()));
            pack(&Act::Bot { person: Box::new(person()), card, device, yes: Box::new(sig()) })
        }),
    ]
}

/// What devices say in a call, and straight to each other.
fn of_links() -> Vec<(&'static str, Vec<u8>)> {
    let copy: Copy = closed((ID, 2u64, card(), sig(), (vec![1u8; 9], vec![2u8; 9], vec![3u8; 9])));
    let held: HeldBag = closed((ID, ID, ID, vec![(ID, vec![1u8; 9])], vec![2u8; 9]));
    let wire_call = Wire::Call { room: ID, call: ID, msg: CallMsg::Want(ID) };
    let ask = CallMsg::Ask { by: ID, time: 5, since: 4, into: Some(ID), package: ID, to: Some(ID) };
    let state = Far::State { on: true, broken: Some("no".into()), keeps: true, about: "Hi".into() };
    let bot = |far| pack(&Wire::Bot(far));
    let command = Command { name: "play".into(), about: "Hi".into(), params: vec![Field::default()] };
    let about = |to| pack(&About { call: [1; 8], by: [2; 8], level: 1, key: true, rate: 9000, to });
    let side = || String::from("Side");
    let typing = Signal::Typing { bot: ID, command: "play".into(), param: "song".into(), text: "Hi".into() };
    let suggest = Signal::Suggest {
        to: ID,
        command: "play".into(),
        param: "song".into(),
        text: "Hi".into(),
        options: vec!["High".into()],
    };
    vec![
        ("call ask", pack(&ask)),
        ("call package", pack(&CallMsg::Package(vec![1; 9]))),
        ("call soon", pack(&CallMsg::Soon { by: ID, count: 2, adds: vec![ID], takes: 5 })),
        ("call commit", pack(&CallMsg::Commit { count: 2, order: vec![ID], bytes: vec![1; 9] })),
        ("call welcome", pack(&CallMsg::Welcome { to: vec![ID], order: vec![ID], bytes: vec![1; 9] })),
        ("call here", pack(&CallMsg::Here { by: ID, time: 5, count: 2, epoch: ID, size: 3 })),
        ("call bye", pack(&CallMsg::Bye { by: ID, time: 5 })),
        ("call has", pack(&CallMsg::Has(ID, 2))),
        ("call want", pack(&CallMsg::Want(ID))),
        ("call hand", pack(&CallMsg::Hand(vec![ID], Box::new(CallMsg::Want(ID))))),
        ("wire unknown", pack(&Wire::Unknown(ID))),
        ("wire call", pack(&wire_call)),
        ("wire copies", pack(&Wire::Copies { who: ID, numbers: vec![1, 2] })),
        ("wire want copy", pack(&Wire::WantCopy { who: ID, number: 2 })),
        ("wire copy", pack(&Wire::Copy(Box::new(copy)))),
        ("wire keeps", pack(&Wire::Keeps(vec![("pin".into(), AT, Some(vec![1; 9])), ("mute".into(), AT, None)]))),
        ("wire hold", pack(&Wire::Hold(held))),
        ("wire held", pack(&Wire::Held { room: ID, ops: vec![ID] })),
        ("wire bot state", bot(state)),
        ("wire bot log", bot(Far::Log(vec![(5, "Hi".into())]))),
        ("wire bot on", bot(Far::On(true))),
        ("wire bot name", bot(Far::Name("Bot".into()))),
        ("wire bot restart", bot(Far::Restart)),
        ("wire bot gone", bot(Far::Gone)),
        ("wire all names", pack(&Wire::Names(ID, vec![named()]))),
        ("wire back", pack(&Wire::Back { card: Box::new(card()), rooms: vec![ID] })),
        ("wire welcome", pack(&Wire::Welcome(Box::new(welcome())))),
        ("wire hash of names", pack(&Wire::NamesHash(vec![(ID, ID)]))),
        ("wire names wanted", pack(&Wire::NamesWanted(ID, vec![5]))),
        ("signal commands", pack(&Signal::Commands { about: "Hi".into(), list: vec![command] })),
        ("signal move", pack(&Signal::Move { who: ID, side: side() })),
        ("signal new name", pack(&Signal::RenameSide { side: side(), name: "Other".into() })),
        ("signal decline", pack(&Signal::Decline { call: ID })),
        ("signal typing", pack(&typing)),
        ("signal suggest", pack(&suggest)),
        ("file", pack(&Wanted::File { id: [1; 32], from: 5 })),
        ("file of a release", pack(&Wanted::Paper(Paper::Release))),
        ("file with a notice", pack(&Wanted::Paper(Paper::Notice))),
        ("picture for some", about(media::To::You(vec![([3; 8], 1)]))),
        ("picture for one", about(media::To::Device([3; 8]))),
    ]
}

fn samples() -> Vec<(&'static str, Vec<u8>)> {
    [of_doors(), of_rooms(), of_logs(), of_lists(), of_links()].concat()
}

fn of_doors() -> Vec<(&'static str, Vec<u8>)> {
    let package = Package { room: ID, device: ID, time: 5, package: vec![1; 9] };
    let keys = DoorKeys { keys: closed((vec![(ID, vec![ID])], vec![1u8; 9])), changes: changes() };
    let helpers = vec![([3; 32], here())];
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
    let (command, param, text_) = ("echo".to_owned(), "Text".to_owned(), "x".to_owned());
    let typing = Aside::Typing { command: command.clone(), param: param.clone(), text: text_.clone() };
    let suggest = Aside::Suggest { command, param, text: text_, options: vec!["xa".into()] };
    let room_link = RoomLink {
        room: ID,
        name: "Lounge".into(),
        by: "Alice".into(),
        secret: [1; 32],
        until: 5,
        answer: [2; 32],
        here: here(),
        doors: vec![[3; 32]],
        no_public: false,
    };
    let dm_link = DmLink { who: ID, name: "Alice".into(), door: [3; 32], here: here() };
    vec![
        ("knock with an invite", pack(&Knock::Invite(ID))),
        ("knock with a message link", pack(&Knock::Person)),
        ("knock of a new device", pack(&Knock::Back(Box::new(back)))),
        ("knock with a code", pack(&Knock::Code)),
        ("knock for parts later", pack(&Knock::Able(ID))),
        ("knock for parts", pack(&Knock::Parts(Box::new(shows)))),
        ("knock of a member", pack(&Knock::Member(Box::new(closed((ID, ([1u8; 32], ID, vec![ID], sig()), here())))))),
        ("met", pack::<Met>(&closed((([1u8; 32], ID, vec![ID], sig()), vec![changes()])))),
        ("greeting to nobody", pack(&Greeting::Unknown)),
        ("greeting", pack(&greeting)),
        ("asks", pack(&asks)),
        ("changes known", pack::<KnownChanges>(&vec![ID])),
        ("brings", pack(&Brings { package: Some(signed(package)), changes: changes() })),
        ("keys", pack(&keys)),
        ("helpers", pack::<Helpers>(&helpers)),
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
        ("wire start", pack(&Wire::Start(changes().into()))),
        ("wire spot", pack(&Wire::Spot { room: ID, mark: ID, secret: [13; 32] })),
        ("wire tag", pack(&Wire::Tag([12; 32]))),
        ("wire has tag", pack(&Wire::HasTag)),
        ("wire names", pack(&Wire::NamesKnown(ID, vec![(5, Moment { ms: 5, tick: 1 })]))),
        ("wire aside", pack(&Wire::Aside(ID, typing))),
        ("wire suggest", pack(&Wire::Aside(ID, suggest))),
        ("signal title", pack(&Signal::Title { call: ID, sealed: vec![7; 9] })),
        ("signal aside", pack(&Signal::Aside { to: ID, sealed: vec![7; 9] })),
        ("wire piece", pack(&Wire::Piece(2, vec![7; 3]))),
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
        "met" => of::<Met>(b),
        "greeting" => of::<Greeting>(b),
        "asks" => of::<Asks>(b),
        "changes" => of::<KnownChanges>(b),
        "brings" => of::<Brings>(b),
        "keys" => of::<DoorKeys>(b),
        "helpers" => of::<Helpers>(b),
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
        "msg" => of::<Msg>(b),
        "live" => of::<Live>(b),
        "history" => of::<History>(b),
        "what" => of::<What>(b),
        "act" => of::<Act>(b),
        "call" => of::<CallMsg>(b),
        "file" => of::<Wanted>(b),
        "picture" => of::<About>(b),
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
        // Of changes, those count that come before whatever can't be read.
        assert!(
            ["wire start", "msg changes"].contains(&name) || b.len() < 3 || read(name, &b[..b.len() - 1]).is_none(),
            "half of {name:?} counts"
        );
    }
}
