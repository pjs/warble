// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Bots with a real program behind them. It is the one from bots/tests, so Python has to be there.

mod common;

use std::path::{Path, PathBuf};

use common::{Pc, link};
use warble_core::api::{Attach, Have, Linking, MsgView, PersonView, Put};
use warble_core::bots::{Do, MyBot, Tell};
use warble_core::{Cmd, Event};
use warble_crypto::Hash;
use warble_net::pretend::set_cut;
use warble_sync::log::{FileKind, Given};

/// Writes a bot into someone's folder for bots.
fn write(at: &Path, name: &str, code: &str) {
    let dir = at.join("bots-here").join(name.to_lowercase());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("bot.toml"), format!("name = \"{name}\"\nrun = \"python bot.py\"\n")).unwrap();
    std::fs::write(dir.join("bot.py"), code).unwrap();
    std::fs::write(dir.join("warble.py"), include_str!("../../../bots/python/warble.py")).unwrap();
}

/// Puts the program from bots/tests into someone's folder for bots.
fn helper(at: &Path) -> PathBuf {
    let dir = at.join("bots-here").join("helper");
    std::fs::create_dir_all(&dir).unwrap();
    let bot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bots/tests/bot.py").canonicalize().unwrap();
    let toml = format!("name = \"Helper\"\ndescription = \"Tests\"\nicon = \"dices\"\nrun = [\"python\", {bot:?}]\n");
    std::fs::write(dir.join("bot.toml"), toml).unwrap();
    dir
}

fn list(e: &Event, ok: impl Fn(&MyBot) -> bool) -> Option<MyBot> {
    match e {
        Event::Bots(Tell::List(l)) => l.iter().find(|b| ok(b)).cloned(),
        _ => None,
    }
}

fn says(p: &Pc, who: Hash, text: &str) -> bool {
    p.chats.values().flat_map(|c| &c.msgs).any(|m| m.who == who && m.text == text)
}

fn use_it(p: &Pc, chat: Hash, bot: Hash, name: &str, values: Vec<(&str, Put)>) {
    let values = values.into_iter().map(|(n, v)| (n.to_owned(), v)).collect();
    p.send(Cmd::Command { chat, bot, name: name.into(), values });
}

fn text(s: &str) -> Put {
    Put::Is(Given::Text(s.into()))
}

