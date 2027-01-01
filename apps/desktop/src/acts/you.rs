// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! You: your name, devices, recovery code and backups, your bots, and what you set for one person.

use warble_ui::{Ask, Cx};

use crate::app::{Act, App, Choose, Field, Open, Popup, Typed, View, act};
use crate::cmd::{BotSet, Cmd};
use crate::dialog::Dlg;
use crate::model::{Art, Bot, Id, ME, MyBot, Person, Portrait, Role, Secret, SecretWords};
use crate::view::setup::{Filled, Step};
use crate::{dlg, t};

impl App {
    // ---- your name and picture ----

    /// Keeps what is being typed until `done_typing`, so that nobody sees half a name.
    pub fn type_in(&mut self, field: Field, text: &str) {
        if self.typed.as_ref().is_some_and(|t| t.field != field) {
            self.done_typing();
        }
        let text = text.trim_start().to_owned();
        self.typed = Some(Typed { field, text, save: Some(self.now + 2.0), saved: None });
    }

    pub fn being_typed(&self, field: &Field) -> Option<&str> {
        self.typed.as_ref().filter(|t| t.field == *field).map(|t| &*t.text)
    }

    /// Stops showing a name that was typed and saved, but didn't last: it can't be used, or an admin gave another one at
    /// the same moment.
    pub fn check_typed(&mut self) -> bool {
        let Some(t) = &self.typed else { return false };
        let text = t.text.trim();
        let now = match &t.field {
            Field::Room(id) => self.room(id).map(|r| &*r.name),
            Field::Relay(id) => self.room(id).map(|r| &*r.relay),
            Field::Me => return false,
        };
        let empty = text.is_empty() && matches!(t.field, Field::Room(_));
        let lost = !empty && t.saved.is_some_and(|at| at + 1.0 <= self.now) && now != Some(text);
        if lost {
            self.typed = None;
        }
        lost
    }

    pub fn done_typing(&mut self) {
        self.save_typed();
        self.typed = None;
    }

    /// Changes what was typed about, and keeps the field as it is. A name can't be empty, so then the
    /// old one stays.
    pub fn save_typed(&mut self) {
        let Some(t) = &mut self.typed else { return };
        if t.save.take().is_none() {
            return;
        }
        t.saved = Some(self.now);
        let t = t.clone();
        let text = t.text.trim().to_owned();
        match t.field {
            Field::Relay(room) => self.set_room(&room, |r| r.relay = text),
            _ if warble_core::is_blank(&text) => {}
            Field::Room(room) => self.set_room(&room, |r| r.name = text),
            Field::Me => {
                if self.name(ME) != text {
                    self.edit(ME).name.clone_from(&text);
                    self.send(Cmd::Name(text));
                }
            }
        }
    }

    pub fn set_face(&mut self, p: Portrait) {
        if let Portrait::Own(of, _) = &p {
            self.edit(ME).art = Art::Picture(of.clone());
        } else {
            self.edit(ME).art = crate::view::art::preset(&p);
        }
        self.send(Cmd::Face(p.picked()));
        self.my_face = p;
    }

    pub fn pick_picture(&mut self, then: impl Fn(&mut Self, Portrait) + 'static) {
        self.choose.push(Choose::Portrait(std::rc::Rc::new(then)));
    }

    pub fn own_name(&self) -> Option<String> {
        // Until it is known, this is what the person themselves reads there.
        Some(self.name(ME)).filter(|n| !n.is_empty() && *n != t!("You"))
    }

    pub fn greeting(&self) -> String {
        let hour = crate::when::hour(self.clock);
        // A device that was only just linked hears a bit later what you are called.
        let Some(name) = self.own_name() else {
            return match hour {
                5..12 => t!("Good morning"),
                12..18 => t!("Good afternoon"),
                18.. => t!("Good evening"),
                _ => t!("Hello"),
            };
        };
        match hour {
            5..12 => t!("Good morning, {name}", name = name),
            12..18 => t!("Good afternoon, {name}", name = name),
            18.. => t!("Good evening, {name}", name = name),
            _ => t!("Hello, {name}", name = name),
        }
    }

