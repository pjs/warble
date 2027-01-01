// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Measures how long the app takes to answer a click, a key or the wheel, with far more in it than most people have.
//! It counts the work of the processor up to the finished list of shapes. What the graphics card takes to draw them is
//! measured by itself at the end.

use std::time::Instant;

use warble_ui::{Button, Event, Key, Mods, Point, Press, Scene};

use super::{at, file, liked, picture, say};
use crate::app::App;
use crate::model::{Chat, Id, ME, Msg, Person, Role, Room};

const ROOMS: usize = 60;
const CROWD: usize = 100;
/// As many messages as the core gives of a chat that someone scrolls through, and of one that was only opened.
const MANY: usize = 180;
const PAGE: usize = 60;

const TEXTS: [&str; 8] = [
    "gg all, same time tomorrow?",
    "Bring soup for the winter map, it drains stamina like mad. I put some in the chest by the door, next to the maps.",
    "I’ll be **ten minutes late**, start without me",
    "@Friend 12 did you see what they changed about the *harbor*? The ramps are gone and there is a new way up",
    "https://example.org/notes/winter-update",
    "yes",
    "First the bridge, then the tower.\nIf that goes wrong we meet at the old camp and try it from the other side.",
    "😂😂",
];

fn talk(room: usize, members: &[Id], count: usize) -> Vec<Msg> {
    (0..count)
        .map(|i| {
            let left = (count - i) as i64;
            let who = &members[(i / 3 * 7 + room) % members.len()];
            let m = say(&format!("r{room}m{i}"), who, at(left / 40, 20, 59 - left % 40), TEXTS[(i * 5 + room) % 8]);
            match i % 12 {
                3 => liked(m, "👍", &["f1", "f2", ME]),
                5 => super::with(m, vec![picture("winter-map.png", 2_400_000, "map", (1600, 900))]),
                8 => super::with(m, vec![file("notes.txt", 12_000, crate::model::Have::Here)]),
                _ => m,
            }
        })
        .collect()
}

/// An app with 60 rooms, one of them with a hundred people.
pub fn app() -> App {
    let mut a = super::app();
    a.maximized = true;
    (a.rooms, a.voice) = (vec![], None);
    a.dms.clear();
    a.requests.clear();
    a.chats.clear();
    for i in 0..300 {
        let p = Person { name: format!("Friend {i}"), color: "#CFDDB8".into(), on: i % 3 > 0, ..Person::default() };
        a.people.insert(format!("f{i}").into(), p);
    }
    for r in 0..ROOMS {
        let count = if r == 0 { CROWD } else { 12 };
        let friend = |i: usize| Id::from(format!("f{}", (r * 5 + i) % 300));
        let mut members: Vec<Id> = (1..count).map(friend).collect();
        members.push(ME.into());
        let id: Id = format!("room{r}").into();
        let msgs = talk(r, &members, if r < 2 { MANY } else { PAGE });
        a.chats.insert(id.clone(), Chat { msgs, more: true, ..Chat::default() });
        let members = members.into_iter().map(|u| (u, Role::Member)).collect();
        a.rooms.push((
            id,
            Room { name: format!("Room {r}"), members, voice: vec![("".into(), vec![])], ..Room::default() },
        ));
    }
    a.cur = "room0".into();
    a.shown = MANY;
    a
}

/// The app in a window that is only in memory, and what it did last.
struct Bench {
    app: App,
    ui: warble_ui::stage::Stage<App>,
    parts: [f64; 4],
}

impl Bench {
    fn new() -> Self {
        let mut b =
            Self { app: app(), ui: warble_ui::stage::Stage::new(crate::sheet(), (1440.0, 900.0)), parts: [0.0; 4] };
        b.app.fit((1440.0, 900.0));
        for _ in 0..3 {
            b.rest();
        }
        b
    }

