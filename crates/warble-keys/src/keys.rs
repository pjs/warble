// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The part that is the same on every system.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
#[cfg(any(windows, test))]
use std::time::Instant;

use crate::combo::{Combo, Watch, is_modifier, window_tells};

/// How things are with the helper for games that run as administrator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Help {
    /// It isn't set up.
    #[default]
    No,
    There,
    /// It is there, but still knows other shortcuts than these, so it isn't used.
    Old,
    /// Windows is asking whether it may be set up, changed or removed.
    Asking,
}

/// What there is to tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// The shortcut with this number went down or up.
    Key(usize, bool),
    /// What was pressed while a shortcut is being recorded, if a window can't find out by itself.
    Pressed(String),
    /// This desktop gives apps no shortcuts.
    Nothing,
    /// The desktop gives out the shortcuts itself. These are the ones that it was asked for by number, with what it
    /// calls their key, or nothing if they have none. `opens` says whether it can show them to be changed.
    Given { keys: Vec<(usize, String)>, opens: bool },
    /// A game that runs as administrator hides the keys. This is what its window says, and which program it is.
    Hidden(Option<String>, String),
    /// Something has changed about the helper for such games.
    Helper(Help),
}

pub(crate) struct Shared {
    /// Whoever finds out that something went down or up holds this until it is told. Otherwise a key that goes down could be
    /// heard after all keys were let go, and then the microphone stays open.
    turn: Mutex<()>,
    watch: Mutex<Watch>,
    recording: AtomicBool,
    /// A lone modifier counts when it goes up with nothing else pressed meanwhile.
    alone: Mutex<Option<String>>,
    /// The shortcuts that are down, of those that the system or the helper follows itself.
    given: Mutex<BTreeSet<usize>>,
    /// When each of them was last heard here, and not by the helper.
    #[cfg(any(windows, test))]
    heard: Mutex<std::collections::HashMap<usize, Instant>>,
    tell: Box<dyn Fn(Heard) + Send + Sync>,
}

impl Shared {
    fn new(tell: impl Fn(Heard) + Send + Sync + 'static) -> Self {
        Self {
            turn: Mutex::default(),
            watch: Mutex::default(),
            recording: AtomicBool::new(false),
            alone: Mutex::default(),
            given: Mutex::default(),
            #[cfg(any(windows, test))]
            heard: Mutex::default(),
            tell: Box::new(tell),
        }
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn tell(&self, h: Heard) {
        (self.tell)(h);
    }

    fn all(&self, l: Vec<(usize, bool)>) {
        for (i, down) in l {
            #[cfg(any(windows, test))]
            if down {
                self.heard.lock().unwrap_or_else(PoisonError::into_inner).insert(i, Instant::now());
            }
            self.tell(Heard::Key(i, down));
        }
    }

    /// A key, a mouse button or a controller button went down or up.
    pub fn key(&self, name: &str, down: bool) {
        if self.recording.load(Ordering::Relaxed) {
            self.record(name, down);
            return;
        }
        let _turn = self.turn();
        let l = self.watch.lock().unwrap_or_else(PoisonError::into_inner).key(name, down);
        self.all(l);
    }

    /// The system knows the shortcuts and says which one it was.
    pub fn shortcut(&self, i: usize, down: bool) {
        let _turn = self.turn();
        let mut given = self.given.lock().unwrap_or_else(PoisonError::into_inner);
        if down {
            given.insert(i)
        } else {
            given.remove(&i)
        };
        drop(given);
        self.tell(Heard::Key(i, down));
    }

    /// Whether no shortcut is down.
    #[cfg(any(windows, test))]
    pub fn is_idle(&self) -> bool {
        self.given.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
            && self.watch.lock().unwrap_or_else(PoisonError::into_inner).is_idle()
    }

    /// Whether a shortcut that the helper reports was heard here as well.
    #[cfg(any(windows, test))]
    pub fn is_heard(&self, i: usize) -> bool {
        let recent = |t: &Instant| t.elapsed() < Duration::from_secs(1);
        self.watch.lock().unwrap_or_else(PoisonError::into_inner).is_down(i)
            || self.heard.lock().unwrap_or_else(PoisonError::into_inner).get(&i).is_some_and(recent)
    }

    /// The helper watches all of them, also those that do nothing right now.
    #[cfg(any(windows, test))]
    pub fn helped(&self, i: usize, down: bool) {
        // Letting go always counts, or someone could be heard without knowing it.
        if !down || self.watch.lock().unwrap_or_else(PoisonError::into_inner).wants(i) {
            self.shortcut(i, down);
        }
    }

    fn record(&self, name: &str, down: bool) {
        let mut alone = self.alone.lock().unwrap_or_else(PoisonError::into_inner);
        if is_modifier(name) {
            if down {
                *alone = Some(name.to_owned());
            } else if alone.as_deref() == Some(name) {
                self.tell(Heard::Pressed(name.to_owned()));
            }
        } else if down {
            *alone = None;
            if !window_tells(name) {
                self.tell(Heard::Pressed(name.to_owned()));
            }
        }
    }

    /// Nobody will say any more when what is down now goes up, so it does at once.
    pub fn let_go(&self) {
        let _turn = self.turn();
        self.all_up();
    }

    /// From now on these are the shortcuts.
    fn set(&self, want: Vec<Combo>) {
        let _turn = self.turn();
        self.all_up();
        self.watch.lock().unwrap_or_else(PoisonError::into_inner).set(want);
    }

    fn all_up(&self) {
        let mut l = self.watch.lock().unwrap_or_else(PoisonError::into_inner).let_go();
        let given = std::mem::take(&mut *self.given.lock().unwrap_or_else(PoisonError::into_inner));
        l.extend(given.into_iter().map(|i| (i, false)));
        self.all(l);
    }

    /// The keys that finish the shortcuts which are down.
    #[cfg(any(target_os = "macos", test))]
    pub fn down(&self) -> Vec<Combo> {
        let given = self.given.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.watch.lock().unwrap_or_else(PoisonError::into_inner).down(&given)
    }
}

/// What the system's own part has to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub want: Vec<Combo>,
    /// The same with those that nobody waits for right now, which is what the helper is set up with. Otherwise it would
    /// need an administrator again as soon as one of them counts.
    #[cfg(windows)]
    pub all: Vec<Combo>,
    /// Someone is in voice, so shortcuts count.
    pub on: bool,
    /// A shortcut is being recorded.
    pub record: bool,
    /// Someone chose these shortcuts, so the system may ask about them.
    pub may_ask: bool,
}

