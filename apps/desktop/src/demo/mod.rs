// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Made-up people, rooms and messages, for tests and for pictures of the app. Nothing here is real.

pub mod boards;
pub mod pace;
pub mod smooth;
#[cfg(test)]
mod calls;
#[cfg(test)]
mod tests;
pub mod tiles;
#[cfg(test)]
mod writing;

use std::path::PathBuf;

use warble_ui::Picture;

use crate::app::{App, Place, Usage, Used, dm};
use crate::model::{
    Art, Att, Bot, Chat, Choice, Command, Device, Emoji, File, Have, Id, Invite, Kind, Knock, Link, ME, Msg, MyBot,
    Notice, Notify, Param, Person, Portrait, Question, Role, Room, Shareable, Source, Stream, Wait,
};
use crate::view::art::preset_picture;

/// A Thursday evening, five to nine.
pub const NOW: i64 = 1_797_540_900_000;
const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;

/// A time of day, so many days ago.
pub fn at(days: i64, hour: i64, minute: i64) -> i64 {
    NOW - days * DAY + ((hour * 60 + minute) - (20 * 60 + 55)) * MINUTE
}

pub fn scene(name: &str) -> Picture {
    thread_local!(static ALL: std::cell::RefCell<std::collections::HashMap<String, Picture>> = Default::default());
    ALL.with_borrow_mut(|l| {
        l.entry(name.to_owned())
            .or_insert_with(|| {
                let data: &[u8] = match name {
                    "crown" => include_bytes!("../../assets/demo/crown.webp"),
                    "map" => include_bytes!("../../assets/demo/map.webp"),
                    "planner" => include_bytes!("../../assets/demo/planner.webp"),
                    "camp" => include_bytes!("../../assets/demo/camp.webp"),
                    "editor" => include_bytes!("../../assets/demo/editor.webp"),
                    "wall" => include_bytes!("../../assets/demo/wall.webp"),
                    _ => include_bytes!("../../assets/demo/sea.webp"),
                };
                let of = image::load_from_memory(data).map(|i| i.to_rgba8()).unwrap_or_default();
                Picture::pixels(of.width(), of.height(), of.into_raw())
            })
            .clone()
    })
}

fn emoji(name: &str) -> Emoji {
    let picture = match name {
        "owl" => Picture::svg(include_str!("../../assets/demo/owl.svg")),
        "lowtide" => Picture::svg(include_str!("../../assets/demo/wave.svg")),
        "natural20" => Picture::svg(include_str!("../../assets/demo/dice.svg")),
        "blackcat" => preset_picture("cat").unwrap_or_else(|| scene("sea")),
        _ => preset_picture("shroom").unwrap_or_else(|| scene("sea")),
    };
    Emoji { name: name.into(), picture }
}

