// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! One person who uses Warble on more than one device.

mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::{Pc, link};
use warble_core::api::{Linking, MsgView, Pick, Showing, Talker, Tell};
use warble_core::{Cmd, Event};
use warble_crypto::{Hash, pack};
use warble_sync::log::Moment;
use warble_sync::store::Store;

/// A laptop that is closed.
type Closed = (String, PathBuf);

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// A new laptop is turned off in the moment it is signed in, while a lost tablet makes the PC take another address. They
/// find each other all the same once the laptop is back.
#[test]
fn a_laptop_comes_late_for_the_first_time() {
    common::log();
    let mut ann = Pc::person("Ann");
    let tablet = link(&mut ann, "Tablet");
    let gone = tablet.me.as_ref().unwrap().device;
    let phone = link(&mut ann, "Phone");
    let mut laptop = Pc::new("Laptop");
    laptop.until("nobody is here", |p| p.fresh);
    ann.send(Cmd::LinkOther);
    let words = ann.hear("a code", |e| match e {
        Event::Linking(Linking::Code { words, .. }) => Some(words.join(" ")),
        _ => None,
    });
    laptop.send(Cmd::LinkHere(words));
    let digits = laptop.hear("six digits", |e| match e {
        Event::Linking(Linking::Show(d)) => Some(d.clone()),
        _ => None,
    });
    ann.hear("the laptop is there", |e| matches!(e, Event::Linking(Linking::Digits)).then_some(()));
    ann.send(Cmd::RemoveDevice(gone));
    ann.send(Cmd::LinkDigits(digits));
    laptop.until("it is signed in", |p| p.me.is_some());
    let (name, off) = laptop.off();
    pause(14_000);
    let _phone = phone.off();
    let mut laptop = Pc::at(&name, off);
    let here = |p: &Pc, name: &str| {
        p.me.as_ref().is_some_and(|m| m.devices.iter().any(|d| d.name == format!("{name}'s PC") && d.online))
    };
    ann.until("the laptop is online", |p| here(p, "Laptop"));
    laptop.until("the PC is online", |p| here(p, "Ann"));
}

/// Ann with a PC and a laptop, and Ben, in a room.
fn ann_and_ben() -> (Pc, Pc, Pc, Hash) {
    common::log();
    let mut ann = Pc::person("Ann");
    let mut ben = Pc::person("Ben");
    let room = ann.make_room("Lounge");
    let l = ann.invite(room, true);
    ben.join(&l);
    let (a, b) = (ann.id(), ben.id());
    ann.until("Ben is there", |p| p.people.get(&b).is_some_and(|x| x.online && x.name == "Ben"));
    ben.until("Ann is there", |p| p.people.get(&a).is_some_and(|x| x.online && x.name == "Ann"));
    let mut laptop = link(&mut ann, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.until("it knows Ben", |p| p.people.get(&b).is_some_and(|x| x.online && x.name == "Ben"));
    (ann, laptop, ben, room)
}

fn open(l: Closed) -> Pc {
    Pc::at(&l.0, l.1)
}

fn read_all(p: &mut Pc, room: Hash) {
    p.send(Cmd::Look(Some(room)));
    p.until("it is read", |p| p.chats[&room].unread == 0);
    p.send(Cmd::Look(None));
    // What comes while they still look counts as read, so they have to be through with that first.
    let found = |p: &Pc| p.rest.iter().filter(|e| matches!(e, Event::Found { .. })).count();
    let before = found(p);
    p.send(Cmd::Search { text: "nothing".into(), chat: Some(room) });
    p.until("they look away", |p| found(p) > before);
}

/// What a device called its person to.
fn told(p: &Pc) -> Vec<String> {
    p.rest.iter().filter_map(|e| if let Event::Told(t) = e { Some(t.text.clone()) } else { None }).collect()
}

/// What a chat says, without what differs from one device to another for good reasons.
fn said(p: &Pc, chat: Hash) -> Vec<(Hash, String, bool, Vec<(String, Vec<Hash>)>)> {
    let one = |m: &MsgView| (m.who, m.text.clone(), m.edited, m.reactions.clone());
    p.chats.get(&chat).map(|c| c.msgs.iter().filter(|m| m.notice.is_none()).map(one).collect()).unwrap_or_default()
}

#[track_caller]
fn agree(all: &mut [&mut Pc], chat: Hash) {
    let end = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        all.iter_mut().for_each(|p| drop(p.see()));
        let each: Vec<_> = all.iter().map(|p| said(p, chat)).collect();
        if each.windows(2).all(|w| w[0] == w[1]) {
            return;
        }
        assert!(std::time::Instant::now() < end, "they don't agree: {each:#?}");
        pause(50);
    }
}

#[test]
fn what_was_read_on_the_pc_is_not_new_on_the_laptop() {
    let (mut ann, mut laptop, ben, room) = ann_and_ben();
    for i in 0..3 {
        let off = laptop.off();
        let text = format!("@Ann message {i}");
        ben.say(room, &text);
        ann.reads(room, &text);
        read_all(&mut ann, room);
        pause(1500);
        laptop = open(off);
        laptop.reads(room, &text);
        laptop.until("it isn't new", |p| p.chats[&room].unread == 0);
        pause(5000);
        laptop.see();
        assert_eq!((told(&laptop), laptop.chats[&room].unread), (vec![], 0));
    }
    // What nobody has read is told a moment later.
    let off = laptop.off();
    ben.say(room, "@Ann unread");
    ann.reads(room, "@Ann unread");
    pause(2500);
    laptop = open(off);
    laptop.until("it tells of it", |p| told(p) == ["@Ann unread"]);
    assert_eq!(laptop.chats[&room].unread, 1);
    // While both are on, the laptop hears of it as well.
    read_all(&mut ann, room);
    laptop.hear("it was read", |e| matches!(e, Event::ReadElsewhere(l) if l.len() == 1).then_some(()));
    laptop.until("it isn't new any more", |p| p.chats[&room].unread == 0);
}