impl Plan {
    #[cfg(not(target_os = "linux"))]
    pub fn keyboard(&self) -> bool {
        self.record || self.on && self.want.iter().any(Combo::is_keyboard)
    }

    pub fn mouse(&self) -> bool {
        self.record || self.on && self.want.iter().any(Combo::is_mouse)
    }

    fn controller(&self) -> bool {
        self.record || self.on && self.want.iter().any(Combo::is_controller)
    }
}

#[cfg(target_os = "macos")]
use crate::mac::Sys;
#[cfg(target_os = "linux")]
use linux::Sys;
#[cfg(windows)]
use win::Sys;

/// Watches the shortcuts.
pub struct Keys {
    shared: Arc<Shared>,
    plan: Plan,
    sys: Sys,
    controller: Option<Arc<AtomicBool>>,
}

impl Keys {
    /// Has to be called on the thread of the windows.
    pub fn start(tell: impl Fn(Heard) + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared::new(tell));
        Self { sys: Sys::start(&shared), shared, plan: Plan::default(), controller: None }
    }

    /// The shortcuts to watch, each with whether it does something right now. They count while someone is in voice.
    pub fn set(&mut self, all: &[(String, bool)], may_ask: bool) {
        let read = |always: bool| all.iter().map(|(k, on)| Combo::read(if *on || always { k } else { "" })).collect();
        let want = read(false);
        self.change(Plan {
            want,
            #[cfg(windows)]
            all: read(true),
            may_ask,
            ..self.plan.clone()
        });
    }

    /// Whether someone is in voice.
    pub fn on(&mut self, on: bool) {
        self.change(Plan { on, ..self.plan.clone() });
    }

    /// Whether a shortcut is being recorded.
    pub fn record(&mut self, record: bool) {
        self.change(Plan { record, ..self.plan.clone() });
    }

    fn change(&mut self, p: Plan) {
        if p == self.plan {
            return;
        }
        if p.want != self.plan.want || p.on != self.plan.on || p.record != self.plan.record {
            self.shared.set(p.want.clone());
        }
        self.shared.recording.store(p.record, Ordering::Relaxed);
        self.sys.plan(&self.shared, &p);
        match (&self.controller, p.controller()) {
            (None, true) => self.controller = Some(controllers(self.shared.clone())),
            (Some(stop), false) => {
                stop.store(true, Ordering::Relaxed);
                self.controller = None;
            }
            _ => {}
        }
        self.plan = p;
    }

    /// Asks the desktop for the shortcuts once more, although it has said no to the same ones.
    pub fn ask_again(&mut self) {
        #[cfg(target_os = "linux")]
        self.sys.ask_again(&self.plan);
    }

    /// Lets the desktop show its own list of the shortcuts, to change them there.
    pub fn open_desktop(&mut self) {
        #[cfg(target_os = "linux")]
        self.sys.open_desktop();
    }

    /// Puts the helper for games that run as administrator in place, with the shortcuts as they are now.
    pub fn install_helper(&mut self) {
        #[cfg(windows)]
        self.sys.install_helper(&self.shared, &self.plan);
    }

    pub fn remove_helper(&mut self) {
        #[cfg(windows)]
        self.sys.remove_helper(&self.shared);
    }

    /// Has to be called after hearing that something has changed about the helper, to use it or to do without it.
    pub fn helper_changed(&mut self) {
        #[cfg(windows)]
        self.sys.plan(&self.shared, &self.plan);
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        if let Some(stop) = &self.controller {
            stop.store(true, Ordering::Relaxed);
        }
        self.sys.plan(&self.shared, &Plan::default());
    }
}

