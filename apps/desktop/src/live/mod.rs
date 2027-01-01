// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The part between the screens and the rest: the core with its rooms and messages, the sound card, and the system.
//!
//! The screens change what they show at once and say what they want in a [`Cmd`]. What comes back always says how things
//! stand, so it simply replaces what was there. Some things have no command at all: where you are in voice, whether you
//! are muted, what you watch and what you write. Those are compared after everything that happens, and the core is told
//! what is different.

mod events;
mod feed;
mod ids;
mod out;
pub mod pictures;
pub mod prefs;
mod preview;
mod sound;
mod spelling;
mod still;
mod talk;
mod tube;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use raw_window_handle::RawWindowHandle;
use warble_core::api::{self, ChatView, PersonView, RoomView, Talker};
use warble_core::{Core, Event};
use warble_crypto::Hash;
use warble_media::{Clip, Fail, Image};
use warble_sync::log::{FileKind, FileRef};
use warble_ui::window::{Due, Edges, Glass, Pasted, Place as At, Program, Spec, State, Still, Waker};
use warble_ui::{Color, Cx, El, Hole, On};
use warble_voice::Voice;

use self::ids::Ids;
use self::pictures::{Key, Pictures};
use self::prefs::{Kept, Spot};
use self::sound::Phone;
use crate::app::{App, FileAt, Net, Os, Place, Update, View, act};
use crate::cmd::Cmd;
use crate::dialog::{Dlg, Door};
use crate::model::{Id, Notify, Portrait, Unsent};
use crate::os::{self, System};
use crate::start::Tries;
use crate::{t, view, when};

/// Something that another thread wants done here.
pub type Job = Box<dyn FnOnce(&mut Live, &mut App) + Send>;

/// What to do with the files that someone chose.
type Picking = Box<dyn FnOnce(&mut Live, &mut App, os::Chosen)>;

/// What wakes the windows.
pub enum Wake {
    /// The core said something, which waits in [`Live::heard`].
    Core,
    /// The helper has opened a picture, or couldn't.
    /// Without a reason why it failed, its file isn't here.
    Picture(Key, Result<Vec<Image>, Option<Fail>>, f32),
    Sound(warble_voice::News),
    /// The stream from this computer.
    /// The number says which of the streams it is about.
    Share(u64, warble_screen::News),
    System(os::News),
    Spelled(Vec<warble_spell::Checked>),
    Tube(warble_embed::News),
    Do(Job),
}

/// What the core said, in its order, until the windows get to it.
type Heard = Arc<Mutex<VecDeque<Event>>>;

/// How long after an update Warble goes back to the voice it was in, in milliseconds.
const REJOIN: i64 = 3 * 60_000;
/// How long a room that is being deleted stays out of sight although it is still there.
const GOING: Duration = Duration::from_secs(10);
/// How long the pointer has to rest over a stream that fills the screen until it goes away, in seconds.
const STILL: f64 = 3.0;

/// What the core said last, as it said it.
#[derive(Default)]
struct Views {
    rooms: HashMap<Hash, RoomView>,
    chats: HashMap<Id, ChatView>,
    /// Who is in the call of each conversation.
    direct: HashMap<Hash, Vec<Talker>>,
}

/// What the core and the sound card were told last.
#[derive(Default)]
struct Said {
    look: Option<Hash>,
    /// The chat in which you have scrolled up.
    stay: Option<Hash>,
    /// The chat that is open, looked at or not.
    open: Id,
    drafts: HashMap<Id, (String, Option<Id>)>,
    voice: Option<Place>,
    call: Option<Id>,
    /// Who was in the same voice at the last look, and when that last changed. Nobody is new right after coming in, because
    /// it takes a moment until everyone is known.
    mates: (HashSet<Id>, f64),
    /// The call that was asked for is there.
    in_call: Option<Hash>,
    /// The note that says which device you are in voice on now.
    call_on: Option<u32>,
    /// The notice that nothing can be saved.
    cant_save: Option<u32>,
    asked_at: f64,
    /// Another device of yours signed this one out.
    taken_off: bool,
    /// You have reset your identity since.
    was_reset: bool,
    mute: (bool, bool),
    watch: HashMap<Hash, (u8, u8)>,
    note: (String, String),
    /// Until when that stays, and the devices of this person. Both are shown with a day, which changes at midnight.
    until: Option<i64>,
    devices: Vec<api::DeviceView>,
    line: Option<(Option<u32>, bool)>,
    sound: Option<warble_voice::Settings>,
    under: Option<(HashSet<Hash>, u32)>,
    /// The devices that were asked about because nobody has used them for long.
    old: HashSet<Id>,
    /// Someone comes back with a backup file, not with the recovery code alone.
    file: bool,
}

/// What was in the message box when a message was sent, until it is known that it went out. Each has a number, because two
/// messages can say the same, and the core may send something else than what was typed, such as fewer empty lines.
#[derive(Default)]
struct Posts {
    last: u64,
    all: VecDeque<(u64, Unsent)>,
}

