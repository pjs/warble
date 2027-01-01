// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Lets everything move that can move in the app, as on a screen with a given rate, and notes the time of every single
//! picture. What counts is the slowest one, because one that comes late is what people see.

use std::time::Instant;

use warble_ui::stage::Stage;
use warble_ui::window::{Probe, Took};
use warble_ui::{Button, Event, Key, Mods, Point, Press, Scene, Ui};

use super::pace;
use crate::app::App;
use crate::model::Id;

pub type Do = fn(&mut App, &mut Ui<App>, Tick) -> Vec<Event>;

/// Something that moves: how it starts, and what happens before each picture, by its number and the seconds since the
/// start.
pub struct Scenario {
    pub name: &'static str,
    pub seconds: f64,
    start: fn(&mut App),
    each: Do,
}

const MIDDLE: Point = Point { x: 700.0, y: 450.0 };

fn press(key: Key) -> Event {
    Event::Press(Press { key, plain: None, mods: Mods::default(), repeat: false, text: None })
}

/// One picture: its number, the seconds since the start, and those since the picture before.
#[derive(Clone, Copy)]
pub struct Tick {
    pub i: usize,
    pub t: f64,
    pub by: f64,
}

impl Tick {
    /// Whether a moment that comes back every so many seconds lies between this picture and the last one.
    fn every(self, seconds: f64) -> bool {
        self.i > 0 && (self.t / seconds).floor() > ((self.t - self.by) / seconds).floor()
    }
}

fn say(a: &mut App, n: usize) {
    let m = super::say(&format!("new{n}"), "f3", a.clock, "this one just came in");
    let Some(c) = a.chats.get_mut("room0") else { return };
    c.msgs.push(m);
}

fn nothing(_: &mut App) {}

fn place(ui: &Ui<App>, name: &str) -> Option<Point> {
    ui.place_of(name).map(|r| r.center())
}

pub const ALL: &[Scenario] = &[
    Scenario {
        name: "wheel",
        seconds: 2.0,
        start: nothing,
        each: |_, _, k| match k.i {
            0 => vec![Event::Move(MIDDLE)],
            _ if k.every(0.08) => vec![Event::Wheel(Point::new(0.0, if k.t < 1.0 { -100.0 } else { 100.0 }), true)],
            _ => vec![],
        },
    },
    Scenario {
        name: "touchpad",
        seconds: 2.0,
        start: nothing,
        each: |_, _, k| match k.i {
            0 => vec![Event::Move(MIDDLE)],
            _ => vec![Event::Wheel(Point::new(0.0, if k.t < 1.0 { -9.0 } else { 9.0 }), false)],
        },
    },
    Scenario {
        name: "wheel, messages come in",
        seconds: 2.0,
        start: nothing,
        each: |a, ui, k| {
            if k.every(0.11) {
                say(a, k.i);
                ui.stale = true;
                return vec![Event::Move(MIDDLE), Event::Wheel(Point::new(0.0, -100.0), true)];
            }
            vec![]
        },
    },
    Scenario {
        name: "move the pointer",
        seconds: 1.0,
        start: nothing,
        each: |_, _, k| vec![Event::Move(Point::new(40.0 + 1300.0 * k.t as f32, 200.0 + 500.0 * k.t as f32))],
    },
    Scenario {
        name: "type",
        seconds: 1.0,
        start: |a| a.chat_mut("room0").draft.clear(),
        each: |_, ui, k| match k.i {
            0 => {
                let Some(at) = place(ui, "composer") else { return vec![] };
                vec![Event::Move(at), Event::Down(Button::Left, 1), Event::Up(Button::Left)]
            }
            _ if k.every(0.06) => vec![Event::Text("a".into())],
            _ => vec![],
        },
    },
    Scenario {
        name: "menu",
        seconds: 1.0,
        start: nothing,
        each: |_, _, k| match k.i {
            0 => vec![Event::Move(MIDDLE)],
            _ if k.every(0.5) => vec![press(Key::Escape)],
            _ if k.every(0.25) => vec![Event::Down(Button::Right, 1), Event::Up(Button::Right)],
            _ => vec![],
        },
    },
    Scenario {
        name: "settings",
        seconds: 1.5,
        start: nothing,
        each: |a, ui, k| {
            if k.every(0.5) {
                if k.t % 1.0 < 0.5 {
                    a.settings("profile")
                } else {
                    a.go(&"room0".into())
                }
                ui.stale = true;
            }
            vec![]
        },
    },
    Scenario {
        name: "switch rooms",
        seconds: 1.5,
        start: nothing,
        each: |a, ui, k| {
            if k.every(0.25) {
                a.go(&format!("room{}", (k.t * 4.0) as usize % 3).into());
                ui.stale = true;
            }
            vec![]
        },
    },
    Scenario {
        name: "resize the window",
        seconds: 1.0,
        start: nothing,
        each: |a, ui, k| {
            ui.size.0 = (1440.0 - 400.0 * (k.t * std::f64::consts::PI).sin() as f32).round();
            a.fit(ui.size);
            ui.stale = true;
            vec![]
        },
    },
    Scenario {
        name: "someone talks",
        seconds: 1.5,
        start: |a| {
            let of: Vec<Id> = (1..6).map(|i| format!("f{i}").into()).collect();
            if let Some((_, r)) = a.rooms.first_mut() {
                r.voice = vec![("".into(), of)];
            }
        },
        each: |a, ui, k| {
            if k.every(1.0 / 15.0) {
                a.mic_level = (k.t * 9.0).sin().abs() as f32;
                for n in 1..6 {
                    let on = (k.t * 2.0) as usize % 5 + 1 == n;
                    a.people.entry(format!("f{n}").into()).or_default().talk = on;
                }
                ui.stale = true;
            }
            vec![]
        },
    },
];