#[test]
fn a_bot_beside_its_owner() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lab");
    let link = alice.invite(room, true);
    bob.join(&link);
    alice.say(room, "Before the bot");
    bob.reads(room, "Before the bot");

    // It is there, turned off, until its owner turns it on.
    let dir = helper(alice.core.dir());
    alice.send(Cmd::Bots(Do::List));
    let b = alice.hear("the bot in the folder", |e| list(e, |b| b.name == "Helper"));
    assert!(!b.on && b.rooms.is_empty() && b.fresh);
    // A mistake in its description is told once, and nothing starts.
    let start = || Cmd::Bots(Do::Start { id: b.id.clone(), rooms: vec![room] });
    let toml = std::fs::read_to_string(dir.join("bot.toml")).unwrap();
    std::fs::write(dir.join("bot.toml"), format!("surprise = 3\n{toml}")).unwrap();
    alice.send(start());
    alice.hear("the list says why it can't start", |e| list(e, |b| b.broken.is_some() && !b.on));
    alice.hear("it is told", |e| matches!(e, Event::Refused(_)).then_some(()));
    std::fs::write(dir.join("bot.toml"), toml).unwrap();
    alice.send(start());
    alice.hear("it starts", |e| match e {
        Event::Bots(Tell::Started(id)) => (*id == b.id).then_some(()),
        Event::Refused(why) => panic!("{why}"),
        _ => None,
    });
    let bot = alice.hear("it has an identity", |e| list(e, |b| b.on && b.rooms == [room]).and_then(|b| b.person));
    bob.until("he sees its commands", |p| {
        let ready =
            |p: &PersonView| p.online && p.name == "Helper" && p.bot.as_ref().is_some_and(|b| b.commands.len() == 6);
        p.people.get(&bot).is_some_and(ready)
    });
    let v = &bob.people[&bot];
    assert_eq!((v.name.as_str(), v.bot.as_ref().unwrap().about.as_str()), ("Helper", "Tests"));
    assert_eq!(v.bot.as_ref().unwrap().owner, alice.id());

    // Commands.
    use_it(&bob, room, bot, "echo", vec![("Text", text("ho")), ("Loud", text("yes"))]);
    let m = bob.reads(room, "HO HO");
    let asked = bob.chats[&room].msgs.iter().find(|m| m.command.is_some()).unwrap().clone();
    assert_eq!((m.who, m.re, asked.who), (bot, Some(asked.id), bob.id()));
    assert_eq!(asked.command.unwrap().0, "echo");
    use_it(&bob, room, bot, "test who", vec![("Who", Put::Is(Given::Person(alice.id())))]);
    bob.reads(room, &format!("Alice {}", alice.id().hex()));
    // Only the bot hears what isn't sent yet, and only whoever types it hears what it suggests.
    bob.send(Cmd::Bots(Do::Typing { chat: room, bot, command: "echo".into(), param: "Text".into(), text: "x".into() }));
    let options = bob.hear("suggestions", |e| match e {
        Event::Bots(Tell::Suggest { options, .. }) => Some(options.clone()),
        _ => None,
    });
    assert_eq!(options, ["xa", "xb"]);

    // A file goes to the bot and comes back.
    let path = bob.core.dir().join("a.txt");
    std::fs::write(&path, "abc").unwrap();
    let file = Put::File(Attach { path, name: "a.txt".into(), kind: FileKind::Other });
    use_it(&bob, room, bot, "test save", vec![("What", file)]);
    let m = bob.reads(room, "Saved a.txt");
    assert_eq!((m.files[0].0.name.as_str(), m.files[0].0.size), ("here.txt", 3));
    assert_eq!(std::fs::read_to_string(dir.join("here.txt")).unwrap(), "abc");

    // Messages, and a question that only one person sees.
    bob.say(room, "@Helper hello");
    let seen = |m: &MsgView| m.text == "@Helper hello" && m.reactions.iter().any(|(e, w)| e == "👀" && *w == [bot]);
    bob.until("a reaction", |p| p.chats[&room].msgs.iter().any(seen));
    bob.say(room, "ask");
    let open = |m: &&MsgView| m.ask.as_ref().is_some_and(|a| a.ask.title == "Which one?");
    bob.until("the question", |p| p.chats[&room].msgs.iter().any(|m| open(&m)));
    let q = bob.chats[&room].msgs.iter().find(open).unwrap().id;
    bob.send(Cmd::Answer { chat: room, msg: q, choice: None, values: vec![text("Because")] });
    bob.reads(room, "Bob wrote Because");
    bob.until("it shows what he answered", |p| {
        let m = p.chats[&room].msgs.iter().find(|m| m.id == q).unwrap();
        m.ask
            .as_ref()
            .unwrap()
            .answers
            .iter()
            .any(|(w, c, v)| *w == p.id() && c.is_none() && *v == [Given::Text("Because".into())])
    });
    bob.send(Cmd::Answer { chat: room, msg: q, choice: Some(1), values: vec![] });
    bob.until("it closes", |p| {
        let m = p.chats[&room].msgs.iter().find(|m| m.id == q).unwrap();
        let a = m.ask.as_ref().unwrap();
        // What he wrote before goes along.
        let both = a.answers.iter().any(|(w, c, v)| *w == p.id() && *c == Some(1) && v.len() == 1);
        a.ask.closed.as_deref() == Some("Done") && a.ask.won == Some(1) && both
    });
    alice.see();
    assert!(!alice.chats[&room].msgs.iter().any(|m| m.id == q), "the question was only for Bob");

    // A chat with only the bot.
    use_it(&bob, room, bot, "test chat", vec![]);
    bob.until("a direct message", |p| says(p, bot, "Only you and me: True"));

    // Out of the room and in again, it goes on where it was, and does nothing twice.
    use_it(&bob, room, bot, "echo", vec![("Text", text("only"))]);
    bob.reads(room, "only only");
    alice.send(Cmd::Bots(Do::Rooms { id: b.id.clone(), rooms: vec![] }));
    bob.until("it is out of the room", |p| !p.rooms[&room].members.iter().any(|(w, _)| *w == bot));
    std::thread::sleep(std::time::Duration::from_secs(1));
    alice.send(Cmd::Bots(Do::Rooms { id: b.id.clone(), rooms: vec![room] }));
    bob.until("it is back", |p| p.rooms[&room].members.iter().any(|(w, _)| *w == bot));
    std::thread::sleep(std::time::Duration::from_secs(2));
    use_it(&bob, room, bot, "echo", vec![("Text", text("back"))]);
    bob.reads(room, "back back");

    // It starts again when its files are saved, and remembers what it kept.
    use_it(&bob, room, bot, "test count", vec![]);
    bob.until("one", |p| says(p, bot, "1"));
    let toml = std::fs::read_to_string(dir.join("bot.toml")).unwrap();
    std::fs::write(dir.join("bot.toml"), format!("# Changed\n{toml}")).unwrap();
    alice.hear("it starts again", |e| list(e, |b| b.log.iter().any(|(_, l)| l.contains("files changed"))));
    use_it(&bob, room, bot, "test count", vec![]);
    bob.until("two", |p| says(p, bot, "2"));
    assert_eq!(bob.chats[&room].msgs.iter().filter(|m| m.text == "only only").count(), 1);

    // And it goes.
    alice.send(Cmd::Bots(Do::Remove(b.id)));
    bob.until("it is out of the room", |p| !p.rooms[&room].members.iter().any(|(w, _)| *w == bot));
    assert!(dir.join("data").is_dir());
}

/// A program that asks for something nobody can read hears that it didn't work. It would wait forever otherwise.
#[test]
fn a_bot_that_makes_mistakes() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let code = r#"
import os
import time
from warble import Bot, Error

bot = Bot()

@bot.command("try", "Does everything wrong")
def wrong(c):
    n = 0
    for do in (
        lambda: c.reply(42),
        lambda: c.react(""),
        lambda: c.react("well done"),
        lambda: c.room.ask("Well?", buttons=["Yes", ""]),
        lambda: c.room.ask("Well?"),
        lambda: bot.decline(c.by),
        lambda: bot.watch(c.by),
    ):
        try:
            do()
        except Error:
            n += 1
    c.react("\U0001f44d")
    c.react("\u2764\ufe0f")
    c.reply(f"{n} mistakes")