impl Posts {
    fn add(&mut self, was: Unsent) -> u64 {
        // A few never get an answer, such as those to someone who still has to let this person in.
        if self.all.len() == 100 {
            self.all.pop_front();
        }
        self.last += 1;
        self.all.push_back((self.last, was));
        self.last
    }

    /// The core said what became of it.
    fn done(&mut self, n: u64) -> Option<Unsent> {
        let i = self.all.iter().position(|(m, _)| *m == n)?;
        self.all.remove(i).map(|(_, was)| was)
    }

    /// The numbers go on, so that a late answer never finds another message.
    fn clear(&mut self) {
        self.all.clear();
    }
}

/// An invite that is being used.
struct Join {
    name: String,
    /// The name and picture to have there, if they are different ones.
    nick: Option<(String, crate::cmd::Picked)>,
}

pub struct Live {
    wake: Waker<Wake>,
    heard: Heard,
    core: Core,
    voice: Option<Arc<Voice>>,
    phone: Option<Arc<Phone>>,
    system: System,
    dir: PathBuf,
    pictures: Pictures,
    ids: Ids,
    views: Views,
    /// When something was last said in the chats that haven't come yet.
    heads: HashMap<Id, i64>,
    said: Said,
    posts: Posts,
    kept: Kept,
    keep_at: f64,
    todo: Rc<RefCell<Vec<Cmd>>>,
    now: f64,
    safe: api::Safe,
    /// The bots that run in this app.
    beside: HashSet<Hash>,
    /// Which folder or person each bot in the list stands for.
    bots: HashMap<Id, String>,
    /// Another machine was allowed to run a bot, and hasn't got what it needs for that yet.
    allowed: bool,
    people: HashMap<Hash, PersonView>,
    saved: HashMap<[u8; 32], PathBuf>,
    /// The picture that is open over everything, and those before and after it.
    viewed: Vec<FileAt>,
    /// The links of people who have no way to you yet.
    strangers: HashMap<Id, String>,
    /// The rooms and kinds that invites were asked for, and when.
    invites: HashMap<(Id, bool), Instant>,
    /// The invites that are in use, by the room they lead to.
    joins: HashMap<Hash, Join>,
    /// The invite that was opened last, which nobody has pressed "Join" for yet. Others may still be looked for.
    opened: Option<(String, api::InviteInfo)>,
    /// A link that Warble was opened with. It waits until there is someone to open it for.
    link: Option<String>,
    /// The link that is being read.
    reading: String,
    /// The room to open as soon as it is there.
    goto: Option<Hash>,
    /// What to do again once the lock is open.
    refused: Option<Cmd>,
    last: Option<Cmd>,
    last_at: f64,
    used: Vec<api::FileUse>,
    share: Option<warble_screen::Share>,
    /// Keeps secrets out of every stream, also of one that is only about to begin.
    curtain: warble_screen::Curtain,
    showing: Option<api::Showing>,
    /// Which stream `share` is.
    shared: u64,
    /// The one that is to take its place, once the person has picked something.
    coming: Option<talk::Coming>,
    clips: HashMap<(Id, usize), Arc<Clip>>,
    /// What the files in the message boxes are.
    probed: HashMap<PathBuf, FileKind>,
    /// Pasted things that are still being written into their files.
    writing: HashSet<PathBuf>,
    /// Messages that wait for one of those, and what was sent after them.
    held: Vec<out::Held>,
    /// Files to open or show once they are here.
    opening: HashMap<[u8; 32], (Id, FileRef, out::Then)>,
    beat: f64,
    /// They were told once that they talk while they are muted.
    warned: bool,
    /// Whether the test of the microphone said that nothing is heard.
    silent: bool,
    /// When the test of the microphone last looked, and for how long it has heard something by then.
    loud: (f64, f64),
    /// How many whole seconds of a call its clock shows.
    lasted: Option<i64>,
    /// When the list of what can be shared is made anew. It stays fresh as long as its dialog is open.
    sources_at: f64,
    health: talk::Health,
    camera: Option<os::Camera>,
    /// What happens with the file that is being chosen, and how many times that was asked.
    picking: Option<Picking>,
    asked: u32,
    /// Who gets the picture that is being opened.
    framing: Option<Rc<dyn Fn(&mut App, Portrait)>>,
    /// The next room that appears was made here, so it opens.
    making: bool,
    /// A command holds the talk key down.
    commanded: bool,
    /// The voice to go back to after an update.
    rejoin: Option<(Id, Id)>,
    /// Until the start has gone well.
    tries: Option<Tries>,
    /// It has run long enough for a newer version to come, if there is one.
    settled: bool,
    minute: i64,
    focused: HashSet<String>,
    tube: Option<tube::Playing>,
    /// The player has the keyboard.
    tube_types: bool,
    /// The identity is being reset, and new words are to come.
    renewing: bool,
    /// Rooms that are being deleted and don't show any more, and since when. It takes a moment, unless it goes wrong.
    going: HashMap<Hash, Instant>,
    /// How it was with the talk key helper before Windows asked about it, once that is known.
    helper_was: Option<warble_keys::Help>,
    spelling: spelling::Spelling,
    /// The picture from the last time, or the one for the next.
    still: Option<still::Kept>,
}