struct Who(&'static str, &'static str, &'static str, &'static str, u32, &'static str);

fn people(a: &mut App) {
    // Id, picture, colour, how you reach them, how fast, and the finer print.
    let all = [
        Who("Alice", "moon", "", "Direct", 18, "IPv6"),
        Who("Bob", "shroom", "", "Same network", 2, "LAN"),
        Who("Dave", "", "#CFDDB8", "Direct", 24, "IPv4"),
        Who("Erin", "leaf", "", "Through Bob", 41, "Forwarded by a member"),
        Who("Frank", "frank", "", "Relay", 88, "Looking for a better path"),
        Who("Grace", "", "#DACBE8", "", 0, ""),
        Who("Heidi", "cat", "", "Direct", 33, "IPv4"),
        Who("Judy", "", "#F3CFC0", "Direct", 27, "IPv6"),
        Who("Trent", "planet", "", "Direct", 36, "IPv4"),
        Who("Victor", "", "#BFD9E6", "", 0, ""),
        Who("Peggy", "", "#D9D3EE", "Relay", 92, "Until they accept"),
        Who("Wendy", "", "#C9DDE3", "Relay", 84, "Until you accept"),
        Who("Mallory", "", "#E9CFC6", "Relay", 101, "Until you accept"),
        Who("Walter", "", "#D3DCC6", "Direct", 29, "IPv4"),
        Who("Eve", "", "#EBDCB4", "Relay", 97, "Until you accept"),
    ];
    for Who(name, face, color, how, ms, detail) in all {
        let art = preset_picture(face).map_or(Art::Letter, Art::Picture);
        let p = Person {
            name: name.into(),
            art,
            on: !how.is_empty(),
            how: how.into(),
            ms,
            detail: detail.into(),
            ..Person::default()
        };
        let p = if color.is_empty() { p } else { Person { color: color.into(), ..p } };
        a.people.insert(name.to_lowercase().into(), p);
    }
    a.edit("alice").verified = true;
    a.edit("bob").verified = true;
    a.edit("bob").volume = 80;
    a.edit("frank").fresh = true;
    a.edit("dave").note = "Getting food".into();
    a.edit("dave").mute = true;
    a.edit("heidi").note = "Listening only, baby is asleep".into();
    a.edit("grace").seen = "yesterday".into();
    a.edit("victor").seen = "2 days ago".into();
    a.edit("alice").talk = true;
    let me = a.edit(ME);
    me.name = "Carol".into();
    me.art = preset_picture("peak").map_or(Art::Letter, Art::Picture);
}

fn text(name: &str, hint: &str) -> Param {
    Param { name: name.into(), hint: hint.into(), ..Param::default() }
}

fn choose(name: &str, options: &[&str]) -> Param {
    let options: Vec<String> = options.iter().map(|o| (*o).to_owned()).collect();
    Param { name: name.into(), kind: Kind::Pick, start: options[0].clone(), options, ..Param::default() }
}

/// The song and how loud, as the music bot asks for them.
pub fn play() -> Command {
    let songs = ["Paper Lanterns", "Harbor Lights", "Slow Tide"].map(str::to_owned).to_vec();
    let loud = Param {
        name: "Volume".into(),
        kind: Kind::Number { min: 0, max: 100 },
        start: "60".into(),
        optional: true,
        ..Param::default()
    };
    Command {
        name: "play".into(),
        about: "Play a song".into(),
        params: vec![Param { options: songs, ..text("Song", "A name or a link") }, loud],
    }
}

fn bots(a: &mut App) {
    let simple = |name: &str, about: &str| Command { name: name.into(), about: about.into(), params: Vec::new() };
    let when = ["Tonight, 9:00 PM", "Tomorrow, 8:00 PM", "Saturday, 2:00 PM", "Sunday, 4:00 PM"];
    let plan = Command {
        name: "plan".into(),
        about: "Ask who’s in".into(),
        params: vec![text("What", "Boss rush"), choose("When", &when)],
    };
    let mut dice = choose("Dice", &["d6", "2d6", "d20"]);
    dice.start = "d20".into();
    let roll = Command { name: "roll".into(), about: "Roll some dice".into(), params: vec![dice] };
    let mut add = |id: &str,
                   name: &str,
                   owner: &str,
                   icon: &'static str,
                   color: &str,
                   how: (&str, u32, &str),
                   about: &str,
                   l: Vec<Command>| {
        let bot = Bot { owner: owner.into(), keeps: about.is_empty(), about: about.into(), commands: l, quiet: false };
        let p = Person {
            name: name.into(),
            art: Art::Icon(icon),
            color: color.into(),
            on: true,
            how: how.0.into(),
            ms: how.1,
            detail: how.2.into(),
            bot: Some(bot),
            ..Person::default()
        };
        a.people.insert(id.into(), p);
    };
    let songs = vec![play(), simple("skip", "Skip this song"), simple("queue", "See what’s next")];
    add(
        "jukebox",
        "Jukebox",
        "bob",
        "audio-lines",
        "#E6D3C3",
        ("Same network", 3, "LAN"),
        "Plays music in voice",
        songs,
    );
    add(
        "planner",
        "Planner",
        "alice",
        "calendar-check",
        "#CBDCE6",
        ("Direct", 19, "IPv6"),
        "Asks who’s in",
        vec![plan],
    );
    add("lamplighter", "Lamplighter", "grace", "flame", "#F0DDB8", ("Direct", 22, "IPv4"), "", Vec::new());
    add("nest", "Nest", ME, "moon-star", "#D9D3EE", ("Same network", 1, "LAN"), "", Vec::new());
    add("porter", "Porter", ME, "bot", "#E8E2D4", ("Same network", 1, ""), "", Vec::new());
    add("roller", "Roller", ME, "dices", "#CFDDB8", ("This device", 0, ""), "Rolls dice", vec![roll]);
    let line = |t: &str, w: &str| (t.to_owned(), w.to_owned());
    let nest = MyBot {
        id: "nest".into(),
        on: true,
        host: "Tower".into(),
        rooms: vec!["dice".into(), "fam".into(), "tide".into()],
        log: vec![
            line("6:00 PM", "Started on Tower"),
            line("6:00 PM", "Connected as Carol’s bot, in 3 rooms"),
            line("7:14 PM", "Passed 14 messages to Victor"),
            line("7:52 PM", "Victor went offline"),
            line("7:58 PM", "Got 3 new messages from Bob"),
        ],
        ..MyBot::default()
    };
    a.bots = vec![nest, MyBot { id: "roller".into(), on: true, rooms: vec!["dice".into()], ..MyBot::default() }];
}

fn rooms(a: &mut App) {
    let room = |name: &str, icon: &'static str, members: &[(&str, Role)], voice: &[(&str, &[&str])]| Room {
        name: name.into(),
        art: Art::Icon(icon),
        members: members.iter().map(|(u, r)| ((*u).into(), *r)).collect(),
        voice: voice.iter().map(|(n, l)| ((*n).into(), l.iter().map(|u| (*u).into()).collect())).collect(),
        emoji: ["owl", "blackcat", "lowtide", "natural20", "shroom"].map(emoji).to_vec(),
        ..Room::default()
    };
    use Role::{Admin as A, Member as M, Owner as O};
    let owls = [
        (ME, O),
        ("alice", A),
        ("bob", M),
        ("dave", M),
        ("erin", M),
        ("frank", M),
        ("grace", M),
        ("heidi", M),
        ("jukebox", M),
        ("planner", M),
        ("lamplighter", M),
    ];
    let build = [("judy", O), ("trent", A), (ME, M), ("heidi", M), ("victor", M)];
    let dice = [("bob", O), (ME, A), ("alice", M), ("victor", M), ("grace", M), ("nest", M), ("roller", M)];
    let fam = [("grace", O), (ME, M), ("victor", M), ("nest", M)];
    let tide = [("heidi", O), ("dave", M), (ME, M), ("trent", M), ("nest", M)];
    let talk: &[(&str, &[&str])] = &[("", &["alice", "bob", "dave", ME]), ("Ranked", &["erin", "frank"])];
    a.rooms = vec![
        ("owls".into(), room("Night Owls", "moon-star", &owls, talk)),
        ("build".into(), room("Sunday Builders", "hammer", &build, &[("", &["judy", "trent", "heidi"])])),
        ("dice".into(), room("Board game night", "dices", &dice, &[("", &[])])),
        ("fam".into(), room("Family", "house", &fam, &[("", &[])])),
        ("tide".into(), room("Low Tide Raiders", "waves", &tide, &[("", &[])])),
    ];
    if let Some(r) = a.room_mut("tide") {
        (r.notify, r.muted) = (Notify::Nothing, true);
    }
    let codes = [
        ("owls", "48213 90577 16604 33958 71240 05836"),
        ("build", "70518 22946 81135 60427 39058 14673"),
        ("dice", "15590 63372 48901 27746 90314 58265"),
        ("fam", "33107 78452 96018 54263 11879 40596"),
        ("tide", "90246 11873 57720 38461 02695 74318"),
    ];
    a.codes = codes.iter().map(|(r, c)| ((*r).into(), (*c).to_owned())).collect();
    let invite = |id: &str, by: &str, left: &str, used, history| Invite {
        id: id.into(),
        by: by.into(),
        left: left.into(),
        used,
        history,
    };
    for r in ["owls", "build", "dice", "fam", "tide"] {
        let l = vec![
            invite("1", ME, "5 days left", 1, false),
            invite("2", "alice", "6 days left", 1, false),
            invite("3", "bob", "4 days left", 0, true),
        ];
        a.invites.insert(r.into(), l);
        for history in [false, true] {
            a.invite_links.insert((r.into(), history), INVITE.into());
        }
    }
}

