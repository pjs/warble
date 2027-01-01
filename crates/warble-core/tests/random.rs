// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A few people who do anything at any moment: write, edit, delete, come, go, call, and lose their power. In the end
//! everyone is there, nothing has crashed, and all of them see the same.
//!
//! What they do follows from a number, but not how fast they do it: `WARBLE_SEED=7 cargo test -p warble-core --test
//! random -- --nocapture` does the same once more. `WARBLE_RUNS` and `WARBLE_STEPS` make it longer.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::{Pc, config, folder};
use warble_core::api::{Attach, MsgView, Pick, RoomSet, Showing, Tell};
use warble_core::{Cmd, Core};
use warble_crypto::Hash;
use warble_sync::log::FileKind;
use warble_sync::members::Role;

static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// SplitMix64. It only has to be the same everywhere.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.roll() % n.max(1) as u64) as usize
    }

    fn one<T: Clone>(&mut self, l: &[T]) -> Option<T> {
        let n = self.roll();
        l.get((n % l.len().max(1) as u64) as usize).cloned()
    }
}

const NAMES: [&str; 4] = ["Alice", "Bob", "Carol", "Dave"];
const TEXTS: [&str; 10] = [
    "hello",
    "",
    "\u{200b}",
    "@Bob look",
    "```\n```",
    "👩‍👩‍👧‍👦",
    "\u{202e}gnp.exe",
    "a\nb\n\n\n\n\nc",
    "warble://room/x",
    "\u{0}\u{1b}[2J",
];

enum Who {
    On(Box<Pc>),
    /// Their things are on the disk, and nobody runs.
    Off(std::path::PathBuf),
}

struct World {
    all: Vec<Who>,
    /// What everyone did, to read when something went wrong.
    done: Vec<String>,
    links: Vec<String>,
}

impl World {
    fn on(&mut self, i: usize) -> Option<&mut Pc> {
        match &mut self.all[i] {
            Who::On(p) => Some(p),
            Who::Off(_) => None,
        }
    }

    fn start(&mut self, i: usize) {
        if let Who::Off(dir) = &self.all[i] {
            self.all[i] = Who::On(Box::new(Pc::at(NAMES[i], dir.clone())));
        }
    }

