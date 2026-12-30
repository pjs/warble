// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The part that is the same on every system.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::combo::{Combo, Watch, is_modifier, window_tells};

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
    /// A game that runs as administrator hides the keys.
    Hidden(Option<String>),
    /// The helper for such games is there, or gone.
    Helper(bool),
}

pub(crate) struct Shared {
    watch: Mutex<Watch>,
    recording: AtomicBool,
    /// A lone modifier counts when it goes up with nothing else pressed meanwhile.
    alone: Mutex<Option<String>>,
    tell: Box<dyn Fn(Heard) + Send + Sync>,
}

impl Shared {
    pub fn tell(&self, h: Heard) {
        (self.tell)(h);
    }

    fn all(&self, l: Vec<(usize, bool)>) {
        for (i, down) in l {
            self.tell(Heard::Key(i, down));
        }
    }

    /// A key, a mouse button or a controller button went down or up.
    pub fn key(&self, name: &str, down: bool) {
        if self.recording.load(Ordering::Relaxed) {
            self.record(name, down);
            return;
        }
        let l = self.watch.lock().unwrap_or_else(PoisonError::into_inner).key(name, down);
        self.all(l);
    }

    /// The system knows the shortcuts and says which one it was.
    pub fn shortcut(&self, i: usize, down: bool) {
        self.tell(Heard::Key(i, down));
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

    pub fn let_go(&self) {
        let l = self.watch.lock().unwrap_or_else(PoisonError::into_inner).let_go();
        self.all(l);
    }
}

/// What the system's own part has to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub want: Vec<Combo>,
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
        let shared = Arc::new(Shared {
            watch: Mutex::default(),
            recording: AtomicBool::new(false),
            alone: Mutex::default(),
            tell: Box::new(tell),
        });
        Self { sys: Sys::start(&shared), shared, plan: Plan::default(), controller: None }
    }

    /// The shortcuts to watch. They count while someone is in voice.
    pub fn set(&mut self, want: &[String], may_ask: bool) {
        let want = want.iter().map(|w| Combo::read(w)).collect();
        self.change(Plan { want, may_ask, ..self.plan.clone() });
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
        if p.want != self.plan.want || p.on != self.plan.on {
            let l = self.shared.watch.lock().unwrap_or_else(PoisonError::into_inner).set(p.want.clone());
            self.shared.all(l);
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
    use super::{Arc, Heard, Mutex, Plan, PoisonError, Shared};
    use crate::helper::{self, Line};
    use crate::raw::{Listener, Peek};

    #[derive(Default)]
    pub struct Sys {
        listener: Option<Listener>,
        /// Listens in place of a helper that doesn't answer.
        instead: Arc<Mutex<Option<Listener>>>,
        peek: Option<Peek>,
        line: Option<Line>,
        /// The shortcuts have been set before, so a change comes from a click.
        set: bool,
    }

    fn listen(shared: &Arc<Shared>, what: (bool, bool)) -> Option<Listener> {
        let to = shared.clone();
        Listener::start(what.0, what.1, move |name, down| to.key(name, down))
            .map_err(|e| log::warn!("no shortcuts outside of the window: {e}"))
            .ok()
    }

    impl Sys {
        pub fn start(shared: &Arc<Shared>) -> Self {
            shared.tell(Heard::Helper(helper::is_there()));
            Self::default()
        }

        pub fn plan(&mut self, shared: &Arc<Shared>, p: &Plan) {
            let there = helper::is_there();
            let mut fits = there && helper::watches(&p.want);
            if there && !fits && self.set && !p.want.is_empty() && !p.record {
                // The helper keeps its own list, which only an administrator can change.
                self.install_helper(shared, p);
                fits = true;
            }
            self.set |= !p.want.is_empty();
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
                let (to, again, instead) = (shared.clone(), shared.clone(), self.instead.clone());
                let need = (p.keyboard(), p.mouse());
                self.line = Line::start(
                    move |i, down| to.shortcut(i, down),
                    move || {
                        // Better the keys of every other game than none at all.
                        log::warn!("the talk key helper doesn't answer");
                        *instead.lock().unwrap_or_else(PoisonError::into_inner) = listen(&again, need);
                    },
                );
            }
            if !p.on || there {
                self.peek = None;
            } else if self.peek.is_none() {
                // Without the helper, a game may hide the keys. Then Warble offers it.
                let to = shared.clone();
                self.peek = Some(Peek::start(move |game| to.tell(Heard::Hidden(game))));
            }
        }

        pub fn install_helper(&mut self, shared: &Arc<Shared>, p: &Plan) {
            self.line = None;
            let (to, want) = (shared.clone(), p.want.clone());
            let _ = std::thread::Builder::new().name("helper".into()).spawn(move || {
                if let Err(e) = helper::ask_to_install(&want) {
                    log::warn!("the talk key helper isn't set up: {e}");
                }
                to.tell(Heard::Helper(helper::is_there()));
            });
        }

        pub fn remove_helper(&mut self, shared: &Arc<Shared>) {
            self.line = None;
            let to = shared.clone();
            let _ = std::thread::Builder::new().name("helper".into()).spawn(move || {
                if let Err(e) = helper::ask_to_remove() {
                    log::warn!("the talk key helper is still there: {e}");
                }
                to.tell(Heard::Helper(helper::is_there()));
            });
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
        let s = Shared {
            watch: Mutex::default(),
            recording: AtomicBool::new(true),
            alone: Mutex::default(),
            tell: Box::new(move |h| to.lock().unwrap().push(h)),
        };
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
}