    /// Everything a window does between something that happened and its next picture, in milliseconds.
    fn frame(&mut self) -> f64 {
        let whole = Instant::now();
        let mut t = Instant::now();
        let mut lap = |part: &mut f64| {
            *part += t.elapsed().as_secs_f64() * 1000.0;
            t = Instant::now();
        };
        for _ in 0..4 {
            if !self.ui.ui.stale && !self.ui.ui.sized(&mut self.app, self.ui.now) {
                break;
            }
            let root = crate::view::main(&self.app);
            lap(&mut self.parts[0]);
            self.ui.ui.show(root, self.ui.now);
            lap(&mut self.parts[1]);
        }
        self.ui.ui.frame(self.ui.now);
        lap(&mut self.parts[2]);
        self.ui.ui.draw(&mut Scene::new(1.0), self.ui.now);
        lap(&mut self.parts[3]);
        whole.elapsed().as_secs_f64() * 1000.0
    }

    /// Lets everything that moves come to rest.
    fn rest(&mut self) {
        for _ in 0..3 {
            self.ui.now += 1.0;
            self.app.now = self.ui.now;
            self.frame();
        }
        self.parts = [0.0; 4];
    }

    fn event(&mut self, e: Event) {
        self.ui.event(&mut self.app, e);
        for ask in std::mem::take(&mut self.app.asks) {
            if let Some(a) = self.ui.ui.grant(ask, &mut self.app, self.ui.now) {
                self.ui.left.push(a);
            }
        }
    }

    /// The time from an action to its first picture. It is done a few times, and the middle one counts.
    fn time(&mut self, name: &str, before: impl Fn(&mut Self, usize), act: impl Fn(&mut Self, usize)) {
        let mut all = vec![];
        for i in 0..9 {
            before(self, i);
            self.rest();
            let t = Instant::now();
            act(self, i);
            let event = t.elapsed().as_secs_f64() * 1000.0;
            let frame = self.frame();
            all.push((event + frame, event, self.parts));
        }
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (whole, event, [view, show, frame, draw]) = all[all.len() / 2];
        let most = all[all.len() - 1].0;
        println!(
            "{name:<34}{whole:7.1} ms, at most {most:6.1}   (event {event:.1}, view {view:.1}, show {show:.1}, frame {frame:.1}, draw {draw:.1})"
        );
    }

    /// The time of each picture while something moves.
    fn glide(&mut self, name: &str, step: impl Fn(&mut Self, usize)) {
        self.rest();
        let mut all = vec![];
        for i in 0..120 {
            self.ui.now += 1.0 / 144.0;
            self.app.now = self.ui.now;
            let t = Instant::now();
            step(self, i);
            let event = t.elapsed().as_secs_f64() * 1000.0;
            all.push(event + self.frame());
        }
        let n = all.len() as f64;
        let [view, show, frame, draw] = self.parts.map(|p| p / n);
        all.sort_by(f64::total_cmp);
        println!(
            "{name:<34}{:7.1} ms, at most {:6.1}   (view {view:.1}, show {show:.1}, frame {frame:.1}, draw {draw:.1})",
            all[all.len() / 2],
            all[all.len() - 1]
        );
    }