@bot.command("flood", "Says far too much")
def flood(c):
    n = 0
    start = time.monotonic()
    for i in range(150):
        try:
            c.room.say(str(i))
        except Error:
            n += 1
    with open("refused.part", "w") as f:
        f.write(f"{n} {int(time.monotonic() - start) + 1}")
    os.rename("refused.part", "refused")

bot.run()
"#;
    write(alice.core.dir(), "Clumsy", code);
    alice.send(Cmd::Bots(Do::List));
    let b = alice.hear("the bot in the folder", |e| list(e, |b| b.name == "Clumsy"));
    alice.send(Cmd::Bots(Do::Start { id: b.id, rooms: vec![room] }));
    let bot = alice.hear("it has an identity", |e| list(e, |b| b.on && b.rooms == [room]).and_then(|b| b.person));
    alice.until("its command", |p| {
        p.people.get(&bot).is_some_and(|p| p.bot.as_ref().is_some_and(|b| b.commands.len() == 2))
    });
    use_it(&alice, room, bot, "try", vec![]);
    alice.reads(room, "7 mistakes");
    // Ten in ten seconds show, and a hundred may wait. The longer it takes to say all that, the more have shown by then.
    use_it(&alice, room, bot, "flood", vec![]);
    let count = alice.core.dir().join("bots-here/clumsy/refused");
    alice.until("it was stopped", |_| count.exists());
    let said = std::fs::read_to_string(count).unwrap();
    let (refused, took) = said.split_once(' ').unwrap();
    let (refused, took): (usize, usize) = (refused.parse().unwrap(), took.parse().unwrap());
    let least = 40usize.saturating_sub(took);
    assert!((least..60).contains(&refused), "{refused} of 150 were refused in {took} s");
}

/// A bot can be turned on again right after it was turned off or removed, and goes by the name it got in between.
#[test]
fn a_bot_is_turned_on_again() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let code = "from warble import Bot\n\nbot = Bot()\n\n@bot.command(\"roll\", \"Rolls\")\ndef roll(c):\n    \
                c.reply(\"rolled\")\n\nbot.run()\n";
    write(alice.core.dir(), "Dice", code);
    alice.send(Cmd::Bots(Do::List));
    let id = alice.hear("the bot in the folder", |e| list(e, |b| b.name == "Dice")).id;
    let start = || Cmd::Bots(Do::Start { id: id.clone(), rooms: vec![room] });
    let started = |p: &mut Pc| {
        p.hear("it starts", |e| match e {
            Event::Bots(Tell::Started(_)) => Some(()),
            Event::Refused(why) => panic!("{why}"),
            _ => None,
        });
        p.hear("it is on", |e| list(e, |b| b.on && b.rooms == [room]).and_then(|b| b.person))
    };
    let rolls = |p: &mut Pc, bot: Hash, times: usize| {
        let knows = |p: &PersonView| p.online && p.bot.as_ref().is_some_and(|b| b.commands.len() == 1);
        p.until("it is there", |p| p.people.get(&bot).is_some_and(knows));
        use_it(p, room, bot, "roll", vec![]);
        p.until("it answers", |p| p.chats[&room].msgs.iter().filter(|m| m.text == "rolled").count() == times);
    };
    alice.send(start());
    let bot = started(&mut alice);
    rolls(&mut alice, bot, 1);
    alice.send(Cmd::Bots(Do::On { id: id.clone(), on: false }));
    alice.send(Cmd::Bots(Do::Name { id: id.clone(), name: "Cube".into() }));
    alice.send(Cmd::Bots(Do::On { id: id.clone(), on: true }));
    alice.until("it has its new name", |p| p.people.get(&bot).is_some_and(|b| b.name == "Cube"));
    rolls(&mut alice, bot, 2);
    alice.send(Cmd::Bots(Do::Remove(id.clone())));
    alice.send(start());
    let new = started(&mut alice);
    assert_ne!(new, bot, "it is another one now");
    rolls(&mut alice, new, 3);
    assert!(alice.people[&bot].bot.is_some(), "what the old one wrote still comes from a bot");
    let folders = |p: &Pc| std::fs::read_dir(p.core.dir().join("bots")).unwrap().count();
    alice.until("nothing is left of the old one", |p| folders(p) == 1);
}