/// A message from someone without a connection has an earlier date than what was read meanwhile, but nobody has read it.
#[test]
fn a_late_message_stays_new_on_every_device() {
    let (mut ann, laptop, ben, room) = ann_and_ben();
    let mut eve = Pc::person("Eve");
    let l = ann.invite(room, true);
    eve.join(&l);
    eve.say(room, "hello");
    ann.reads(room, "hello");
    let laptop = laptop.off();
    // Nobody is there to take what Eve writes.
    let (ann, ben) = (ann.off(), ben.off());
    eve.say(room, "@Ann from Eve");
    eve.reads(room, "@Ann from Eve");
    let eve = eve.off();
    pause(50);
    let (mut ann, ben) = (open(ann), open(ben));
    ben.say(room, "from Ben");
    ann.reads(room, "from Ben");
    read_all(&mut ann, room);
    pause(500);
    let _eve = open(eve);
    ann.reads(room, "@Ann from Eve");
    let mut laptop = open(laptop);
    laptop.reads(room, "@Ann from Eve");
    laptop.reads(room, "from Ben");
    for p in [&mut ann, &mut laptop] {
        p.until("it tells of it", |p| told(p).contains(&"@Ann from Eve".to_owned()));
    }
    pause(1000);
    for p in [&mut ann, &mut laptop] {
        p.see();
        assert_eq!(p.chats[&room].unread, 1, "{}", p.name);
        assert!(told(p).contains(&"@Ann from Eve".to_owned()), "{}", p.name);
    }
    assert!(!told(&laptop).contains(&"from Ben".to_owned()));
}

/// A device that was away and has read less takes nothing back.
#[test]
fn reading_old_messages_offline_takes_no_mark_back() {
    let (mut ann, mut laptop, ben, room) = ann_and_ben();
    ben.say(room, "one");
    laptop.reads(room, "one");
    ann.reads(room, "one");
    let laptop = laptop.off();
    ben.say(room, "two");
    ann.reads(room, "two");
    read_all(&mut ann, room);
    pause(300);
    let (ann, ben) = (ann.off(), ben.off());
    let mut laptop = open(laptop);
    laptop.reads(room, "one");
    read_all(&mut laptop, room);
    pause(300);
    let (mut ann, _ben) = (open(ann), open(ben));
    laptop.reads(room, "two");
    pause(5000);
    for p in [&mut ann, &mut laptop] {
        p.see();
        assert_eq!(p.chats[&room].unread, 0, "{}", p.name);
    }
    assert!(!told(&laptop).contains(&"two".to_owned()));
}

/// What someone says about themselves is the same on all their devices and for everyone else.
#[test]
fn one_status_for_one_person() {
    let (mut ann, mut laptop, mut ben, _) = ann_and_ben();
    let id = ann.id();
    let set = |p: &Pc, text: &str| p.send(Cmd::Status { text: text.into(), until: None });
    let mine = |p: &Pc| p.me.as_ref().unwrap().status.clone();
    for (on_laptop, text) in [(false, "on the PC"), (true, "on the laptop"), (false, "")] {
        set(if on_laptop { &laptop } else { &ann }, text);
        ann.until(text, |p| mine(p) == text);
        laptop.until(text, |p| mine(p) == text);
        ben.until(text, |p| p.people[&id].status == text);
    }
    set(&ann, "before");
    laptop.until("it has it", |p| mine(p) == "before");
    let off = laptop.off();
    set(&ann, "");
    ben.until("nothing is left", |p| p.people[&id].status.is_empty());
    let mut laptop = open(off);
    laptop.until("nor there", |p| p.me.is_some() && mine(p).is_empty());
    ben.until("nothing is left", |p| p.people[&id].status.is_empty());
    // One that is over goes by itself.
    let until = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 4000;
    laptop.send(Cmd::Status { text: "for a moment".into(), until: Some(until) });
    ann.until("it came", |p| mine(p) == "for a moment");
    ben.until("it came", |p| p.people[&id].status == "for a moment");
    for p in [&mut ann, &mut laptop] {
        p.until("it is over", |p| mine(p).is_empty());
    }
    ben.until("it is over", |p| p.people[&id].status.is_empty());
}

/// What someone chose about rooms and people holds on all their devices, also on one that comes later.
#[test]
fn what_someone_chose_holds_on_all_devices() {
    let (mut ann, laptop, mut ben, room) = ann_and_ben();
    let b = ben.id();
    let off = laptop.off();
    ann.send(Cmd::Hush { who: b, yes: true });
    ann.send(Cmd::Verified { who: b, yes: true });
    ann.send(Cmd::Notify { room, what: Tell::Nothing });
    ann.send(Cmd::Name("Anna".into()));
    ann.send(Cmd::Face(Pick::Preset("3".into())));
    ann.send(Cmd::Nick { room, name: "Captain".into(), face: Pick::Letter });
    let has = |p: &Pc| {
        let (Some(me), Some(r), Some(x)) = (&p.me, p.rooms.get(&room), p.people.get(&b)) else { return false };
        me.name == "Anna"
            && me.face == warble_sync::members::Icon::Preset("3".into())
            && r.tell == Tell::Nothing
            && r.nicks.iter().any(|n| n.0 == me.id && n.1 == "Captain")
            && (x.hush, x.verified) == (true, true)
    };
    ann.until("it is so", has);
    let mut laptop = open(off);
    laptop.until("it is so there", has);
    let a = ann.id();
    ben.until("he sees it", |p| p.people[&a].name == "Anna");
    let mut tablet = link(&mut ann, "Tablet");
    tablet.until("it is so there, too", has);
    tablet.send(Cmd::Hush { who: b, yes: false });
    for p in [&mut ann, &mut laptop] {
        p.until("she hears him again", |p| !p.people[&b].hush);
    }
    let mut ann = ann.again();
    ann.until("and after a start", |p| p.people.get(&b).is_some_and(|x| !x.hush));
}

