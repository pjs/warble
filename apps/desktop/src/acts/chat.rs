// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Writing, answering and changing messages, and what is in them.

use warble_sync::log::TEXT;
use warble_ui::{Ask, Cx, Key};

use crate::app::{App, Choose, EmojiFor, Form, Net, SHOWN, View, dm};
use crate::cmd::Cmd;
use crate::dialog::{Dlg, Search};
use crate::model::{Att, Chat, Command, File, Filled, Have, Id, ME, Msg, Param, Pending, Unsent, Wait};
use crate::view::bots::{self, fill, said};
use crate::view::chat::{Offer, names_in, offer, opens};
use crate::{emoji, format, t, when};

/// The files in a message that can be saved.
fn file(m: &Msg, at: usize) -> Option<&File> {
    match m.files.get(at)? {
        Att::File(f) | Att::Picture(f) | Att::Clip(f) => Some(f),
        _ => None,
    }
}

/// What follows the name of a command, if the text starts with it.
fn after<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let start = text.get(..name.len())?;
    let rest = &text[name.len()..];
    let whole = rest.is_empty() || rest.starts_with(char::is_whitespace);
    (whole && start.to_lowercase() == name).then(|| rest.trim())
}

/// The longest text that a box for messages takes. More would make typing slow.
pub const LONGEST: usize = 50_000;