pub const INVITE: &str = "https://pjs.github.io/warble/#room/q7Zk2vXn9TfRb4LmW8sYpHc3Jd6GtAe5uN1xKwV0";
/// An invite that has run out.
pub const OLD_INVITE: &str = "https://pjs.github.io/warble/#room/m3Hw7pQeV1sKx9TzBn5LcRj2Yf8GuDa4oWk6";
pub const SEED: &str = "harbor lantern velvet cousin orbit maple drift pencil winter saddle echo garden thimble copper ripple window meadow anchor biscuit falcon ember quiet ladder bridge";

pub fn ids(l: &[&str]) -> Vec<Id> {
    l.iter().map(|u| (*u).into()).collect()
}

/// A message, with an id of its own.
pub fn say(id: &str, who: &str, at: i64, text: &str) -> Msg {
    Msg { id: id.into(), who: who.into(), at, text: text.into(), ..Msg::default() }
}

pub fn notice(id: &str, at: i64, what: Notice) -> Msg {
    Msg { id: id.into(), at, notice: Some(what), ..Msg::default() }
}

fn with(m: Msg, files: Vec<Att>) -> Msg {
    Msg { files, ..m }
}

fn liked(mut m: Msg, emoji: &str, who: &[&str]) -> Msg {
    m.reactions.push((emoji.into(), ids(who)));
    m
}

