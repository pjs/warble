// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Someone who clicks, types, scrolls, drags and resizes without any sense, while friends write, leave and delete things.
//!
//! Every run follows from a number. `WARBLE_SEED=7 cargo test -p warble --features demo random_use` repeats one, and
//! `WARBLE_RUNS` and `WARBLE_STEPS` make it longer. A run that fails is cut down to the fewest steps that still fail.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use warble_ui::{Ask, Button, Event, Key, Mods, On, Point, Press};

use super::{NOW, Screen, boards, screen};
use crate::app::{App, Call, Place, dm};
use crate::model::{Att, ME, Notice, Role};

/// Nothing may take longer than this to show. It leaves room for a busy computer and a build without optimisation.
const SLOW: Duration = Duration::from_secs(5);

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

    fn part(&mut self) -> f32 {
        self.below(1001) as f32 / 1000.0
    }
}

/// One thing that happens. It says by number what it is about, so it still means something after others were left out.
#[derive(Clone, Copy, Debug)]
enum Step {
    Open(usize),
    /// Clicks on one of the things that can be clicked: which one, the button, and how many times.
    Hit(usize, Button, u8),
    /// Clicks anywhere.
    Click(f32, f32, Button),
    Point(f32, f32),
    Drag(f32, f32, f32, f32),
    /// Starts a drag at something that can be clicked and lets go elsewhere.
    Carry(usize, f32, f32),
    Wheel(f32, f32, bool),
    Press(usize, u8),
    Text(usize),
    Pending(usize),
    Away,
    Size(f32, f32),
    /// What a screen reader asks for: which element, and what.
    Told(usize, u8),
    /// Something changes by itself: what, and whom it is about.
    World(u8, usize),
    /// Time passes, in seconds.
    Wait(f64),
}

const KEYS: [Key; 17] = [
    Key::Enter,
    Key::Escape,
    Key::Tab,
    Key::Backspace,
    Key::Delete,
    Key::Up,
    Key::Down,
    Key::Left,
    Key::Right,
    Key::Home,
    Key::End,
    Key::PageUp,
    Key::PageDown,
    Key::Menu,
    Key::F(6),
    Key::F(10),
    Key::Other,
];

const LETTERS: &str = "abcdefgijklmnprstuvxyz1290,.-+/@:# ";

const TEXTS: [&str; 30] = [
    "a",
    "hello",
    " ",
    "\n",
    "\r\n\r\n",
    "\t",
    "@",
    "@Al",
    ":",
    ":ow",
    "/",
    "/roll ",
    "/play x",
    "**bold** and *both*",
    "**",
    "```",
    "```\ncode\n```",
    "`` ` ``",
    "> quote\n> > more",
    "- one\n- two\n  1. three",
    "https://youtube.com/watch?v=x",
    "warble://room/abc",
    "👩‍👩‍👧‍👦🏳️‍🌈👍🏽",
    "e\u{301}\u{301}\u{301}\u{301}",
    "\u{202e}txt.exe",
    "\u{200b}\u{feff}\u{2060}",
    "\u{0}\u{7}\u{1b}[31m",
    "שלום עולם مرحبا بالعالم",
    "ﷺ𒐫꧅ไทย汉字",
    "999999999999999999999999999999",
];

fn step(d: &mut Dice) -> Step {
    let button = |d: &mut Dice| match d.below(10) {
        0 => Button::Middle,
        1 | 2 => Button::Right,
        _ => Button::Left,
    };
    match d.below(100) {
        0 => Step::Open(d.below(boards::ALL.len())),
        1..=32 => Step::Hit(d.below(10_000), button(d), [1, 1, 1, 2, 3][d.below(5)]),
        33..=38 => Step::Click(d.part(), d.part(), button(d)),
        39..=42 => Step::Point(d.part(), d.part()),
        43..=45 => Step::Drag(d.part(), d.part(), d.part(), d.part()),
        46..=47 => Step::Carry(d.below(10_000), d.part(), d.part()),
        48..=52 => {
            let far = [30.0, 300.0, 9000.0][d.below(3)] * if d.below(2) == 0 { 1.0 } else { -1.0 };
            Step::Wheel(if d.below(8) == 0 { far } else { 0.0 }, far, d.below(2) == 0)
        }
        53..=67 => Step::Press(d.below(KEYS.len() + LETTERS.len()), [0, 0, 0, 1, 2, 3, 4][d.below(7)]),
        68..=76 => Step::Text(d.below(TEXTS.len() + 1)),
        77 => Step::Pending(d.below(TEXTS.len())),
        78 => Step::Away,
        79..=81 => Step::Size(d.part(), d.part()),
        82..=87 => Step::Told(d.below(10_000), d.below(9) as u8),
        88..=96 => Step::World(d.below(WORLD) as u8, d.below(10_000)),
        _ => Step::Wait([0.01, 0.3, 2.0, 11.0, 3600.0][d.below(5)]),
    }
}