/// What is left of a text that got too long, and what goes along as a file: whatever came last, if that was a lot at once,
/// and otherwise all of it.
fn split_long(was: &str, now: &str) -> (String, String) {
    let same = was.chars().zip(now.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum::<usize>();
    let (w, n) = (&was[same..], &now[same..]);
    let back = w.chars().rev().zip(n.chars().rev()).take_while(|(a, b)| a == b);
    let end = back.map(|(a, _)| a.len_utf8()).sum::<usize>();
    let new = &n[..n.len() - end];
    if new.len() > 1000 && now.len() - new.len() <= LONGEST {
        (format!("{}{}", &now[..same], &n[n.len() - end..]), new.to_owned())
    } else {
        (String::new(), now.to_owned())
    }
}

impl App {
    // ---- writing ----

    fn draft(&mut self, text: String) {
        let id = self.cur.clone();
        self.chat_mut(&id).draft = text;
    }

    /// Something was typed in the message box.
    pub fn typed(&mut self, c: &mut Cx) {
        let id = self.cur.clone();
        let was = self.chat(&id).map_or(0, |c| c.draft.len());
        (self.caret, self.selected) = (c.sel.end, c.sel.clone());
        self.hi = 0;
        self.shut = None;
        // A command finished with a space opens its form.
        let done = (c.text.len() == was + 1)
            .then(|| c.text.strip_prefix('/')?.strip_suffix(' '))
            .flatten()
            .map(str::to_lowercase);
        if let Some(name) = done {
            let all = bots::commands(self, &id);
            // Unless it could still become a longer one, such as `/poll start` after `/poll`.
            let longer = all.iter().any(|(_, x)| x.name.strip_prefix(&name).is_some_and(|r| r.starts_with(' ')));
            let known = all.into_iter().find(|(_, x)| x.name == name && !x.params.is_empty());
            if let Some((bot, x)) = known.filter(|_| !longer) {
                return self.pick_command(c, &bot, &x, None);
            }
        }
        if c.text.len() > LONGEST {
            let was = self.chat(&id).map(|c| c.draft.clone()).unwrap_or_default();
            let (rest, long) = split_long(&was, &c.text);
            let text = long.clone();
            if !self.send(Cmd::AttachText(id.clone(), long)) {
                let f = Pending {
                    name: "message.txt".into(),
                    size: text.len() as u64,
                    path: "".into(),
                    ..Pending::default()
                };
                self.attach(&id, vec![f]);
            }
            self.toast(t!("Long text is sent as a file")).icon = Some("file-text");
            return self.draft(rest);
        }
        self.draft(c.text.clone());
    }

    /// Puts marks around what is selected, or takes them away if they are there.
    pub fn wrap(&mut self, c: &mut Cx, a: &str, b: &str) {
        let id = self.cur.clone();
        let text = self.chat(&id).map(|c| c.draft.clone()).unwrap_or_default();
        // The buttons are not part of the box, so its selection comes from what is known here.
        let r = if c.sel.is_empty() { self.selected.clone() } else { c.sel.clone() };
        let r = if text.get(r.clone()).is_some() { r } else { text.len()..text.len() };
        let r = if (a, b) == format::ITALIC { format::whole_words(&text, r) } else { r };
        let (new, r) = format::mark(&text, r, a, b);
        self.draft(new);
        (self.sel, self.selected) = (!r.is_empty(), r.clone());
        c.focus("composer");
        c.ask(Ask::Select("composer".into(), r));
    }

    pub fn compose_key(&mut self, c: &mut Cx) {
        let id = self.cur.clone();
        let list = offer(self, &id);
        let n = match &list {
            Offer::Nothing => 0,
            Offer::None(_) => {
                if c.key() == Some(&Key::Escape) {
                    self.shut = self.chat(&id).map(|c| c.draft.clone());
                    c.take();
                }
                0
            }
            Offer::People(_, l) => l.len(),
            Offer::Emoji(_, l) => l.len(),
            Offer::Commands(l) => l.len(),
        };
        let text = self.chat(&id).map(|c| c.draft.clone()).unwrap_or_default();
        let plain = !c.mods.ctrl && !c.mods.meta && !c.mods.alt;
        if n > 0 && plain {
            match c.key() {
                Some(Key::Escape) => self.shut = Some(text),
                Some(Key::Down) => self.hi = (self.hi + 1) % n,
                Some(Key::Up) => self.hi = (self.hi + n - 1) % n,
                Some(Key::Enter | Key::Tab) => self.take_offer(c),
                _ => return,
            }
            c.take();
            c.ask(Ask::ScrollTo("picked".into()));
            return;
        }
        match c.key() {
            Some(Key::Enter) if plain && !c.mods.shift && self.prefs.enter_sends => self.post(c),
            // Without it, Ctrl+Enter sends.
            Some(Key::Enter) if c.mods.main() => self.post(c),
            Some(Key::Up) if plain && text.is_empty() => {
                let last = self
                    .chat(&id)
                    .and_then(|c| c.msgs.iter().rev().find(|m| &*m.who == ME && !m.text.is_empty()))
                    .map(|m| m.id.clone());
                let Some(m) = last else { return };
                self.edit_message(c, &id, &m);
            }
            Some(Key::Escape) if self.chat(&id).is_some_and(|c| c.reply.is_some()) => self.chat_mut(&id).reply = None,
            _ if !c.sel.is_empty() && c.is("Ctrl+B") => self.wrap(c, format::BOLD.0, format::BOLD.1),
            _ if !c.sel.is_empty() && c.is("Ctrl+I") => self.wrap(c, format::ITALIC.0, format::ITALIC.1),
            _ => return,
        }
        c.take();
    }

    /// A key in the box that changes a message. They do what they do in the message box.
    pub fn edit_key(&mut self, c: &mut Cx) {
        let marks = match c.key() {
            Some(Key::Enter) if c.mods.main() || self.prefs.enter_sends && !c.mods.shift => {
                self.save_edit(c);
                return c.take();
            }
            Some(Key::Escape) => {
                self.stop_edit(c);
                return c.take();
            }
            _ if c.sel.is_empty() => return,
            _ if c.is("Ctrl+B") => format::BOLD,
            _ if c.is("Ctrl+I") => format::ITALIC,
            _ => return,
        };
        let chat = self.cur.clone();
        if let Some((_, text)) = &mut self.chat_mut(&chat).edit
            && text.get(c.sel.clone()).is_some()
        {
            let r = if marks == format::ITALIC { format::whole_words(text, c.sel.clone()) } else { c.sel.clone() };
            let (new, r) = format::mark(text, r, marks.0, marks.1);
            *text = new;
            c.ask(Ask::Select("edit".into(), r));
        }
        c.take();
    }

    /// Takes the offer that is picked above the message box.
    pub fn take_offer(&mut self, c: &mut Cx) {
        let id = self.cur.clone();
        let text = self.chat(&id).map(|c| c.draft.clone()).unwrap_or_default();
        let caret = self.caret.min(text.len());
        let (at, put) = match offer(self, &id) {
            Offer::People(at, l) => (at, format!("@{} ", self.name_in(&l[self.hi % l.len()], &id))),
            Offer::Emoji(at, l) => (at, format!("{} ", l[self.hi % l.len()].0)),
            Offer::Commands(l) => {
                let (bot, x) = l[self.hi % l.len()].clone();
                return self.pick_command(c, &bot, &x, None);
            }
            _ => return,
        };
        self.hi = 0;
        self.caret = at + put.len();
        self.draft(format!("{}{put}{}", &text[..at], &text[caret..]));
        c.focus("composer");
        c.ask(Ask::Select("composer".into(), self.caret..self.caret));
    }

    /// The same command can be picked from the list, finished with a space, or typed or pasted whole.
    fn pick_command(&mut self, c: &mut Cx, bot: &Id, x: &Command, first: Option<&str>) {
        let chat = self.cur.clone();
        self.draft(String::new());
        self.chat_mut(&chat).reply = None;
        self.hi = 0;
        let mut values: Vec<String> = x.params.iter().map(|p| p.start.clone()).collect();
        if let (Some(f), Some(p), Some(v)) = (first, x.params.first(), values.first_mut()) {
            let known = p.options.iter().find(|o| o.eq_ignore_ascii_case(f));
            match known {
                Some(o) => v.clone_from(o),
                None if p.kind != crate::model::Kind::Pick => f.clone_into(v),
                None => {}
            }
        }
        let typed =
            x.params.iter().position(|p| !matches!(p.kind, crate::model::Kind::Pick | crate::model::Kind::Switch));
        let form = Form {
            chat,
            bot: bot.clone(),
            command: x.clone(),
            values: values.clone(),
            focus: typed,
            hi: 0,
            done: false,
        };
        if x.params.is_empty() {
            self.run_command(&form);
        } else {
            let first = typed.or_else(|| values.iter().position(String::is_empty));
            c.focus(first.map_or_else(|| "form-send".to_owned(), |i| format!("form {i}")));
            // Typing replaces what the bot suggests.
            if let Some(i) = typed.filter(|i| values[*i] == x.params[*i].start && !values[*i].is_empty()) {
                c.ask(Ask::Select(format!("form {i}"), 0..values[i].len()));
            }
            self.form = Some(form);
        }
    }

    pub fn run_command(&mut self, f: &Form) {
        if self.net == Net::Off {
            self.toast(t!("You’re offline, so bots can’t answer"));
            return;
        }
        // What was left as it was isn't worth repeating. The bot knows its own defaults.
        let same = |p: &Param, v: &str| v.trim().is_empty() || (p.optional && p.start == v);
        let all = f.command.params.iter().zip(&f.values).filter(|(p, v)| !same(p, v));
        let values: Vec<(String, Filled)> = all.map(|(p, v)| (p.name.clone(), fill(p, v))).collect();
        let text = self.command_text(&f.chat, &f.command.name, &values);
        let cmd = Cmd::Command { chat: f.chat.clone(), bot: f.bot.clone(), name: f.command.name.clone(), values };
        if !self.send(cmd) {
            self.pretend(&f.chat, Msg { text, ..self.mine() });
        }
    }

    /// How a command reads in the chat.
    pub fn command_text(&self, chat: &str, name: &str, values: &[(String, Filled)]) -> String {
        let one = |(name, v): &(String, Filled)| {
            let s = said(self, chat, v);
            if s.parse::<i64>().is_ok() { format!("{} {s}", name.to_lowercase()) } else { s }
        };
        let words = values.iter().map(one).collect::<Vec<_>>().join(", ");
        format!("`/{name}`{}{words}", if words.is_empty() { "" } else { " " })
    }

    // ---- sending ----

    /// A message from you that is written now.
    pub(crate) fn mine(&self) -> Msg {
        Msg { who: ME.into(), at: self.clock, ..Msg::default() }
    }

    /// Adds a message without sending it anywhere.
    pub(crate) fn pretend(&mut self, chat: &Id, mut m: Msg) {
        self.made += 1;
        if m.id.is_empty() {
            m.id = format!("new{}", self.made).into();
        }
        let c = self.chat_mut(chat);
        c.new = None;
        c.msgs.push(m);
    }

    /// What a message to a chat has to wait for. In a room it waits only when nobody else is online to take it. A bot on
    /// another computer counts.
    pub fn waits(&self, chat: &Id) -> Option<Wait> {
        if let Some(u) = self.with(chat) {
            return (!self.up(&u) || self.person(&u).asked).then_some(Wait::Person(u));
        }
        if self.net == Net::Off {
            return Some(Wait::Net);
        }
        let r = self.room(chat)?;
        let mut others = r.members.iter().map(|(u, _)| u).filter(|u| &***u != ME).peekable();
        let any = others.peek().is_some();
        let here = |u: &Id| self.bots.iter().any(|b| b.id == *u && b.host.is_empty());
        (any && !others.any(|u| self.up(u) && !here(u))).then_some(Wait::Anyone)
    }

    pub fn post(&mut self, c: &mut Cx) {
        let id = self.cur.clone();
        let conv = self.chat(&id).cloned().unwrap_or_default();
        let text = if format::is_empty(&conv.draft) { "" } else { warble_core::bare(&conv.draft) }.to_owned();
        if text.is_empty() && conv.files.is_empty() {
            return;
        }
        if conv.files.is_empty()
            && !text.contains('\n')
            && let Some(rest) = text.strip_prefix('/')
        {
            // The longest name wins, so that `/poll start` isn't taken for `/poll`.
            let all = bots::commands(self, &id);
            let found = all.iter().filter_map(|(bot, x)| Some((bot, x, after(rest, &x.name)?)));
            if let Some((bot, x, first)) = found.max_by_key(|(_, x, _)| x.name.len()) {
                return self.pick_command(c, bot, x, Some(first).filter(|f| !f.is_empty()));
            }
        }
        let text = emoji::fill(&text, &self.own_emoji(&id));
        let files = conv.files.iter().map(|f| f.path.clone()).collect();
        let was = Unsent { draft: conv.draft.clone(), files: conv.files.clone(), reply: conv.reply.clone() };
        if !self.send(Cmd::Post { chat: id.clone(), text: text.clone(), re: conv.reply.clone(), files, was }) {
            let files = conv
                .files
                .iter()
                .map(|f| {
                    let x = File {
                        name: f.name.clone(),
                        size: f.size,
                        have: Have::Here,
                        picture: f.picture.clone(),
                        ..File::default()
                    };
                    if f.picture.is_some() { Att::Picture(x) } else { Att::File(x) }
                })
                .collect();
            let m = Msg { text, re: conv.reply.clone(), files, wait: self.waits(&id), ..self.mine() };
            self.pretend(&id, m);
        }
        let conv = self.chat_mut(&id);
        conv.files.clear();
        conv.reply = None;
        self.draft(String::new());
        self.caret = 0;
        self.sel = false;
        (self.far, self.below) = (0, 0);
        self.chat_mut(&id).missed = 0;
        self.newest(&id);
        c.focus("composer");
        c.ask(Ask::ScrollEnd("messages".into()));
    }

    /// Whether files that are dropped on a window can go into the message box. It isn't always there, and nothing goes
    /// into it while a dialog is in front.
    pub fn takes_files(&self, window: &str) -> bool {
        let form = self.form.as_ref().is_some_and(|f| f.chat == self.cur);
        window == "main" && self.view == View::App && self.dlg.is_none() && !form && !self.is_closed(&self.cur)
    }

    /// Adds files to the message box.
    pub fn attach(&mut self, id: &Id, files: Vec<Pending>) {
        if self.chat(id).is_some() || self.room(id).is_some() {
            self.chat_mut(id).files.extend(files);
        }
    }

    /// A browser gives a file another name until all of it is there. It can be sent, but it won't be of much use.
    pub fn half_there(&mut self, files: &[std::path::PathBuf]) {
        const ENDS: [&str; 4] = ["crdownload", "part", "partial", "opdownload"];
        let half = |f: &&std::path::PathBuf| {
            let end = f.extension().unwrap_or_default().to_string_lossy().to_lowercase();
            ENDS.contains(&&*end)
        };
        if let Some(f) = files.iter().find(half) {
            let name = f.file_name().unwrap_or_default().to_string_lossy();
            self.toast(t!("{name} is still being downloaded", name = name)).icon = Some("circle-alert");
        }
    }

    pub fn pick_files(&mut self, pictures: bool) {
        self.choose.push(Choose::Send(pictures));
    }

    // ---- a message that is there ----

    pub fn reply(&mut self, c: &mut Cx, chat: &Id, msg: &Id) {
        let conv = self.chat_mut(chat);
        (conv.reply, conv.edit) = (Some(msg.clone()), None);
        c.focus("composer");
    }

    pub fn edit_message(&mut self, c: &mut Cx, chat: &Id, msg: &Id) {
        let Some(text) = self.chat(chat).and_then(|x| x.msg(msg)).map(|m| m.text.clone()) else { return };
        let end = text.len();
        self.chat_mut(chat).edit = Some((msg.clone(), text));
        c.focus("edit");
        c.ask(Ask::Select("edit".into(), end..end));
    }

    /// What a room calls its own emoji.
    fn own_emoji(&self, chat: &str) -> Vec<String> {
        self.room(chat).map(|r| r.emoji.iter().map(|e| e.name.clone()).collect()).unwrap_or_default()
    }

    pub fn save_edit(&mut self, c: &mut Cx) {
        let chat = self.cur.clone();
        let Some((msg, was)) = self.chat_mut(&chat).edit.take() else { return };
        let text = emoji::fill(warble_core::bare(&was), &self.own_emoji(&chat));
        let long = text.chars().count();
        if long > TEXT {
            self.chat_mut(&chat).edit = Some((msg, was));
            self.toast(t!("One message can have {most} characters, and this has {long}.", most = TEXT, long = long))
                .bad = true;
            return c.focus("edit");
        }
        c.focus("composer");
        // Without its words, a message with a picture or a file is still one.
        let more = |m: &Msg| m.files.iter().any(|f| !matches!(f, Att::Link(_)));
        let blank = format::is_empty(&text);
        if blank && !self.chat(&chat).and_then(|c| c.msg(&msg)).is_some_and(more) {
            return self.ask(c, Dlg::DeleteMessage { chat, msg });
        }
        let text = if blank { String::new() } else { text };
        let Some(m) = self.chat_mut(&chat).msg_mut(&msg) else { return };
        if m.text != text {
            let new_link = crate::format::first_link(&m.text) != crate::format::first_link(&text);
            m.text.clone_from(&text);
            m.edited = true;
            self.send(Cmd::Edit { chat, msg, text, new_link });
        }
    }

    /// Messages were deleted. An answer to one becomes a message like any other, and what someone was making of one of
    /// their own isn't lost.
    pub fn on_gone(&mut self, gone: &[String]) {
        let is_gone = |id: &Id| gone.iter().any(|g| **g == **id);
        let (mut kept, mut answered) = (false, false);
        for (id, c) in &mut self.chats {
            answered |= c.reply.take_if(|r| is_gone(r)).is_some() && *id == self.cur;
            let Some((msg, text)) = c.edit.take_if(|(m, _)| is_gone(m)) else { continue };
            if !text.trim().is_empty() && c.msg(&msg).is_none_or(|m| m.text != text) {
                c.take_back(Unsent { draft: text, ..Unsent::default() });
                kept |= *id == self.cur;
            }
        }
        if kept {
            self.toast(t!("This message was deleted. What you wrote is in the message box now."));
        } else if answered {
            self.toast(t!("The message you were replying to was deleted"));
        }
    }

    pub fn stop_edit(&mut self, c: &mut Cx) {
        let chat = self.cur.clone();
        self.chat_mut(&chat).edit = None;
        c.focus("composer");
    }

    pub fn delete_message(&mut self, chat: &Id, msg: &Id) {
        self.chat_mut(chat).msgs.retain(|m| m.id != *msg);
        self.send(Cmd::Delete { chat: chat.clone(), msg: msg.clone() });
        self.shut();
    }

    pub fn react(&mut self, chat: &Id, msg: &Id, emoji: &str) {
        let Some(m) = self.chat_mut(chat).msg_mut(msg) else { return };
        let mut yes = true;
        match m.reactions.iter_mut().find(|(e, _)| e == emoji) {
            Some((_, l)) => {
                if l.iter().any(|u| &**u == ME) {
                    yes = false;
                    l.retain(|u| &**u != ME);
                } else {
                    l.push(ME.into());
                }
            }
            None => m.reactions.push((emoji.to_owned(), vec![ME.into()])),
        }
        m.reactions.retain(|(_, l)| !l.is_empty());
        if yes {
            self.used(emoji);
        }
        self.send(Cmd::React { chat: chat.clone(), msg: msg.clone(), emoji: emoji.to_owned(), yes });
    }

    /// Moves an emoji to the front of the ones you use.
    fn used(&mut self, e: &str) {
        self.often.retain(|x| x != e);
        self.often.insert(0, e.to_owned());
        self.often.truncate(emoji::OFTEN.len() * 2);
    }

    pub fn pick_emoji(&mut self, c: &mut Cx, to: &EmojiFor, e: &str) {
        self.menu = None;
        match to {
            EmojiFor::Message(chat, msg) => {
                let there = self
                    .chat(chat)
                    .and_then(|x| x.msg(msg))
                    .is_some_and(|m| m.reactions.iter().any(|(x, l)| x == e && l.iter().any(|u| &**u == ME)));
                if !there {
                    self.react(chat, msg, e);
                }
            }
            EmojiFor::Draft(chat) => {
                self.used(e);
                let text = self.chat(chat).map(|c| c.draft.clone()).unwrap_or_default();
                let at = self.caret.min(text.len());
                let at = (0..=at).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
                self.caret = at + e.len();
                self.draft(format!("{}{e}{}", &text[..at], &text[at..]));
                c.focus("composer");
                c.ask(Ask::Select("composer".into(), self.caret..self.caret));
            }
        }
    }

    pub fn emoji_groups(&self) -> Vec<(String, Vec<&'static str>)> {
        emoji::groups()
    }

    /// What you are called in a chat.
    pub fn own_names(&self, chat: &Id) -> Vec<String> {
        let nick = self.room(chat).map(|r| r.nick.clone()).filter(|n| !n.is_empty());
        let everyone = self.room(chat).map(|_| format::EVERYONE.to_owned());
        self.own_name().into_iter().chain(nick).chain(everyone).collect()
    }

    /// When something was said: just now, or the time.
    pub fn said(&self, at: i64) -> String {
        if (0..60_000).contains(&(self.clock - at)) { t!("Now") } else { when::clock(at) }
    }

    /// Opens a chat at one message and lights it up for a moment.
    pub fn jump(&mut self, c: &mut Cx, chat: &Id, msg: &Id) {
        if self.cur != *chat || self.view != View::App {
            self.go(chat);
        }
        let known = self.chat(chat).and_then(|x| x.msgs.iter().rev().position(|m| m.id == *msg));
        match known {
            Some(back) => {
                (self.seek, self.shown) = (None, self.shown.max(back + 40));
                self.hit = Some((msg.clone(), self.now + 2.2));
                c.ask(Ask::ScrollTo(format!("m-{msg}")));
                // Whoever has no mouse goes on from there, and a screen reader reads it.
                if c.keyboard {
                    self.asks.push(Ask::Focus(format!("m-{msg}"), false));
                }
            }
            None => {
                self.seek = Some((chat.clone(), Some(msg.clone())));
                self.seek_keys = c.keyboard;
                self.send(Cmd::Around { chat: chat.clone(), msg: msg.clone() });
            }
        }
    }

    /// The start of what is loaded came into view.
    pub fn older(&mut self, chat: &Id) -> bool {
        let shown = self.shown;
        let Some(c) = self.chats.get_mut(chat) else { return false };
        if shown < c.msgs.len() {
            // Only a few at a time, as all of them would take longer than one picture stays on the screen.
            self.shown += 24;
            return true;
        } else if c.more && !std::mem::replace(&mut c.asked, true) {
            self.send(Cmd::Older(chat.clone()));
        }
        false
    }

    /// The end of what is loaded came into view.
    pub fn newer(&mut self, chat: &Id) {
        if let Some(c) = self.chats.get_mut(chat)
            && c.later
            && !std::mem::replace(&mut c.asked, true)
        {
            self.send(Cmd::Newer(chat.clone()));
        }
    }

    /// Brings the newest messages back after a jump to earlier ones, and lets go of the many that were read before them.
    pub fn newest(&mut self, chat: &Id) {
        let Some(c) = self.chat(chat) else { return };
        if c.later {
            self.seek = Some((chat.clone(), None));
        } else if c.msgs.len() <= SHOWN {
            return;
        }
        self.shown = SHOWN;
        self.send(Cmd::Newest(chat.clone()));
    }

    /// What was loaded has come, so the chat can go to where it was meant to.
    pub fn arrive(&mut self, chat: &Id) {
        let Some((at, msg)) = self.seek.take_if(|(c, _)| c == chat) else { return };
        let Some(c) = self.chat(chat) else { return };
        match &msg {
            None if !c.later => self.asks.push(Ask::ScrollEnd("messages".into())),
            Some(m) if let Some(back) = c.msgs.iter().rev().position(|x| x.id == *m) => {
                self.shown = self.shown.max(back + 40);
                self.hit = Some((m.clone(), self.now + 2.2));
                self.asks.push(Ask::ScrollTo(format!("m-{m}")));
                if std::mem::take(&mut self.seek_keys) {
                    self.asks.push(Ask::Focus(format!("m-{m}"), false));
                }
            }
            _ => self.seek = Some((at, msg)),
        }
    }

    pub fn open_search(&mut self, c: &mut Cx, one: Option<Id>) {
        self.ask(c, Dlg::Search(Search { one, ..Search::default() }));
    }

    // ---- files and clips ----

    fn file_of(&self, chat: &Id, msg: &Id, at: usize) -> Option<&File> {
        file(self.chat(chat)?.msg(msg)?, at)
    }

    pub fn copy_picture(&mut self, chat: &Id, msg: &Id, at: usize) {
        if self.file_of(chat, msg, at).and_then(|f| f.picture.as_ref()).is_some() {
            self.send(Cmd::CopyPicture { chat: chat.clone(), msg: msg.clone(), at });
        }
    }

    pub fn save_file(&mut self, chat: &Id, msg: &Id, at: usize) {
        let Some(name) = self.file_of(chat, msg, at).map(|f| f.name.clone()) else { return };
        self.choose.push(Choose::Save { chat: chat.clone(), msg: msg.clone(), at, name });
    }

    pub fn get_file(&mut self, chat: &Id, msg: &Id, at: usize) {
        self.send(Cmd::GetFile { chat: chat.clone(), msg: msg.clone(), at });
    }

    pub fn stop_file(&mut self, chat: &Id, msg: &Id, at: usize) {
        self.send(Cmd::StopFile { chat: chat.clone(), msg: msg.clone(), at });
    }

    /// Opens a file with the app it belongs to. A program is never started from here: it only shows where it is.
    pub fn open_file(&mut self, chat: &Id, msg: &Id, at: usize) {
        let Some(name) = self.file_of(chat, msg, at).map(|f| f.name.clone()) else { return };
        let (chat, msg) = (chat.clone(), msg.clone());
        self.send(if opens(&name) { Cmd::OpenFile { chat, msg, at } } else { Cmd::ShowFile { chat, msg, at } });
    }

    pub fn show_file(&mut self, chat: &Id, msg: &Id, at: usize) {
        self.send(Cmd::ShowFile { chat: chat.clone(), msg: msg.clone(), at });
    }

    /// Starts a clip or a sound in the chat, or lets it wait where it is. A site's own player closes instead.
    pub fn play(&mut self, chat: &Id, msg: &Id, at: usize, on: bool) {
        let key = (msg.clone(), at);
        if on {
            let p = self.playing.entry(key).or_default();
            (p.chat, p.paused) = (chat.clone(), false);
        } else if self.tube.take_if(|t| t.key == key).is_some() {
            self.playing.remove(&key);
        } else if let Some(p) = self.playing.get_mut(&key) {
            p.paused = true;
        }
        self.send(Cmd::Play { chat: chat.clone(), msg: msg.clone(), at, on });
    }

    /// Goes on somewhere else in what is playing.
    pub fn seek(&mut self, msg: &Id, at: usize, to: f64) {
        let now = self.now;
        if let Some(p) = self.playing.get_mut(&(msg.clone(), at)) {
            (p.at, p.jump) = (to, Some((to, now)));
        }
    }

    // ---- requests from people who have your link ----

    pub fn refuse(&mut self, who: &Id) {
        self.request = None;
        self.requests.retain(|u| u != who);
        self.send(Cmd::Request { who: who.clone(), yes: false });
        if &*self.cur == "req" {
            let to = if self.requests.is_empty() { self.home() } else { "req".into() };
            self.go(&to);
        }
        self.toast(t!("Request deleted"));
    }

    pub fn accept(&mut self, who: &Id) {
        self.request = None;
        self.requests.retain(|u| u != who);
        self.send(Cmd::Request { who: who.clone(), yes: true });
        self.dm(who);
    }

    /// Whether you share a room with someone or have them in your direct messages.
    pub fn knows(&self, who: &Id) -> bool {
        self.dms.contains(who) || self.rooms.iter().any(|(_, r)| r.out.is_none() && r.role(who).is_some())
    }

    /// The same, or you have written to each other.
    pub fn met(&self, who: &Id) -> bool {
        self.knows(who) || self.chat(&dm(who)).is_some_and(Chat::has_words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_split() {
        let (a, b) = ("é".repeat(10), "log\n".repeat(20_000));
        assert_eq!(split_long(&a, &format!("{a}{b}")), (a.clone(), b.clone()));
        assert_eq!(split_long("xy", &format!("x{b}y")), ("xy".into(), b.clone()));
        assert_eq!(split_long("", &b), (String::new(), b.clone()));
        // It got there a little at a time.
        assert_eq!(split_long(&b, &format!("{b}a")), (String::new(), format!("{b}a")));
        assert_eq!(split_long(&format!("a{b}"), &b), (String::new(), b));
    }

    #[test]
    fn names_of_more_than_one_word() {
        assert_eq!(after("poll end", "poll end"), Some(""));
        assert_eq!(after("Poll Start  Chess or Go? ", "poll start"), Some("Chess or Go?"));
        assert_eq!(after("poll start now", "poll"), Some("start now"));
        assert_eq!(after("polls", "poll"), None);
        assert_eq!(after("pol", "poll"), None);
        assert_eq!(after("é", "p"), None);
    }
}