/// Both devices change the same things while they are apart. Afterwards everyone sees the same.
#[test]
fn changes_on_two_devices_that_were_apart() {
    let (mut ann, mut laptop, mut ben, room) = ann_and_ben();
    for t in ["both edit", "edit and delete", "delete and edit", "both react", "react and back"] {
        ann.say(room, t);
    }
    for p in [&mut ann, &mut laptop, &mut ben] {
        p.reads(room, "react and back");
    }
    agree(&mut [&mut ann, &mut laptop, &mut ben], room);
    let id = |t: &str| ann.msg(room, t).unwrap().id;
    let ids: Vec<Hash> =
        ["both edit", "edit and delete", "delete and edit", "both react", "react and back"].map(id).into();
    let edit = |p: &Pc, i: usize, t: &str| p.send(Cmd::Edit { chat: room, msg: ids[i], text: t.into() });
    let delete = |p: &Pc, i: usize| p.send(Cmd::Delete { chat: room, msg: ids[i] });
    let react = |p: &Pc, i: usize, e: &str, yes| p.send(Cmd::React { chat: room, msg: ids[i], emoji: e.into(), yes });
    react(&ann, 4, "👍", true);
    laptop.until("it has it", |p| p.msg(room, "react and back").is_some_and(|m| m.reactions.len() == 1));
    let (off, ben_off) = (laptop.off(), ben.off());
    edit(&ann, 0, "the PC's");
    edit(&ann, 1, "changed on the PC");
    delete(&ann, 2);
    react(&ann, 3, "👍", true);
    react(&ann, 4, "👍", false);
    ann.say(room, "said on the PC");
    ann.reads(room, "said on the PC");
    ann.until("it is done", |p| p.msg(room, "react and back").is_some_and(|m| m.reactions.is_empty()));
    let pc = ann.off();
    let mut laptop = open(off);
    laptop.reads(room, "both edit");
    edit(&laptop, 0, "the laptop's");
    delete(&laptop, 1);
    edit(&laptop, 2, "changed on the laptop");
    react(&laptop, 3, "👍", true);
    react(&laptop, 3, "🎉", true);
    laptop.say(room, "said on the laptop");
    laptop.reads(room, "said on the laptop");
    let (mut ann, mut ben) = (open(pc), open(ben_off));
    ben.reads(room, "said on the PC");
    ben.reads(room, "said on the laptop");
    agree(&mut [&mut ann, &mut laptop, &mut ben], room);
    pause(1000);
    agree(&mut [&mut ann, &mut laptop, &mut ben], room);
    let texts: Vec<_> = said(&ben, room).into_iter().map(|m| m.1).collect();
    assert_eq!(texts, ["the laptop's", "both react", "react and back", "said on the PC", "said on the laptop"]);
    let r = ben.msg(room, "both react").unwrap();
    assert_eq!(r.reactions.iter().map(|x| x.1.len()).collect::<Vec<_>>(), [1, 1], "one person counts once");
}