const WORLD: usize = 26;

/// Any of them, if there is one.
fn one<T>(l: &[T], n: usize) -> Option<&T> {
    l.get(n % l.len().max(1))
}

/// What others do, or the computer, while someone is in the middle of something.
fn world(a: &mut App, what: u8, n: usize) {
    let friends = ["alice", "bob", "dave", "erin", "frank", "grace", "heidi", "judy", "trent", "victor", "mallory"];
    let who = crate::model::Id::from(friends[n % friends.len()]);
    let room = one(&a.rooms, n / 11).map(|r| r.0.clone());
    let chat = if n % 3 == 0 { a.cur.clone() } else { room.clone().unwrap_or_else(|| dm(&who)) };
    match what {
        0..=3 => {
            let id = format!("new{}", a.made + n as u32);
            if a.chat(&chat).is_some_and(|c| c.msg(&id).is_none()) {
                let m = super::say(&id, &who, a.clock, TEXTS[n % TEXTS.len()]);
                a.chat_mut(&chat).msgs.push(m);
            }
        }
        4 | 5 => {
            if let Some(c) = a.chats.get_mut(&chat).filter(|c| !c.msgs.is_empty()) {
                let i = n % c.msgs.len();
                c.msgs.remove(i);
            }
        }
        6 => a.chat_mut(&chat).msgs.clear(),
        7 => {
            if let Some(r) = room.and_then(|r| a.room_mut(&r)) {
                r.members.retain(|(u, _)| *u != who);
                r.voice.iter_mut().for_each(|v| v.1.retain(|u| *u != who));
            }
        }
        8 => {
            if let Some(r) = room.and_then(|r| a.room_mut(&r)) {
                if r.role(&who).is_none() {
                    r.members.push((who.clone(), Role::Member));
                }
                let side = n % r.voice.len().max(1);
                r.voice.iter_mut().for_each(|v| v.1.retain(|u| *u != who));
                if let Some(v) = r.voice.get_mut(side) {
                    v.1.push(who);
                }
            }
        }
        9 if a.rooms.len() > 1 => {
            a.rooms.remove(n % a.rooms.len());
        }
        10 => {
            if let Some(r) = room.and_then(|r| a.room_mut(&r)) {
                r.voice.truncate(1);
            }
        }
        11 => a.edit(&who).stream = None,
        12 => {
            let s = super::stream("Something", "sea", "1080p, 60 fps", true, &["alice"]);
            a.edit(&who).stream = Some(s);
        }
        13 => {
            let p = a.edit(&who);
            p.on = !p.on;
        }
        14 => a.edit(&who).name = ["", " ", "W", "\u{202e}ecilA", "عبد الله", "Alice"][n % 6].into(),
        15 => a.net = if n % 2 == 0 { crate::app::Net::Ok } else { crate::app::Net::Off },
        16 => a.ringing = (n % 2 == 0).then_some(who),
        17 => {
            let since = (n % 4 == 0).then_some(a.now);
            a.call = (n % 2 == 0).then_some(Call { with: who, since });
        }
        18 => a.voice = None,
        19 => {
            if let Some(room) = room {
                a.voice = Some(Place { room, side: "".into() });
            }
        }
        20 => {
            if let Some(r) = room.and_then(|r| a.room_mut(&r)) {
                r.out = Some(who);
            }
        }
        21 => {
            if let Some(Att::Picture(f) | Att::Clip(f) | Att::File(f)) =
                a.chats.get_mut(&chat).and_then(|c| c.msgs.iter_mut().flat_map(|m| &mut m.files).next())
            {
                f.picture = None;
                f.shape = [None, Some((0, 0)), Some((1, 60_000)), Some((60_000, 1))][n % 4];
                f.length = [None, Some(0.0), Some(f64::NAN), Some(1e18)][n / 4 % 4];
                f.size = [0, u64::MAX, 1][n % 3];
            }
        }
        22 => {
            let at = [0, i64::from(i32::MAX) * 1000, -1, NOW * 30, a.clock + 1][n % 5];
            let m = super::notice(&format!("n{n}"), at, Notice::Left { who });
            a.chat_mut(&chat).msgs.push(m);
        }
        23 => {
            let p = &mut a.prefs;
            match n % 4 {
                0 => p.large = !p.large,
                1 => p.contrast = !p.contrast,
                2 => p.theme = [crate::app::Theme::Light, crate::app::Theme::Dark][n / 4 % 2],
                _ => p.background = !p.background,
            }
        }
        24 => {
            a.mics.clear();
            a.speakers.clear();
            a.devices.truncate(1);
            a.sources.truncate(n % 3);
        }
        25 => {
            if let Some(r) = room.and_then(|r| a.room_mut(&r)) {
                r.emoji.clear();
                if let Some(m) = r.members.iter_mut().find(|m| &*m.0 == ME) {
                    m.1 = [Role::Member, Role::Admin, Role::Owner][n % 3];
                }
            }
        }
        _ => {}
    }
}