fn picture(name: &str, size: u64, of: &str, shape: (u32, u32)) -> Att {
    let picture = Some(scene(of));
    Att::Picture(File { name: name.into(), size, have: Have::Here, picture, shape: Some(shape), ..File::default() })
}

fn file(name: &str, size: u64, have: Have) -> Att {
    Att::File(File { name: name.into(), size, have, ..File::default() })
}

fn chats(a: &mut App) {
    let chat = |msgs: Vec<Msg>, new: Option<&str>, unread: u32, at: u32| Chat {
        msgs,
        new: new.map(Into::into),
        unread,
        at,
        ..Chat::default()
    };
    let owls = vec![
        say("o1", "bob", at(1, 23, 2), "gg all. same time tomorrow?"),
        liked(
            say(
                "o2",
                "alice",
                at(1, 23, 4),
                "Yes. I found the shortcut on the way out, **two** jumps and you skip the whole bridge.",
            ),
            "👍",
            &["bob", "dave", ME],
        ),
        say("o3", "dave", at(1, 23, 5), "You found it by falling off the bridge"),
        say("o4", "alice", at(1, 23, 5), "I found it *quickly*"),
        notice(
            "o5",
            at(0, 17, 20),
            Notice::Joined { who: "frank".into(), by: "alice".into(), like: None, open: false },
        ),
        say("o6", "frank", at(0, 17, 22), "Hi all! Alice said there was a spare seat on Tuesdays"),
        liked(
            say("boss", "bob", at(0, 20, 12), "Boss rush at 9? I finally beat the tutorial one without crying."),
            "😂",
            &["alice", "dave", ME],
        ),
        say("o8", "alice", at(0, 20, 14), "Proud of you. Bring soup for the winter map, it drains stamina like mad."),
        liked(
            with(
                say("o9", "alice", at(0, 20, 26), "Marked the three camps. The blue one is a trap."),
                vec![picture("winter-map.png", 1_800_000, "map", (352, 198))],
            ),
            "🙏",
            &["bob", ME],
        ),
        say("men", "dave", at(0, 20, 31), "@Carol can you host? Yours is the only connection here not made of string."),
        liked(say("o11", "bob", at(0, 20, 52), "Sharing now, come look at this build"), "👀", &["alice", "dave"]),
    ];
    a.chats.insert("owls".into(), chat(owls, Some("men"), 0, 0));

    let list = "Block list for tonight:\n```\nstone brick   2,400\ndark oak        640\nlantern          96\n```";
    let gate = File {
        name: "gate-at-night.mp4".into(),
        size: 18_000_000,
        have: Have::Here,
        picture: Some(scene("crown")),
        shape: Some((1280, 720)),
        length: Some(48.0),
        ..File::default()
    };
    let moats = "moat-opinions-with-diagrams-and-a-short-history-of-moats.pdf";
    let build = vec![
        say("b1", "judy", at(0, 18, 40), "Castle walls are up. Who wants the moat?"),
        say("moat", "trent", at(0, 18, 44), "Me. I have opinions about moats."),
        liked(say("b3", "heidi", at(0, 18, 58), list), "🫡", &["trent", "judy"]),
        with(say("b4", "trent", at(0, 19, 2), "As promised, my opinions"), vec![file(moats, 3_100_000, Have::Here)]),
        with(
            say("b5", "heidi", at(0, 19, 10), "Everything is in the pack"),
            vec![file("castle-pack-v9.zip", 214_000_000, Have::There)],
        ),
        with(say("b6", "judy", at(0, 20, 20), "First look at the gate"), vec![Att::Clip(gate)]),
        Msg { re: Some("moat".into()), ..say("b7", "judy", at(0, 20, 35), "Come and tell us, voice is open") },
    ];
    a.chats.insert("build".into(), chat(build, None, 1, 0));

    let rules = Link {
        url: "https://youtube.com/watch?v=big-box-rules".into(),
        site: "YouTube".into(),
        title: "The big box, taught in 14 minutes".into(),
        text: "Slow Lantern".into(),
        still: Some(scene("camp")),
        pictured: true,
        length: Some(872.0),
        plays: true,
    };
    let watch = "Watch this first, it is a good run through\nhttps://youtube.com/watch?v=big-box-rules";
    let dice = vec![
        say("d1", "bob", at(1, 19, 15), "Next one is at mine. Vote on the big box please."),
        with(say("d2", "alice", at(1, 19, 18), watch), vec![Att::Link(rules)]),
        say("d3", "grace", at(1, 19, 40), "So not the one with the 200 page rulebook. Noted."),
        say("men2", "bob", at(0, 16, 5), "@Carol can you bring the folding table again?"),
        liked(say("men3", "alice", at(0, 16, 20), "And the good dice @Carol"), ":natural20:", &["bob"]),
    ];
    a.chats.insert("dice".into(), chat(dice, Some("men2"), 1, 2));

    let fam = vec![
        say("f1", "grace", at(4, 10, 12), "Lunch at one. Bring nothing, we have everything."),
        say("f2", "victor", at(4, 10, 30), "Bringing cake"),
        say("f3", ME, at(4, 10, 31), "Bringing a fork"),
        notice("f4", at(4, 14, 15), Notice::DeviceAdded { who: "victor".into() }),
    ];
    a.chats.insert("fam".into(), chat(fam, None, 0, 0));

    let tide = vec![
        say("t1", "heidi", at(3, 21, 10), "Setting sail in ten if anyone is around early"),
        say("t2", "dave", at(3, 21, 12), "Anyone have the reef chart?"),
        liked(
            with(
                say("t3", "heidi", at(3, 21, 20), "Four chests, no holes"),
                vec![picture("lantern-coast.png", 2_400_000, "sea", (400, 225))],
            ),
            "🏆",
            &["dave", "trent", ME],
        ),
    ];
    a.chats.insert("tide".into(), chat(tide, None, 0, 0));

    let alice = vec![
        notice("a1", at(0, 13, 10), Notice::Call { who: "alice".into(), length: 2520.0 }),
        with(
            say("a2", "alice", at(0, 18, 2), "The gate was the problem, not your mic. These are the settings I use."),
            vec![file("alice-voice.txt", 2_000, Have::Here)],
        ),
        say("a3", ME, at(0, 18, 5), "You were right, it is so much better. Thank you!"),
        say("a4", "alice", at(0, 20, 50), "Are you hosting tonight or am I?"),
    ];
    a.chats.insert(dm("alice"), chat(alice, Some("a4"), 1, 1));
    let bob = vec![
        say("p1", "bob", at(5, 15, 20), "Happy birthday!! :blackcat:"),
        say("p2", ME, at(5, 15, 24), "Thank you! Cake is on the desk, do not let the cat near it."),
    ];
    a.chats.insert(dm("bob"), chat(bob, None, 0, 0));
    let wait = |m: Msg| Msg { wait: Some(Wait::Person("grace".into())), ..m };
    let grace = vec![
        say("g1", "grace", at(1, 21, 40), "Back at the weekend, bad signal until then"),
        wait(say("g2", ME, at(0, 16, 12), "No rush. I saved you a seat for Sunday.")),
        wait(say("g3", ME, at(0, 16, 12), "Bring the good headset")),
    ];
    a.chats.insert(dm("grace"), chat(grace, None, 0, 0));
    let one = |id: &str, who: &str, at: i64, text: &str| (dm(who), say(id, who, at, text));
    let asks = [
        one(
            "w1",
            "wendy",
            at(0, 20, 2),
            "Hey, Bob said you know your way around path tracing. Could I ask you a couple of things about it?",
        ),
        one(
            "m1",
            "mallory",
            at(0, 18, 48),
            "Hi Carol, we played one round together last night and it was the most fun I’ve had with that map. My group is short two people on Thursdays, usually around nine, and nobody minds if you’re late or have to leave early. No pressure at all, just thought I’d ask before we start looking elsewhere.",
        ),
        one("m2", "mallory", at(0, 18, 49), "This is Mallory, by the way. I was the one stuck behind the waterfall."),
        one(
            "e1",
            "eve",
            at(0, 19, 25),
            "Hi, I got your link from Heidi. Are you still looking for one more for the winter map? My last run is on youtube.com/watch?v=winter-map-run",
        ),
    ];
    for (id, m) in asks {
        a.chat_mut(&id).msgs.push(m);
    }
    a.dms = ids(&["alice", "bob", "grace"]);
    a.requests = ids(&["eve"]);
}