    fn step(&mut self, d: &mut Dice) {
        let i = d.below(NAMES.len());
        let what = d.below(100);
        let n = self.done.len();
        if self.on(i).is_none() {
            // Whoever is off comes back sooner or later.
            if what < 30 {
                self.done.push(format!("{n}: {} starts", NAMES[i]));
                self.start(i);
            }
            return;
        }
        if (94..97).contains(&what) {
            self.done.push(format!("{n}: {} {}", NAMES[i], if what < 96 { "quits" } else { "loses power" }));
            let Who::On(p) = std::mem::replace(&mut self.all[i], Who::Off("".into())) else { unreachable!() };
            let dir = if what < 96 {
                p.off().1
            } else {
                // A copy of what is on the disk at this moment is all that is left.
                let to = folder(NAMES[i]);
                common::copy(&p.dir, &to);
                to
            };
            self.all[i] = Who::Off(dir);
            return;
        }
        let link = d.one(&self.links);
        let p = self.on(i).expect("they are there");
        p.see();
        let rooms: Vec<Hash> = p.rooms.keys().copied().collect();
        let chats: Vec<Hash> = p.chats.keys().chain(p.rooms.keys()).copied().collect();
        let people: Vec<Hash> = p.people.keys().copied().collect();
        let (room, chat, who) = (d.one(&rooms), d.one(&chats), d.one(&people));
        let msgs: Vec<Hash> =
            chat.and_then(|c| p.chats.get(&c)).map(|c| c.msgs.iter().map(|m| m.id).collect()).unwrap_or_default();
        let msg = d.one(&msgs);
        let (x, yes) = (d.below(1000), d.below(2) == 0);
        let text = if x < 700 { format!("{n} from {}", NAMES[i]) } else { TEXTS[x % TEXTS.len()].to_owned() };
        let side = ["", "", "Ranked", "Side"][x % 4].to_owned();
        let told = format!("does {what} ({x}, {yes}) in {room:?} or {chat:?}, to {msg:?} or {who:?}: {text:?}");
        let c = match (what, room, chat, msg, who) {
            (0..=2, ..) if rooms.len() < 4 => Some(Cmd::MakeRoom { name: format!("Room {n}"), icon: Pick::Letter }),
            (3..=7, Some(room), ..) => {
                // It comes back as an event, which is picked up below.
                Some(Cmd::Invite { room, history: yes })
            }
            (8..=14, ..) if link.is_some() => link.map(|link| Cmd::Join { link, name: None }),
            (15..=39, _, Some(chat), ..) => {
                let re = msg.filter(|_| x % 5 == 0);
                let files = if x % 9 == 0 { vec![file(p, n, x)] } else { vec![] };
                Some(Cmd::Say { chat, text, re, files })
            }
            (40..=45, _, Some(chat), Some(msg), _) => Some(Cmd::Edit { chat, msg, text }),
            (46..=49, _, Some(chat), Some(msg), _) => Some(Cmd::Delete { chat, msg }),
            (50..=55, _, Some(chat), Some(msg), _) => {
                Some(Cmd::React { chat, msg, emoji: ["👍", "😂", ":owl:"][x % 3].into(), yes })
            }
            (56, Some(room), ..) if x < 300 => Some(Cmd::LeaveRoom { room, delete: yes }),
            (57, Some(room), ..) if x < 50 => Some(Cmd::DeleteRoom(room)),
            (58..=60, Some(room), ..) => Some(Cmd::Room {
                room,
                what: match x % 6 {
                    0 => RoomSet::Name(text),
                    1 => RoomSet::Rate(x as u32),
                    2 => RoomSet::History(yes),
                    3 => RoomSet::Limit([0, 100, 3][x % 3]),
                    4 => RoomSet::Approve(yes),
                    _ => RoomSet::Relays(yes),
                },
            }),
            (61, Some(room), ..) => Some(Cmd::Nick { room, name: text, face: Pick::Letter }),
            (62..=63, Some(room), _, _, Some(who)) => {
                Some(Cmd::SetRole { room, who, role: if yes { Role::Admin } else { Role::Member } })
            }
            (64, Some(room), _, _, Some(who)) => Some(Cmd::Remove { room, who: vec![who], since: yes.then_some(0) }),
            (66..=69, Some(room), ..) => {
                let waits: Vec<Hash> = p.rooms[&room].waiting.iter().map(|w| w.0).collect();
                d.one(&waits).map(|who| Cmd::LetIn { room, who, yes: x % 5 > 0 })
            }
            (70, Some(room), _, _, Some(who)) => Some(Cmd::ShareHistory { room, who, from: 0 }),
            (71..=76, Some(room), ..) => Some(Cmd::Voice { room, side }),
            (77..=78, ..) => Some(Cmd::LeaveVoice),
            (79, ..) => Some(Cmd::Mute { mic: yes, sound: x % 3 == 0 }),
            (80, Some(room), _, _, Some(who)) => Some(Cmd::Move { room, who, side }),
            (81, Some(room), ..) => Some(Cmd::RenameSide { room, side, name: text }),
            (82..=83, _, _, _, Some(who)) => Some(Cmd::Direct(who)),
            (84, _, _, _, Some(who)) => Some(Cmd::Call(who)),
            (85, _, _, _, Some(who)) => Some(Cmd::PickUp { who, yes }),
            (86, ..) => Some(Cmd::Show(yes.then(Showing::default))),
            (87, _, _, _, Some(who)) => Some(Cmd::Watch { who, level: 1, plays: 0, on: yes }),
            (88, ..) => Some(Cmd::Name(if x < 800 { format!("{} {n}", NAMES[i]) } else { text })),
            (89, _, Some(chat), ..) => Some(Cmd::Look(yes.then_some(chat))),
            (90, _, Some(chat), ..) => Some(if yes { Cmd::Older(chat) } else { Cmd::Newest(chat) }),
            (91, Some(room), ..) => Some(Cmd::Notify { room, what: Tell::All }),
            (92, ..) => Some(Cmd::Woke),
            (93, ..) => Some(Cmd::NewAddress),
            (97, _, Some(chat), ..) => Some(Cmd::Search { text: text.chars().take(1).collect(), chat: Some(chat) }),
            (98, ..) => Some(Cmd::StopJoining),
            _ => None,
        };
        let told = c.is_some().then_some(told);
        if let Some(c) = c {
            p.send(c);
        }
        let wait = d.below(4) * 40;
        std::thread::sleep(Duration::from_millis(wait as u64));
        for i in 0..self.all.len() {
            let Some(p) = self.on(i) else { continue };
            p.see();
            let new: Vec<String> = (p.rest.drain(..))
                .filter_map(|e| match e {
                    warble_core::Event::InviteLink { link, .. } => Some(link),
                    _ => None,
                })
                .collect();
            self.links.extend(new);
        }
        if let Some(t) = told {
            self.done.push(format!("{n}: {} {}", NAMES[i], t));
        }
    }