struct Run {
    s: Screen,
    clip: String,
}

impl Run {
    fn new() -> Self {
        Self { s: screen("main", (1200.0, 800.0), false).expect("the main window"), clip: "copied".into() }
    }

    fn at(&self, x: f32, y: f32) -> Point {
        // A little of it lies outside.
        let (w, h) = self.s.stage.ui.size;
        Point::new(x * (w + 20.0) - 10.0, y * (h + 20.0) - 10.0)
    }

    fn event(&mut self, e: Event) {
        self.s.stage.event(&mut self.s.app, e);
    }

    /// The middle of one of the things that can be clicked and seen.
    fn thing(&self, n: usize) -> Option<Point> {
        let ui = &self.s.stage.ui;
        let (w, h) = ui.size;
        let l: Vec<Point> = (ui.tree.nodes.iter())
            .filter(|n| n.seen && (n.handler(On::Click).is_some() || n.takes_focus()))
            .map(|n| Point::new(n.rect.x + n.rect.w / 2.0, n.rect.y + n.rect.h / 2.0))
            .filter(|p| (0.0..w).contains(&p.x) && (0.0..h).contains(&p.y))
            .collect();
        one(&l, n).copied()
    }

    fn click(&mut self, at: Point, button: Button, times: u8) {
        self.event(Event::Move(at));
        for n in 1..=times {
            self.event(Event::Down(button, n));
            self.event(Event::Up(button));
            self.s.show();
        }
    }

    fn go(&mut self, step: Step) {
        match step {
            Step::Open(n) => {
                // What has to be clicked for some of them is out of sight in a small window.
                let size = self.s.stage.ui.size;
                let name = boards::ALL[n % boards::ALL.len()];
                self.s = screen(name, (1440.0, 900.0), n % 2 == 0).expect("every state opens");
                self.s.stage.ui.size = size;
            }
            Step::Hit(n, b, times) => {
                if let Some(p) = self.thing(n) {
                    self.click(p, b, times);
                }
            }
            Step::Click(x, y, b) => self.click(self.at(x, y), b, 1),
            Step::Point(x, y) => self.event(Event::Move(self.at(x, y))),
            Step::Drag(x, y, to_x, to_y) => self.drag(self.at(x, y), self.at(to_x, to_y)),
            Step::Carry(n, x, y) => {
                if let Some(p) = self.thing(n) {
                    self.drag(p, self.at(x, y));
                }
            }
            Step::Wheel(x, y, glide) => self.event(Event::Wheel(Point::new(x, y), glide)),
            Step::Press(n, m) => {
                let mods = Mods { ctrl: m & 1 != 0, shift: m & 2 != 0, alt: m & 4 != 0, meta: false };
                let letter = n.checked_sub(KEYS.len()).and_then(|n| LETTERS.chars().nth(n));
                let key = letter.map_or_else(|| KEYS[n % KEYS.len()].clone(), |c| Key::Char(c.to_string()));
                let text = letter.filter(|_| m & 5 == 0).map(|c| c.to_string());
                self.event(Event::Press(Press { key, plain: letter, mods, repeat: n % 7 == 0, text }));
            }
            Step::Text(n) => {
                let t = TEXTS.get(n).map_or_else(|| "long ".repeat(3000), |t| (*t).to_owned());
                self.event(Event::Text(t));
            }
            Step::Pending(n) => self.event(Event::Pending(TEXTS[n].to_owned())),
            Step::Away => self.event(Event::Away),
            Step::Size(w, h) => self.s.stage.ui.size = ((480.0 + w * 1500.0).round(), (480.0 + h * 900.0).round()),
            Step::Told(n, what) => self.told(n, what),
            Step::World(what, n) => world(&mut self.s.app, what, n),
            Step::Wait(by) => {
                self.s.stage.now += by;
                self.s.app.now = self.s.stage.now;
                self.s.app.clock += (by * 1000.0) as i64;
            }
        }
        for a in std::mem::take(&mut self.s.stage.left) {
            match a {
                Ask::Copy(t) | Ask::CopySecret(t) => self.clip = t.chars().take(5000).collect(),
                Ask::Paste => self.event(Event::Text(self.clip.clone())),
                _ => {}
            }
        }
        self.s.show();
        self.check();
    }