/// Names that only differ in a space or a capital are still two bots, and a folder that is only there does nothing to
/// another one.
#[test]
fn bots_with_nearly_the_same_name() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let code = "from warble import Bot\n\nBot().run()\n";
    let bot = |p: &mut Pc, id: &str| {
        p.send(Cmd::Bots(Do::List));
        let id = p.hear("the bot in the folder", |e| list(e, |b| b.id == id)).id;
        p.send(Cmd::Bots(Do::Start { id: id.clone(), rooms: vec![room] }));
        let who = p.hear("it has an identity", |e| list(e, |b| b.id == id && b.on).and_then(|b| b.person));
        p.until("it is there", |p| p.people.get(&who).is_some_and(|p| p.online));
        who
    };
    write(alice.core.dir(), "Dice bot", code);
    let first = bot(&mut alice, "dice bot");

    // It kept its things in a folder with nothing but its name before.
    let (name, dir) = alice.off();
    let at = std::fs::read_dir(dir.join("bots")).unwrap().next().unwrap().unwrap().path();
    std::fs::rename(at, dir.join("bots/dice-bot")).unwrap();
    warble_sync::store::Store::open(&dir.join("warble.db"), &[7; 32]).unwrap().unset("bot place dice bot").unwrap();
    write(&dir, "Dice-bot", code);
    let mut alice = Pc::at(&name, dir);
    alice.until("it comes back", |p| p.people.get(&first).is_some_and(|p| p.online));
    let second = bot(&mut alice, "dice-bot");
    assert_ne!(first, second);
    let mut alice = alice.again();
    alice.until("both come back", |p| [first, second].iter().all(|b| p.people.get(b).is_some_and(|p| p.online)));

    alice.send(Cmd::Bots(Do::Remove("dice-bot".into())));
    alice.until("it leaves", |p| p.rooms[&room].members.len() == 2);
    let mut alice = alice.again();
    alice.until("the other one stays", |p| p.people.get(&first).is_some_and(|p| p.online));
    assert_eq!(std::fs::read_dir(alice.core.dir().join("bots")).unwrap().count(), 1);
}

/// What another bot said isn't for a bot, also when that one has left before it hears of it.
#[test]
fn a_bot_does_not_hear_one_that_left() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let code = "from warble import Bot\n\nbot = Bot()\n\n@bot.on(\"message\")\ndef heard(m):\n    \
                m.reply(f\"heard {m.by.name}\")\n\n@bot.command(\"call\", \"Says something\")\ndef call(c):\n    \
                c.room.say(\"@Ear hello\")\n\nbot.run()\n";
    let mut bots = vec![];
    for name in ["Ear", "Mouth"] {
        write(alice.core.dir(), name, code);
        alice.send(Cmd::Bots(Do::List));
        let id = alice.hear("the bot in the folder", |e| list(e, |b| b.name == name)).id;
        alice.send(Cmd::Bots(Do::Start { id: id.clone(), rooms: vec![room] }));
        let bot =
            alice.hear("it is on", |e| list(e, |b| b.name == name && b.on && b.rooms == [room]).and_then(|b| b.person));
        let knows = |p: &PersonView| p.online && p.bot.as_ref().is_some_and(|b| b.commands.len() == 1);
        alice.until("it is there", |p| p.people.get(&bot).is_some_and(knows));
        bots.push((id, bot));
    }
    let [(ear, e), (mouth, m)] = &bots[..] else { unreachable!() };
    alice.send(Cmd::Bots(Do::On { id: ear.clone(), on: false }));
    alice.until("one is off", |p| !p.people[e].online);
    use_it(&alice, room, *m, "call", vec![]);
    alice.until("the other says something", |p| says(p, *m, "@Ear hello"));
    alice.send(Cmd::Bots(Do::Remove(mouth.clone())));
    alice.until("it is gone", |p| !p.rooms[&room].members.iter().any(|(w, _)| w == m));
    alice.send(Cmd::Bots(Do::On { id: ear.clone(), on: true }));
    alice.until("the first one is back", |p| p.people[e].online);
    alice.say(room, "@Ear and me?");
    alice.until("it answers", |p| says(p, *e, "heard Alice"));
    assert!(!says(&alice, *e, "heard Mouth"));
}

/// A bot that can't stay up isn't shown as if it were fine.
#[test]
fn a_bot_that_crashes() {
    common::log();
    let mut alice = Pc::person("Alice");
    write(alice.core.dir(), "Shaky", "raise SystemExit(3)\n");
    alice.send(Cmd::Bots(Do::List));
    let b = alice.hear("the bot in the folder", |e| list(e, |b| b.name == "Shaky"));
    assert_eq!(b.broken, None);
    alice.send(Cmd::Bots(Do::On { id: b.id, on: true }));
    let why = alice.hear("it crashed", |e| list(e, |b| b.on && b.broken.is_some())).broken.unwrap();
    assert!(why.contains("starting again"), "{why}");
}