/// Someone gives up linking at each step, and it works the next time.
#[test]
fn linking_after_giving_up() {
    common::log();
    let mut ann = Pc::person("Ann");
    let room = ann.make_room("Lounge");
    let code = |p: &mut Pc| {
        p.send(Cmd::LinkOther);
        p.hear("a code", |e| match e {
            Event::Linking(Linking::Code { words, .. }) => Some(words.join(" ")),
            _ => None,
        })
    };
    let show = |p: &mut Pc| {
        p.hear("six digits", |e| if let Event::Linking(Linking::Show(d)) = e { Some(d.clone()) } else { None })
    };
    let mut new = Pc::new("Laptop");
    new.until("nobody is here", |p| p.fresh);
    eprintln!("the PC gives up before anyone comes");
    let old = code(&mut ann);
    ann.send(Cmd::StopLinking);
    eprintln!("the laptop gives up before it finds anyone");
    new.send(Cmd::LinkHere(old.clone()));
    pause(1000);
    new.send(Cmd::StopLinking);
    pause(300);
    eprintln!("the laptop gives up while it shows the digits");
    let c = code(&mut ann);
    new.send(Cmd::LinkHere(c));
    show(&mut new);
    new.send(Cmd::StopLinking);
    eprintln!("the PC gives up while the laptop shows them");
    let c = code(&mut ann);
    new.send(Cmd::LinkHere(c));
    show(&mut new);
    ann.send(Cmd::StopLinking);
    new.hear("it doesn't work", |e| matches!(e, Event::Linking(Linking::Failed | Linking::Unlike)).then_some(()));
    eprintln!("the laptop is closed while it shows them");
    let c = code(&mut ann);
    new.send(Cmd::LinkHere(c));
    show(&mut new);
    drop(new);
    ann.see();
    assert_eq!(ann.me.as_ref().unwrap().devices.len(), 1);
    eprintln!("and then it works");
    let mut laptop = link(&mut ann, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    // A code that was used opens nothing any more, and neither does one that was given up.
    let mut thief = Pc::new("Thief");
    thief.until("nobody is here", |p| p.fresh);
    thief.send(Cmd::LinkHere(old));
    pause(5000);
    thief.see();
    ann.see();
    assert!(thief.me.is_none() && ann.me.as_ref().unwrap().devices.len() == 2);
}

/// Rooms that someone joins, leaves or is taken out of while one of their devices is off.
#[test]
fn rooms_change_while_a_device_is_off() {
    let (mut ann, laptop, mut ben, room) = ann_and_ben();
    let a = ann.id();
    let (gone, left) = (ben.make_room("Ben's"), ben.make_room("Boring"));
    for r in [gone, left] {
        let l = ben.invite(r, true);
        ann.join(&l);
    }
    let mut laptop = laptop;
    for r in [gone, left] {
        laptop.until("it has both", |p| p.rooms.get(&r).is_some_and(|r| r.ready));
    }
    let off = laptop.off();
    let new = ben.make_room("New");
    let l = ben.invite(new, true);
    ben.say(new, "from before");
    ann.join(&l);
    ann.reads(new, "from before");
    ben.send(Cmd::Remove { room: gone, who: vec![a], since: None });
    ann.until("she is out", |p| p.rooms.get(&gone).is_none_or(|r| r.out.is_some()));
    ann.send(Cmd::LeaveRoom { room: left, delete: true });
    ann.until("she left", |p| !p.rooms.contains_key(&left));
    ben.until("he knows", |p| !p.rooms[&left].members.iter().any(|m| m.0 == a));
    let mut laptop = open(off);
    laptop.until("the new one is there", |p| p.rooms.get(&new).is_some_and(|r| r.ready));
    laptop.reads(new, "from before");
    laptop.until("she is out there, too", |p| p.rooms.get(&gone).is_none_or(|r| r.out.is_some()));
    laptop.until("she left there, too", |p| !p.rooms.contains_key(&left));
    laptop.say(new, "from the laptop");
    ben.reads(new, "from the laptop");
    // She is let in again while the laptop is off.
    let off = laptop.off();
    for r in [gone, left] {
        let l = ben.invite(r, true);
        ann.send(Cmd::Join { link: l, name: None });
        if r == gone {
            // Whoever was taken out needs a yes.
            ben.until("she asks", |p| p.rooms[&r].waiting.iter().any(|w| w.0 == a));
            ben.send(Cmd::LetIn { room: r, who: a, yes: true });
        }
        ann.until("she is in again", |p| p.rooms.get(&r).is_some_and(|r| r.ready && r.out.is_none()));
    }
    ben.say(left, "welcome back");
    ann.reads(left, "welcome back");
    let mut laptop = open(off);
    for r in [gone, left] {
        laptop.until("it is in both again", |p| p.rooms.get(&r).is_some_and(|r| r.ready && r.out.is_none()));
        laptop.say(r, "here again");
        ben.reads(r, "here again");
    }
    laptop.reads(left, "welcome back");
    assert!(laptop.rooms.contains_key(&room));
}

/// Five devices, and each hears what the others do.
#[test]
fn five_devices() {
    let (ann, laptop, mut ben, room) = ann_and_ben();
    let mut all = vec![ann, laptop];
    for name in ["Tablet", "Mini", "Old"] {
        let new = link(&mut all[0], name);
        all.push(new);
    }
    let id = ben.id();
    for p in &mut all {
        p.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.members.len() == 2));
        p.until("it knows all five", |p| p.me.as_ref().unwrap().devices.iter().filter(|d| d.online).count() == 5);
        p.until("it knows Ben", |p| p.people.get(&id).is_some_and(|x| x.online));
    }
    for (i, p) in all.iter().enumerate() {
        p.say(room, &format!("from device {i}"));
    }
    for i in 0..5 {
        let text = format!("from device {i}");
        ben.reads(room, &text);
        for p in &mut all {
            p.reads(room, &text);
            assert_eq!(p.chats[&room].unread, 0);
        }
    }
    ben.say(room, "to all");
    for p in &mut all {
        p.reads(room, "to all");
    }
    read_all(&mut all[3], room);
    for p in &mut all {
        p.until("it is read", |p| p.chats[&room].unread == 0);
    }
    assert_eq!(ben.rooms[&room].members.len(), 2);
    // Any of them may take another one off.
    let gone = all[4].me.as_ref().unwrap().device;
    all[2].send(Cmd::RemoveDevice(gone));
    all[4].hear("it is signed out", |e| matches!(e, Event::TakenOff).then_some(()));
    all.pop();
    for p in &mut all {
        p.until("four are left", |p| p.me.as_ref().unwrap().devices.len() == 4);
    }
}

/// A backup that is opened on another computer while the first one still runs makes that one another device.
#[test]
fn a_backup_opened_elsewhere_meanwhile() {
    let (mut ann, mut laptop, mut ben, room) = ann_and_ben();
    ann.say(room, "keep this");
    for p in [&mut ann, &mut laptop, &mut ben] {
        p.reads(room, "keep this");
    }
    ann.send(Cmd::WordsSaved(None));
    ann.until("they are saved", |p| p.me.as_ref().unwrap().code_saved);
    let file = std::env::temp_dir().join(format!("warble-backup-{:x}", common::rand()));
    let pass = || common::secret("a long enough one");
    ann.send(Cmd::Export { path: file.clone(), history: true, pass: Some(pass()) });
    ann.hear("it is written", |e| matches!(e, Event::Exported(Ok(()))).then_some(()));
    ann.say(room, "after the backup");
    ben.reads(room, "after the backup");
    let mut other = Pc::new("Other");
    other.until("nobody is here", |p| p.fresh);
    other.send(Cmd::Restore { path: file.clone(), secret: pass() });
    let id = ann.id();
    other.until("it is her", |p| p.me.as_ref().is_some_and(|m| m.id == id));
    other.reads(room, "keep this");
    other.reads(room, "after the backup");
    other.until("it is in the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    for (i, p) in [&ann, &laptop, &other].into_iter().enumerate() {
        p.say(room, &format!("from {i}"));
    }
    let mut all = [&mut ann, &mut laptop, &mut other, &mut ben];
    for p in &mut all {
        (0..3).for_each(|i| drop(p.reads(room, &format!("from {i}"))));
    }
    agree(&mut all, room);
    for p in &mut all[..3] {
        p.until("all three are on the list", |p| p.me.as_ref().unwrap().devices.len() == 3);
    }
    assert_eq!(all[3].rooms[&room].members.len(), 2);
    // What is noted for all of them gets to all of them.
    all[2].send(Cmd::Status { text: "on the other one".into(), until: None });
    for p in &mut all[..3] {
        p.until("it hears of it", |p| p.me.as_ref().unwrap().status == "on the other one");
    }
    let _ = std::fs::remove_file(file);
}

