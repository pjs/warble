// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The app in every state worth looking at. The tests open each of them, and the pictures of the app come from here.

use warble_ui::Cx;

use super::{INVITE, NOW, OLD_INVITE, at, backup, friday, ids, knock, notice, rush, say, scene, stream};
use crate::app::{App, Call, ClockOff, Form, Grid, Net, Os, Pop, Share, Theme, View, Waiting, act};
use crate::dialog::{Dlg, Door, Find, NewBot, Scan, Search};
use crate::model::{
    Art, Att, Buttons, Choice, Have, Id, ME, Msg, MyBot, Notice, Pending, Person, Role, Room, Shut, Source, Tube, Wait,
};
use crate::os::update::Stop;
use crate::view::setup::Step;

/// What to do once the first picture is there.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    Click(&'static str),
    Menu(&'static str),
    Hover(&'static str),
}

/// Every state, by name.
pub const ALL: &[&str] = &[
    "main",
    "rail",
    "idle",
    "sidenew",
    "rename",
    "side",
    "switch",
    "moved",
    "person",
    "pblocked",
    "people",
    "crowd",
    "roommenu",
    "account",
    "status",
    "friendnote",
    "mix",
    "muted",
    "deaf",
    "micbad",
    "unplug",
    "recon",
    "conn",
    "nopath",
    "slow",
    "update",
    "updmenu",
    "updrail",
    "updset",
    "appmenu",
    "mac",
    "macrail",
    "linux",
    "linuxrail",
    "linuxclose",
    "linuxleft",
    "live",
    "watch",
    "two",
    "wide",
    "popped",
    "grid",
    "focus",
    "full",
    "share",
    "sharing",
    "sharemenu",
    "yours",
    "sharequiet",
    "reply",
    "mention",
    "emoji",
    "msgmenu",
    "files",
    "video",
    "youtube",
    "format",
    "image",
    "imgaway",
    "imghuge",
    "imgbroken",
    "manyfiles",
    "opening",
    "drop",
    "nobrowser",
    "roomwait",
    "late",
    "catchup",
    "samename",
    "samenames",
    "offline",
    "notices",
    "clock",
    "clocks",
    "old",
    "search",
    "find",
    "findroom",
    "findfiles",
    "findroomfiles",
    "findnone",
    "del",
    "dm",
    "ring",
    "ringgame",
    "incall",
    "noans",
    "missed",
    "dmwait",
    "newdm",
    "mylink",
    "request",
    "requests",
    "requestone",
    "verify",
    "scan",
    "block",
    "asked",
    "make",
    "fresh",
    "join",
    "joinas",
    "joinlate",
    "joinbig",
    "waitadm",
    "waitmem",
    "waitlong",
    "expired",
    "turnedoff",
    "invite",
    "inviteip",
    "nick",
    "rcode",
    "unlock",
    "knock",
    "knocks",
    "rgeneral",
    "rpeople",
    "rinvites",
    "remoji",
    "rvoice",
    "rconn",
    "remove",
    "stopped",
    "flood",
    "leaveown",
    "hand",
    "handcode",
    "handed",
    "leaveroom",
    "offer",
    "out",
    "askedback",
    "toonew",
    "newer",
    "sprofile",
    "sdevices",
    "srecovery",
    "sblocked",
    "link",
    "digits",
    "showdigits",
    "lock",
    "svoice",
    "smicquiet",
    "sptt",
    "sshare",
    "skeys",
    "helper",
    "slook",
    "snotif",
    "nonotes",
    "sametwice",
    "halffile",
    "sgeneral",
    "stale",
    "updcome",
    "updfresh",
    "updfull",
    "updshut",
    "updbroke",
    "updagain",
    "schats",
    "sconn",
    "lanblocked",
    "keyfile",
    "sabout",
    "recovery",
    "recheck",
    "lockit",
    "reset",
    "export",
    "import",
    "first",
    "shut",
    "shutbroken",
    "name",
    "mic",
    "stay",
    "home",
    "code",
    "back",
    "backfile",
    "words",
    "linkwords",
    "linkstay",
    "backhome",
    "quit",
    "quitfile",
    "quitwait",
    "watchers",
    "botask",
    "botyou",
    "botshut",
    "botplay",
    "botcard",
    "botcmd",
    "botfill",
    "botdm",
    "bothold",
    "sbots",
    "botaway",
    "botmenu",
    "newbot",
    "boton",
    "botlog",
    "botleave",
    "newaway",
    "botpick",
    "botcode",
    "botpc",
    "botok",
    "botrun",
    "macscreen",
    "linuxkeys",
];

fn out_of_voice(a: &mut App) {
    a.leave();
}

fn gone(a: &mut App, who: &[&str]) {
    for (_, r) in &mut a.rooms {
        for (_, l) in &mut r.voice {
            l.retain(|u| !who.contains(&&**u));
        }
    }
}

fn unread(a: &mut App, l: &[(&str, u32, u32)]) {
    for c in a.chats.values_mut() {
        (c.unread, c.at) = (0, 0);
    }
    for (id, n, at) in l {
        let c = a.chat_mut(id);
        (c.unread, c.at) = (*n, *at);
    }
}

fn open(a: &mut App, chat: &str) {
    a.cur = chat.into();
}

fn settings(a: &mut App, tab: &'static str) {
    a.view = View::Settings;
    a.tab = tab;
}

fn room_settings(a: &mut App, tab: &'static str) {
    a.view = View::Room;
    a.room_tab = tab;
}

fn setup(a: &mut App, step: Step) {
    a.view = View::Setup;
    a.setup_step(&mut Cx::default(), step);
}

fn show(a: &mut App, d: Dlg) {
    a.dlg = Some(d);
}

fn old(a: &mut App) {
    a.chat_mut("owls").new = None;
}

fn more(a: &mut App, chat: &str, l: Vec<Msg>) {
    a.chat_mut(chat).msgs.extend(l);
}

fn mine(a: &mut App) {
    let stream = stream("The Lantern Coast", "sea", "Auto", true, &["alice", "bob"]);
    a.share = Some(Share { stream, asking: false });
}

fn members(a: &mut App, room: &str, who: &[&str]) {
    if let Some(r) = a.room_mut(room) {
        r.members.extend(ids(who).into_iter().map(|u| (u, Role::Member)));
    }
}

fn place(a: &mut App, room: &str, side: &str, who: &[&str]) {
    if let Some(r) = a.room_mut(room) {
        r.voice.retain(|(n, _)| &**n != side);
        r.voice.push((side.into(), ids(who)));
        r.voice.sort_by_key(|(n, _)| !n.is_empty());
    }
}

fn empty(a: &mut App) {
    a.leave();
    a.rooms.clear();
    a.dms.clear();
    a.requests.clear();
    a.chats.clear();
    a.code_later = true;
    a.cur = "home".into();
}

fn alone(a: &mut App, id: &str, name: &str, icon: &'static str) {
    let r =
        Room { name: name.into(), art: Art::Icon(icon), members: vec![(ME.into(), Role::Owner)], ..Room::default() };
    a.rooms.insert(0, (id.into(), r));
    a.chats.insert(id.into(), Default::default());
    a.cur = id.into();
}

fn new_bot(a: &mut App, b: NewBot) {
    settings(a, "bots");
    show(a, Dlg::NewBot(b));
}

fn busy(a: &mut App) {
    a.edit("alice").stream = Some(stream("The Lantern Coast", "sea", "1080p, 60 fps", true, &[]));
    a.edit("frank").stream = Some(stream("Map workshop", "map", "1080p, 60 fps", false, &[]));
    a.watch = ids(&["bob", "erin"]);
}

fn grid(a: &mut App, focus: Option<&str>) {
    busy(a);
    a.grid = Some(Grid {
        room: "owls".into(),
        focus: focus.map(Into::into),
        top: true,
        order: ids(&["bob", "erin", "alice", "frank"]),
        hidden: false,
    });
}

/// Builds one of the states, and says what to click then.
#[allow(clippy::too_many_lines)]
pub fn board(name: &str) -> Option<(App, Option<Then>)> {
    use Then::{Click, Hover, Menu};
    let mut app = super::app();
    let a = &mut app;
    let c = &mut Cx::default();
    let owls: Id = "owls".into();
    let mut then = None;
    match name {
        "main" => {}
        "rail" => a.rail = true,
        "idle" => {
            out_of_voice(a);
            a.code_later = true;
        }
        "code" => out_of_voice(a),
        "sidenew" => show(a, Dlg::Side { room: owls, side: None, name: "Carol’s room".into() }),
        "rename" => show(a, Dlg::Side { room: owls, side: Some("Ranked".into()), name: "Ranked".into() }),
        "side" => {
            place(a, "owls", "", &["bob", "dave"]);
            place(a, "owls", "Carol’s room", &[ME, "alice"]);
            a.voice = Some(crate::app::Place { room: owls, side: "Carol’s room".into() });
        }
        "switch" => {
            open(a, "build");
            a.folds.insert("build".into(), true);
            show(a, Dlg::Switch(crate::app::Place { room: "build".into(), side: "".into() }));
        }
        "moved" => {
            place(a, "owls", "", &["bob", "dave"]);
            place(a, "owls", "Ranked", &["erin", "frank", "alice", ME]);
            a.voice = Some(crate::app::Place { room: owls, side: "Ranked".into() });
            a.moved(&"alice".into());
        }
        "person" => then = Some(Click("Alice")),
        "pblocked" => {
            a.edit("dave").blocked = true;
            a.edit("dave").hush = true;
            then = Some(Click("Dave"));
        }
        "friendnote" => then = Some(Click("Dave")),
        "people" => then = Some(Click("[id=members]")),
        "crowd" => {
            for n in 1..=28 {
                let id = format!("guest{n}");
                (a.edit(&id).name, a.edit(&id).on) = (format!("Guest {n}"), true);
                members(a, "owls", &[&id]);
            }
            then = Some(Click("[id=members]"));
        }
        "conn" => then = Some(Click("[data-conn=1]")),
        "roommenu" => then = Some(Click("[id=title]")),
        "account" => then = Some(Click("[id=account]")),
        "status" => {
            a.me.note = "Back in 5".into();
            a.me.clear = "30 min".into();
            then = Some(Click("[id=account]"));
        }
        "mix" => {
            place(a, "owls", "", &["alice", "bob", "dave", "trent", "judy", "heidi", ME]);
            place(a, "owls", "Ranked", &["erin", "frank", "walter"]);
            place(a, "build", "", &[]);
            for (u, mute, deaf, note) in [
                ("bob", true, false, "In a match"),
                ("dave", true, false, "Getting food"),
                ("heidi", false, true, "Listening only, baby is asleep"),
                ("erin", true, false, "Be right back"),
                ("frank", false, true, ""),
                ("trent", false, false, "In a match"),
            ] {
                let p = a.edit(u);
                (p.mute, p.deaf, p.note) = (mute, deaf, note.into());
            }
            a.edit("judy").hush = true;
            a.edit("trent").stream = Some(stream("Map workshop", "map", "1080p, 60 fps", false, &["alice"]));
            a.edit("judy").stream = Some(stream("Hollow Crown", "crown", "1080p, 60 fps", true, &[]));
            a.edit("frank").stream = Some(stream("Hollow Crown", "crown", "1080p, 60 fps", true, &[]));
            mine(a);
            a.mute = true;
            a.chat_mut("build").at = 128;
            a.code_later = true;
            a.me.note = "Back at 9".into();
        }
        "muted" => {
            a.mute = true;
            a.talking_muted = true;
        }
        "deaf" => a.deaf = true,
        "micbad" => a.mic_blocked = true,
        "unplug" => {
            a.instead[0] = a.speakers.iter().find(|s| *s != "Headset (Arctis Nova)").cloned().unwrap_or_default();
            let mic = a.device_name(true);
            a.unplugged("Headset (Arctis Nova)", &mic, true);
        }
        "recon" => a.net = Net::Reconnecting,
        "nopath" => {
            place(a, "owls", "", &["frank", ME]);
            place(a, "owls", "Ranked", &[]);
            if let Some(r) = a.room_mut("owls") {
                r.voice.retain(|(n, _)| n.is_empty());
                r.relays = false;
            }
            a.edit("bob").stream = None;
            a.edit("erin").stream = None;
            let frank = a.edit("frank");
            (frank.lost, frank.how) = (true, String::new());
            then = Some(Click("[data-conn=1]"));
        }
        "slow" => {
            members(a, "owls", &["judy", "trent", "walter"]);
            place(a, "build", "", &[]);
            place(a, "owls", "", &["alice", "bob", "dave", "erin", "frank", "heidi", "judy", "trent", "walter", ME]);
            if let Some(r) = a.room_mut("owls") {
                r.voice.retain(|(n, _)| n.is_empty());
            }
            a.requests.clear();
            a.struggling();
        }
        "update" => a.update.ready = Some("0.1.1".into()),
        "updmenu" => {
            (a.update.ready, a.update.keeps) = (Some("0.1.1".into()), Some(true));
            then = Some(Click("[id=update]"));
        }
        "updrail" => {
            a.update.ready = Some("0.1.1".into());
            a.rail = true;
        }
        "updset" => {
            a.update.ready = Some("0.1.1".into());
            settings(a, "general");
        }
        "appmenu" => then = Some(Click("[id=app-menu]")),
        "mac" | "macrail" => {
            a.os = Os::Mac;
            a.rail = name == "macrail";
        }
        "linux" | "linuxrail" => {
            a.os = Os::Linux;
            a.rail = name == "linuxrail";
        }
        "linuxclose" | "linuxleft" => {
            a.os = Os::Linux;
            a.buttons = Buttons::read(if name == "linuxclose" { "appmenu:close" } else { "close,minimize,maximize:" });
        }
        "live" => a.panel = true,
        "watch" => {
            a.panel = true;
            a.watch = ids(&["bob"]);
        }
        "two" => {
            a.panel = true;
            a.watch = ids(&["bob", "erin"]);
        }
        "wide" => {
            a.panel = true;
            a.wide = true;
            a.watch = ids(&["bob", "erin"]);
        }
        "popped" => {
            a.watch = ids(&["bob"]);
            a.pops = vec![("bob".into(), Pop { opacity: 100, through: false, place: 0 })];
        }
        "grid" => grid(a, None),
        "focus" => grid(a, Some("bob")),
        "full" => {
            a.watch = ids(&["bob"]);
            a.full = Some("bob".into());
        }
        "share" => show(a, Dlg::Share { kind: Source::Game, at: 0, sound: true, quality: 0 }),
        "sharequiet" => {
            a.no_stream_sound = true;
            show(a, Dlg::Share { kind: Source::Game, at: 0, sound: false, quality: 0 });
        }
        "macscreen" => {
            a.os = Os::Mac;
            show(a, Dlg::ScreenBlocked);
        }
        "sharing" => mine(a),
        "sharemenu" => {
            mine(a);
            then = Some(Click(".live"));
        }
        "yours" => {
            mine(a);
            a.panel = true;
            a.mirror = true;
        }
        "reply" => {
            let ch = a.chat_mut("owls");
            ch.reply = Some("men".into());
            ch.draft = "On it. Give me five minutes".into();
        }
        "mention" => {
            a.chat_mut("owls").draft = "@".into();
            a.caret = 1;
        }
        "botcmd" => {
            a.chat_mut("owls").draft = "/".into();
            a.caret = 1;
        }
        "emoji" => then = Some(Hover("[id=m-boss]")),
        "msgmenu" => then = Some(Menu("[id=m-boss]")),
        "files" => {
            open(a, "build");
            unread(a, &[("dice", 1, 2), ("@alice", 1, 1)]);
        }
        "youtube" => {
            open(a, "dice");
            a.tube = Some(Tube { chat: "dice".into(), key: ("d2".into(), 0), ready: true, full: false });
        }
        "video" => {
            open(a, "dice");
            unread(a, &[("build", 1, 0), ("@alice", 1, 1)]);
        }
        "format" => {
            let ch = a.chat_mut("owls");
            ch.draft = "**Boss rush** at 9, bring *soup*".into();
            let room = Pending {
                name: "boss-room.png".into(),
                size: 1_200_000,
                picture: Some(scene("crown")),
                ..Default::default()
            };
            ch.files = vec![room, Pending { name: "loadout.txt".into(), size: 3_000, ..Default::default() }];
            a.sel = true;
        }
        "manyfiles" => {
            let files = (1..=60).map(|i| {
                let picture = (i % 3 == 0).then(|| scene("crown"));
                let name = if picture.is_some() { format!("holiday {i}.jpg") } else { format!("notes {i}.txt") };
                Pending { name, size: 40_000 * i, picture, ..Default::default() }
            });
            a.chat_mut("owls").files = files.collect();
        }
        "opening" => {
            let one = |name: &str| Pending { name: name.into(), opening: true, ..Default::default() };
            a.chat_mut("owls").files = vec![one("picture.png"), one("loadout.txt")];
        }
        "image" => show(a, Dlg::Image { chat: owls, msg: "o9".into(), at: 0 }),
        "imgaway" => {
            for m in &mut a.chat_mut(&owls).msgs {
                if let Some(Att::Picture(f)) = m.files.first_mut() {
                    (f.picture, f.have) = (None, Have::There);
                }
            }
        }
        "imghuge" | "imgbroken" => {
            for m in &mut a.chat_mut(&owls).msgs {
                if let Some(Att::Picture(f)) = m.files.first_mut() {
                    (f.picture, f.shut) = (None, Some(if name == "imghuge" { Shut::Huge } else { Shut::Broken }));
                }
            }
        }
        "drop" => a.files_over = true,
        "halffile" => a.half_there(&["Map pack.zip.crdownload".into()]),
        "nobrowser" => a.no_browser("https://www.openstreetmap.org/#map=13/50.9".into()),
        "roomwait" => {
            open(a, "build");
            unread(a, &[("dice", 1, 2), ("@alice", 0, 1)]);
            for u in ["judy", "trent", "heidi"] {
                a.edit(u).on = false;
            }
            place(a, "build", "", &[]);
            let wait =
                |id: &str, min: i64, text: &str| Msg { wait: Some(Wait::Anyone), ..say(id, ME, at(0, 21, min), text) };
            more(
                a,
                "build",
                vec![
                    wait("w1", 5, "Just got home, looks like I missed you all"),
                    wait("w2", 6, "West wall is done, go and have a look"),
                ],
            );
        }
        "late" => {
            open(a, "build");
            unread(a, &[("dice", 1, 2), ("@alice", 0, 1)]);
            a.chat_mut("build").late = Some((14, ids(&["heidi", "dave"]), "b1".into()));
        }
        "catchup" => {
            open(a, "build");
            unread(a, &[("dice", 1, 2)]);
            let c = a.chat_mut("build");
            (c.new, c.missed) = (c.msgs.get(1).map(|m| m.id.clone()), 36);
        }
        "offline" => {
            a.leave();
            a.net = Net::Off;
            for r in ["owls", "build"] {
                place(a, r, "", &[]);
                if let Some(r) = a.room_mut(r) {
                    r.voice.retain(|(n, _)| n.is_empty());
                }
            }
            a.edit("bob").stream = None;
            a.edit("erin").stream = None;
        }
        "notices" => {
            let l = &mut a.chat_mut("owls").msgs;
            let end = l.split_off(l.len() - 3);
            l.clear();
            let who = |u: &str| -> Id { u.into() };
            let all = [
                Notice::Joined { who: who("frank"), by: who("alice"), like: None, open: false },
                Notice::Joined { who: who("walter"), by: who("dave"), like: None, open: true },
                Notice::DeviceAdded { who: who("heidi") },
                Notice::Reset { who: who("grace") },
                Notice::Removed { who: ids(&["victor"]), by: ME.into(), cleared: true, link: false },
                Notice::Owner { who: ME.into() },
                Notice::Overruled { who: ids(&["heidi", "victor"]), by: who("dave"), role: false },
                Notice::TwoWays { who: who("walter") },
                Notice::Newer { who: who("walter") },
            ];
            l.extend(all.into_iter().enumerate().map(|(i, n)| notice(&format!("s{i}"), at(0, 18, 1 + i as i64), n)));
            l.extend(end);
        }
        "samename" | "samenames" => {
            // Heidi was here before Bob came back, and has just taken that name.
            let bob = a.name("bob");
            a.edit("heidi").fresh = true;
            let r = a.room_mut("owls").unwrap();
            r.nicks.push(("heidi".into(), bob.clone(), None));
            r.voice[0].1.push("heidi".into());
            let old = a.person("heidi").name.clone();
            let l = &mut a.chat_mut("owls").msgs;
            l.push(notice("named", at(0, 20, 53), Notice::Named { who: "heidi".into(), old, new: bob }));
            l.push(say("copy", "heidi", at(0, 20, 54), "it’s me, new phone. can someone send me the invite?"));
            if name == "samenames" {
                a.chat_mut("owls").draft = "@bo".into();
                a.caret = 3;
            }
        }
        "clock" => {
            a.clock_off = Some(ClockOff { by: crate::when::whole_days(2 * 86_400_000), ahead: true, sure: true })
        }
        "clocks" => {
            a.clock_off = Some(ClockOff { by: crate::when::whole_days(2 * 86_400_000), ahead: true, sure: false });
            let wait = Some(Wait::Until(a.clock + 3 * 86_400_000));
            let early = Msg { wait, ..say("early", ME, at(0, 20, 55), "same time tomorrow?") };
            a.chat_mut("owls").msgs.push(early);
        }
        "old" => a.chat_mut("owls").old = Some("dave".into()),
        "search" => show(a, Dlg::Search(Search::default())),
        "find" => show(a, Dlg::Search(Search { text: "the".into(), ..Search::default() })),
        "findroom" => show(a, Dlg::Search(Search { text: "soup".into(), one: Some(owls), ..Search::default() })),
        "findfiles" => show(a, Dlg::Search(Search { kind: Find::Files, ..Search::default() })),
        "findroomfiles" => {
            show(a, Dlg::Search(Search { kind: Find::Files, one: Some("build".into()), ..Search::default() }));
        }
        "findnone" => show(a, Dlg::Search(Search { text: "umbrella".into(), kind: Find::Files, ..Search::default() })),
        "del" => show(a, Dlg::DeleteMessage { chat: owls, msg: "men".into() }),
        "dm" => {
            open(a, "@alice");
            unread(a, &[("build", 1, 0), ("dice", 1, 2)]);
        }
        "dmwait" => open(a, "@grace"),
        "ring" | "ringgame" => {
            a.over_game = name == "ringgame";
            gone(a, &["alice"]);
            a.ringing = Some("alice".into());
        }
        "incall" | "noans" => {
            gone(a, &["alice", ME]);
            a.voice = None;
            a.call = Some(Call { with: "alice".into(), since: Some(a.now - 724.0) });
            open(a, "@alice");
            unread(a, &[("dice", 1, 2)]);
            a.code_later = true;
            if name == "noans" {
                a.call = None;
                a.missed_call(&"alice".into(), true);
            }
        }
        "missed" => {
            out_of_voice(a);
            gone(a, &["alice"]);
            open(a, "@alice");
            unread(a, &[("dice", 1, 2)]);
            a.code_later = true;
            a.missed_call(&"alice".into(), false);
        }
        "newdm" => show(a, Dlg::new_dm()),
        "mylink" => show(a, Dlg::MyLink { ask: false }),
        "request" => open(a, "req"),
        "requestname" => {
            open(a, "req");
            a.people.get_mut("eve").expect("she asks").name = "B0b".into();
        }
        "requests" | "requestone" => {
            open(a, "req");
            a.requests = ids(&["wendy", "eve", "mallory"]);
            if name == "requestone" {
                a.request = Some("mallory".into());
            }
        }
        "verify" => show(a, Dlg::verify(&"dave".into())),
        "scan" => show(a, Dlg::Scan(Scan::Link)),
        "block" => show(a, Dlg::Block { who: "frank".into() }),
        "asked" => {
            a.dms.insert(0, "peggy".into());
            a.edit("peggy").asked = true;
            open(a, "@peggy");
            let text = "Hi, Heidi gave me your link. We need one more for the winter map tonight, are you in?";
            let m = Msg { wait: Some(Wait::Person("peggy".into())), ..say("rb", ME, at(0, 21, 10), text) };
            more(a, "@peggy", vec![m]);
        }
        "make" => {
            let mut d = Dlg::new_room();
            if let Dlg::New { name, .. } = &mut d {
                *name = "Thursday squad".into();
            }
            show(a, d);
        }
        "fresh" => alone(a, "thu", "Thursday squad", "flame"),
        "join" => show(a, Dlg::join_room()),
        "expired" => {
            let mut d = Dlg::join_room();
            if let Dlg::New { link, .. } = &mut d {
                *link = OLD_INVITE.into();
            }
            a.link_wrong = Some("This invite ran out on December 4. Ask Bob for a new one.".into());
            show(a, d);
        }
        "joinas" | "joinlate" | "joinbig" | "turnedoff" => {
            let door = Door { link: INVITE.into(), room: "Thursday squad".into(), by: "Bob".into(), id: "thu".into() };
            let looks = ["joinlate", "joinbig"].contains(&name);
            let step = if name == "turnedoff" { 2 } else { u8::from(looks) };
            a.waiting.extend(looks.then(|| Waiting {
                id: "thu".into(),
                room: "Thursday squad".into(),
                art: Art::Letter,
                names: Vec::new(),
                admin: false,
                since: None,
                strange: false,
                late: if name == "joinbig" { f64::INFINITY } else { 0.0 },
                got: (name == "joinbig").then_some(40),
            }));
            show(a, Dlg::JoinAs { door, name: "Carol".into(), face: a.my_face.clone(), step });
        }
        "waitadm" | "waitmem" | "waitlong" => {
            let names = if name == "waitadm" { vec!["Bob".to_owned()] } else { Vec::new() };
            a.waiting.push(Waiting {
                id: "thu".into(),
                room: "Thursday squad".into(),
                art: Art::Letter,
                names,
                admin: name == "waitadm",
                since: (name == "waitlong").then_some(a.clock - 90_000_000),
                strange: false,
                late: f64::INFINITY,
                got: None,
            });
            a.ask_waiting(c, &"thu".into());
        }
        "invite" => show(a, Dlg::Invite { room: owls, history: false, all: false, fresh: false }),
        "inviteip" => {
            if let Some(r) = a.room_mut("owls") {
                r.relays = false;
            }
            show(a, Dlg::Invite { room: owls, history: false, all: false, fresh: false });
        }
        "nick" => a.ask_nick(c, &owls),
        "rcode" => show(a, Dlg::Code { room: owls }),
        "unlock" => show(a, Dlg::Unlock { room: owls, who: "frank".into(), msg: "o5".into() }),
        "knock" | "knocks" => {
            a.requests.clear();
            if let Some(r) = a.room_mut("owls") {
                r.approve = true;
                r.knocks = vec![knock("walter", "dave", None)];
                if name == "knocks" {
                    r.knocks.push(knock("trent", "heidi", Some((ME, "yesterday"))));
                }
            }
            if name == "knocks" {
                room_settings(a, "people");
            }
        }
        "rgeneral" => room_settings(a, "general"),
        "rpeople" => room_settings(a, "people"),
        "rinvites" => room_settings(a, "invites"),
        "remoji" => room_settings(a, "emoji"),
        "rvoice" => room_settings(a, "voice"),
        "rconn" => room_settings(a, "connection"),
        "remove" => {
            a.requests.clear();
            members(a, "owls", &["walter"]);
            old(a);
            let n = Notice::Joined { who: "walter".into(), by: "frank".into(), like: None, open: false };
            more(a, "owls", vec![notice("kitin", NOW, n)]);
            show(a, Dlg::Remove { who: "frank".into(), room: owls, clear: true, since: 1, too: Vec::new() });
        }
        "stopped" => {
            if let Some(r) = a.room_mut("owls") {
                r.members.retain(|(u, _)| &**u != "frank");
            }
            gone(a, &["frank"]);
            a.invites.remove("owls");
            old(a);
            let n = Notice::Removed { who: ids(&["frank"]), by: "alice".into(), cleared: false, link: true };
            more(a, "owls", vec![notice("rmw", at(0, 20, 58), n)]);
        }
        "flood" => {
            old(a);
            a.chat_mut("owls").flood = Some("frank".into());
            let l = [
                "free coins here",
                "free coins here!!",
                "FREE COINS",
                "last chance, free coins",
                "free coins free coins free coins",
                "everyone come look",
                "FREE COINS HERE",
            ];
            let l = l.iter().enumerate().map(|(i, x)| say(&format!("fl{i}"), "frank", at(0, 20, 57), x)).collect();
            more(a, "owls", l);
        }
        "leaveown" => show(a, Dlg::LeaveOwn { room: owls }),
        "hand" => show(a, Dlg::Hand { room: owls, who: None, words: None, bad: false }),
        "handcode" => {
            a.code_here = true;
            show(a, Dlg::Hand { room: owls, who: None, words: None, bad: false });
        }
        "handed" => {
            room_settings(a, "general");
            if let Some(r) = a.room_mut("owls") {
                r.offered = Some("bob".into());
            }
        }
        "leaveroom" => {
            open(a, "build");
            show(a, Dlg::leave(&"build".into()));
        }
        "offer" => {
            open(a, "dice");
            unread(a, &[("build", 1, 0), ("@alice", 1, 1)]);
            if let Some(r) = a.room_mut("dice") {
                r.offer = Some("bob".into());
            }
        }
        "out" => {
            open(a, "build");
            place(a, "build", "", &[]);
            unread(a, &[("dice", 1, 2), ("@alice", 1, 1)]);
            if let Some(r) = a.room_mut("build") {
                r.out = Some("judy".into());
            }
        }
        "askedback" => {
            open(a, "build");
            place(a, "build", "", &[]);
            if let Some(r) = a.room_mut("build") {
                r.out = Some("judy".into());
            }
            a.waiting.push(Waiting {
                room: "Sunday Builders".into(),
                id: "build".into(),
                art: Art::Letter,
                names: vec!["Judy".into()],
                admin: true,
                since: None,
                strange: false,
                late: f64::INFINITY,
                got: None,
            });
        }
        "toonew" => {
            open(a, "build");
            place(a, "build", "", &[]);
            a.chat_mut("build").moved = true;
        }
        "newer" => {
            open(a, "build");
            a.chat_mut("build").newer = Some("bob".into());
        }
        "sprofile" => settings(a, "profile"),
        "sdevices" => settings(a, "devices"),
        "srecovery" => settings(a, "recovery"),
        "sblocked" => {
            settings(a, "blocked");
            a.edit("mallory").blocked = true;
        }
        "sgeneral" => settings(a, "general"),
        "stale" => {
            settings(a, "general");
            a.update.stale = true;
            a.update.seen = Some(("Bob".into(), "0.1.1".into()));
        }
        "updcome" | "updfull" | "updshut" | "updbroke" | "updunfit" => {
            settings(a, "general");
            a.update.newer = Some("0.1.1".into());
            a.update.coming = name == "updcome";
            a.update.stop = match name {
                "updfull" => Some(Stop::Full),
                "updshut" => Some(Stop::Shut),
                "updbroke" => Some(Stop::Other),
                "updunfit" => Some(Stop::Unfit),
                _ => None,
            };
        }
        "updfresh" => {
            settings(a, "general");
            (a.update.ready, a.update.keeps) = (Some("0.1.1".into()), Some(false));
        }
        "updagain" => {
            settings(a, "general");
            (a.update.ready, a.update.again) = (Some("0.1.1".into()), true);
        }
        "slook" => settings(a, "look"),
        "svoice" => settings(a, "voice"),
        "smicquiet" => {
            settings(a, "voice");
            (a.mic_test, a.mic_since) = (Some(0.02), a.now - 6.0);
        }
        "sptt" => {
            settings(a, "voice");
            a.prefs.push = true;
        }
        "sshare" => settings(a, "share"),
        "skeys" => settings(a, "keys"),
        "snotif" => settings(a, "notify"),
        "nonotes" => {
            (a.os, a.notes_blocked) = (Os::Linux, true);
            settings(a, "notify");
        }
        "sametwice" => {
            a.devices[1].name = a.devices[0].name.clone();
            for (d, at) in a.devices.iter_mut().zip([at(41, 18, 20), at(3, 20, 5)]) {
                d.seen += &format!(". Added {}", crate::when::moment(at, NOW));
            }
            settings(a, "devices");
        }
        "schats" => settings(a, "chats"),
        "sconn" => settings(a, "connection"),
        "lanblocked" => {
            (a.os, a.lan_blocked) = (Os::Mac, true);
            settings(a, "connection");
        }
        "sabout" => settings(a, "about"),
        "keyfile" => {
            (a.os, a.key_in_file) = (Os::Linux, true);
            settings(a, "recovery");
        }
        "linuxkeys" => {
            a.os = Os::Linux;
            a.talk_commands = true;
            settings(a, "voice");
            show(a, Dlg::TalkCommands);
        }
        "link" => {
            settings(a, "devices");
            show(a, Dlg::link());
        }
        "digits" => {
            settings(a, "devices");
            show(a, Dlg::LinkDevice { step: 1, words: false, digits: "4079".into() });
        }
        "showdigits" => {
            setup(a, Step::Digits);
            a.filled.digits = "407 912".to_owned().into();
        }
        "lock" => {
            settings(a, "devices");
            let then = act(|a, _| a.shut());
            let why = "Warble wants to link a new device.".into();
            show(a, Dlg::Lock { why, pass: String::new().into(), bad: false, then, back: None });
        }
        "helper" => {
            a.prefs.push = true;
            show(a, Dlg::TalkHelper { game: Some((Some("Hollow Crown".into()), String::new())) });
        }
        "recovery" | "recheck" | "lockit" => {
            settings(a, "recovery");
            let mut d = Dlg::recovery(None);
            if let Dlg::Recovery { step, words, .. } = &mut d {
                *step = match name {
                    "recovery" => 0,
                    "recheck" => 1,
                    _ => 2,
                };
                if name == "recheck" {
                    words[0] = a.seed[3].clone().into();
                }
            }
            show(a, d);
        }
        "reset" => {
            settings(a, "recovery");
            show(a, Dlg::Reset { words: vec![String::new(); 24].into() });
        }
        "export" => {
            settings(a, "recovery");
            show(a, Dlg::Export { history: true, pass: None, see: false });
        }
        "import" => {
            settings(a, "recovery");
            let (path, size, saved) = backup();
            show(a, Dlg::Import { path, size, saved, locked: false, pass: String::new().into(), bad: false });
        }
        "first" => setup(a, Step::Start),
        "shut" => {
            setup(a, Step::Shut);
            let why = "Nothing was deleted. Check that Warble may write to ~/.local/share/warble, then try again.";
            a.filled.wrong = Some(why.into());
        }
        "shutbroken" => {
            setup(a, Step::Shut);
            a.filled.broken = true;
            let why = "It’s damaged. Nothing was deleted, and after a restart Warble shows what you can do.";
            a.filled.wrong = Some(why.into());
        }
        "name" => {
            setup(a, Step::Name);
            a.filled.name = "Carol".into();
        }
        "wasreset" => {
            setup(a, Step::Start);
            let t = a.toast("This PC was signed out");
            (t.icon, t.until) = (Some("log-out"), None);
            t.more = "You reset your identity. Use the recovery code you got then.".into();
        }
        "mic" => setup(a, Step::Mic),
        "stay" => setup(a, Step::Reach),
        "back" => setup(a, Step::Back),
        "words" => setup(a, Step::Code),
        "linkwords" => setup(a, Step::Words),
        "linkstay" => {
            setup(a, Step::Reach);
            a.filled.linked = true;
        }
        "backfile" => {
            setup(a, Step::Backup);
            a.filled.backup = Some(backup());
        }
        "home" => empty(a),
        "backhome" => {
            empty(a);
            a.back = true;
            a.code_saved = true;
        }
        "quit" => show(a, Dlg::Quit),
        "quitwait" => {
            let c = a.cur.clone();
            a.chat_mut(&c).waiting = 2;
            show(a, Dlg::Quit);
        }
        "quitfile" => {
            a.giving = true;
            show(a, Dlg::Quit);
        }
        "watchers" => {
            a.voice = None;
            let r = a.room_mut("owls").expect("it is there");
            r.voice.iter_mut().for_each(|(_, l)| l.retain(|u| &**u != ME));
            r.watchers = vec!["grace".into(), ME.into()];
        }
        "botask" | "botshut" => {
            old(a);
            let mut q = rush();
            if name == "botask" {
                out_of_voice(a);
                a.code_later = true;
            } else {
                q.picture = None;
                q.closed = Some("Closed at 9:00 PM. It’s on.".into());
                q.won = Some(0);
                q.choices[0] = Choice { text: "I’m in".into(), who: ids(&["bob", "alice", "erin", ME]) };
            }
            more(a, "owls", vec![Msg { files: vec![Att::Ask(q)], ..say("bq", "planner", NOW, "") }]);
        }
        "botyou" => {
            old(a);
            more(a, "owls", vec![Msg { files: vec![Att::Ask(friday())], ..say("bq", "planner", at(0, 20, 56), "") }]);
        }
        "botfill" => {
            a.form = Some(Form {
                chat: owls,
                bot: "jukebox".into(),
                command: super::play(),
                values: vec!["Pap".into(), "60".into()],
                focus: Some(0),
                hi: 0,
                done: false,
            });
        }
        "botplay" => {
            old(a);
            place(a, "owls", "", &["alice", "bob", "dave", ME, "jukebox"]);
            a.edit("jukebox").talk = true;
            more(
                a,
                "owls",
                vec![
                    notice("bj", at(0, 20, 54), Notice::BotAdded { who: "jukebox".into(), by: "bob".into() }),
                    say("bc", "bob", NOW, "`/play` Paper Lanterns"),
                    say("bp", "jukebox", NOW, "Playing **Paper Lanterns**"),
                ],
            );
        }
        "botcard" => {
            old(a);
            more(a, "owls", vec![say("bp", "jukebox", NOW, "Join voice first, then ask me again.")]);
            then = Some(Click("Jukebox"));
        }
        "botdm" => {
            a.dms.insert(0, "jukebox".into());
            open(a, "@jukebox");
            more(
                a,
                "@jukebox",
                vec![
                    say("d1", ME, at(0, 19, 30), "Can you play my playlist tonight?"),
                    say("d2", "jukebox", at(0, 19, 30), "Yes. Send me the link here, or use `/play` in a room."),
                ],
            );
        }
        "bothold" => {
            open(a, "@grace");
            let ch = a.chat_mut("@grace");
            ch.msgs.truncate(1);
            let held = |id: &str, at: i64, text: &str, there: bool| Msg { held: Some(there), ..say(id, ME, at, text) };
            ch.msgs.push(held("h0", at(1, 21, 52), "Safe travels. The group says hi.", true));
            ch.msgs.push(held("h1", at(0, 16, 12), "No rush. I saved you a seat for Sunday.", false));
        }
        "sbots" => settings(a, "bots"),
        "botaway" => {
            settings(a, "bots");
            (a.bots[0].on, a.bots[0].away) = (false, true);
            a.edit("nest").on = false;
        }
        "botmenu" => {
            settings(a, "bots");
            then = Some(Click("[aria-label=More about Nest]"));
        }
        "newbot" => new_bot(a, NewBot { name: "Scorekeeper".into(), ..NewBot::default() }),
        "newaway" => new_bot(a, NewBot { name: "Porter".into(), away: true, ..NewBot::default() }),
        "botpick" | "botcode" | "botok" => {
            let step = match name {
                "botpick" => 1,
                "botcode" => 2,
                _ => 3,
            };
            new_bot(
                a,
                NewBot {
                    step,
                    name: "Porter".into(),
                    away: true,
                    language: 0,
                    rooms: ids(&["owls", "build"]),
                    code: "K7QM-4TXR-9WBN".to_owned().into(),
                    host: "Tower".into(),
                    host_about: "Linux, on your home network".into(),
                },
            );
        }
        "boton" => {
            settings(a, "bots");
            a.bots[1] = MyBot { id: "roller".into(), fresh: true, ..MyBot::default() };
            show(a, Dlg::BotOn { id: "roller".into(), rooms: Vec::new() });
        }
        "botlog" => {
            settings(a, "bots");
            show(a, Dlg::BotLog { id: "nest".into() });
        }
        "botleave" => show(a, Dlg::remove(&"grace".into(), &owls)),
        "botpc" => setup(a, Step::Bot),
        "botrun" => {
            setup(a, Step::Running);
            a.filled.running = Some(("porter".into(), 2));
        }
        _ => return None,
    }
    a.fit((1440.0, 900.0));
    Some((app, then))
}

/// The same in the dark.
pub fn dark(mut a: App) -> App {
    a.prefs.theme = Theme::Dark;
    a
}

/// Makes a room with a great many people and messages in it, to see how fast it is.
pub fn crowd(people: usize, messages: usize) -> App {
    let mut a = super::app();
    for i in 0..people {
        let id: Id = format!("p{i}").into();
        a.people.insert(id.clone(), Person { name: format!("Person {i}"), on: i % 3 > 0, ..Person::default() });
        members(&mut a, "owls", &[&id]);
    }
    let l = (0..messages)
        .map(|i| {
            let at = NOW - ((messages - i) as i64) * 90_000;
            say(
                &format!("n{i}"),
                if i % 7 < 4 { "bob" } else { "alice" },
                at,
                "Yes. I found the **shortcut** on the way out.",
            )
        })
        .collect();
    a.chat_mut("owls").msgs = l;
    a
}