/// Reads controllers on a thread of its own until it is told to stop.
fn controllers(shared: Arc<Shared>) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let end = stop.clone();
    let run = move || {
        let mut g = match gilrs::Gilrs::new() {
            Ok(g) => g,
            Err(e) => return log::info!("no controllers: {e}"),
        };
        while !end.load(Ordering::Relaxed) {
            let Some(e) = g.next_event_blocking(Some(Duration::from_millis(300))) else { continue };
            match e.event {
                gilrs::EventType::ButtonPressed(b, _) => press(&shared, b, true),
                gilrs::EventType::ButtonReleased(b, _) => press(&shared, b, false),
                gilrs::EventType::Disconnected => shared.let_go(),
                _ => {}
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("controllers".into()).spawn(run) {
        log::warn!("controllers can't be read: {e}");
    }
    stop
}

fn press(shared: &Shared, b: gilrs::Button, down: bool) {
    use gilrs::Button::{
        C, DPadDown, DPadLeft, DPadRight, DPadUp, East, LeftThumb, LeftTrigger, LeftTrigger2, Mode, North, RightThumb,
        RightTrigger, RightTrigger2, Select, South, Start, Unknown, West, Z,
    };
    let name = match b {
        South => "A",
        East => "B",
        North => "Y",
        West => "X",
        C => "C",
        Z => "Z",
        LeftTrigger => "LB",
        LeftTrigger2 => "LT",
        RightTrigger => "RB",
        RightTrigger2 => "RT",
        Select => "View",
        Start => "Menu",
        Mode => "Home",
        LeftThumb => "LS",
        RightThumb => "RS",
        DPadUp => "Up",
        DPadDown => "Down",
        DPadLeft => "Left",
        DPadRight => "Right",
        Unknown => return,
    };
    shared.key(&format!("Controller {name}"), down);
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Arc, Plan, Shared};
    use crate::portal::Portal;
    use crate::x11::X11;

    pub enum Sys {
        X11(X11),
        Portal(Portal),
        Nothing,
    }

    impl Sys {
        pub fn start(shared: &Arc<Shared>) -> Self {
            // Under Wayland, X11 would only tell about the keys of old programs.
            if crate::by_desktop() {
                return Self::Portal(Portal::start(shared.clone()));
            }
            match X11::start(shared.clone()) {
                Ok(x) => Self::X11(x),
                Err(e) => {
                    log::warn!("no shortcuts outside of the window: {e}");
                    Self::Nothing
                }
            }
        }

        pub fn plan(&mut self, _: &Arc<Shared>, p: &Plan) {
            match self {
                Self::X11(x) => x.plan(p),
                Self::Portal(x) => x.plan(p),
                Self::Nothing => {}
            }
        }

        pub fn ask_again(&mut self, p: &Plan) {
            if let Self::Portal(x) = self {
                x.ask_again(p);
            }
        }

        pub fn open_desktop(&self) {
            if let Self::Portal(x) = self {
                x.open();
            }
        }
    }
}

#[cfg(windows)]
mod win {
    use super::{Arc, AtomicBool, Combo, Heard, Help, Mutex, Ordering, Plan, PoisonError, Shared};
    use crate::helper::{self, Line, Said};
    use crate::raw::{Listener, Peek};

    #[derive(Default)]
    pub struct Sys {
        listener: Option<Listener>,
        /// Listens until the helper answers, and in place of one that doesn't.
        instead: Arc<Mutex<Option<Listener>>>,
        peek: Option<Peek>,
        line: Option<Line>,
        /// All shortcuts as they are now, to see whether the helper has the same ones.
        all: Vec<Combo>,
        /// Windows is asking right now.
        asking: Arc<AtomicBool>,
        said: Option<Help>,
    }

    fn state(all: &[Combo]) -> Help {
        match (helper::is_there(), helper::watches(all)) {
            (false, _) => Help::No,
            (true, true) => Help::There,
            (true, false) => Help::Old,
        }
    }

    fn listen(shared: &Arc<Shared>, what: (bool, bool)) -> Option<Listener> {
        let to = shared.clone();
        Listener::start(what.0, what.1, move |name, down| to.key(name, down))
            .map_err(|e| log::warn!("no shortcuts outside of the window: {e}"))
            .ok()
    }

    impl Sys {
        pub fn start(_: &Arc<Shared>) -> Self {
            Self::default()
        }

        pub fn plan(&mut self, shared: &Arc<Shared>, p: &Plan) {
            // The helper keeps its own list, which only an administrator can change. Windows asks about that when someone
            // presses the button for it, and never by itself.
            let help = if self.asking.load(Ordering::Acquire) { Help::Asking } else { state(&p.all) };
            let any = p.all.iter().any(Combo::is_set);
            self.all.clone_from(&p.all);
            if any && help != Help::Asking && self.said != Some(help) {
                self.said = Some(help);
                shared.tell(Heard::Helper(help));
            }
            let there = matches!(help, Help::There | Help::Old);
            let fits = help == Help::There;
            // Only one of them listens, so that nothing is heard twice.
            let by_helper = fits && p.on && !p.record;
            let need = if by_helper { (false, false) } else { (p.keyboard(), p.mouse()) };
            if self.listener.as_ref().map_or((false, false), Listener::what) != need {
                self.listener = None;
                if need.0 || need.1 {
                    self.listener = listen(shared, need);
                }
            }
            if !by_helper {
                self.line = None;
                *self.instead.lock().unwrap_or_else(PoisonError::into_inner) = None;
            } else if self.line.is_none() {
                let need = (p.keyboard(), p.mouse());
                *self.instead.lock().unwrap_or_else(PoisonError::into_inner) = listen(shared, need);
                let (to, again) = (shared.clone(), shared.clone());
                let (instead, back) = (self.instead.clone(), self.instead.clone());
                self.line = Line::start(
                    move |what| {
                        let mut own = instead.lock().unwrap_or_else(PoisonError::into_inner);
                        match what {
                            Said::Key(i, down) if own.is_none() => to.helped(i, down),
                            Said::Key(i, true) => {
                                // Usually this one is heard here, too. Over a program that runs as administrator only
                                // the helper hears it, so from here on it is the one that counts.
                                if !(0..4).any(|_| {
                                    let heard = to.is_heard(i);
                                    if !heard {
                                        std::thread::sleep(std::time::Duration::from_millis(5));
                                    }
                                    heard
                                }) {
                                    *own = None;
                                    to.helped(i, true);
                                }
                            }
                            Said::Key(_, false) => {}
                            // A key that is held is let go where it was pressed.
                            Said::StillHere if to.is_idle() => *own = None,
                            Said::StillHere => {}
                        }
                    },
                    move || {
                        // Better the keys of every other game than none at all.
                        log::warn!("the talk key helper doesn't answer");
                        let mut own = back.lock().unwrap_or_else(PoisonError::into_inner);
                        if own.is_none() {
                            *own = listen(&again, need);
                        }
                    },
                );
            }
            if !p.on || there || !p.may_ask {
                self.peek = None;
            } else if self.peek.is_none() {
                // Without the helper, a game may hide the keys. Then Warble offers it.
                let to = shared.clone();
                self.peek = Some(Peek::start(move |game, program| to.tell(Heard::Hidden(game, program))));
            }
        }

        pub fn install_helper(&mut self, shared: &Arc<Shared>, p: &Plan) {
            self.all.clone_from(&p.all);
            let all = p.all.clone();
            self.ask(shared, move || helper::ask_to_install(&all));
        }

        pub fn remove_helper(&mut self, shared: &Arc<Shared>) {
            self.ask(shared, helper::ask_to_remove);
        }

        /// Windows asks in a window of its own, which can take as long as someone likes.
        fn ask(&mut self, shared: &Arc<Shared>, what: impl FnOnce() -> Result<(), helper::Error> + Send + 'static) {
            if self.asking.swap(true, Ordering::AcqRel) {
                return;
            }
            self.line = None;
            self.said = None;
            shared.tell(Heard::Helper(Help::Asking));
            let (to, asking, all) = (shared.clone(), self.asking.clone(), self.all.clone());
            let run = move || {
                if let Err(e) = what() {
                    log::warn!("the talk key helper stays as it is: {e}");
                }
                asking.store(false, Ordering::Release);
                to.tell(Heard::Helper(state(&all)));
            };
            if let Err(e) = std::thread::Builder::new().name("helper".into()).spawn(run) {
                log::warn!("nobody asks about the talk key helper: {e}");
                self.asking.store(false, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_what_a_window_misses() {
        let heard = Arc::new(Mutex::new(vec![]));
        let to = heard.clone();
        let s = Shared::new(move |h| to.lock().unwrap().push(h));
        s.recording.store(true, Ordering::Relaxed);
        for (k, d) in [("Left Ctrl", true), ("M", true), ("M", false), ("Left Ctrl", false)] {
            s.key(k, d);
        }
        assert!(heard.lock().unwrap().is_empty());
        s.key("Right Alt", true);
        s.key("Right Alt", false);
        s.key("Mouse 4", true);
        let l = heard.lock().unwrap();
        assert_eq!(*l, [Heard::Pressed("Right Alt".into()), Heard::Pressed("Mouse 4".into())]);
    }

    #[test]
    fn the_helper_may_know_more_than_counts() {
        let heard = Arc::new(Mutex::new(vec![]));
        let to = heard.clone();
        let s = Shared::new(move |h| to.lock().unwrap().push(h));
        s.watch.lock().unwrap().set(vec![Combo::read(""), Combo::read("Ctrl+M")]);
        for i in 0..3 {
            s.helped(i, true);
        }
        assert_eq!(std::mem::take(&mut *heard.lock().unwrap()), [Heard::Key(1, true)]);
        assert!(!s.is_heard(1), "only the helper heard it");
        // It stops counting while it is held, and still goes up.
        s.watch.lock().unwrap().set(vec![Combo::read(""), Combo::read("")]);
        s.helped(1, false);
        assert_eq!(*heard.lock().unwrap(), [Heard::Key(1, false)]);
        s.watch.lock().unwrap().set(vec![Combo::read("F8")]);
        s.key("F8", true);
        assert!(s.is_heard(0));
        s.key("F8", false);
        assert!(s.is_heard(0), "the helper's word for it may come a little later");
    }

    #[test]
    fn nothing_stays_down() {
        let heard = Arc::new(Mutex::new(vec![]));
        let to = heard.clone();
        let s = Shared::new(move |h| to.lock().unwrap().push(h));
        s.watch.lock().unwrap().set(vec![Combo::read("Mouse 4"), Combo::read("Ctrl+M")]);
        s.key("Mouse 4", true);
        s.shortcut(1, true);
        assert_eq!(s.down(), [Combo::read("Mouse 4"), Combo::read("Ctrl+M")]);
        assert!(!s.is_idle());
        heard.lock().unwrap().clear();
        s.let_go();
        assert_eq!(*heard.lock().unwrap(), [Heard::Key(0, false), Heard::Key(1, false)]);
        assert!(s.down().is_empty() && s.is_idle());
    }

    /// Voice ends, or the settings change, at the moment when someone begins to talk.
    #[test]
    fn nothing_goes_down_after_all_went_up() {
        for by_system in [false, true] {
            let heard = Arc::new(Mutex::new(vec![]));
            let to = heard.clone();
            let s = Arc::new(Shared::new(move |h| {
                if matches!(h, Heard::Key(_, true)) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                to.lock().unwrap().push(h);
            }));
            s.set(vec![Combo::read("F8")]);
            let keyboard = s.clone();
            let press = move || if by_system { keyboard.shortcut(0, true) } else { keyboard.key("F8", true) };
            let t = std::thread::spawn(press);
            std::thread::sleep(Duration::from_millis(20));
            s.let_go();
            t.join().unwrap();
            assert_eq!(*heard.lock().unwrap(), [Heard::Key(0, true), Heard::Key(0, false)]);
        }
    }
}