impl App {
    /// The app with everything behind it.
    pub fn start(up: Start, wake: Waker<Wake>) -> Self {
        let Start { dir, core, mut events, mut kept, system, exe, tries, no_pictures, quiet } = up;
        let to = wake.clone();
        let heard = Heard::default();
        let list = heard.clone();
        let _ = std::thread::Builder::new().name("events".into()).spawn(move || {
            while let Some(e) = events.blocking_recv() {
                list.lock().unwrap_or_else(PoisonError::into_inner).push_back(e);
                to.wake(Wake::Core);
            }
        });
        let opener = warble_media::Opener::new(exe, vec![warble_media::HELPER.into()]);
        forget_all_pasted(&dir);
        let mut pictures = Pictures::new(core.dir().to_owned(), opener, wake.clone());
        pictures.off = no_pictures;
        let todo = Rc::new(RefCell::new(vec![]));
        let list = todo.clone();
        let mut a = Self {
            prefs: kept.prefs.clone(),
            view: View::Setup,
            step: view::setup::Step::Opening,
            core: Some(Rc::new(move |c| list.borrow_mut().push(c))),
            rail: kept.rail,
            mirror: kept.mirror,
            mute: kept.mute,
            deaf: kept.deaf,
            mute_before: kept.mute,
            system: os::name(),
            bots_folder: os::nice(&os::bots_folder(&kept)),
            admin: os::is_admin(),
            talk_commands: kept.talk_commands,
            no_stream_sound: !os::shares_sound(),
            desk_keys: os::desk_keys(),
            update: Update { own: !os::update::can(), ..Update::default() },
            clock: when::now(),
            hidden: quiet && system.can_hide(),
            ..Self::default()
        };
        if kept.panel > 0.0 {
            a.panel_width = kept.panel;
        }
        if kept.opacity > 0 {
            a.opacity = kept.opacity;
        }
        if !kept.often.is_empty() {
            a.often.clone_from(&kept.often);
        }
        let rejoin =
            kept.rejoin.take().filter(|r| (0..REJOIN).contains(&(a.clock - r.2))).map(|r| (r.0.into(), r.1.into()));
        let saved = kept.saved.iter().filter_map(|(k, p)| Some((ids::unhex(k)?, p.clone()))).collect();
        let mut l = Live {
            wake: wake.clone(),
            heard,
            voice: None,
            phone: None,
            system,
            dir,
            pictures,
            ids: Ids::default(),
            views: Views::default(),
            heads: HashMap::new(),
            said: Said::default(),
            posts: Posts::default(),
            kept,
            keep_at: 0.0,
            todo,
            now: 0.0,
            safe: api::Safe::default(),
            beside: HashSet::new(),
            bots: HashMap::new(),
            allowed: false,
            people: HashMap::new(),
            saved,
            viewed: vec![],
            strangers: HashMap::new(),
            invites: HashMap::new(),
            joins: HashMap::new(),
            opened: None,
            link: None,
            reading: String::new(),
            goto: None,
            refused: None,
            last: None,
            last_at: 0.0,
            used: vec![],
            share: None,
            curtain: Default::default(),
            showing: None,
            shared: 0,
            coming: None,
            clips: HashMap::new(),
            probed: HashMap::new(),
            writing: HashSet::new(),
            held: vec![],
            opening: HashMap::new(),
            beat: 0.0,
            warned: false,
            silent: false,
            loud: (0.0, 0.0),
            lasted: None,
            sources_at: f64::INFINITY,
            health: talk::Health::default(),
            camera: None,
            picking: None,
            asked: 0,
            framing: None,
            making: false,
            commanded: false,
            rejoin,
            tries: Some(tries),
            settled: false,
            minute: 0,
            focused: HashSet::new(),
            tube: None,
            tube_types: false,
            renewing: false,
            going: HashMap::new(),
            helper_was: None,
            spelling: spelling::Spelling::default(),
            still: None,
            core,
        };
        l.start_sound();
        l.settle(&mut a);
        a.key_in_file = os::secret::is_in_file(&l.dir);
        a.tops = !os::is_wayland();
        if no_pictures {
            let t = a.toast(t!("Warble crashed twice while starting, so pictures are off until you open it again"));
            (t.icon, t.until) = (Some("circle-alert"), None);
        }
        if os::login::is_in_passing() {
            let t = a.toast(t!("Move Warble to your Applications folder"));
            t.more = t!("Then open it there. From here it can’t update, or start when you sign in.");
            (t.icon, t.until) = (Some("circle-alert"), None);
        }
        a.live = Some(Box::new(l));
        a
    }
}

/// What has to be there before the first window opens.
pub struct Start {
    pub dir: PathBuf,
    pub core: Core,
    pub events: tokio::sync::mpsc::UnboundedReceiver<Event>,
    pub kept: Kept,
    pub system: System,
    /// This program, which also is the helper that opens files.
    pub exe: PathBuf,
    /// Counts starts that crash.
    pub tries: Tries,
    pub no_pictures: bool,
    /// No window opens.
    pub quiet: bool,
}

impl Live {
    /// Nothing is heard or seen from here any more, and nothing is played.
    fn fall_silent(&mut self) {
        self.share = None;
        self.camera = None;
        self.clips.clear();
        self.core.media().listen(None);
        if let Some(v) = &self.voice {
            v.call(None, false);
        }
    }