    /// Opens your own card with the keyboard in the status line.
    pub fn open_status(&mut self, c: &mut Cx) {
        let at = Open { up: true, ..Open::default() };
        self.open(c, Popup::Person { who: ME.into(), room: None }, at);
        c.focus("note");
    }

    // ---- first launch ----

    pub fn setup_step(&mut self, c: &mut Cx, to: Step) {
        let words = match to {
            Step::Words => 12,
            Step::Code | Step::Backup => 24,
            _ => 0,
        };
        // Nothing typed on one page waits on another.
        if to != self.step || words != self.filled.words.len() {
            self.filled.words = vec![String::new(); words].into();
            (self.filled.bot, self.filled.digits) = (Secret::default(), Secret::default());
        }
        if self.step == Step::Mic && to != Step::Mic && self.mic_test.is_some() {
            self.toggle_mic_test();
        }
        if std::mem::take(&mut self.filled.asking) || self.step == Step::Digits && to != Step::Digits {
            self.send(Cmd::StopLinking);
        }
        self.filled.wrong = None;
        self.step = to;
        if matches!(to, Step::Name | Step::Words | Step::Code | Step::Bot) {
            c.focus("first");
        } else if to != Step::Start {
            c.focus(crate::view::setup::STEP);
        }
    }

    /// Signs in with the words that another device shows.
    pub fn link_here(&mut self, words: Secret) -> bool {
        self.filled.asking = true;
        self.filled.wrong = None;
        self.send(Cmd::LinkHere(words))
    }

    pub fn finish_setup(&mut self) {
        let name = self.filled.name.trim().to_owned();
        self.edit(ME).name.clone_from(&name);
        self.edit(ME).art = crate::view::art::preset(&self.my_face);
        self.send(Cmd::Finish { name, face: self.my_face.picked() });
        self.send(Cmd::Prefs);
        self.filled = Filled::default();
        self.view = View::App;
        self.cur = self.home();
        self.asks.push(Ask::Focus(if &*self.cur == "home" { "home" } else { "composer" }.into(), false));
    }

    /// The setup is over, and nothing of what was filled in there stays.
    pub fn signed_in(&mut self) {
        self.filled = Filled::default();
        self.view = View::App;
        self.cur = "home".into();
    }

    /// Whether the setup is over, whatever page is open.
    pub fn is_inside(&self) -> bool {
        self.view != View::Setup
    }

    pub fn finish_linked(&mut self) {
        let hello = self.own_name().map_or_else(|| t!("Welcome back"), |n| t!("Welcome back, {name}", name = n));
        self.toast(hello).icon = Some("circle-check");
        self.filled = Filled::default();
        self.view = View::App;
        self.cur = "home".into();
        self.asks.push(Ask::Focus("home".into(), false));
        self.send(Cmd::Settled);
    }

    // ---- the mic ----

    /// The microphone is only open for the test while the page with the test is there. Says whether it was stopped.
    pub fn end_mic_test(&mut self) -> bool {
        let ends = self.mic_test.is_some() && !self.sees_devices();
        if ends {
            self.toggle_mic_test();
        }
        ends
    }

    /// Whether the page is open that shows the microphone and the speakers.
    pub fn sees_devices(&self) -> bool {
        !self.hidden
            && !self.covered
            && match self.view {
                View::Settings => self.tab == "voice",
                View::Setup => self.step == Step::Mic,
                _ => false,
            }
    }

    pub fn toggle_mic_test(&mut self) {
        let on = self.mic_test.is_none();
        self.mic_test = on.then_some(0.0);
        self.mic_heard = false;
        self.mic_since = self.now;
        self.send(Cmd::MicTest(on));
    }

    /// What to say when the test hears nothing for a while.
    pub fn mic_silent(&self) -> Option<String> {
        let silent = self.mic_test.is_some() && !self.mic_heard && self.now - self.mic_since > 5.0;
        silent.then(|| t!("Nothing heard yet. Try another microphone, or check that yours isn’t muted."))
    }