/// Both devices were given another name and another direct message with the same person while they were apart.
#[test]
fn the_same_things_made_twice_apart() {
    let (ann, laptop, mut ben, room) = ann_and_ben();
    let (a, b) = (ann.id(), ben.id());
    let off = laptop.off();
    ann.send(Cmd::Direct(b));
    ann.say(b, "from the PC");
    let mut ann = ann;
    ann.reads(b, "from the PC");
    ann.send(Cmd::Name("Anna".into()));
    pause(500);
    let ben_off = ben.off();
    let pc = ann.off();
    let mut laptop = open(off);
    laptop.until("it knows Ben", |p| p.people.contains_key(&b) && p.rooms.contains_key(&room));
    laptop.send(Cmd::Direct(b));
    laptop.say(b, "from the laptop");
    laptop.reads(b, "from the laptop");
    laptop.send(Cmd::Name("Annie".into()));
    pause(500);
    let mut ann = open(pc);
    ben = open(ben_off);
    let name = |p: &Pc| p.me.as_ref().is_some_and(|m| m.name == "Annie");
    ann.until("the last name counts", name);
    laptop.until("there, too", name);
    ben.until("he sees it", |p| p.people.get(&a).is_some_and(|x| x.name == "Annie"));
    for p in [&mut ann, &mut laptop] {
        p.reads(b, "from the PC");
        p.reads(b, "from the laptop");
    }
    ben.until("both are there", |p| {
        let has = |t: &str| p.msg(a, t).is_some();
        has("from the PC") && has("from the laptop") || !p.requests.is_empty()
    });
    if !ben.requests.is_empty() {
        ben.send(Cmd::Request { who: a, yes: true });
    }
    ben.reads(a, "from the PC");
    ben.reads(a, "from the laptop");
    ben.say(a, "got both");
    ann.reads(b, "got both");
    laptop.reads(b, "got both");
    agree(&mut [&mut ann, &mut laptop], b);
}

/// A laptop that comes back after a long time, with another one linked and the PC's keys changed many times since.
#[test]
fn back_after_a_long_time() {
    let (mut ann, laptop, mut ben, room) = ann_and_ben();
    let off = laptop.off();
    // Every newcomer, and everyone who goes, changes the keys.
    let mut guests = vec![];
    for i in 0..4 {
        let mut p = Pc::person(&format!("Guest {i}"));
        let l = ann.invite(room, true);
        p.join(&l);
        guests.push(p);
        for j in 0..10 {
            ben.say(room, &format!("{i} {j}"));
            pause(300);
        }
        ann.reads(room, &format!("{i} 9"));
    }
    let who = vec![guests[0].id(), guests[1].id()];
    ann.send(Cmd::Remove { room, who, since: None });
    ann.until("they are gone", |p| p.rooms[&room].members.len() == 4);
    let mut tablet = link(&mut ann, "Tablet");
    tablet.reads(room, "3 9");
    read_all(&mut ann, room);
    ben.say(room, "@Ann the last one");
    ann.reads(room, "@Ann the last one");
    pause(2500);
    let mut laptop = open(off);
    laptop.reads(room, "@Ann the last one");
    laptop.until("only one is new", |p| p.chats[&room].unread == 1);
    laptop.until("all is the same", |p| p.rooms[&room].members.len() == 4 && p.me.as_ref().unwrap().devices.len() == 3);
    // Its other devices might have read it, so it waits for a few seconds before it tells of it.
    laptop.until("it tells of it", |p| !told(p).is_empty());
    pause(1000);
    laptop.see();
    assert_eq!(told(&laptop), ["@Ann the last one"]);
    laptop.say(room, "I'm back");
    ben.reads(room, "I'm back");
    guests[3].reads(room, "I'm back");
    agree(&mut [&mut ann, &mut laptop, &mut tablet, &mut ben], room);
}

/// What was new on the PC is new on a device that is linked then, and what was read isn't.
#[test]
fn a_new_device_gets_the_marks_as_they_are() {
    common::log();
    let mut ann = Pc::person("Ann");
    let mut ben = Pc::person("Ben");
    let rooms: Vec<Hash> = (0..12).map(|i| ann.make_room(&format!("Room {i}"))).collect();
    for r in &rooms {
        let l = ann.invite(*r, true);
        ben.join(&l);
        ben.say(*r, "first");
        ann.reads(*r, "first");
    }
    for r in &rooms[..6] {
        read_all(&mut ann, *r);
    }
    for r in &rooms[3..] {
        ben.say(*r, "second");
        ann.reads(*r, "second");
    }
    let m = ann.msg(rooms[0], "first").unwrap().id;
    ann.send(Cmd::React { chat: rooms[0], msg: m, emoji: "👍".into(), yes: true });
    let want: Vec<u32> = (0..12)
        .map(|i| match i {
            0..3 => 0,
            3..6 => 1,
            _ => 2,
        })
        .collect();
    let unread = |p: &Pc| rooms.iter().map(|r| p.chats.get(r).map_or(99, |c| c.unread)).collect::<Vec<_>>();
    ann.until("it is so here", |p| unread(p) == want);
    let mut laptop = link(&mut ann, "Laptop");
    for (i, r) in rooms.iter().enumerate() {
        laptop.reads(*r, if i < 3 { "first" } else { "second" });
    }
    laptop.within(10, "the same is new there", |p| {
        let same = unread(p) == want;
        if !same {
            pause(200);
        }
        same
    });
    agree(&mut [&mut ann, &mut laptop], rooms[0]);
}