#[test]
fn a_bot_on_another_machine() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let link = alice.invite(room, false);
    let mut bob = Pc::person("Bob");
    bob.join(&link);
    let gone = bob.id();
    alice.until("he said his name", |p| p.people.get(&gone).is_some_and(|x| x.name == "Bob"));
    drop(bob);
    alice.send(Cmd::Bots(Do::Code { name: "Helper".into(), rooms: vec![room] }));
    let code = alice.hear("a code", |e| match e {
        Event::Bots(Tell::Code { code, .. }) => Some(code.clone()),
        _ => None,
    });
    let mut tower = Pc::new("Tower");
    helper(tower.core.dir());
    tower.until("nobody is here", |p| p.fresh);
    tower.send(Cmd::RunBot("nonsense".into()));
    tower.hear("it isn't a code", |e| matches!(e, Event::Linking(Linking::Wrong)).then_some(()));
    tower.send(Cmd::RunBot(code));
    let machine = alice.hear("someone uses it", |e| match e {
        Event::Bots(Tell::Asks { machine }) => Some(machine.clone()),
        _ => None,
    });
    assert_eq!(machine, "Tower's PC");
    tower.hear("it waits", |e| matches!(e, Event::Bots(Tell::Waiting)).then_some(()));
    alice.send(Cmd::Bots(Do::Allow(true)));
    let name = alice.hear("it got there", |e| match e {
        Event::Bots(Tell::Came(name)) => Some(name.clone()),
        _ => None,
    });
    assert_eq!(name, "Helper");
    tower.until("it is the bot now", |p| p.me.as_ref().is_some_and(|m| m.name == "Helper"));
    let bot = tower.id();
    tower.until("it also knows who isn't here", |p| p.people.get(&gone).is_some_and(|x| x.name == "Bob"));
    alice.until("it is online with its commands", |p| {
        p.people.get(&bot).is_some_and(|p| p.online && p.bot.as_ref().is_some_and(|b| b.commands.len() == 6))
    });
    use_it(&alice, room, bot, "echo", vec![("Text", text("ho")), ("Times", text("1"))]);
    let m = alice.reads(room, "ho");
    assert_eq!(m.who, bot);
    // Someone without a link to the bot gets its suggestions as well. The others pass on what they can't read.
    let mut carol = Pc::person("Carol");
    carol.join(&link);
    carol.until("she sees the bot's commands", |p| {
        p.people.get(&bot).is_some_and(|p| p.bot.as_ref().is_some_and(|b| b.commands.len() == 6))
    });
    let ends = [&carol, &tower].map(|p| p.me.as_ref().unwrap().device);
    for (cut, typed) in [(false, "x"), (true, "y")] {
        set_cut(ends[0], ends[1], cut);
        let (command, param, text) = ("echo".into(), "Text".into(), typed.into());
        carol.send(Cmd::Bots(Do::Typing { chat: room, bot, command, param, text }));
        let options = carol.hear("suggestions", |e| match e {
            Event::Bots(Tell::Suggest { text, options, .. }) if text == typed => Some(options.clone()),
            _ => None,
        });
        assert_eq!(options, [format!("{typed}a"), format!("{typed}b")]);
    }
    set_cut(ends[0], ends[1], false);
    drop(carol);

    let b = alice.hear("its log comes along", |e| list(e, |b| !b.log.is_empty()));
    assert_eq!((b.host.as_str(), b.rooms.as_slice()), ("Tower's PC", &[room][..]));

    // Its owner turns it off and on from afar.
    alice.send(Cmd::Bots(Do::On { id: b.id.clone(), on: false }));
    alice.hear("it is off", |e| list(e, |b| !b.on));
    alice.until("everyone sees that", |p| !p.people[&bot].online);
    let (name, dir) = tower.off();
    alice.hear("its computer is away", |e| list(e, |b| b.away));
    alice.send(Cmd::Bots(Do::On { id: b.id.clone(), on: true }));
    alice.hear("nothing comes of it", |e| matches!(e, Event::Refused(_)).then_some(()));
    let mut tower = Pc::at(&name, dir);
    tower.until("it is back", |p| p.me.as_ref().is_some_and(|m| m.id == bot));
    alice.hear("it can be reached and is still off", |e| list(e, |b| !b.away && !b.on));
    std::thread::sleep(std::time::Duration::from_secs(3));
    alice.until("nobody sees it come back", |p| !p.people[&bot].online);
    alice.send(Cmd::Bots(Do::On { id: b.id.clone(), on: true }));
    alice.hear("it is on", |e| list(e, |b| b.on));
    alice.until("everyone sees that, too", |p| p.people[&bot].online);
    use_it(&alice, room, bot, "test count", vec![]);
    alice.reads(room, "1");

    // It is still the same bot after a restart.
    let mut tower = tower.again();
    tower.until("it is back", |p| p.me.as_ref().is_some_and(|m| m.id == bot));
    alice.within(60, "it is online again", |p| p.people[&bot].online);
    use_it(&alice, room, bot, "test count", vec![]);
    alice.reads(room, "2");

    // Someone puts an old copy of its files back. It goes on with a new key, and its owner still finds it.
    let device = tower.me.as_ref().unwrap().device;
    let (name, dir) = tower.off();
    let old = common::folder("old copy");
    common::copy(&dir, &old);
    let mut tower = Pc::at(&name, dir);
    alice.within(60, "it is online after the copy", |p| p.people[&bot].online);
    use_it(&alice, room, bot, "test count", vec![]);
    alice.reads(room, "3");
    tower.until("it is back", |p| p.me.is_some());
    drop(tower);
    let mut tower = Pc::at(&name, old);
    tower.within(60, "it has a new key", |p| p.me.as_ref().is_some_and(|m| m.id == bot && m.device != device));
    std::thread::sleep(std::time::Duration::from_secs(3));
    alice.within(60, "it is online with the new key", |p| p.people[&bot].online);
    use_it(&alice, room, bot, "echo", vec![("Text", text("new key")), ("Times", text("1"))]);
    alice.reads(room, "new key");

    alice.send(Cmd::Bots(Do::Remove(b.id)));
    tower.until("nobody is here any more", |p| p.fresh);
    let (name, dir) = alice.off();
    let mut alice = Pc::at(&name, dir);
    alice.until("what it wrote still has its name", |p| p.people.get(&bot).is_some_and(|x| x.name == "Helper"));
}