    /// What friends with an older Warble get from here.
    pub fn has_papers(&self, of: warble_core::papers::Shelf) {
        self.core.has_papers(of);
    }

    fn send(&self, c: warble_core::Cmd) {
        self.core.send(c);
    }

    /// Does something slow on a thread of its own, and what it leads to back here.
    fn away<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&mut Self, &mut App, T) + Send + 'static,
    ) {
        let wake = self.wake.clone();
        let _ = std::thread::Builder::new().name("errand".into()).spawn(move || {
            let r = work();
            wake.wake(Wake::Do(Box::new(move |l, a| then(l, a, r))));
        });
    }

    /// Everything that depends on the preferences.
    fn settle(&mut self, a: &mut App) {
        self.kept.prefs = a.prefs.clone();
        self.kept.dirty = true;
        crate::text::speak(&a.prefs.language);
        self.system.settle(&a.prefs);
        self.set_sound(a);
        let bytes = |s: &str| {
            let n = s.split(' ').next().and_then(|n| n.parse::<f64>().ok())?;
            Some((n * if s.contains("GB") { 1e9 } else { 1e6 }) as u64)
        };
        let p = &a.prefs;
        let each = if p.auto_download == "Never" { 0 } else { bytes(&p.auto_download).unwrap_or(25_000_000) };
        self.send(warble_core::Cmd::Space { most: bytes(&p.disk), daily: bytes(&p.daily).unwrap_or(u64::MAX), each });
        let most = p.upload.split(' ').next().and_then(|n| n.parse::<u32>().ok()).map_or(0, |n| n * 1000);
        self.send(warble_core::Cmd::Helps(warble_core::Helping { forward: p.forward, most }));
        self.send(warble_core::Cmd::Usually(match p.notify {
            Notify::All => api::Tell::All,
            Notify::Mentions => api::Tell::Mentions,
            Notify::Nothing => api::Tell::Nothing,
        }));
        self.send(warble_core::Cmd::HearRoom(p.under));
        self.send(warble_core::Cmd::OpenPort(p.open_port));
    }

    /// Starts with the computer or not, as the switch says, unless that was changed outside Warble.
    fn follow_login(&mut self, a: &mut App) {
        if self.kept.linked {
            return;
        }
        let was = self.kept.starts;
        if self.system.stay(a.prefs.login, &mut self.kept.starts) {
            a.prefs.login = false;
            self.settle(a);
        }
        self.kept.dirty |= self.kept.starts != was;
    }

    fn keep(&mut self, a: &App) {
        let k = &mut self.kept;
        k.rail = a.rail && !a.narrow;
        k.panel = a.panel_width;
        k.mirror = a.mirror;
        (k.mute, k.deaf, k.opacity) = (a.mute, a.deaf, a.opacity);
        k.often.clone_from(&a.often);
        k.save(&self.dir);
    }

    // ---- after everything that happens ----

    fn tick(&mut self, a: &mut App, c: &mut Cx) -> Due {
        let mut changed = a.waiting.iter().any(|w| (self.now..a.now).contains(&w.late));
        // While the first window opens, a lot piles up. It belongs into the first picture, and not one by one after it.
        while !a.told
            && let Some(e) = self.next_heard()
        {
            self.heard(a, e);
            changed = true;
        }
        self.now = a.now;
        if a.typed.as_ref().and_then(|t| t.save).is_some_and(|t| t <= a.now) {
            a.save_typed();
            changed = true;
        }
        changed |= a.check_typed();
        loop {
            let todo = std::mem::take(&mut *self.todo.borrow_mut());
            if todo.is_empty() && a.choose.is_empty() && a.wishes.is_empty() {
                break;
            }
            changed = true;
            for x in todo {
                self.last = x.can_wait().then(|| x.clone());
                self.last_at = a.now;
                self.act(a, x);
            }
            for x in std::mem::take(&mut a.choose) {
                self.choose(a, x);
            }
            a.grant_wishes(c);
        }
        self.system.look_for_updates(a.prefs.updates && !is_new(a));
        if a.view != View::Setup
            && let Some(l) = self.link.take()
        {
            a.wishes.push(act(move |a, c| a.open_link(c, &l)));
            a.grant_wishes(c);
            changed = true;
        }
        if let Some((room, _)) = &self.rejoin
            && a.net == Net::Ok
            && a.room(room).is_some()
            && let Some((room, side)) = self.rejoin.take()
        {
            a.join(&room, &side);
            changed = true;
        }
        let viewed = view::dialogs::looked_at(a);
        let sharper = self.pictures.sharpen(a.fine);
        if std::mem::take(&mut a.nearer) || sharper || viewed != self.viewed {
            self.viewed = viewed;
            changed |= self.open_pictures(a);
        }
        a.forget_codes();
        // The answer that the lock is shut comes at once, or never.
        if self.last.is_some() && a.now - self.last_at > 30.0 {
            self.last = None;
        }
        self.end_tube(a);
        c.asks.append(&mut a.asks);
        changed |= self.compare(a);
        let giving = self.core.media().is_giving();
        changed |= std::mem::replace(&mut a.giving, giving) != giving;
        self.check_spelling(a);
        changed |= self.listen(a);
        if a.now >= self.sources_at {
            self.sources_at = f64::INFINITY;
            if matches!(a.dlg, Some(Dlg::Share { .. })) {
                self.find_sources();
            }
        }
        changed |= a.old_toasts();
        if a.hit.as_ref().is_some_and(|h| h.1 <= a.now) {
            a.hit = None;
            changed = true;
        }
        if a.full.is_none() {
            a.still.0 = a.now;
        }
        let still = a.full.is_some() && a.now - a.still.0 >= STILL;
        if still != a.still.1 {
            a.still.1 = still;
            changed = true;
        }
        if a.now > 20.0
            && let Some(t) = self.tries.take()
        {
            t.done();
        }
        if a.now > 300.0 && !std::mem::replace(&mut self.settled, true) {
            crate::start::settled(&self.dir);
        }
        let minute = a.clock / 60_000;
        if minute != self.minute {
            // A long gap means that the computer slept.
            if self.minute > 0 && minute > self.minute + 2 {
                self.send(warble_core::Cmd::Woke);
            }
            self.minute = minute;
            self.pictures.sweep();
            self.drop_pictures(a);
            self.each_minute(a);
            // While someone uses Warble, it could hold up a picture.
            if cfg!(target_os = "linux") && a.call.is_none() && (a.hidden || !self.in_front()) {
                let _ = std::thread::Builder::new().name("spare".into()).spawn(warble_core::free::give_back);
            }
            changed = true;
        }
        changed |= self.land(a);
        // What was plugged in has to show soon on the page that lists it, and no preference changes when that is opened.
        if self.said.sound.as_ref().is_some_and(|s| s.seen != a.sees_devices()) {
            self.set_sound(a);
        }
        if a.view == View::App && *a.cur != *self.kept.last && (a.room(&a.cur).is_some() || a.with(&a.cur).is_some()) {
            self.kept.last = a.cur.to_string();
            self.kept.dirty = true;
        }
        let seen = (a.rail && !a.narrow, a.panel_width, a.mirror, a.mute, a.deaf, a.opacity);
        let k = &self.kept;
        if seen != (k.rail, k.panel, k.mirror, k.mute, k.deaf, k.opacity) || a.often != k.often {
            self.kept.dirty = true;
        }
        if self.kept.dirty && a.now >= self.keep_at {
            self.keep(a);
            self.keep_at = a.now + 2.0;
        }
        self.system.show(a);
        let soon = [
            a.toasts.iter().filter_map(|t| t.until).fold(f64::INFINITY, f64::min),
            a.hit.as_ref().map_or(f64::INFINITY, |h| h.1),
            if a.full.is_some() && !still { a.still.0 + STILL } else { f64::INFINITY },
            a.typed.as_ref().and_then(|t| t.save).unwrap_or(f64::INFINITY),
            a.typed.as_ref().and_then(|t| t.saved).map(|t| t + 1.0).filter(|t| *t > a.now).unwrap_or(f64::INFINITY),
            a.now + (60_000 - a.clock.rem_euclid(60_000)) as f64 / 1000.0 + 0.05,
            if self.kept.dirty { self.keep_at } else { f64::INFINITY },
            self.next_beat(a),
            a.waiting.iter().map(|w| w.late).filter(|t| *t > a.now).fold(f64::INFINITY, f64::min),
            self.sources_at,
        ];
        Due { next: soon.into_iter().reduce(f64::min), changed }
    }

    fn woken(&mut self, a: &mut App, w: Wake) {
        match w {
            Wake::Core => {
                // Nothing is left if it was needed for the first picture already.
                if let Some(e) = self.next_heard() {
                    self.heard(a, e);
                }
            }
            Wake::Picture(k, r, fine) => {
                if self.pictures.done(k.clone(), r, fine) {
                    self.fresh_picture(a, &k);
                }
                if self.pictures.let_go() {
                    self.drop_pictures(a);
                }
            }
            Wake::Sound(n) => self.on_sound(a, n),
            Wake::Share(no, n) => self.on_share(a, no, n),
            Wake::System(n) => self.on_system(a, n),
            Wake::Tube(n) => self.on_tube(a, n),
            Wake::Spelled(w) => a.spelled.extend(w.into_iter().map(|w| (w.word, w.wrong))),
            Wake::Do(f) => f(self, a),
        }
    }

    /// What the core said and nobody has looked at yet.
    fn next_heard(&self) -> Option<Event> {
        self.heard.lock().unwrap_or_else(PoisonError::into_inner).pop_front()
    }

    /// Puts a picture that has just been opened wherever it belongs.
    pub fn fresh_picture(&mut self, a: &mut App, k: &Key) {
        if k.1 == pictures::Size::Small {
            let has = |i: &warble_sync::members::Icon| matches!(i, warble_sync::members::Icon::File(f) if *ids::hex(&f.id) == *k.0);
            let who: Vec<PersonView> = self.people.values().filter(|p| has(&p.face)).cloned().collect();
            for p in who {
                self.on_person(a, &p);
                if self.ids.me == Some(p.id) {
                    a.my_face = crate::model::Portrait::Kept(a.person(crate::model::ME).art.clone());
                }
            }
            let rooms: Vec<RoomView> = self
                .views
                .rooms
                .values()
                .filter(|r| {
                    has(&r.settings.icon)
                        || r.nicks.iter().any(|n| has(&n.2))
                        || r.emoji.iter().any(|e| *ids::hex(&e.1.id) == *k.0)
                })
                .cloned()
                .collect();
            for r in rooms {
                self.on_room(a, &r);
            }
        } else {
            self.open_pictures(a);
        }
    }

    // ---- the windows ----

    fn windows(&self, a: &App) -> Vec<(String, Spec)> {
        let spot = |n: &str| self.kept.spots.get(n).copied().filter(|_| a.prefs.remember_windows || n == "main");
        // A window that has only ever filled the screen has no place and size of its own.
        let own = |s: Option<Spot>| s.filter(|s| s.w >= 200.0 && s.h >= 100.0);
        let place = |s: Option<Spot>| own(s).map_or(At::Any, |s| At::At(s.x, s.y));
        let size = |s: Option<Spot>, usual: (f32, f32)| own(s).map_or(usual, |s| (s.w, s.h));
        let main = spot("main");
        let full = a.full.is_some() || a.tube.as_ref().is_some_and(|t| t.full);
        let glass = if a.dark() { Glass::Dark } else { Glass::Light };
        let look = (a.prefs.theme != crate::app::Theme::System).then_some(glass);
        let mut out = vec![(
            "main".to_owned(),
            Spec {
                title: os::NAME.into(),
                size: size(main, (1200.0, 800.0)),
                // Larger text needs more room.
                min: (480.0 * a.zoom(), 480.0 * a.zoom()),
                place: place(main),
                maximized: main.is_some_and(|s| s.maximized),
                visible: !a.hidden,
                full,
                glass: Some(glass),
                look,
                hidden_from_capture: a.shows_secret(),
                ..Spec::default()
            },
        )];
        if let Some(g) = a.grid.as_ref().filter(|g| !g.hidden) {
            let s = spot("streams");
            let title = a.title_of(&g.room).unwrap_or_else(|| os::NAME.to_owned());
            let spec = Spec {
                title,
                size: size(s, (960.0, 600.0)),
                min: (360.0, 260.0),
                place: place(s),
                maximized: s.is_some_and(|s| s.maximized),
                // It would lie over whatever fills the screen.
                top: g.top && !full,
                ..Spec::default()
            };
            out.push(("streams".to_owned(), spec));
        }
        if let Some(u) = a.ringing.as_ref().filter(|_| a.over_game) {
            let size = view::dialogs::RING;
            let size = (size.0 * a.zoom(), size.1 * a.zoom());
            let spec = Spec {
                title: t!("{name} is calling", name = a.name(u)),
                size,
                min: size,
                place: At::Low,
                edges: Edges::Bare,
                top: true,
                active: false,
                aloof: true,
                clear: true,
                ..Spec::default()
            };
            out.push(("ring".to_owned(), spec));
        }
        for (u, p) in &a.pops {
            let name = format!("pop {u}");
            let s = spot(&name);
            // The first time, they line up below each other in the corner.
            let line = |by| At::Line { n: p.place, room: (454.0, 262.0), by };
            let spec = Spec {
                title: format!("{} · {}", a.name_here(u), os::NAME),
                size: size(s, (440.0, 248.0)),
                min: (300.0, 169.0),
                place: own(s).map_or_else(|| line((14.0, 0.0)), |s| At::At(s.x, s.y)),
                edges: Edges::Bare,
                top: true,
                through: p.through,
                visible: a.full.as_ref() != Some(u),
                active: false,
                clear: true,
                hidden_from_capture: true,
                floats: true,
                ..Spec::default()
            };
            if p.through {
                let at = s.map_or_else(|| line((22.0, 8.0)), |s| At::At(s.x + 8.0, s.y + 8.0));
                let back = Spec {
                    title: os::NAME.into(),
                    size: (252.0, 40.0),
                    min: (80.0, 30.0),
                    place: at,
                    edges: Edges::Bare,
                    top: true,
                    active: false,
                    clear: true,
                    hidden_from_capture: true,
                    ..Spec::default()
                };
                out.push((format!("back {u}"), back));
            }
            out.push((name, spec));
        }
        out
    }
}