/// How long something took, sorted.
pub struct Times(Vec<f64>);

impl Times {
    pub fn new(mut all: Vec<f64>) -> Self {
        all.sort_by(f64::total_cmp);
        Self(all)
    }

    /// The time that this part of all pictures stays below.
    pub fn at(&self, part: f64) -> f64 {
        self.0.get(((self.0.len() as f64 * part) as usize).min(self.0.len().saturating_sub(1))).copied().unwrap_or(0.0)
    }

    /// How many took longer than one picture stays on a screen with this rate.
    pub fn over(&self, rate: f64) -> usize {
        self.0.iter().filter(|t| **t > 1000.0 / rate).count()
    }
}

pub const HEAD: &str =
    "                              middle     99 %    worst   pictures   too late at 120   144   240   360 Hz";

pub fn line(name: &str, t: &Times) -> String {
    let [a, b, c, d] = [120.0, 144.0, 240.0, 360.0].map(|r| t.over(r));
    let n = t.0.len();
    format!("{name:<28}{:8.2} {:8.2} {:8.2}   {n:8}   {a:15} {b:5} {c:5} {d:5}", t.at(0.5), t.at(0.99), t.at(1.0))
}

impl Scenario {
    /// Runs it without a window on a screen with this rate. Gives the milliseconds the processor took for every picture.
    pub fn run(&self, rate: f64) -> Times {
        let mut a = pace::app();
        let mut s = Stage::new(crate::sheet(), (1440.0, 900.0));
        a.fit((1440.0, 900.0));
        (self.start)(&mut a);
        for _ in 0..4 {
            s.now += 1.0;
            picture(&mut a, &mut s, &[]);
        }
        let mut all = vec![];
        for i in 0..(self.seconds * rate) as usize {
            s.now += 1.0 / rate;
            let events = (self.each)(&mut a, &mut s.ui, Tick { i, t: i as f64 / rate, by: 1.0 / rate });
            let t = Instant::now();
            picture(&mut a, &mut s, &events);
            all.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        Times::new(all)
    }
}

/// Everything a window does for one picture, without the graphics card.
fn picture(a: &mut App, s: &mut Stage<App>, events: &[Event]) {
    a.now = s.now;
    for e in events {
        s.event(a, e.clone());
    }
    for ask in std::mem::take(&mut a.asks) {
        s.ui.grant(ask, a, s.now);
    }
    for _ in 0..4 {
        if !s.ui.stale && !s.ui.sized(a, s.now) {
            break;
        }
        s.ui.show(crate::view::main(a), s.now);
    }
    s.ui.frame(s.now);
    s.ui.draw(&mut Scene::new(1.0), s.now);
}

/// Measures everything that has this in its name.
pub fn run(only: &str) {
    println!("{HEAD}");
    for s in ALL.iter().filter(|s| s.name.contains(only)) {
        println!("{}", line(s.name, &s.run(240.0)));
    }
}

/// Runs all of it in a real window.
struct Driver {
    only: String,
    free: bool,
    /// The one that is on, when it started and when its last picture was.
    at: usize,
    since: Option<(f64, f64, usize)>,
    rate: f64,
    took: Vec<Took>,
    done: Vec<f64>,
}

/// How long everything gets to come to rest before something else moves, in seconds.
const REST: f64 = 0.7;

impl Driver {
    fn tell(&mut self, name: &str) {
        let work = Times::new(self.took.iter().map(|t| t.work).collect());
        let apart = self.took.windows(2).map(|w| (w[1].began - w[0].began) * 1000.0).collect::<Vec<_>>();
        let uneven = self.took.windows(2).map(|w| {
            let step = (w[1].shows - w[0].shows) * 1000.0;
            (step - 1000.0 / self.rate).abs()
        });
        let uneven = Times::new(uneven.collect());
        let late = apart.iter().filter(|t| **t > 1500.0 / self.rate).count();
        let seconds = apart.iter().sum::<f64>() / 1000.0;
        let done = Times::new(std::mem::take(&mut self.done));
        println!(
            "{}   {:7.0} {:8.2} {:8.2} {late:6} {:8.2}",
            line(name, &work),
            apart.len() as f64 / seconds.max(0.001),
            done.at(0.5),
            done.at(0.99),
            uneven.at(0.99)
        );
        self.took.clear();
    }
}

impl Probe<App> for Driver {
    fn before(&mut self, a: &mut App, ui: &mut Ui<App>, now: f64, rate: f64) -> Option<Vec<Event>> {
        while ALL.get(self.at).is_some_and(|s| !s.name.contains(&self.only)) {
            self.at += 1;
        }
        let s = ALL.get(self.at)?;
        let Some((start, last, i)) = self.since else {
            if self.took.is_empty() && self.at == 0 {
                println!(
                    "{}x{} points, {rate:.0} Hz, {}",
                    ui.size.0,
                    ui.size.1,
                    if self.free { "free" } else { "in step" }
                );
                println!("{HEAD}  per second  done     99 %  skipped  uneven");
            }
            self.rate = rate;
            *a = pace::app();
            a.fit(ui.size);
            (s.start)(a);
            ui.stale = true;
            self.since = Some((now + REST, now, 0));
            return Some(vec![]);
        };
        if now < start {
            self.took.clear();
            return Some(vec![]);
        }
        if now - start > s.seconds {
            self.tell(s.name);
            (self.at, self.since) = (self.at + 1, None);
            return Some(vec![]);
        }
        self.since = Some((start, now, i + 1));
        Some((s.each)(a, ui, Tick { i, t: now - start, by: now - last }))
    }

    fn after(&mut self, took: Took) {
        self.took.push(took);
    }

    fn done(&mut self, after: f64) {
        self.done.push(after);
    }

    fn free(&self) -> bool {
        self.free
    }
}

/// Measures everything that has this in its name in a real window, in step with the screen, or as fast as it can.
pub fn window(only: &str, free: bool) {
    let driver = Driver { only: only.into(), free, at: 0, since: None, rate: 60.0, took: vec![], done: vec![] };
    let about = warble_ui::window::About { id: "warble-smooth", name: "Warble", icon: None };
    let ahead = warble_ui::window::Ahead::start();
    if let Err(e) = warble_ui::window::run_with(crate::sheet(), about, ahead, |_| pace::app(), Some(Box::new(driver))) {
        eprintln!("{e}");
    }
}