/// The other machine is turned off before its owner has said yes. They hear of that, and there is no bot.
#[test]
fn a_machine_that_does_not_wait() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    alice.send(Cmd::Bots(Do::Code { name: "Spare".into(), rooms: vec![room] }));
    let code = alice.hear("a code", |e| match e {
        Event::Bots(Tell::Code { code, .. }) => Some(code.clone()),
        _ => None,
    });
    let mut tower = Pc::new("Tower");
    tower.until("nobody is here", |p| p.fresh);
    tower.send(Cmd::RunBot(code));
    alice.hear("someone uses it", |e| matches!(e, Event::Bots(Tell::Asks { .. })).then_some(()));
    drop(tower);
    alice.hear("it is gone", |e| matches!(e, Event::Bots(Tell::Left)).then_some(()));
    alice.send(Cmd::Bots(Do::Allow(true)));
    std::thread::sleep(std::time::Duration::from_secs(1));
    alice.see();
    assert!(!alice.rest.iter().any(|e| list(e, |b| b.name == "Spare").is_some()), "there is no bot");
}

/// A spare device of someone becomes their bot. They stay signed in there until that has worked, and then nothing of them
/// is left.
#[test]
fn a_device_becomes_a_bot() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let mut tower = link(&mut alice, "Tower");
    helper(tower.core.dir());
    tower.until("the room is there", |p| p.rooms.contains_key(&room));
    let person = tower.id();
    tower.fresh = false;
    let code = |alice: &mut Pc| {
        alice.send(Cmd::Bots(Do::Code { name: "Helper".into(), rooms: vec![room] }));
        alice.hear("a code", |e| match e {
            Event::Bots(Tell::Code { code, .. }) => Some(code.clone()),
            _ => None,
        })
    };
    let asked = |alice: &mut Pc, tower: &mut Pc, code: String, yes: bool| {
        tower.send(Cmd::RunBot(code));
        alice.hear("someone uses it", |e| matches!(e, Event::Bots(Tell::Asks { .. })).then_some(()));
        tower.hear("it waits", |e| matches!(e, Event::Bots(Tell::Waiting)).then_some(()));
        alice.send(Cmd::Bots(Do::Allow(yes)));
    };

    tower.send(Cmd::RunBot("nonsense".into()));
    tower.hear("it isn't a code", |e| matches!(e, Event::Linking(Linking::Wrong)).then_some(()));
    let no = code(&mut alice);
    asked(&mut alice, &mut tower, no, false);
    tower.hear("it wasn't allowed", |e| matches!(e, Event::Linking(Linking::Failed)).then_some(()));
    tower.say(room, "still me");
    let m = alice.reads(room, "still me");
    assert_eq!(m.who, person);
    assert!(!tower.fresh);

    let yes = code(&mut alice);
    asked(&mut alice, &mut tower, yes, true);
    tower.until("it is the bot now", |p| p.me.as_ref().is_some_and(|m| m.name == "Helper"));
    assert!(tower.fresh, "nobody was signed in for a moment");
    let bot = tower.id();
    assert_ne!(bot, person);
    alice.until("the device is gone", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 1));
    alice.until("it is online with its commands", |p| {
        p.people.get(&bot).is_some_and(|p| p.online && p.bot.as_ref().is_some_and(|b| !b.commands.is_empty()))
    });
    use_it(&alice, room, bot, "echo", vec![("Text", text("ho")), ("Times", text("1"))]);
    assert_eq!(alice.reads(room, "ho").who, bot);

    let mut tower = tower.again();
    tower.until("it stays the bot", |p| p.me.as_ref().is_some_and(|m| m.id == bot));
}

/// Someone's device is on its way to become a bot when it is turned off or loses its power. It is the bot at the next
/// start, and nothing of the person is left.
#[test]
fn a_device_becomes_a_bot_after_all() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let mut tower = link(&mut alice, "Tower");
    helper(tower.core.dir());
    tower.until("the room is there", |p| p.rooms.contains_key(&room));
    let person = tower.id();
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "notes").unwrap();
    let a = Attach { path: dir.join("notes.txt"), name: "notes.txt".into(), kind: FileKind::Other };
    alice.send(Cmd::Say { chat: room, text: "for you".into(), re: None, files: vec![a], post: 0 });
    tower.until("the file is here", |p| p.msg(room, "for you").is_some_and(|m| m.files[0].1 == Have::Here));
    let files = |d: &std::path::Path| std::fs::read_dir(d.join("files")).unwrap().count();
    assert_eq!(files(&tower.dir), 1);

    alice.send(Cmd::Bots(Do::Code { name: "Helper".into(), rooms: vec![room] }));
    let code = alice.hear("a code", |e| match e {
        Event::Bots(Tell::Code { code, .. }) => Some(code.clone()),
        _ => None,
    });
    tower.send(Cmd::RunBot(code));
    alice.hear("someone uses it", |e| matches!(e, Event::Bots(Tell::Asks { .. })).then_some(()));
    alice.send(Cmd::Bots(Do::Allow(true)));
    alice.until("the device is gone", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 1));
    // What a power cut would leave at this moment.
    let cut = common::folder("Tower");
    common::copy(&tower.dir, &cut);
    assert_eq!(files(&cut), 1);
    let (name, off) = tower.off();
    assert_eq!(files(&off), 0, "it was turned off properly");

    let mut tower = Pc::at(&name, cut);
    tower.until("it is the bot", |p| p.me.as_ref().is_some_and(|m| m.name == "Helper"));
    assert_ne!(tower.id(), person);
    assert_eq!(files(&tower.dir), 0);
    let bot = tower.id();
    alice.until("it is online", |p| p.people.get(&bot).is_some_and(|b| b.online));
    let _ = tower.off();
    let mut tower = Pc::at(&name, off);
    tower.until("so it is where it was turned off", |p| p.me.as_ref().is_some_and(|m| m.id == bot));
    let _ = std::fs::remove_dir_all(dir);
}