/// The qualities to pick from below the one that is sent, such as `1080p, 60 fps`.
fn steps(sent: &str) -> Vec<String> {
    let lines: u32 = sent.split('p').next().and_then(|n| n.trim().parse().ok()).unwrap_or(1080);
    let fast = sent.contains("60");
    let all = [2160, 1440, 1080, 720, 480].into_iter().filter(|l| *l <= lines);
    all.map(|l| format!("{l}p, {} fps", if fast && l > 480 { 60 } else { 30 })).collect()
}

pub fn stream(title: &str, of: &str, quality: &str, sound: bool, watched_by: &[&str]) -> Stream {
    Stream {
        title: title.into(),
        quality: quality.into(),
        steps: crate::demo::steps(quality),
        sound,
        watched_by: ids(watched_by),
        far: false,
        unfit: false,
        small: false,
        video: None,
        still: Some(scene(of)),
    }
}

fn you(a: &mut App) {
    let device = |id: &str, name: &str, system: &str, icon: &'static str, seen: &str| Device {
        id: id.into(),
        name: name.into(),
        system: system.into(),
        icon,
        seen: seen.into(),
        here: id == "d1",
        old: id == "d3",
    };
    a.devices = vec![
        device("d1", "Desk PC", "Windows 11", "monitor", "this device"),
        device("d2", "Travel laptop", "macOS 26", "laptop", "online now"),
        device("d3", "Old laptop", "Linux", "laptop", "last seen 94 days ago"),
    ];
    a.my_face = Portrait::Preset("peak");
    a.seed = SEED.split(' ').map(str::to_owned).collect::<Vec<_>>().into();
    a.link_words = "river candle ocean basket thunder lemon puzzle forest silver ticket yellow camera"
        .split(' ')
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into();
    a.my_link = "https://pjs.github.io/warble/#dm/x4Kq8NvRm2TzYb7WcHj5PdLf9SgGt6AeB1uX".into();
    let number = "30417 88265 09153 74620 56391 12874 60948 27735 41106 95582 38024 67719";
    a.safety = a.people.keys().map(|u| (u.clone(), number.to_owned())).collect();
    a.mics = ["Fifine K688", "Headset mic (Arctis Nova)", "Webcam mic"].map(str::to_owned).to_vec();
    a.speakers = ["Headset (Arctis Nova)", "Speakers (Realtek)"].map(str::to_owned).to_vec();
    a.bots_folder = r"C:\Users\Carol\Warble\Bots".into();
    a.system = "Windows 11".into();
    a.history_size = 640_000_000;
    let mb = 1_000_000;
    let part = |l: &[(&str, u64)]| {
        l.iter().map(|(w, n)| ((*w).into(), Used { all: *n, others: if *w == ME { 0 } else { *n } })).collect()
    };
    a.usage = Usage {
        total: 6_200 * mb,
        free: 118_000 * mb,
        parts: [
            part(&[("tide", 2_600 * mb), ("build", 2_100 * mb), ("owls", 1_100 * mb), ("direct", 400 * mb)]),
            part(&[
                ("heidi", 3_000 * mb),
                ("judy", 1_300 * mb),
                ("bob", 900 * mb),
                ("alice", 600 * mb),
                (ME, 400 * mb),
            ]),
            part(&[("video", 3_400 * mb), ("other", 1_900 * mb), ("picture", 800 * mb), ("audio", 100 * mb)]),
        ],
    };
    let source = |id: &str, kind, title: &str, about: &str, of: &str| Shareable {
        id: id.into(),
        kind,
        title: title.into(),
        about: about.into(),
        still: Some(scene(of)),
        gone: false,
    };
    a.sources = vec![
        source("1", Source::Game, "The Lantern Coast", "Running now", "sea"),
        source("2", Source::Game, "Hollow Crown", "Minimized", "crown"),
        source("3", Source::Window, "Base plan", "Browser", "planner"),
        source("4", Source::Window, "notes.md", "Editor", "editor"),
        source("5", Source::Window, "winter-map.png", "Photos", "map"),
        source("6", Source::Screen, "Screen 1", "2560 × 1440", "wall"),
        source("7", Source::Screen, "Screen 2", "1920 × 1080", "editor"),
    ];
}