    /// What the mic or the speakers are called. Without a choice, the system's own is used.
    pub fn device_name(&self, mic: bool) -> String {
        let (pick, all) = if mic { (&self.prefs.mic, &self.mics) } else { (&self.prefs.speakers, &self.speakers) };
        if !pick.is_empty() {
            return pick.clone();
        }
        all.first().cloned().unwrap_or_else(|| t!("None found"))
    }

    pub fn set_push(&mut self, on: bool) {
        self.set(|p| p.push = on);
    }

    pub fn use_push(&mut self, c: &mut Cx) {
        self.menu = None;
        self.set_push(true);
        if self.key("Push to talk").is_empty() {
            self.settings("voice");
            c.focus("key Push to talk");
        }
    }

    // ---- the recovery code ----

    pub fn open_recovery(&mut self, c: &mut Cx) {
        self.lock(c, t!("Warble wants to show your recovery code."), |a, c| {
            let back = a.dlg.take();
            a.ask(c, Dlg::recovery(back));
        });
    }

    /// A passphrase to use when you can't think of one: words from the same list as the recovery code.
    pub fn suggest(&self) -> Secret {
        crate::codes::passphrase(5).into()
    }

    /// Locks the identity with a passphrase, or else with what the system has for that. The system may ask first, and
    /// it can say no.
    pub fn lock_identity(&mut self, pass: Option<Secret>) {
        self.lock_failed = false;
        if pass.is_none() {
            if !self.send(Cmd::SeedLocked) {
                self.done_recovery();
            }
            return;
        }
        self.locked = true;
        self.send(Cmd::SeedSaved(pass));
        self.done_recovery();
    }

    pub fn recovery_saved(&mut self, _: &mut Cx) {
        self.send(Cmd::SeedSaved(None));
        self.done_recovery();
    }

    pub fn done_recovery(&mut self) {
        (self.code_saved, self.code_here) = (true, false);
        self.seed = SecretWords::default();
        let back = match self.dlg.take() {
            Some(Dlg::Recovery { back, .. }) => back,
            _ => None,
        };
        self.dlg = back.map(|b| *b);
        self.toast(t!("Recovery code saved")).icon = Some("shield-check");
    }

    /// Lets go of what only an open dialog may show. An answer can come when that is closed already.
    pub fn forget_codes(&mut self) {
        let asks = |d: &Dlg| matches!(d, Dlg::Recovery { .. });
        let locked = matches!(&self.dlg, Some(Dlg::Lock { back: Some(b), .. }) if asks(b));
        if !self.seed.is_empty() && !locked && !self.dlg.as_ref().is_some_and(asks) {
            self.seed = SecretWords::default();
        }
        if !self.link_words.is_empty() && !matches!(self.dlg, Some(Dlg::LinkDevice { .. })) {
            self.link_words = SecretWords::default();
        }
    }

    // ---- devices ----

    pub fn type_digits(&mut self, c: &mut Cx, v: String) {
        let done = v.len() == 6;
        dlg!(self, Dlg::LinkDevice { digits, step, .. } => {
            digits.clone_from(&v);
            *step = 1;
        });
        if done && !self.send(Cmd::LinkDigits(v)) {
            self.shut();
            self.toast(t!("Device linked")).icon = Some("circle-check");
        }
        c.focus("first");
    }

    pub fn keep_device(&mut self, id: &Id) {
        if let Some(d) = self.devices.iter_mut().find(|d| d.id == *id) {
            d.old = false;
        }
        self.send(Cmd::KeepDevice(id.clone()));
    }

    pub fn remove_device(&mut self, c: &mut Cx, id: &Id) {
        let name = self.devices.iter().find(|d| d.id == *id).map(|d| d.name.clone()).unwrap_or_default();
        let i = id.clone();
        self.lock(c, t!("Warble wants to remove {name}.", name = name), move |a, _| {
            a.shut();
            a.devices.retain(|d| d.id != i);
            a.send(Cmd::RemoveDevice(i.clone()));
            a.toast(t!("{name} removed", name = name));
        });
    }