/// The machine takes a while to start as the bot. Its owner takes another address because a device of theirs is gone, but
/// only once the bot has come, as it knows no other way to them.
#[test]
fn a_device_takes_a_while_to_become_a_bot() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    let mut tower = link(&mut alice, "Tower");
    helper(tower.core.dir());
    tower.until("the room is there", |p| p.rooms.contains_key(&room));
    alice.send(Cmd::Bots(Do::Code { name: "Helper".into(), rooms: vec![room] }));
    let code = alice.hear("a code", |e| match e {
        Event::Bots(Tell::Code { code, .. }) => Some(code.clone()),
        _ => None,
    });
    tower.send(Cmd::RunBot(code));
    alice.hear("someone uses it", |e| matches!(e, Event::Bots(Tell::Asks { .. })).then_some(()));
    alice.send(Cmd::Bots(Do::Allow(true)));
    alice.until("the device is gone", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 1));
    let (name, off) = tower.off();
    std::thread::sleep(std::time::Duration::from_secs(8));
    let mut tower = Pc::at(&name, off);
    tower.until("it is the bot", |p| p.me.as_ref().is_some_and(|m| m.name == "Helper"));
    let bot = tower.id();
    alice.until("it is online", |p| p.people.get(&bot).is_some_and(|b| b.online));
}

/// A bot's machine may be the reason for a new identity, so nobody goes there with the old keys afterwards.
#[test]
fn a_reset_stays_away_from_bots() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    alice.send(Cmd::Bots(Do::Code { name: "Helper".into(), rooms: vec![room] }));
    let code = alice.hear("a code", |e| match e {
        Event::Bots(Tell::Code { code, .. }) => Some(code.clone()),
        _ => None,
    });
    let mut tower = Pc::new("Tower");
    helper(tower.core.dir());
    tower.until("nobody is here", |p| p.fresh);
    tower.send(Cmd::RunBot(code));
    alice.hear("someone uses it", |e| matches!(e, Event::Bots(Tell::Asks { .. })).then_some(()));
    alice.send(Cmd::Bots(Do::Allow(true)));
    let old = alice.id();
    tower.until("it knows its owner", |p| p.people.get(&old).is_some_and(|a| a.online));
    let (name, dir) = tower.off();
    alice.send(Cmd::Words);
    let code = alice.hear("24 words", |e| match e {
        Event::Words(w) => Some(w.join(" ")),
        _ => None,
    });
    alice.send(Cmd::NewIdentity(common::secret(&code)));
    alice
        .until("she is someone new with her name", |p| p.me.as_ref().is_some_and(|m| m.id != old && m.name == "Alice"));
    let mut tower = Pc::at(&name, dir);
    tower.until("it is back", |p| p.me.is_some());
    let end = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < end {
        tower.see();
        alice.see();
        assert!(!tower.people.get(&old).is_some_and(|a| a.online), "it sees her");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Two versions have to understand each other, because friends don't update on the same day. `WARBLE_OTHER` is the
/// `warble-headless` of another one.
#[test]
#[ignore = "needs another version of Warble"]
fn a_bot_of_another_version() {
    common::log();
    let mut alice = Pc::person_outside("Alice");
    let room = alice.make_room("Lab");
    alice.send(Cmd::Bots(Do::Code { name: "Helper".into(), rooms: vec![room] }));
    let code = alice.hear("a code", |e| match e {
        Event::Bots(Tell::Code { code, .. }) => Some(code.clone()),
        _ => None,
    });
    let there = common::folder("Tower");
    helper(&there);
    let mut other = std::process::Command::new(std::env::var_os("WARBLE_OTHER").expect("WARBLE_OTHER isn't set"))
        .env("WARBLE_DATA", there.join("data"))
        .env("WARBLE_BOTS", there.join("bots-here"))
        .env("WARBLE_CODE", code)
        .spawn()
        .unwrap();
    alice.hear("someone uses it", |e| matches!(e, Event::Bots(Tell::Asks { .. })).then_some(()));
    alice.send(Cmd::Bots(Do::Allow(true)));
    let ready = |p: &&PersonView| p.online && p.bot.as_ref().is_some_and(|b| b.commands.len() == 6);
    alice.within(60, "it is online with its commands", |p| p.people.values().any(|x| ready(&x)));
    let bot = alice.people.values().find(ready).unwrap().id;
    use_it(&alice, room, bot, "echo", vec![("Text", text("ho")), ("Times", text("1"))]);
    assert_eq!(alice.reads(room, "ho").who, bot);
    other.kill().unwrap();
    other.wait().unwrap();
}

/// Plays a tone for a second when a person comes into voice.
const SINGER: &str = r#"
import math, struct
from warble import Bot
bot = Bot()

@bot.command("ready")
def ready(c):
    pass

@bot.on("voice_joined")
def come(v):
    if v.person.bot:
        return
    v.room.join_voice(v.side)
    tone = [int(8000 * math.sin(i * 440 * 2 * math.pi / 48000)) for i in range(4800)]
    for _ in range(40):
        bot.play(b"".join(struct.pack("<hh", s, s) for s in tone))
    bot.leave_voice()

bot.run()
"#;

/// Says who made a sound, once it is sure.
const LISTENER: &str = r#"
import struct
from warble import Bot
bot = Bot()
loud = {}

@bot.command("ready")
def ready(c):
    pass

@bot.on("voice_joined")
def come(v):
    if not v.person.bot:
        v.room.join_voice(v.side)
        bot.listen()

@bot.on("sound")
def sound(s):
    if max(struct.unpack(f"<{len(s.pcm) // 2}h", s.pcm)) > 4000:
        loud[s.person.name] = loud.get(s.person.name, 0) + 1
        if loud[s.person.name] == 50:
            next(iter(bot.rooms.values())).say(f"I hear {s.person.name}")

bot.run()
"#;

#[test]
fn bots_in_voice() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lab");
    write(alice.core.dir(), "Singer", SINGER);
    write(alice.core.dir(), "Listener", LISTENER);
    alice.send(Cmd::Bots(Do::List));
    for id in ["singer", "listener"] {
        alice.send(Cmd::Bots(Do::On { id: id.into(), on: true }));
        alice.send(Cmd::Bots(Do::Rooms { id: id.into(), rooms: vec![room] }));
    }
    let listener = alice.hear("both are there", |e| {
        list(e, |b| b.id == "singer" && b.rooms == [room]).and(list(e, |b| b.id == "listener" && b.rooms == [room]))
    });
    let ready = |p: &PersonView| p.online && p.bot.as_ref().is_some_and(|b| b.commands.len() == 1);
    alice.until("both are ready", |p| p.people.values().filter(|p| ready(p)).count() == 2);
    alice.send(Cmd::Voice { room, side: String::new() });
    alice.until("both come along", |p| p.rooms[&room].voice.iter().map(|(_, l)| l.len()).sum::<usize>() == 3);
    let m = alice.reads(room, "I hear Singer");
    assert_eq!(Some(m.who), listener.person);
    alice.until("the singer goes", |p| p.rooms[&room].voice.iter().map(|(_, l)| l.len()).sum::<usize>() == 2);
}