/// Carol's Warble, on an ordinary evening.
pub fn app() -> App {
    crate::when::set(jiff::tz::TimeZone::UTC, true);
    let mut a = App::default();
    (a.os, a.clock, a.now, a.size) = (crate::app::Os::Windows, NOW, 1.0, (1440.0, 900.0));
    a.told = true;
    a.maximized = true;
    people(&mut a);
    bots(&mut a);
    rooms(&mut a);
    chats(&mut a);
    you(&mut a);
    a.edit("bob").stream = Some(stream("Hollow Crown", "crown", "1440p, 60 fps", true, &["alice"]));
    a.edit("erin").stream = Some(stream("Base plan", "planner", "1080p, 60 fps", false, &["frank"]));
    a.stream_volumes = [("bob".into(), 70), ("erin".into(), 60)].into();
    a.voice = Some(Place { room: "owls".into(), side: "".into() });
    a.cur = "owls".into();
    a.room_set = "owls".into();
    a.link_minutes = 4;
    a.folds.insert("owls".into(), true);
    a
}

/// Someone who wants to come in.
pub fn knock(who: &str, by: &str, back: Option<(&str, &str)>) -> Knock {
    Knock { who: who.into(), by: by.into(), back: back.map(|(u, w)| (u.into(), w.to_owned())) }
}