/// A new device hears what was read and who is blocked before any message, so it never shows or tells what it shouldn't.
#[test]
fn a_new_device_never_shows_too_much() {
    common::log();
    let mut ann = Pc::person("Ann");
    let mut ben = Pc::person("Ben");
    let mut carl = Pc::person("Carl");
    let rooms: Vec<Hash> = (0..8).map(|i| ann.make_room(&format!("Room {i}"))).collect();
    for r in &rooms {
        for p in [&mut ben, &mut carl] {
            let l = ann.invite(*r, true);
            p.join(&l);
        }
        for i in 0..5 {
            ben.say(*r, &format!("@Ann {i}"));
            pause(250);
        }
        ann.reads(*r, "@Ann 4");
        read_all(&mut ann, *r);
    }
    ann.send(Cmd::Block { who: carl.id(), yes: true });
    for r in &rooms {
        carl.say(*r, "@Ann look at me");
        ben.reads(*r, "@Ann look at me");
    }
    ben.say(rooms[0], "@Ann the last one");
    ann.reads(rooms[0], "@Ann the last one");
    let mut laptop = link(&mut ann, "Laptop");
    for r in &rooms {
        laptop.reads(*r, "@Ann 4");
    }
    laptop.reads(rooms[0], "@Ann the last one");
    // What is told late is held for a while first.
    pause(6000);
    laptop.see();
    let most: Vec<u32> = rooms.iter().map(|r| laptop.most_new.get(r).copied().unwrap_or(0)).collect();
    assert_eq!(most, [1, 0, 0, 0, 0, 0, 0, 0]);
    assert!(told(&laptop).iter().all(|t| t == "@Ann the last one"), "{:?}", told(&laptop));
    let c = carl.id();
    assert!(rooms.iter().all(|r| laptop.chats[r].msgs.iter().all(|m| m.who != c || m.notice.is_some())));
}

/// The same person watches their own stream on another device, calls ring and stop on all of them, and one that is closed
/// in a call doesn't stay in it.
#[test]
fn voice_on_two_devices() {
    let (mut ann, mut laptop, mut ben, room) = ann_and_ben();
    let (a, b) = (ann.id(), ben.id());
    let voice = |p: &Pc| -> Vec<Talker> { p.rooms[&room].voice.iter().flat_map(|(_, t)| t.clone()).collect() };
    ann.send(Cmd::Voice { room, side: String::new() });
    ben.send(Cmd::Voice { room, side: String::new() });
    ann.send(Cmd::Show(Some(Showing { layers: vec![(960, 540, 30, 1500)], ..Showing::default() })));
    for p in [&mut ann, &mut laptop, &mut ben] {
        p.until("both are in voice, and one streams", |p| {
            voice(p).len() == 2 && voice(p).iter().any(|t| t.who == a && t.shows.is_some())
        });
    }
    // She looks at her own stream on the laptop, and she is there only once.
    laptop.send(Cmd::Watch { who: a, level: 0, plays: 0, on: true });
    ann.until("the laptop watches", |p| p.core.media().watched().first().is_some_and(|w| w.on));
    pause(3000);
    for p in [&mut ann, &mut laptop, &mut ben] {
        p.see();
        assert_eq!(voice(p).len(), 2, "{}: {:?}", p.name, voice(p));
        assert!(voice(p).iter().any(|t| t.who == a && t.shows.is_some() && !t.watching), "{}", p.name);
    }
    assert!(ann.core.media().watched()[0].on, "the laptop goes on watching");
    laptop.send(Cmd::Watch { who: a, level: 0, plays: 0, on: false });
    // She goes on with the call on the laptop. The stream was the PC's.
    laptop.send(Cmd::Voice { room, side: String::new() });
    ann.hear("it isn't on the PC any more", |e| matches!(e, Event::InCall(None)).then_some(()));
    ben.until("she is there once, without a stream", |p| {
        voice(p).len() == 2 && voice(p).iter().all(|t| t.shows.is_none())
    });
    // The laptop breaks down in the middle of it.
    drop(laptop);
    ben.within(90, "she is gone from it", |p| voice(p).len() == 1);
    ann.until("here, too", |p| voice(p).len() == 1);
    ann.send(Cmd::Voice { room, side: String::new() });
    ben.until("she is back", |p| voice(p).len() == 2);
    [&ann, &ben].into_iter().for_each(|p| p.send(Cmd::LeaveVoice));
    for p in [&mut ann, &mut ben] {
        p.until("it is over", |p| voice(p).is_empty());
    }
    assert!(ann.people.contains_key(&b));
}

/// A call that nobody picks up is missed once it is over, and one that was answered is missed on no device.
#[test]
fn what_a_call_leaves_on_each_device() {
    let (mut ann, mut laptop, mut ben, _) = ann_and_ben();
    let (a, b) = (ann.id(), ben.id());
    let missed = |p: &Pc| p.rest.iter().filter(|e| matches!(e, Event::Missed { out: false, .. })).count();
    ben.send(Cmd::Call(a));
    for p in [&mut ann, &mut laptop] {
        p.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    }
    laptop.send(Cmd::PickUp { who: b, yes: true });
    ann.hear("it rings no more", |e| matches!(e, Event::Ringing { on: false, .. }).then_some(()));
    laptop.hear("it is in", |e| matches!(e, Event::InCall(Some(_))).then_some(()));
    pause(1500);
    laptop.send(Cmd::LeaveVoice);
    ben.hear("it is over", |e| matches!(e, Event::InCall(None)).then_some(()));
    pause(1500);
    for p in [&mut ann, &mut laptop] {
        p.see();
        assert_eq!(missed(p), 0, "{}", p.name);
        p.rest.clear();
    }
    // Ben hangs up before anyone answers, and one of the devices is off.
    let off = laptop.off();
    ben.send(Cmd::Call(a));
    ann.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    ben.send(Cmd::LeaveVoice);
    ann.until("she missed it", |p| missed(p) == 1);
    ann.until("the chat shows it", |p| p.chats.contains_key(&b));
    let mut laptop = open(off);
    laptop.until("it says so, too", |p| missed(p) == 1);
    pause(1500);
    for p in [&mut ann, &mut laptop] {
        p.see();
        assert_eq!(missed(p), 1, "{}", p.name);
    }
}