/// Runs something with the live part taken out, so that both can change.
macro_rules! live {
    ($a:expr, $l:ident => $e:expr) => {
        if let Some(mut $l) = $a.live.take() {
            let r = $e;
            $a.live = Some($l);
            Some(r)
        } else {
            None
        }
    };
}

impl Program for App {
    type Wake = Wake;

    fn like_new(&mut self, _: &str, n: usize) -> bool {
        self.next_still(n)
    }

    fn keep(&mut self, s: Still) {
        self.keep_still(&s);
    }

    fn kept(&mut self, w: u32, h: u32, scale: f32, dark: bool) -> Option<Vec<[u8; 4]>> {
        self.kept_still(w, h, scale, dark)
    }

    fn ready(&self) -> bool {
        if self.view == View::Setup { self.step != view::setup::Step::Opening } else { self.told }
    }

    fn windows(&self) -> Vec<(String, Spec)> {
        self.live.as_ref().map_or_else(|| vec![("main".into(), Spec::default())], |l| l.windows(self))
    }

    fn view(&mut self, window: &str, s: State) -> El<Self> {
        // On Linux the windows don't know it, and the desktop tells it by itself.
        if !cfg!(target_os = "linux") {
            self.dark_system = s.dark;
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.calm_system = os::is_calm();
        }
        // Other systems round the corners of a window by themselves.
        let round = self.os == Os::Linux && !s.maximized && !s.full;
        match window.split_once(' ') {
            None if window == "main" => {
                self.maximized = s.maximized;
                self.fine = s.scale;
                self.fit(s.size);
                // Before it is drawn, so that nobody sees it even for a moment.
                if let Some(l) = &self.live {
                    l.curtain.hold(self.shows_secret());
                }
                // The sidebar of a Mac's window lets some of what is behind it through, unless that is hard to read. In
                // full screen there is only black behind it.
                let glass = self.os == Os::Mac && !self.prefs.contrast && !s.full;
                view::main(self).cls_if(glass, "glass").cls_if(s.full, "full-screen").cls_if(round, "round")
            }
            None if window == "ring" => view::frame(self).css("background:none").kid(view::dialogs::ring_alone(self)),
            None => view::frame(self)
                .on(On::Key, view::streams::leave_full)
                .cls_if(s.full, "full-screen")
                .cls_if(round, "round")
                .kid(view::streams::window(self, s.maximized))
                .kid(view::menus(self, window)),
            Some(("pop", u)) => {
                let e = view::frame(self).css("background:none").on(On::Key, view::streams::leave_full);
                e.kid(view::streams::pop(self, &u.into())).kid(view::menus(self, window))
            }
            Some((_, u)) => view::frame(self).css("background:none").kid(view::streams::pass_through(&u.into())),
        }
    }