    pub fn reset_identity(&mut self, _: &mut Cx) {
        let Some(Dlg::Reset { words }) = &self.dlg else { return };
        // It stays until it worked, so nobody types all the words again because one of them was wrong.
        let cmd = Cmd::NewIdentity(words.join(" ").into());
        if !self.send(cmd) {
            self.shut();
        }
    }

    // ---- backups ----

    pub fn export(&mut self, _: &mut Cx) {
        let Some(Dlg::Export { history, pass, .. }) = self.dlg.clone() else { return };
        self.shut();
        self.choose.push(Choose::Export { history, pass });
    }

    pub fn pick_backup(&mut self) {
        self.choose.push(Choose::Backup);
    }

    pub fn import(&mut self) {
        let Some(Dlg::Import { path, pass, .. }) = &self.dlg else { return };
        if pass.trim().is_empty() || self.opening {
            return;
        }
        let cmd = Cmd::Restore { path: path.clone(), secret: pass.trim().to_owned().into() };
        self.send(cmd);
    }

    /// Clears what others sent. Files that this person sent stay, because the others may still want them.
    pub fn clear_space(&mut self, by: usize, what: &Id) {
        let Some((_, x)) = self.usage.parts[by].iter_mut().find(|(w, _)| w == what) else { return };
        let size = std::mem::take(&mut x.others);
        x.all -= size;
        self.usage.total = self.usage.total.saturating_sub(size);
        self.send(Cmd::ClearSpace { by, what: what.clone() });
        self.toast(t!("{size} cleared", size = crate::when::size(size)));
    }

    /// Closes the window but keeps running.
    pub fn hide(&mut self) {
        self.shut();
        // What waited for the lock would open where nobody sees it.
        self.pending = None;
        self.send(Cmd::Hide);
        self.hidden = true;
    }

    // ---- one person ----

    /// Takes the mark off someone with a name like another's.
    pub fn allow_same_name(&mut self, who: &Id) {
        self.edit(who).fresh = false;
        self.menu = None;
        self.send(Cmd::SameName(who.clone()));
    }

    pub fn set_volume(&mut self, who: &Id, percent: u32) {
        self.edit(who).volume = percent;
        self.send(Cmd::Volume { who: who.clone(), percent });
    }

    pub fn set_hush(&mut self, who: &Id, yes: bool) {
        self.edit(who).hush = yes;
        self.send(Cmd::Hush { who: who.clone(), yes });
    }

    pub fn set_verified(&mut self, who: &Id, yes: bool) {
        self.edit(who).verified = yes;
        self.send(Cmd::Verified { who: who.clone(), yes });
        self.shut();
        let name = self.name(who);
        if yes {
            self.toast(t!("{name} is verified", name = name)).icon = Some("shield-check");
        } else {
            self.toast(t!("{name} is no longer verified", name = name));
        }
    }

    pub fn quiet_bot(&mut self, who: &Id, yes: bool) {
        self.menu = None;
        if let Some(b) = &mut self.edit(who).bot {
            b.quiet = yes;
        }
        self.send(Cmd::QuietBot { who: who.clone(), yes });
    }

    // ---- your bots ----

    fn bot_mut(&mut self, id: &Id) -> Option<&mut MyBot> {
        self.bots.iter_mut().find(|b| b.id == *id)
    }

    /// The switch in the list. The first time, Warble says what a bot can do.
    pub fn flip_bot(&mut self, id: &Id, on: bool) {
        let Some(b) = self.bot_mut(id) else { return };
        if b.away {
            let host = b.host.clone();
            self.fault(t!("Warble can’t reach {host} right now", host = host));
            return;
        }
        if on && b.fresh {
            let rooms = b.rooms.clone();
            self.wishes.push(act({
                let id = id.clone();
                move |a, c| a.ask(c, Dlg::BotOn { id: id.clone(), rooms: rooms.clone() })
            }));
            return;
        }
        self.set_bot(id, on);
    }

    /// Turns a bot on for the first time.
    pub fn start_bot(&mut self, id: &Id, rooms: Vec<Id>) {
        if !self.send(Cmd::Bot { id: id.clone(), what: BotSet::Start(rooms.clone()) }) {
            self.bot_rooms(id, rooms);
            self.set_bot(id, true);
            self.started(id);
        }
    }