/// A question about tonight.
pub fn rush() -> Question {
    let choice = |text: &str, who: &[&str]| Choice { text: text.into(), who: ids(who) };
    Question {
        title: "Boss rush at 9. Who’s in?".into(),
        text: "We need four.".into(),
        picture: Some(scene("crown")),
        choices: vec![
            choice("I’m in", &["bob", "alice", "erin"]),
            choice("Maybe", &["dave"]),
            choice("Can’t make it", &[]),
        ],
        open: true,
        voice: Some("owls".into()),
        ..Question::default()
    }
}

/// A question only you see.
pub fn friday() -> Question {
    Question {
        title: "What should we play on Friday?".into(),
        fields: vec![
            choose("Game", &["Hollow Crown", "The Lantern Coast", "Something else"]),
            Param { optional: true, ..text("Anything to add", "I can only stay an hour") },
        ],
        only: true,
        ..Question::default()
    }
}

/// A backup file to open.
pub fn backup() -> (PathBuf, u64, String) {
    (PathBuf::from("warble-2026-12-02.wbk"), 640_000_000, "December 2".into())
}

/// A window that is only in memory.
pub struct Screen {
    pub app: App,
    pub stage: warble_ui::stage::Stage<App>,
    view: fn(&App) -> warble_ui::El<App>,
}

impl Screen {
    pub fn new(app: App, size: (f32, f32), view: fn(&App) -> warble_ui::El<App>) -> Self {
        let stage = warble_ui::stage::Stage::new(crate::sheet(), size);
        let mut s = Self { app, stage, view };
        s.show();
        s
    }

    pub fn show(&mut self) {
        let view = self.view;
        let sheet = self.stage.ui.size;
        self.app.fit(sheet);
        self.stage.show(&mut self.app, |a| view(a));
        if !self.app.wishes.is_empty() {
            let mut c = warble_ui::Cx::default();
            self.app.grant_wishes(&mut c);
            self.stage.wish(&mut self.app, c.asks);
            self.stage.show(&mut self.app, |a| view(a));
        }
    }