/// A missed call is nothing new on a laptop that was off, once the chat was open on the PC. One that nobody saw is.
#[test]
fn a_missed_call_is_seen_once() {
    let (mut ann, laptop, ben, _) = ann_and_ben();
    let (a, b) = (ann.id(), ben.id());
    let missed = |p: &Pc| p.rest.iter().filter(|e| matches!(e, Event::Missed { out: false, .. })).count();
    let mut off = laptop.off();
    for seen in [true, false] {
        ben.send(Cmd::Call(a));
        ann.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
        ben.send(Cmd::LeaveVoice);
        ann.hear("she missed it", |e| matches!(e, Event::Missed { out: false, .. }).then_some(()));
        ann.until("the chat shows it", |p| p.chats.contains_key(&b));
        if seen {
            ann.send(Cmd::Look(Some(b)));
            pause(500);
            ann.send(Cmd::Look(None));
        }
        pause(2500);
        let mut laptop = open(off);
        laptop.until("it has the call", |p| {
            p.chats.get(&b).is_some_and(|c| c.msgs.iter().filter(|m| m.notice.is_some()).count() > usize::from(!seen))
        });
        pause(6000);
        laptop.see();
        assert_eq!(missed(&laptop), usize::from(!seen));
        off = laptop.off();
    }
}

/// A lost device is off while it is taken off, and every room goes on without it. It is asked for nothing and learns
/// nothing once it is on again.
#[test]
fn a_lost_laptop_learns_nothing() {
    let (mut ann, laptop, mut ben, room) = ann_and_ben();
    let lost = laptop.me.as_ref().unwrap().device;
    let off = laptop.off();
    ann.send(Cmd::RemoveDevice(lost));
    ann.until("it is off the list", |p| p.me.as_ref().unwrap().devices.len() == 1);
    ann.say(room, "not for the thief");
    ben.reads(room, "not for the thief");
    let new = ann.make_room("Later");
    ann.send(Cmd::Status { text: "safe again".into(), until: None });
    // The thief reaches only Ben at first.
    let pc = ann.off();
    let mut laptop = open(off);
    laptop.within(60, "it is signed out", |p| p.fresh);
    assert!(laptop.msg(room, "not for the thief").is_none());
    assert!(!laptop.rooms.contains_key(&new));
    let mut ann = open(pc);
    ann.until("she has one device", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 1));
    // The laptop turned up, and she links it anew.
    let dir = std::mem::take(&mut laptop.dir);
    drop(laptop);
    let _ = std::fs::remove_dir_all(dir);
    let mut laptop = link(&mut ann, "Laptop");
    laptop.reads(room, "not for the thief");
    laptop.say(room, "it is mine again");
    ben.reads(room, "it is mine again");
}

/// What is being written on one device stays there, and sending it on the other leaves it alone.
#[test]
fn a_draft_stays_on_its_device() {
    let (ann, laptop, mut ben, room) = ann_and_ben();
    ann.send(Cmd::Draft { chat: room, text: "half a sent".into(), re: None });
    laptop.send(Cmd::Draft { chat: room, text: "something else".into(), re: None });
    laptop.say(room, "something else, done");
    ben.reads(room, "something else, done");
    let (mut ann, mut laptop) = (ann.again(), laptop.again());
    ann.until("it is still there", |p| p.chats.get(&room).is_some_and(|c| c.draft == "half a sent"));
    laptop.reads(room, "something else, done");
    assert_eq!(laptop.chats[&room].draft, "");
}

/// Four people with three devices each.
#[test]
fn many_devices_in_one_room() {
    common::log();
    let mut first = Pc::person("P0");
    let room = first.make_room("Hall");
    let mut all = vec![first];
    for i in 1..4 {
        let mut p = Pc::person(&format!("P{i}"));
        let l = all[0].invite(room, true);
        p.join(&l);
        all.push(p);
    }
    let mut more = vec![];
    for p in &mut all {
        for n in ["L", "T"] {
            let name = format!("{}{n}", p.name);
            more.push(link(p, &name));
        }
    }
    all.extend(more);
    for p in &mut all {
        p.within(60, "four people are there", |p| {
            p.rooms.get(&room).is_some_and(|r| r.ready && r.members.len() == 4)
                && p.me.as_ref().unwrap().devices.len() == 3
        });
    }
    for (i, p) in all.iter().enumerate() {
        p.say(room, &format!("from {i}"));
    }
    let start = std::time::Instant::now();
    for p in &mut all {
        for i in 0..12 {
            p.reads(room, &format!("from {i}"));
        }
    }
    eprintln!("12 devices had 12 messages after {:?}", start.elapsed());
    let mut each: Vec<&mut Pc> = all.iter_mut().collect();
    agree(&mut each, room);
    for p in each {
        p.until("only the others' are new", |p| p.chats[&room].unread == 9);
    }
}