    pub fn started(&mut self, id: &Id) {
        self.toast(t!("{name} is online", name = self.name(id))).icon = Some("circle-check");
    }

    pub fn set_bot(&mut self, id: &Id, on: bool) {
        if let Some(b) = self.bot_mut(id) {
            b.on = on;
            b.fresh = b.fresh && !on;
            b.broken = None;
        }
        if !self.send(Cmd::Bot { id: id.clone(), what: BotSet::On(on) }) {
            self.edit(id).on = on;
            if !on && self.holder.as_ref() == Some(id) {
                self.holder = None;
            }
        }
    }

    /// Its rooms see it come and go like anyone else, with a line that says who added it.
    pub fn bot_rooms(&mut self, id: &Id, rooms: Vec<Id>) {
        let Some(b) = self.bot_mut(id) else { return };
        let was = std::mem::replace(&mut b.rooms, rooms.clone());
        if self.send(Cmd::Bot { id: id.clone(), what: BotSet::Rooms(rooms.clone()) }) {
            return;
        }
        for (r, room) in &mut self.rooms {
            room.members.retain(|(u, _)| u != id || rooms.contains(r));
            if rooms.contains(r) && !was.contains(r) {
                room.members.push((id.clone(), Role::Member));
            }
        }
    }

    pub fn name_bot(&mut self, id: &Id, name: &str) {
        self.edit(id).name = name.to_owned();
        self.send(Cmd::Bot { id: id.clone(), what: BotSet::Name(name.to_owned()) });
    }

    pub fn make_bot(&mut self, name: &str, language: &str) {
        self.shut();
        if !self.send(Cmd::NewBot { name: name.to_owned(), language: language.to_owned() }) {
            self.new_bot(name, "", true);
        }
        let t = self.toast(t!("{name} is in your bots folder", name = name));
        t.icon = Some("circle-check");
        t.button = Some((
            t!("Open folder"),
            act(|a, _| {
                a.send(Cmd::OpenBotsFolder(None));
            }),
        ));
    }

    fn new_bot(&mut self, name: &str, host: &str, fresh: bool) -> Id {
        self.made += 1;
        let id: Id = format!("bot{}", self.made).into();
        let bot = Bot { owner: ME.into(), keeps: !host.is_empty(), ..Bot::default() };
        let p =
            Person { name: name.to_owned(), art: Art::Icon("bot"), on: !fresh, bot: Some(bot), ..Person::default() };
        self.people.insert(id.clone(), p);
        self.bots.push(MyBot { id: id.clone(), on: !fresh, host: host.to_owned(), fresh, ..MyBot::default() });
        id
    }

    /// Another computer used the code. It may run the bot now.
    pub fn allow_bot(&mut self) {
        let Some(Dlg::NewBot(b)) = self.dlg.clone() else { return };
        // Closing it with `shut` would say no.
        self.dlg = None;
        let name = b.name.trim().to_owned();
        if !self.send(Cmd::AllowBot(true)) {
            let id = self.new_bot(&name, &b.host, false);
            self.bot_rooms(&id, b.rooms);
            self.bot_came(&name);
        }
    }

    /// The other computer runs the bot now.
    pub fn bot_came(&mut self, name: &str) {
        self.toast(t!("{name} is online", name = name)).icon = Some("circle-check");
    }

    pub fn remove_bot(&mut self, id: &Id) {
        self.bot_rooms(id, Vec::new());
        self.bots.retain(|b| b.id != *id);
        if self.holder.as_ref() == Some(id) {
            self.holder = None;
        }
        self.dms.retain(|u| u != id);
        if self.cur == crate::app::dm(id) {
            self.go(&self.home());
        }
        self.send(Cmd::Bot { id: id.clone(), what: BotSet::Remove });
    }

    /// Runs what had to wait for an event of its own.
    pub fn grant_wishes(&mut self, c: &mut Cx) {
        for f in std::mem::take(&mut self.wishes) {
            let f: Act = f;
            f(self, c);
        }
    }
}