    /// How much there was to compare.
    fn sum(&mut self) -> String {
        let on: Vec<&Pc> = self.all.iter().filter_map(|w| if let Who::On(p) = w { Some(&**p) } else { None }).collect();
        let rooms: Vec<(usize, usize)> = (on.iter())
            .flat_map(|p| {
                p.rooms
                    .iter()
                    .filter(|r| r.1.out.is_none())
                    .map(|(id, r)| (r.members.len(), p.chats.get(id).map_or(0, |c| c.msgs.len())))
            })
            .collect();
        format!("members and messages by room: {rooms:?}")
    }

    /// Everyone is there again and waits until nothing is new, and then they have to see the same.
    fn settle(&mut self) -> Result<(), String> {
        for i in 0..self.all.len() {
            self.start(i);
        }
        // The last words have to be clearly later than when anyone came in.
        for _ in 0..60 {
            (0..self.all.len()).for_each(|i| drop(self.on(i).map(Pc::see)));
            std::thread::sleep(Duration::from_millis(100));
        }
        let end = Instant::now() + Duration::from_secs(90);
        let mut said = BTreeSet::new();
        loop {
            for i in 0..self.all.len() {
                let p = self.on(i).expect("everyone is there");
                p.see();
                for (id, r) in &p.rooms {
                    if r.ready && r.out.is_none() && said.insert((i, *id)) {
                        p.send(Cmd::Newest(*id));
                        p.say(*id, &format!("the end from {}", NAMES[i]));
                    }
                }
            }
            let wrong = self.compare();
            if wrong.is_none() {
                return Ok(());
            }
            if Instant::now() > end {
                return Err(wrong.unwrap_or_default());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn compare(&self) -> Option<String> {
        let on: Vec<&Pc> = self.all.iter().filter_map(|w| if let Who::On(p) = w { Some(&**p) } else { None }).collect();
        let rooms: BTreeSet<Hash> = on.iter().flat_map(|p| p.rooms.keys().copied()).collect();
        for id in rooms {
            let inside: Vec<&&Pc> =
                (on.iter()).filter(|p| p.rooms.get(&id).is_some_and(|r| r.out.is_none()) && p.me.is_some()).collect();
            let Some(first) = inside.first() else { continue };
            let want = &first.rooms[&id];
            for p in &inside {
                let r = &p.rooms[&id];
                let name = format!("room {:?} ({id:?}) of {} and {}", want.settings.name, first.name, p.name);
                if !r.ready {
                    return Some(format!("{name}: no keys"));
                }
                let members = |r: &warble_core::api::RoomView| r.members.iter().copied().collect::<BTreeMap<_, _>>();
                if members(r) != members(want) {
                    return Some(format!("{name}: members {:?} and {:?}", want.members, r.members));
                }
                if r.settings != want.settings {
                    return Some(format!("{name}: settings {:?} and {:?}", want.settings, r.settings));
                }
                if !members(r).contains_key(&p.id()) {
                    return Some(format!("{name}: the second is in it, and is no member"));
                }
                let (a, b) = (first.chats.get(&id), p.chats.get(&id));
                let (Some(a), Some(b)) = (a, b) else { return Some(format!("{name}: no chat")) };
                // What was said before someone came in isn't meant for everyone.
                let from = inside.iter().map(|p| p.rooms[&id].since).max().unwrap_or(0);
                let oldest = |c: &warble_core::api::ChatView| c.msgs.first().filter(|_| c.more).map_or(0, |m| m.at);
                let from = from.max(oldest(a)).max(oldest(b)) + 5000;
                let of = |c: &warble_core::api::ChatView| -> BTreeMap<Hash, _> {
                    (c.msgs.iter().filter(|m| m.at > from && m.notice.is_none())).map(|m| (m.id, short(m))).collect()
                };
                let (a, b) = (of(a), of(b));
                if let Some(k) = a.keys().chain(b.keys()).find(|k| a.get(k) != b.get(k)) {
                    return Some(format!("{name}: {:?} and {:?}", a.get(k), b.get(k)));
                }
                for q in &inside {
                    let end = format!("the end from {}", q.name);
                    if !b.values().any(|m| m.0 == end) {
                        return Some(format!("{name}: the second doesn't have {end:?}"));
                    }
                }
            }
        }
        None
    }
}

/// What everyone should see of a message.
fn short(m: &MsgView) -> (String, bool, Hash, BTreeMap<String, BTreeSet<Hash>>) {
    let reactions = m.reactions.iter().map(|(e, l)| (e.clone(), l.iter().copied().collect())).collect();
    (m.text.clone(), m.edited, m.who, reactions)
}

fn file(p: &Pc, n: usize, x: usize) -> Attach {
    let path = p.dir.join(format!("to send {n}"));
    let size = [0, 1, 70_000, 3_000_000][x % 4];
    let _ = std::fs::write(&path, vec![x as u8; size]);
    let name = ["a.txt", "../../../evil", "CON", "a/b\\c:d.", "photo.jpg.exe", "", "\u{202e}gpj.exe"][x % 7];
    Attach { path, name: name.into(), kind: FileKind::Other }
}

#[test]
fn random_people() {
    common::log();
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        PANICS.lock().unwrap().push(i.to_string());
        before(i);
    }));
    let number = |name: &str| std::env::var(name).ok().and_then(|s| s.parse::<u64>().ok());
    let (first, runs) = (number("WARBLE_SEED").unwrap_or(1), number("WARBLE_RUNS").unwrap_or(1));
    let steps = number("WARBLE_STEPS").unwrap_or(120);
    let mut bad = vec![];
    for seed in first..first + runs {
        let mut dice = Dice(seed);
        let mut all: Vec<Pc> = NAMES.iter().map(|n| Pc::person(n)).collect();
        let lounge = all[0].make_room("Lounge");
        // An invite that opens what was said before works once.
        for i in 1..all.len() {
            let link = all[0].invite(lounge, true);
            all[i].join(&link);
        }
        let all = all.into_iter().map(|p| Who::On(Box::new(p))).collect();
        let mut w = World { all, done: vec![], links: vec![] };
        for _ in 0..steps {
            w.step(&mut dice);
        }
        let end = w.settle();
        let panics = std::mem::take(&mut *PANICS.lock().unwrap());
        if end.is_err() || !panics.is_empty() {
            let what = format!("WARBLE_SEED={seed}: {end:?} {panics:?}");
            eprintln!("{what}\n{}", w.done.join("\n"));
            bad.push(what);
        } else {
            eprintln!("seed {seed} is fine, {}", w.sum());
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A database that is broken in any way is refused or opened, but never ends the program.
#[test]
fn a_broken_database() {
    let (name, dir) = {
        let mut p = Pc::person("Alice");
        let room = p.make_room("Lounge");
        for i in 0..30 {
            p.say(room, &format!("message {i}"));
        }
        p.reads(room, "message 29");
        p.off()
    };
    let mut dice = Dice(1);
    let whole = std::fs::read(dir.join("warble.db")).unwrap();
    for i in 0..number_of_broken() {
        let to = folder(&name);
        common::copy(&dir, &to);
        let mut b = whole.clone();
        match i % 4 {
            0 => b.truncate(dice.below(whole.len())),
            1 => {
                let at = dice.below(whole.len());
                b[at] ^= 1 << dice.below(8);
            }
            2 => {
                let at = dice.below(whole.len() / 4096) * 4096;
                b[at..(at + 4096).min(whole.len())].fill(0);
            }
            _ => b.extend([0; 5000]),
        }
        std::fs::write(to.join("warble.db"), b).unwrap();
        match Core::start(config(to.clone(), &name)) {
            Ok((core, mut events)) => {
                std::thread::sleep(Duration::from_millis(150));
                while events.try_recv().is_ok() {}
                core.close();
            }
            Err(e) => eprintln!("{i}: {e}"),
        }
        let _ = std::fs::remove_dir_all(to);
    }
    let _ = std::fs::remove_dir_all(dir);
    assert!(PANICS.lock().unwrap().is_empty());
}

fn number_of_broken() -> usize {
    std::env::var("WARBLE_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(12)
}