    fn woken(&mut self, w: Wake) {
        live!(self, l => l.woken(self, w));
    }

    fn at(&mut self, now: f64) {
        self.now = now;
        self.clock = when::now();
    }

    fn tick(&mut self, c: &mut Cx) -> Due {
        self.at(c.now);
        live!(self, l => l.tick(self, c)).unwrap_or_default()
    }

    fn close(&mut self, window: &str) {
        match window.split_once(' ') {
            None if window == "main" => {
                let talks = self.voice.is_some() || self.call.is_some();
                let asked = matches!(self.dlg, Some(Dlg::Quit));
                // Nobody should drop out of a call because they closed a window.
                if !self.prefs.background && talks && !asked && self.view != View::Setup {
                    self.wishes.push(act(|a, c| a.ask(c, Dlg::Quit)));
                    return;
                }
                // A bot goes on in the background, and says so.
                let bot = self.view == View::Setup && self.step == view::setup::Step::Running;
                if !bot && (!self.prefs.background || self.view == View::Setup) {
                    self.leave();
                    self.quit = true;
                    return;
                }
                if self.live.as_ref().is_some_and(|l| l.system.can_hide()) {
                    self.hide();
                } else {
                    self.wishes.push(act(|a, c| a.ask(c, Dlg::Quit)));
                }
            }
            None if window == "ring" => self.over_game = false,
            None => self.streams_back(),
            Some((_, u)) => self.unwatch(&u.into()),
        }
    }