    pub fn click(&mut self, what: &str) -> bool {
        let there = self.stage.click(&mut self.app, what, warble_ui::Button::Left);
        self.show();
        there
    }

    pub fn key(&mut self, press: warble_ui::Press) {
        self.stage.event(&mut self.app, warble_ui::Event::Press(press));
        self.show();
    }
}

/// Opens one of the states in a window.
pub fn screen(name: &str, size: (f32, f32), dark: bool) -> Option<Screen> {
    use boards::Then;
    let (app, then) = boards::board(name)?;
    let app = if dark { boards::dark(app) } else { app };
    let view: fn(&App) -> warble_ui::El<App> = match name {
        "grid" | "focus" => |a| crate::view::frame(a).kid(crate::view::streams::window(a, false)),
        "popped" => |a| {
            let menu = crate::view::menus(a, "pop bob");
            let e = crate::view::frame(a).css("background:none");
            e.kid(crate::view::streams::pop(a, &"bob".into())).kid(menu)
        },
        "full" => |a| crate::view::frame(a).kid(crate::view::streams::full(a)),
        "ringgame" => |a| crate::view::frame(a).css("background:none").kid(crate::view::dialogs::ring_alone(a)),
        _ => crate::view::main,
    };
    let mut s = Screen::new(app, size, view);
    let there = match then {
        None => true,
        Some(Then::Click(w)) => s.click(w),
        Some(Then::Menu(w)) => s.stage.click(&mut s.app, w, warble_ui::Button::Right),
        Some(Then::Hover(w)) => {
            s.stage.point(&mut s.app, w);
            s.show();
            s.click("[id=m-boss] >> [data-react=1]")
        }
    };
    if !there {
        log::warn!("there is nothing to click in {name}");
        return None;
    }
    s.show();
    Some(s)
}

/// Says what a copy of a data folder holds. See [`warble_core::look`].
pub fn look(
    folder: &std::path::Path,
    save: Option<&std::path::Path>,
    with: Option<&std::path::Path>,
) -> Result<String, String> {
    if !folder.join("warble.db").exists() {
        return Err(format!("there is no warble.db in {}", folder.display()));
    }
    let key = crate::os::secret::key(folder).map_err(|e| format!("there is no key: {e:?}"))?;
    if let Some(p) = save {
        let all = warble_core::look::changes(folder, &key).map_err(|e| e.to_string())?;
        std::fs::write(p, all).map_err(|e| e.to_string())?;
    }
    let others = with.map(std::fs::read).transpose().map_err(|e| e.to_string())?;
    warble_core::look::look(folder, &key, others.as_deref()).map_err(|e| e.to_string())
}

/// Saves pictures of the states with these names, or of all of them.
pub fn pictures(folder: &std::path::Path, names: &[String]) -> Result<(), String> {
    let size = std::env::var("SIZE").ok().and_then(|s| {
        let (w, h) = s.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    });
    let scale = std::env::var("SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let dark = std::env::var("DARK").is_ok();
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let mut gpu = warble_ui::stage::gpu()?;
    let save = |p: image::RgbaImage, name: &str| p.save(folder.join(name)).map_err(|e| e.to_string());
    let all: Vec<String> = boards::ALL.iter().map(|n| (*n).to_owned()).collect();
    for n in if names.is_empty() { &all } else { names } {
        if let Some(t) = tiles::ALL.iter().find(|t| t.name == *n) {
            save(t.still(&mut gpu, dark), &format!("{n}-still.png"))?;
            for (i, p) in t.moving(&mut gpu, dark).into_iter().enumerate() {
                save(p, &format!("{n}-{i:03}.png"))?;
            }
            continue;
        }
        let usual = match n.as_str() {
            "popped" => (440.0, 248.0),
            "ringgame" => crate::view::dialogs::RING,
            "grid" | "focus" => (1040.0, 640.0),
            _ => (1440.0, 900.0),
        };
        let Some(mut s) = screen(n, size.unwrap_or(usual), dark) else {
            println!("{n}: missing");
            continue;
        };
        let back = warble_ui::Color::from_hex(if dark { "1f1e1d" } else { "faf9f5" }).unwrap_or_default();
        save(s.stage.picture(&mut gpu, scale, back), &format!("{n}.png"))?;
    }
    Ok(())
}