    fn drag(&mut self, from: Point, to: Point) {
        self.event(Event::Move(from));
        self.event(Event::Down(Button::Left, 1));
        for i in 1..=3 {
            let part = i as f32 / 3.0;
            self.event(Event::Move(Point::new(from.x + (to.x - from.x) * part, from.y + (to.y - from.y) * part)));
            self.s.show();
        }
        self.event(Event::Up(Button::Left));
    }

    fn told(&mut self, n: usize, what: u8) {
        use accesskit::{Action, ActionData, ActionRequest, NodeId, TreeId};
        let all = self.s.stage.ui.told("Warble", 1.0).nodes;
        let Some((target_node, _)) = one(&all, n) else { return };
        let (action, data) = match what {
            0 => (Action::Click, None),
            1 => (Action::Expand, None),
            2 => (Action::Collapse, None),
            3 => (Action::ShowContextMenu, None),
            4 => (Action::Focus, None),
            5 => (Action::ScrollIntoView, None),
            6 => (Action::SetValue, Some(ActionData::Value(TEXTS[n % TEXTS.len()].into()))),
            7 => (Action::SetValue, Some(ActionData::NumericValue([0.0, -1e9, f64::NAN, 50.0][n % 4]))),
            _ => (Action::Increment, None),
        };
        let r = ActionRequest { action, target_tree: TreeId::ROOT, target_node: NodeId(target_node.0), data };
        self.s.stage.ui.asked(&r, &mut self.s.app, self.s.stage.now);
        let asks = std::mem::take(&mut self.s.stage.ui.asks);
        self.s.stage.wish(&mut self.s.app, asks);
    }

    /// Whatever happened, the window can be drawn and read out.
    fn check(&mut self) {
        let ui = &mut self.s.stage.ui;
        for n in ui.tree.nodes.iter().filter(|n| n.seen) {
            let r = n.rect;
            assert!([r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()), "{:?} is at {r:?}", n.attr("aria-label"));
        }
        super::tests::each_is_told_once(&self.s);
        let now = self.s.stage.now;
        self.s.stage.ui.draw(&mut warble_ui::Scene::new(1.0), now);
    }
}

/// Where a run fails, and how.
fn fails(steps: &[Step]) -> Option<(usize, String)> {
    let mut run = None;
    for (i, s) in steps.iter().enumerate() {
        let from = Instant::now();
        let ok = catch_unwind(AssertUnwindSafe(|| run.get_or_insert_with(Run::new).go(*s)));
        if let Err(e) = ok {
            // What is left of it may not even be good for being dropped.
            std::mem::forget(run);
            let what = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| (*s).into()));
            return Some((i, what.unwrap_or_default()));
        }
        if from.elapsed() > SLOW {
            return Some((i, format!("it took {:?}", from.elapsed())));
        }
    }
    None
}

/// Leaves out whatever isn't needed for it to fail.
fn cut(mut steps: Vec<Step>) -> Vec<Step> {
    let end = Instant::now() + Duration::from_secs(120);
    let mut part = steps.len() / 2;
    while part > 0 {
        let mut i = 0;
        while i < steps.len() && Instant::now() < end {
            let less: Vec<Step> = [&steps[..i], &steps[(i + part).min(steps.len())..]].concat();
            match fails(&less) {
                Some((at, _)) => steps = less[..=at].to_vec(),
                None => i += part,
            }
        }
        part /= 2;
    }
    steps
}

#[test]
fn random_use() {
    let number = |name: &str| std::env::var(name).ok().and_then(|s| s.parse::<u64>().ok());
    let (first, runs) = (number("WARBLE_SEED").unwrap_or(1), number("WARBLE_RUNS").unwrap_or(4));
    let steps = number("WARBLE_STEPS").unwrap_or(150) as usize;
    let mut bad = vec![];
    for seed in first..first + runs {
        let mut dice = Dice(seed);
        let all: Vec<Step> = (0..steps).map(|_| step(&mut dice)).collect();
        // Something else may have kept the computer busy for a moment, so it has to fail twice.
        if let Some((at, what)) = fails(&all).and_then(|_| fails(&all)) {
            let short = cut(all[..=at].to_vec());
            let (_, after) = fails(&short).unwrap_or_default();
            bad.push(format!("WARBLE_SEED={seed}, step {at}: {what}\n  cut down to {short:?}: {after}"));
            eprintln!("{}", bad[bad.len() - 1]);
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