    fn files_over(&mut self, window: &str, files: &[PathBuf]) {
        self.files_over = !files.is_empty() && self.takes_files(window);
    }

    fn files_dropped(&mut self, window: &str, files: Vec<PathBuf>) {
        self.files_over = false;
        if self.takes_files(window) {
            live!(self, l => l.add_files(self, files));
        }
    }

    fn pasted(&mut self, _: &str, field: &str, what: Pasted) {
        // A picture that is pasted into the name of a room, or into a passphrase, doesn't belong in the chat behind it.
        if field != "composer" {
            return;
        }
        live!(self, l => match what {
            Pasted::Files(f) => l.add_files(self, f),
            Pasted::Image { width, height, rgba } => l.add_image(self, width, height, rgba),
        });
    }

    fn moved(&mut self, window: &str, at: (f32, f32), size: (f32, f32), maximized: bool) {
        live!(self, l => {
            let s = l.kept.spots.entry(window.to_owned()).or_default();
            // Where it goes when it no longer fills the screen stays as it was.
            *s = if maximized { Spot { maximized, ..*s } } else { Spot { x: at.0, y: at.1, w: size.0, h: size.1, maximized } };
            l.kept.dirty = true;
        });
    }

    fn seen(&mut self, window: &str, on: bool) {
        if window == "main" {
            self.covered = !on;
        }
    }