    /// What the graphics card takes to draw the picture that is there now, with the way back to the memory, which a window
    /// doesn't need.
    fn card(&mut self, gpu: &mut warble_ui::Gpu, scale: f32) {
        let mut all = vec![];
        for _ in 0..30 {
            let t = Instant::now();
            self.ui.picture(gpu, scale, warble_ui::Color::BLACK);
            all.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        all.sort_by(f64::total_cmp);
        let (w, h) = ((1440.0 * scale) as u32, (900.0 * scale) as u32);
        println!("draw {w} x {h:<23}{:7.1} ms, at most {:6.1}", all[15], all[29]);
    }

    fn point(&mut self, what: &str) {
        assert!(self.ui.point(&mut self.app, what), "{what} isn't there");
    }

    fn click(&mut self, what: &str) {
        self.point(what);
        self.frame();
        self.event(Event::Down(Button::Left, 1));
        self.event(Event::Up(Button::Left));
    }
}

fn press(key: Key) -> Event {
    Event::Press(Press { key, plain: None, mods: Mods::default(), repeat: false, text: None })
}

/// Measures everything, or only what has this in its name.
pub fn run(only: &str) {
    let on = |name: &str| name.contains(only);
    let mut b = Bench::new();
    println!("{} elements", b.ui.ui.tree.nodes.len());
    let home = |b: &mut Bench, _: usize| {
        b.app.shut();
        b.app.menu = None;
        b.app.go(&"room0".into());
        b.app.shown = MANY;
        b.ui.ui.stale = true;
    };
    if on("switch") {
        b.time("switch to a room", home, |b, i| b.click(&format!("[id=chat room{}]", 3 + i % 6)));
        b.time("switch to the crowd", |b, _| b.app.go(&"room4".into()), |b, _| b.click("[id=chat room0]"));
    }
    home(&mut b, 0);
    if on("point") {
        let mid = |i: usize| Event::Move(Point::new(700.0, 250.0 + 37.0 * (i % 12) as f32));
        b.time("point at a message", home, |b, i| b.event(mid(i)));
        b.glide("move the pointer", |b, i| b.event(Event::Move(Point::new(700.0, 200.0 + 4.0 * i as f32))));
    }
    if on("type") {
        b.click("[id=composer]");
        b.time("type a letter", |_, _| {}, |b, _| b.event(Event::Text("a".into())));
        b.app.chat_mut("room0").draft.clear();
    }
    if on("scroll") {
        home(&mut b, 0);
        b.rest();
        b.event(Event::Move(Point::new(700.0, 450.0)));
        b.glide("scroll with the wheel", |b, i| {
            if i % 10 == 0 {
                b.event(Event::Wheel(Point::new(0.0, -120.0), true));
            }
        });
        b.glide("scroll with a touchpad", |b, _| b.event(Event::Wheel(Point::new(0.0, 18.0), false)));
    }
    if on("menu") {
        b.time("open a message’s menu", home, |b, _| {
            b.event(Event::Move(Point::new(700.0, 450.0)));
            b.event(Event::Down(Button::Right, 1));
            b.event(Event::Up(Button::Right));
        });
    }
    if on("search") {
        let open = |b: &mut Bench, i: usize| {
            home(b, i);
            let mut c = warble_ui::Cx::default();
            b.app.open_search(&mut c, None);
            b.app.asks.extend(c.asks);
        };
        b.time("open the search", home, open);
        for (name, word) in [("search: one letter", "b"), ("search: a word", "winter")] {
            b.time(name, open, |b, _| {
                b.event(Event::Move(Point::new(5.0, 890.0)));
                b.frame();
                b.event(Event::Text(word.into()));
            });
        }
    }
    if on("settings") {
        b.time("open the settings", home, |b, _| {
            b.app.settings("profile");
            b.ui.ui.stale = true;
        });
        b.time(
            "another settings page",
            |b, _| b.app.settings("profile"),
            |b, _| {
                b.app.settings("voice");
                b.ui.ui.stale = true;
            },
        );
        b.time("back to the chat", |b, _| b.app.settings("voice"), |b, i| home(b, i));
    }
    if on("picture") {
        b.time("open a picture", home, |b, _| {
            let chat: Id = "room0".into();
            b.app.dlg = Some(crate::dialog::Dlg::Image { chat, msg: "r0m173".into(), at: 0 });
            b.ui.ui.stale = true;
        });
        b.time("close it", |_, _| {}, |b, _| b.event(press(Key::Escape)));
    }
    if on("draw") {
        home(&mut b, 0);
        b.rest();
        match warble_ui::stage::gpu() {
            Ok(mut gpu) => [1.0, 2.0].into_iter().for_each(|k| b.card(&mut gpu, k)),
            Err(e) => println!("no graphics card: {e}"),
        }
    }
}