/// Earlier versions kept a status, and who isn't heard, only on the device where that was set.
#[test]
fn what_an_earlier_version_kept_gets_to_the_others() {
    let (ann, mut laptop, mut ben, _) = ann_and_ben();
    let b = ben.id();
    let a = ann.id();
    let off = ann.off();
    let store = Store::open(&off.1.join("warble.db"), &[7; 32]).unwrap();
    store.set("status", &("from before", None::<i64>)).unwrap();
    store.set(&format!("hush {}", b.hex()), &true).unwrap();
    drop(store);
    let mut ann = open(off);
    let has =
        |p: &Pc| p.me.as_ref().is_some_and(|m| m.status == "from before") && p.people.get(&b).is_some_and(|x| x.hush);
    ann.until("it is still so", has);
    ben.until("he sees it", |p| p.people[&a].status == "from before");
    laptop.within(40, "it hears of it", has);
    ann.send(Cmd::Hush { who: b, yes: false });
    ann.send(Cmd::Status { text: String::new(), until: None });
    let none = |p: &Pc| p.me.as_ref().is_some_and(|m| m.status.is_empty()) && !p.people[&b].hush;
    ann.until("it is over", none);
    laptop.until("there, too", none);
    let mut ann = ann.again();
    ann.until("it is over for good", |p| p.people.contains_key(&b) && none(p));
}

/// An earlier version only noted the date up to which a room was read. That was no help to a device that was off meanwhile.
#[test]
fn what_an_earlier_version_read_is_not_new() {
    let (mut ann, laptop, ben, room) = ann_and_ben();
    let laptop = laptop.off();
    for i in 0..5 {
        ben.say(room, &format!("@Ann {i}"));
        pause(250);
    }
    ann.reads(room, "@Ann 4");
    let at = ann.msg(room, "@Ann 3").unwrap().at;
    let ann = ann.off();
    let store = Store::open(&ann.1.join("warble.db"), &[7; 32]).unwrap();
    let (n, _) = store.rooms().unwrap().into_iter().find(|(_, id)| *id == room).unwrap();
    let read: Vec<Hash> = store.all_unseen(n).unwrap().iter().filter(|o| o.link.at.ms <= at).map(|o| o.hash).collect();
    assert_eq!(read.len(), 4);
    store.set_seen(n, &read).unwrap();
    let date = Moment { ms: at, tick: u32::MAX };
    store.set(&format!("copied read/{}", room.hex()), &(date, Some(pack(&date)))).unwrap();
    drop(store);
    let mut ann = open(ann);
    ann.until("one is new", |p| p.chats.get(&room).is_some_and(|c| c.unread == 1));
    let mut laptop = open(laptop);
    laptop.reads(room, "@Ann 4");
    laptop.until("one is new there, too", |p| p.chats[&room].unread == 1);
    pause(6000);
    laptop.see();
    assert_eq!((laptop.chats[&room].unread, told(&laptop)), (1, vec!["@Ann 4".to_owned()]));
}

/// Someone wrote something and changed it while the laptop was off. It tells of what the message says now, and only if that
/// is still for her.
#[test]
fn what_was_taken_back_is_not_told() {
    let (mut ann, laptop, mut ben, room) = ann_and_ben();
    let off = laptop.off();
    for (was, is) in [("@Ann the code is 1234", "@Ann never mind"), ("@Ann come here", "wrong room")] {
        ben.say(room, was);
        let m = ben.reads(room, was).id;
        ben.send(Cmd::Edit { chat: room, msg: m, text: is.into() });
        ann.reads(room, is);
    }
    pause(2500);
    let mut laptop = open(off);
    laptop.until("it tells of the one that still names her", |p| !told(p).is_empty());
    pause(3000);
    laptop.see();
    assert_eq!(told(&laptop), ["@Ann never mind"]);
}

/// The PC ended without a word to the laptop of what was read on it. What comes in at its next start isn't read by that.
#[test]
fn a_mark_that_waited_says_only_what_was_read() {
    let (mut ann, laptop, mut ben, room) = ann_and_ben();
    let off = laptop.off();
    // The PC doesn't count the laptop as gone at once.
    ann.until("the laptop is gone", |p| p.me.as_ref().unwrap().devices.iter().filter(|d| d.online).count() == 1);
    ben.say(room, "seen");
    ann.reads(room, "seen");
    ann.send(Cmd::Look(Some(room)));
    ann.until("it is read", |p| p.chats[&room].unread == 0);
    // As after a crash: nothing was told any more.
    let dir = common::folder("Ann");
    common::copy(&ann.dir, &dir);
    drop(ann);
    ben.say(room, "@Ann not seen");
    ben.reads(room, "@Ann not seen");
    let mut ann = Pc::at("Ann", dir);
    ann.reads(room, "@Ann not seen");
    pause(3000);
    let mut laptop = open(off);
    laptop.reads(room, "@Ann not seen");
    laptop.until("one of them is new", |p| p.chats[&room].unread == 1);
    laptop.until("it tells of it", |p| !told(p).is_empty());
    pause(1000);
    for p in [&mut ann, &mut laptop] {
        p.see();
        assert_eq!(p.chats[&room].unread, 1, "{}", p.name);
    }
    assert_eq!(told(&laptop), ["@Ann not seen"]);
}

/// A message that came late is read on the PC. Its date is older than that of others that were read before, and the laptop
/// hears of it all the same.
#[test]
fn reading_a_late_message_is_told() {
    let (mut ann, mut laptop, ben, room) = ann_and_ben();
    let mut eve = Pc::person("Eve");
    let l = ann.invite(room, true);
    eve.join(&l);
    eve.say(room, "hello");
    ann.reads(room, "hello");
    let (pc, off, ben) = (ann.off(), laptop.off(), ben.off());
    eve.say(room, "late");
    eve.reads(room, "late");
    let eve = eve.off();
    let (mut ann, ben) = (open(pc), open(ben));
    laptop = open(off);
    ben.say(room, "from Ben");
    ann.reads(room, "from Ben");
    read_all(&mut ann, room);
    laptop.reads(room, "from Ben");
    laptop.until("it is read there, too", |p| p.chats[&room].unread == 0);
    let _eve = open(eve);
    for p in [&mut ann, &mut laptop] {
        p.reads(room, "late");
        p.until("it is new", |p| p.chats[&room].unread == 1);
    }
    read_all(&mut ann, room);
    laptop.until("it was read", |p| p.chats[&room].unread == 0);
}