    fn focused(&mut self, window: &str, on: bool) {
        live!(self, l => {
            if on { l.focused.insert(window.to_owned()) } else { l.focused.remove(window) };
            // The window that comes up has the same card.
            if on && window == "main" {
                self.over_game = false;
                if let Some(u) = self.ringing.clone() {
                    l.system.call(self, &u, false);
                }
            }
            if on && (self.view != View::Setup || self.step == view::setup::Step::Running) {
                l.follow_login(self);
            }
            if on {
                l.system.look_at_notes();
            }
        });
    }

    fn unopened(&mut self, url: String) {
        self.no_browser(url);
    }

    fn holes(&mut self, window: &str, on: RawWindowHandle, holes: &[Hole], scale: f32) {
        if window == "main" {
            live!(self, l => l.place_tube(self, on, holes.first(), scale));
        }
    }

    fn pressed(&mut self, window: &str) {
        if window == "main" {
            live!(self, l => l.leave_tube());
        }
    }

    fn back(&self, window: &str) -> Color {
        if window != "main" {
            return Color::from_hex("#111110").unwrap_or(Color::BLACK);
        }
        Color::from_hex(if self.dark() { "#1A1918" } else { "#FAF9F5" }).unwrap_or(Color::BLACK)
    }

    fn zoom(&self) -> f32 {
        if self.prefs.large { 1.15 } else { 1.0 }
    }

    fn token(&mut self, window: &str) -> Option<String> {
        self.token.take_if(|_| window == "main")
    }

    fn ending(&mut self) {
        os::one::ending();
        self.stop();
    }

    fn done(&self) -> bool {
        if self.quit && self.live.is_some() {
            os::one::ending();
        }
        self.quit
    }
}

impl App {
    /// Ends everything in order. The others see that you are gone.
    pub fn stop(&mut self) {
        if let Some(mut l) = self.live.take() {
            l.fall_silent();
            l.keep(self);
            if let Some(t) = l.tries.take() {
                t.done();
            }
            l.core.close();
            forget_all_pasted(&l.dir);
            drop(l.system);
            os::forget_opened();
        }
    }
}

/// The door that an invite's info leads to.
fn door(link: &str, i: &api::InviteInfo) -> Door {
    Door { link: link.to_owned(), id: i.room.hex(), room: i.name.clone(), by: i.by.clone() }
}

/// Files that were pasted wait here until they are sent.
fn pasted_dir(dir: &Path) -> PathBuf {
    dir.join(warble_core::PASTED)
}

/// Where one of them goes. Each has a folder of its own.
fn pasted_file(dir: &Path, name: &str) -> PathBuf {
    pasted_dir(dir).join(format!("{:016x}", u64::from_be_bytes(warble_crypto::random()))).join(name)
}

/// Whether Warble is still being set up. Until then it contacts nobody, and nobody could have said that it shouldn't look
/// for updates. One that can't open what is saved may need an update for that.
fn is_new(a: &App) -> bool {
    use crate::view::setup::Step;
    a.view == View::Setup && !matches!(a.step, Step::Shut | Step::Running)
}

/// Whatever was pasted and never sent. The message boxes don't keep files either when Warble closes.
fn forget_all_pasted(dir: &Path) {
    let _ = std::fs::remove_dir_all(pasted_dir(dir));
}

/// One of them, with the folder of its own that it is in. Any other file belongs to the person and stays.
fn forget_pasted(dir: &Path, file: &Path) {
    let all = pasted_dir(dir);
    if let Some(own) = file.parent().filter(|p| p.parent() == Some(&*all))
        && let Err(e) = std::fs::remove_dir_all(own)
    {
        log::warn!("a pasted picture couldn't be deleted: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What comes back into the message box is what was in it for this very message, also where others say the same or
    /// never got an answer.
    #[test]
    fn what_could_not_be_sent_comes_back_by_its_number() {
        let was = |t: &str| Unsent { draft: t.into(), ..Unsent::default() };
        let mut p = Posts::default();
        let (first, second, third) = (p.add(was("one")), p.add(was("")), p.add(was("")));
        assert!(first != second && second != third);
        assert!(p.done(second).is_some());
        assert!(p.done(second).is_none(), "an answer counts once");
        assert_eq!(p.done(first).unwrap().draft, "one");
        p.clear();
        assert!(p.done(third).is_none());
        assert!(p.add(was("two")) > third, "a late answer finds no other message");
        // Without an answer, they don't pile up.
        for _ in 0..500 {
            p.add(was("three"));
        }
        assert!(p.all.len() <= 100);
    }

    /// Two pictures that were pasted can have the same name. What someone dropped is their own file.
    #[test]
    fn only_what_was_pasted_is_deleted() {
        let dir = std::env::temp_dir().join(format!("warble-pasted-{}", std::process::id()));
        let (one, two) = (pasted_file(&dir, "Picture.png"), pasted_file(&dir, "Picture.png"));
        let (own, beside) = (dir.join("own").join("Picture.png"), pasted_dir(&dir).join("Picture.png"));
        for f in [&one, &two, &own, &beside] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "a picture").unwrap();
        }
        for f in [&one, &own, &beside] {
            forget_pasted(&dir, f);
        }
        assert!(!one.parent().unwrap().exists());
        assert!(two.exists() && own.exists() && beside.exists());
        forget_all_pasted(&dir);
        assert!(!pasted_dir(&dir).exists() && own.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