/// A bot holds what is said to its owner while they are away, also where the other one began to write.
#[test]
fn a_bot_holds_messages() {
    common::log();
    let mut hana = Pc::person("Hana");
    let room = hana.make_room("Lab");
    let link = hana.invite(room, false);
    let mut finn = Pc::person("Finn");
    finn.join(&link);
    hana.send(Cmd::Bots(Do::Code { name: "Keeper".into(), rooms: vec![room] }));
    let code = hana.hear("a code", |e| match e {
        Event::Bots(Tell::Code { code, .. }) => Some(code.clone()),
        _ => None,
    });
    let mut tower = Pc::new("Tower");
    tower.until("nobody is here", |p| p.fresh);
    tower.send(Cmd::RunBot(code));
    hana.hear("someone uses it", |e| matches!(e, Event::Bots(Tell::Asks { .. })).then_some(()));
    hana.send(Cmd::Bots(Do::Allow(true)));
    tower.until("it is the bot now", |p| p.me.as_ref().is_some_and(|m| m.name == "Keeper"));
    let (bot, her) = (tower.id(), hana.id());
    finn.until("the bot is online", |p| p.people.get(&bot).is_some_and(|b| b.online));
    hana.send(Cmd::HoldMessages(Some(bot)));
    hana.until("it is chosen", |p| p.me.as_ref().is_some_and(|m| m.holds == Some(bot)));
    finn.say(her, "hello");
    hana.reads(finn.id(), "hello");
    finn.until("she knows of it", |p| p.msg(her, "hello").is_some_and(|m| m.wait.is_none()));
    let (name, dir) = hana.off();
    finn.until("she is gone", |p| !p.people[&her].online);
    finn.say(her, "are you there?");
    finn.within(60, "the bot has it", |p| p.msg(her, "are you there?").is_some_and(|m| m.held.is_some()));
    let him = finn.id();
    drop(finn);
    let mut hana = Pc::at(&name, dir);
    hana.within(60, "it comes from the bot", |p| {
        p.chats.get(&him).is_some_and(|c| c.msgs.iter().any(|m| m.text == "are you there?"))
    });
    std::thread::sleep(std::time::Duration::from_secs(1));
    let (_, dir) = tower.off();
    let store = warble_sync::store::Store::open(&dir.join("warble.db"), &[7; 32]).unwrap();
    assert!(store.all::<()>("bag ").is_ok_and(|b| b.is_empty()), "the bot keeps nothing that has arrived");
}
