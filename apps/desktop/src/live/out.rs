// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the screens ask for, handed on to the core or the system.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use warble_core::api::{self, Attach, Have, Opens, Pick, Put, Tell};
use warble_core::{Cmd as Do, Reader, bots};
use warble_media::{Opener, STILL, What};
use warble_sync::log::{FileKind, FileRef, Given};
use warble_sync::members::Role as CoreRole;
use warble_ui::{Ask, Cx};

use super::ids::hex;
use super::pictures::{Key, Pictures, Plain, Sealed, Size, shown};
use super::{Join, Live, Wake, forget_pasted, pasted_file};
use crate::app::{App, Choose, act};
use crate::cmd::{BotSet, Cmd, Picked, RoomSet};
use crate::dialog::Dlg;
use crate::model::{Filled, Id, Notify, Pending, Portrait, Role, Unsent};
use crate::os::update::Stop;
use crate::os::{self, Chosen, Want};
use crate::view::chat::has_picture;
use crate::view::settings::LATEST;
use crate::{t, when};

/// What happens to a file once it is here.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    Open,
    Show,
    /// It plays in this message, at this place.
    Play(Id, usize),
}

/// This many files go into a message box at once, at most, and this many of them are looked at before they show up there.
const FILES: usize = 500;
const SOME: usize = 20;
/// How many pixels a side of a face, an icon or an emoji has.
const FACE: u32 = 256;

/// Makes what someone picked ready for the core. A picture is made small, and nothing else in its file goes along.
pub fn pick(o: &Opener, p: &Picked) -> Pick {
    match p {
        Picked::Letter => Pick::Letter,
        Picked::Preset(n) => Pick::Preset((*n).to_owned()),
        Picked::Same => Pick::Same,
        Picked::File(p) => match Plain::open(p).ok().and_then(|f| o.shrink(&f, FACE).ok()) {
            Some(png) => Pick::Data(png),
            None => Pick::Same,
        },
    }
}

fn kind(w: What) -> FileKind {
    match w {
        What::Other => FileKind::Other,
        What::Picture { width, height, .. } => FileKind::Picture { w: width, h: height },
        What::Sound { ms } => FileKind::Sound { ms },
        What::Clip { width, height, ms, still } => FileKind::Clip { w: width, h: height, ms, still },
    }
}

/// The place of a file in the message box, until it is known what is in it.
fn place(path: &Path) -> Pending {
    Pending { name: name_of(path), path: path.to_owned(), opening: true, ..Pending::default() }
}

/// How long the window waits to hear which of the things that someone adds are files.
const SOON: Duration = Duration::from_millis(100);

/// Keeps the files, and says whether there were folders.
fn sort_out(mut all: Vec<PathBuf>) -> (Vec<PathBuf>, bool) {
    let folders = all.iter().any(|f| f.is_dir());
    all.retain(|f| f.is_file());
    (all, folders)
}

fn in_box(a: &App, chat: &Id, file: &Path) -> bool {
    a.chat(chat).is_some_and(|c| c.files.iter().any(|f| f.path == file))
}

/// A message that waits for its files.
pub struct Held {
    chat: Id,
    text: String,
    re: Option<warble_crypto::Hash>,
    files: Vec<PathBuf>,
    was: Unsent,
}

/// The small picture that goes along with a clip.
fn still_of(k: &FileKind) -> &[u8] {
    if let FileKind::Clip { still, .. } = k { still } else { &[] }
}

/// The stills of several clips share the room that a message has for them.
fn lighten(o: &Opener, kinds: &mut [FileKind]) {
    if kinds.iter().map(|k| still_of(k).len()).sum::<usize>() <= STILL {
        return;
    }
    let each = STILL / kinds.iter().filter(|k| !still_of(k).is_empty()).count();
    for k in kinds {
        if let FileKind::Clip { still, .. } = k
            && still.len() > each
        {
            *still = o.still(&*still, 640, each).unwrap_or_default();
        }
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

impl Live {
    /// Makes a picture ready on another thread, and then sends what it is for.
    fn with_pick(&self, p: Picked, then: impl FnOnce(Pick) -> Do + Send + 'static) {
        if !matches!(p, Picked::File(_)) {
            return self.send(then(pick(&self.pictures.opener, &p)));
        }
        let (core, opener) = (self.core.clone(), self.pictures.opener.clone());
        self.away(move || pick(&opener, &p), move |_, _, p| core.send(then(p)));
    }

    /// The file at one place of a message, and where it is.
    pub fn file_ref(&self, chat: &Id, msg: &Id, at: usize) -> Option<(warble_crypto::Hash, FileRef, Have)> {
        let h = self.ids.hash(msg)?;
        let of = self.views.chats.get(chat).and_then(|v| v.msgs.iter().find(|m| m.id == h));
        let (f, have) = of?.files.get(at)?;
        Some((self.ids.hash(chat)?, f.clone(), *have))
    }

    /// Gets a file and does something with it when it has come.
    pub fn when_here(&mut self, chat: &Id, f: &FileRef, then: Then) {
        self.opening.insert(f.id, (chat.clone(), f.clone(), then));
        if let Some(chat) = self.ids.hash(chat) {
            self.send(Do::GetFile { chat, file: f.id });
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn act(&mut self, a: &mut App, x: Cmd) {
        let ids = self.ids.clone();
        let h = |i: &Id| ids.hash(i);
        match x {
            // ---- the app itself ----
            Cmd::Prefs => self.settle(a),
            Cmd::Restart => {
                let place = a.voice.as_ref().map(|v| (v.room.to_string(), v.side.to_string(), a.clock));
                let args = if a.hidden { vec!["--quiet".into()] } else { vec![] };
                if let Err(why) = self.system.install(args) {
                    let t = a.toast(crate::view::settings::no_update(why, t!("The update couldn’t be installed")));
                    (t.icon, t.bad) = (Some("circle-alert"), true);
                    if why == Stop::Shut {
                        t.button = Some((t!("Download it"), act(|a, c| a.browse(c, LATEST))));
                    }
                } else {
                    self.kept.rejoin = place;
                    a.leave();
                    a.quit = true;
                }
            }
            Cmd::CheckUpdates => self.system.check_updates(),
            Cmd::FixClock => self.send(Do::TrustFriends(true)),
            Cmd::OpenSystemSettings(which) => os::open_settings(which),
            // One that is still being written is deleted as soon as it is there.
            Cmd::Unattach(p) if self.writing.contains(&p) => {}
            Cmd::Unattach(p) => forget_pasted(&self.dir, &p),
            Cmd::AttachText(chat, t) => self.add_text(a, chat, t),
            Cmd::AddWord(w) => self.add_word(w),
            Cmd::InstallTalkHelper => self.system.install_helper(),
            Cmd::RemoveTalkHelper => self.system.remove_helper(),
            Cmd::OpenDeskKeys => self.system.open_keys(),
            Cmd::AskKeys => self.system.ask_keys(),
            Cmd::Hide => {
                if !self.kept.said_hidden {
                    self.kept.said_hidden = true;
                    self.kept.dirty = true;
                    self.system.say_hidden(a.voice.is_some() || a.call.is_some());
                }
            }

            // ---- who you are ----
            Cmd::Finish { name, face } => self.with_pick(face, |face| Do::Finish { name, face }),
            Cmd::Settled => {
                (self.kept.linked, self.kept.dirty) = (false, true);
                self.follow_login(a);
            }
            Cmd::Name(n) => self.send(Do::Name(n)),
            Cmd::Face(p) => self.with_pick(p, Do::Face),
            Cmd::Seed => {
                self.system.find_lock();
                self.send(Do::Words);
            }
            Cmd::SeedSaved(pass) => self.send(Do::WordsSaved(pass.map(Opens::Passphrase))),
            // The system keeps a key of its own for it, and only gives it out to you.
            Cmd::SeedLocked => self.system.make_lock(|l, a, key| {
                if let Some(key) = key {
                    l.send(Do::WordsSaved(Some(Opens::System(key))));
                    a.done_recovery();
                } else {
                    a.lock_failed = true;
                }
            }),
            Cmd::Unlock(what) => {
                if self.safe == api::Safe::Passphrase {
                    self.send(Do::Unlock(Opens::Passphrase(what)));
                } else if self.safe == api::Safe::System {
                    self.system.ask_who(&what);
                } else {
                    // Nothing is locked yet, or it was turned down.
                    a.wishes.push(crate::app::act(|a, c| a.unlocked(c, true)));
                }
            }
            Cmd::Recover(w) => {
                self.said.file = false;
                self.send(Do::Recover(w));
            }
            Cmd::LinkHere(w) => self.send(Do::LinkHere(w.to_string())),
            Cmd::LinkOther => {
                a.link_words = Default::default();
                self.send(Do::LinkOther);
            }
            Cmd::LinkDigits(d) => self.send(Do::LinkDigits(d)),
            Cmd::StopLinking => self.send(Do::StopLinking),
            Cmd::KeepDevice(d) => self.on(h(&d), Do::KeepDevice),
            Cmd::RemoveDevice(d) => self.on(h(&d), Do::RemoveDevice),
            Cmd::NewAddress => self.send(Do::NewAddress),
            Cmd::NewIdentity(w) => {
                self.renewing = true;
                self.send(Do::NewIdentity(w));
            }
            Cmd::Export { path, history, pass } => {
                a.toasts.retain(|t| t.icon != Some("hard-drive"));
                let t = a.toast(t!("Making the backup"));
                (t.icon, t.until) = (Some("hard-drive"), None);
                self.send(Do::Export { path, history, pass });
            }
            Cmd::Restore { path, secret } => {
                (self.said.file, a.opening) = (true, true);
                self.send(Do::Restore { path, secret });
            }
            Cmd::Weigh => self.send(Do::Weigh),

            // ---- rooms ----
            Cmd::MakeRoom { name, icon } => {
                // It opens as soon as it is there.
                self.making = true;
                self.with_pick(icon, |icon| Do::MakeRoom { name, icon });
            }
            Cmd::ReadInvite(l) => {
                self.reading.clone_from(&l);
                self.send(Do::ReadInvite(l));
            }
            Cmd::HoldInvite(l) => self.send(Do::HoldInvite(l)),
            Cmd::Join { link, name, face } => {
                let other = name != a.name(crate::model::ME);
                let there = other.then(|| name.clone());
                let nick = (other || !matches!(face, Picked::Same) && a.my_face.picked() != face)
                    .then(|| (if other { name } else { String::new() }, face));
                if let Some((_, i)) = self.opened.take().filter(|(l, _)| *l == link) {
                    self.joins.insert(i.room, Join { name: i.name, nick });
                }
                self.send(Do::Join { link, name: there });
            }
            Cmd::LookIn(link) => {
                self.opened = None;
                self.send(Do::LookIn(link));
            }
            Cmd::StopJoining(room) => {
                let Some(room) = h(&room) else { return };
                self.joins.remove(&room);
                self.send(Do::StopJoining(room));
            }
            Cmd::LeaveRoom { room, delete } => {
                self.going.extend(h(&room).filter(|_| delete).map(|r| (r, Instant::now())));
                self.on(h(&room), |room| Do::LeaveRoom { room, delete });
            }
            Cmd::DeleteRoom(r) => {
                self.going.extend(h(&r).map(|r| (r, Instant::now())));
                self.on(h(&r), Do::DeleteRoom);
            }
            Cmd::Room { room, what } => {
                let Some(room) = h(&room) else { return };
                let what = match what {
                    RoomSet::Icon(p) => {
                        return self.with_pick(p, move |p| Do::Room { room, what: api::RoomSet::Icon(p) });
                    }
                    RoomSet::Name(n) => api::RoomSet::Name(n),
                    RoomSet::Rate(n) => api::RoomSet::Rate(n),
                    RoomSet::Relays(y) => api::RoomSet::Relays(y),
                    RoomSet::Relay(r) => api::RoomSet::Relay(r),
                    RoomSet::History(y) => api::RoomSet::History(y),
                    RoomSet::Limit(n) => api::RoomSet::Limit(n),
                    RoomSet::Approve(y) => api::RoomSet::Approve(y),
                };
                self.send(Do::Room { room, what });
            }
            Cmd::Nick { room, name, face } => {
                let Some(room) = h(&room) else { return };
                self.with_pick(face.unwrap_or(Picked::Letter), move |face| Do::Nick { room, name, face });
            }
            Cmd::Notify { room, what } => {
                let what = match what {
                    Notify::All => Tell::All,
                    Notify::Mentions => Tell::Mentions,
                    Notify::Nothing => Tell::Nothing,
                };
                self.on(h(&room), |room| Do::Notify { room, what });
            }
            Cmd::SetRole { room, who, role } => {
                let role = match role {
                    Role::Member => CoreRole::Member,
                    Role::Admin => CoreRole::Admin,
                    Role::Owner => CoreRole::Owner,
                };
                self.on(h(&room).zip(h(&who)), |(room, who)| Do::SetRole { room, who, role });
            }
            Cmd::HandOver { room, who, words } => {
                self.on(h(&room).zip(h(&who)), |(room, who)| Do::HandOver { room, who, words });
            }
            Cmd::TakeOver { room, yes } => self.on(h(&room), |room| Do::TakeOver { room, yes }),
            Cmd::Invite { room, history } => {
                let key = (room.clone(), history);
                // One that got no answer doesn't stand in the way of the next one.
                let asked = self.invites.get(&key).is_some_and(|t| t.elapsed() < Duration::from_secs(10));
                if !asked && !a.invite_links.contains_key(&key) {
                    self.invites.insert(key, Instant::now());
                    self.on(h(&room), |room| Do::Invite { room, history });
                }
            }
            // Both come with the room by themselves.
            Cmd::TurnOff { room, invite } => {
                self.on(h(&room).zip(h(&invite)), |(room, invite)| Do::TurnOff { room, invite });
            }
            Cmd::LetIn { room, who, yes } => {
                self.on(h(&room).zip(h(&who)), |(room, who)| Do::LetIn { room, who, yes });
            }
            Cmd::Remove { room, who, since } => {
                let who = ids.hashes(&who);
                self.on(h(&room), |room| Do::Remove { room, who, since });
            }
            Cmd::ShareHistory { room, who } => {
                self.on(h(&room).zip(h(&who)), |(room, who)| Do::ShareHistory { room, who, from: 0 });
            }
            Cmd::MoveRoomOn { room } => {
                // Whoever still runs an old Warble is left behind, and can come back with an update and an invite.
                let old = a.chat(&room).and_then(|c| c.old.clone());
                self.on(h(&room), |room| Do::MoveOn { room, without: old.and_then(|o| ids.hash(&o)) });
            }
            Cmd::AddEmoji { room, name, picture } => {
                let Some(room) = h(&room) else { return };
                self.with_pick(Picked::File(picture), move |p| Do::AddEmoji {
                    room,
                    name,
                    png: if let Pick::Data(b) = p { b } else { vec![] },
                });
            }
            Cmd::RestoreEmoji { room, name } => self.on(h(&room), |room| Do::RestoreEmoji { room, name }),
            Cmd::DeleteEmoji { room, name } => self.on(h(&room), |room| Do::DeleteEmoji { room, name }),
            Cmd::TestRelay(url) => self.send(Do::TestRelay(url)),

            // ---- people ----
            Cmd::MyLink => self.send(Do::MyLink),
            Cmd::NewDmLink => self.send(Do::NewDmLink),
            Cmd::Knock(l) => {
                self.reading.clone_from(&l);
                self.send(Do::ReadDmLink(l));
            }
            Cmd::Request { who, yes } => self.on(h(&who), |who| Do::Request { who, yes }),
            Cmd::Block { who, yes } => self.on(h(&who), |who| Do::Block { who, yes }),
            Cmd::SafetyNumber(u) => self.on(h(&u), Do::SafetyNumber),
            Cmd::Verified { who, yes } => self.on(h(&who), |who| Do::Verified { who, yes }),
            Cmd::SameName(u) => self.on(h(&u), Do::SameName),
            Cmd::StreamVolume { who, percent } => self.on(h(&who), |who| Do::StreamVolume { who, percent }),
            Cmd::Volume { who, percent } => self.on(h(&who), |who| Do::Volume { who, percent }),
            Cmd::Hush { who, yes } => self.on(h(&who), |who| Do::Hush { who, yes }),
            Cmd::QuietBot { who, yes } => self.on(h(&who), |who| Do::QuietBot { who, yes }),
            Cmd::HoldMessages(u) => self.send(Do::HoldMessages(u.and_then(|u| h(&u)))),

            // ---- messages ----
            Cmd::Post { chat, text, re, files, was } => {
                self.post(a, &chat, text, re.and_then(|r| h(&r)), files, was);
            }
            Cmd::Edit { chat, msg, text, new_link } => {
                let Some((chat, msg)) = h(&chat).zip(h(&msg)) else { return };
                self.send(Do::Edit { chat, msg, text: text.clone() });
                if new_link {
                    self.show_link(a, chat, msg, &text);
                }
            }
            Cmd::Delete { chat, msg } => self.on(h(&chat).zip(h(&msg)), |(chat, msg)| Do::Delete { chat, msg }),
            Cmd::React { chat, msg, emoji, yes } => {
                self.on(h(&chat).zip(h(&msg)), |(chat, msg)| Do::React { chat, msg, emoji, yes });
            }
            Cmd::Older(chat) => self.on(h(&chat), Do::Older),
            Cmd::Newer(chat) => self.on(h(&chat), Do::Newer),
            Cmd::Newest(chat) => self.on(h(&chat), Do::Newest),
            Cmd::Around { chat, msg } => self.on(h(&chat).zip(h(&msg)), |(chat, msg)| Do::Around { chat, msg }),
            Cmd::Search { text, chat } => {
                if text.trim().is_empty() {
                    a.found.clear();
                } else {
                    self.send(Do::Search { text, chat: chat.and_then(|i| h(&i)) });
                }
            }
            Cmd::StopFile { chat, msg, at } => {
                if let Some((_, f, _)) = self.file_ref(&chat, &msg, at) {
                    self.send(Do::StopFile(f.id));
                }
            }
            Cmd::GetFile { chat, msg, at } => {
                if let Some((chat, f, have)) = self.file_ref(&chat, &msg, at) {
                    if have == Have::Here {
                        // It is here, but so large that someone has to ask for it.
                        self.pictures.again(&f, Size::Chat);
                    } else {
                        self.send(Do::GetFile { chat, file: f.id });
                    }
                }
            }
            Cmd::OpenFile { chat, msg, at } => self.open_or_show(a, &chat, &msg, at, Then::Open),
            Cmd::ShowFile { chat, msg, at } => self.open_or_show(a, &chat, &msg, at, Then::Show),
            Cmd::SaveFile { chat, msg, at, to } => {
                if let Some((chat, f, have)) = self.file_ref(&chat, &msg, at) {
                    if have == Have::Nowhere {
                        let l = t!(
                            "Nobody who has {name} is online right now. It’s saved as soon as someone is.",
                            name = f.name
                        );
                        a.toast(l).icon = Some("clock");
                    }
                    self.send(Do::SaveFile { chat, file: f.id, to });
                }
            }
            Cmd::CopyPicture { chat, msg, at } => {
                let Some((_, f, _)) = self.file_ref(&chat, &msg, at) else { return };
                // The one in the chat is only as large as it is shown there.
                let (dir, wake) = (self.core.dir().to_owned(), self.wake.clone());
                self.pictures.run(move |o| {
                    let all = Reader::open(&dir, &f).ok().and_then(|r| o.look(&Sealed(r), (3840, 2160), true).ok());
                    wake.wake(Wake::Do(Box::new(move |_, a| match all.and_then(shown) {
                        Some(p) => {
                            a.asks.push(Ask::CopyPicture(p));
                            a.toast(t!("Copied")).icon = Some("check");
                        }
                        None => {
                            a.fault(t!("That picture can’t be opened"));
                        }
                    })));
                });
            }
            Cmd::Play { chat, msg, at, on } => self.play_clip(a, &chat, &msg, at, on),
            Cmd::ClearSpace { by, what } => {
                let of = self.used.iter().filter(|f| self.part(by, f) == what && !self.is_mine(f));
                let of: Vec<[u8; 32]> = of.map(|f| f.file.id).collect();
                for id in of {
                    self.send(Do::ClearFile(id));
                }
            }

            // ---- voice and streams ----
            Cmd::Move { room, who, side } => {
                self.on(h(&room).zip(h(&who)), |(room, who)| Do::Move { room, who, side: side.to_string() });
            }
            Cmd::RenameSide { room, side, name } => {
                if let Some(v) = self.said.voice.as_mut().filter(|v| v.room == room && v.side == side) {
                    v.side = name.as_str().into();
                }
                self.on(h(&room), |room| Do::RenameSide { room, side: side.to_string(), name });
            }
            Cmd::PickUp { who, yes } => {
                if yes {
                    (self.said.voice, self.said.call) = (None, Some(who.clone()));
                    (self.said.in_call, self.said.asked_at) = (None, a.now);
                }
                self.ring(a, false);
                self.system.call(a, &who, false);
                self.on(h(&who), |who| Do::PickUp { who, yes });
            }
            Cmd::MicTest(on) => {
                if let Some(v) = &self.voice {
                    v.test(on);
                }
            }
            Cmd::Sources => self.find_sources(),
            Cmd::Share { source, sound, quality } => self.start_share(a, source, sound, &quality),
            Cmd::ShareSet { sound, quality } => self.set_share(sound, &quality),
            Cmd::StopShare => self.stop_share(),
            Cmd::Loud { who, volume } => {
                if let (Some(p), Some(h)) = (&self.phone, h(&who)) {
                    p.set_loud(&h, volume);
                }
            }
            Cmd::Camera(on) => {
                self.camera = on.then(|| os::Camera::start(self.wake.clone()));
                a.no_camera = None;
                a.camera = self.camera.as_ref().map(os::Camera::video);
            }

            // ---- bots ----
            Cmd::Vote { chat, msg, choice } => {
                let choice = choice.map(|c| c as u32);
                self.on(h(&chat).zip(h(&msg)), |(chat, msg)| Do::Answer { chat, msg, choice, values: vec![] });
            }
            Cmd::Answer { chat, msg, values } => {
                self.on(h(&chat).zip(h(&msg)), |(chat, msg)| Do::Answer {
                    chat,
                    msg,
                    choice: None,
                    values: values.into_iter().map(|v| self.put(v)).collect(),
                });
            }
            Cmd::Command { chat, bot, name, values } => {
                self.on(h(&chat).zip(h(&bot)), |(chat, bot)| {
                    let values = values.into_iter().map(|(n, v)| (n, self.put(v))).collect();
                    Do::Command { chat, bot, name, values }
                });
            }
            Cmd::Typing { chat, bot, command, param, text } => {
                self.on(h(&chat).zip(h(&bot)), |(chat, bot)| {
                    Do::Bots(bots::Do::Typing { chat, bot, command, param, text })
                });
            }
            Cmd::NewBot { name, language } => self.send(Do::Bots(bots::Do::New { name, language })),
            Cmd::BotCode { name, rooms } => {
                self.send(Do::Bots(bots::Do::Code { name, rooms: ids.hashes(&rooms) }));
            }
            Cmd::AllowBot(yes) => {
                self.allowed = yes;
                self.send(Do::Bots(bots::Do::Allow(yes)));
            }
            Cmd::Bot { id, what } => {
                let Some(id) = self.bots.get(&id).cloned() else { return };
                self.send(Do::Bots(match what {
                    BotSet::On(on) => bots::Do::On { id, on },
                    BotSet::Start(r) => bots::Do::Start { id, rooms: ids.hashes(&r) },
                    BotSet::Rooms(r) => bots::Do::Rooms { id, rooms: ids.hashes(&r) },
                    BotSet::Name(name) => bots::Do::Name { id, name },
                    BotSet::Remove => bots::Do::Remove(id),
                }));
            }
            Cmd::OpenBotsFolder(id) => {
                let dir = os::bots_folder(&self.kept);
                let _ = std::fs::create_dir_all(&dir);
                let one = id.and_then(|i| self.bots.get(&i)).map(|f| dir.join(f)).filter(|d| d.is_dir());
                os::open_folder(&one.unwrap_or(dir));
            }
            // The code it takes is what signs this person out, so that nothing is lost before there is one.
            Cmd::RunBot(code) => self.send(Do::RunBot(code.to_string())),
            Cmd::StopBeingBot => self.send(Do::Bots(bots::Do::Quit)),
        }
    }

    /// Sends something about people and rooms that are known.
    fn on<T>(&self, of: Option<T>, what: impl FnOnce(T) -> Do) {
        match of {
            Some(x) => self.send(what(x)),
            None => log::warn!("something was asked about someone who isn't known"),
        }
    }

    // ---- sending ----

    fn post(
        &mut self,
        a: &mut App,
        chat: &Id,
        text: String,
        re: Option<warble_crypto::Hash>,
        files: Vec<PathBuf>,
        was: Unsent,
    ) {
        if let Some(u) = a.with(chat)
            && let Some(link) = self.strangers.remove(&u)
        {
            // The first message to someone goes out with the link, and they decide whether to take it.
            if !files.is_empty() {
                a.toast(t!("Files can be sent once {name} accepts", name = a.name(&u)));
            }
            if text.trim().is_empty() {
                self.strangers.insert(u, link);
            } else {
                self.send(Do::Knock { link, text });
            }
            return;
        }
        if files.iter().any(|f| self.writing.contains(f)) || self.held.iter().any(|h| h.chat == *chat) {
            return self.held.push(Held { chat: chat.clone(), text, re, files, was });
        }
        let Some(h) = self.ids.hash(chat) else { return };
        self.said.drafts.insert(chat.clone(), (String::new(), None));
        let post = self.posts.add(was);
        let known: Vec<Option<FileKind>> = files.iter().map(|f| self.probed.remove(f)).collect();
        if known.iter().all(|k| k.as_ref().is_some_and(|k| still_of(k).is_empty())) {
            let kinds = files.into_iter().zip(known.into_iter().flatten());
            let files = kinds.map(|(path, kind)| Attach { name: name_of(&path), path, kind }).collect();
            return self.send(Do::Say { chat: h, text, re, files, post });
        }
        let (opener, core) = (self.pictures.opener.clone(), self.core.clone());
        self.away(
            move || {
                let kinds = known.into_iter().zip(&files);
                let mut kinds: Vec<_> = kinds
                    .map(|(k, f)| k.unwrap_or_else(|| kind(Pictures::probe(&opener, f).unwrap_or_default())))
                    .collect();
                lighten(&opener, &mut kinds);
                let all = files.into_iter().zip(kinds);
                all.map(|(path, kind)| Attach { name: name_of(&path), path, kind }).collect::<Vec<_>>()
            },
            move |_, _, files| core.send(Do::Say { chat: h, text, re, files, post }),
        );
    }

    /// What someone filled in for a bot.
    fn put(&self, v: Filled) -> Put {
        Put::Is(match v {
            Filled::Text(s) => Given::Text(s),
            Filled::Time(t) => Given::Time(t),
            Filled::Person(p) => self.ids.hash(&p).map_or_else(|| Given::Text(String::new()), Given::Person),
            Filled::File(path) => {
                let name = name_of(&path);
                return Put::File(Attach { path, name, kind: FileKind::Other });
            }
        })
    }

    /// Puts files into the message box. They have their places there at once, so that nothing stays behind when someone
    /// sends right away, and show their small pictures as soon as those are there.
    pub fn add_files(&mut self, a: &mut App, files: Vec<PathBuf>) {
        let (tell, told) = std::sync::mpsc::channel();
        let look = files.clone();
        std::thread::spawn(move || tell.send(sort_out(look)));
        // A network drive may take many seconds to say what is a file, and the window doesn't wait for that.
        if let Ok((files, folders)) = told.recv_timeout(SOON) {
            return self.take_files(a, files, folders);
        }
        let (to, all) = (a.cur.clone(), files.clone());
        self.take_files(a, files, false);
        self.away(
            move || told.recv().unwrap_or_default(),
            move |_, a, (good, folders)| {
                if folders {
                    a.toast(t!("Folders can’t be sent, only files"));
                }
                if a.chat(&to).is_some() {
                    a.chat_mut(&to).files.retain(|f| !all.contains(&f.path) || good.contains(&f.path));
                }
            },
        );
    }

    fn take_files(&mut self, a: &mut App, mut files: Vec<PathBuf>, folders: bool) {
        if folders {
            a.toast(t!("Folders can’t be sent, only files"));
        }
        if files.len() > FILES {
            a.toast(t!("Only the first {n} files were added", n = FILES));
            files.truncate(FILES);
        }
        a.asks.push(Ask::Focus("composer".into(), false));
        a.half_there(&files);
        let to = a.cur.clone();
        a.attach(&to, files.iter().map(|f| place(f)).collect());
        self.open_files(a, files, &to);
    }

    /// Opening many pictures takes a while, so they show up a few at a time.
    fn open_files(&mut self, a: &App, mut files: Vec<PathBuf>, to: &Id) {
        // Whatever was sent or taken out meanwhile needs no small picture any more.
        files.retain(|f| in_box(a, to, f));
        if files.is_empty() {
            return;
        }
        let edge = if files.len() > 50 { 250 } else { 480 };
        let rest = files.split_off(files.len().min(SOME));
        let (opener, to) = (self.pictures.opener.clone(), to.clone());
        self.away(
            move || {
                let mut out = vec![];
                for path in files {
                    let size = path.metadata().map_or(0, |m| m.len());
                    let k = Pictures::probe(&opener, &path).map(kind);
                    let picture = match k.as_ref().unwrap_or(&FileKind::Other) {
                        FileKind::Picture { .. } => {
                            let f = Plain::open(&path).ok();
                            f.and_then(|f| opener.look(&f, (edge, edge), true).ok()).and_then(super::pictures::shown)
                        }
                        FileKind::Clip { still, .. } => {
                            opener.look(still, (edge, edge), false).ok().and_then(super::pictures::shown)
                        }
                        _ => None,
                    };
                    out.push((Pending { size, picture, opening: false, ..place(&path) }, k));
                }
                out
            },
            move |l, a, files| {
                let mut plain = false;
                for (p, k) in files {
                    if !in_box(a, &to, &p.path) {
                        continue;
                    }
                    a.chat_mut(&to).opened(&p);
                    match k {
                        Some(k) => _ = l.probed.insert(p.path, k),
                        // It is looked at again when it is sent.
                        None => plain |= has_picture(&p.name),
                    }
                }
                let sorry = t!("Pictures and videos can’t be opened right now, so they may go out as plain files");
                if plain && a.toasts.iter().all(|t| t.text != sorry) {
                    a.toast(sorry);
                }
                l.open_files(a, rest, &to);
            },
        );
    }

    /// Writes something that was pasted into a file. A message that is sent before it is there waits for it.
    fn make(
        &mut self,
        a: &mut App,
        chat: Id,
        name: &str,
        write: impl FnOnce(&Path) -> Result<(), String> + Send + 'static,
        failed: impl FnOnce(&mut App, &Id) + Send + 'static,
    ) {
        let path = pasted_file(&self.dir, name);
        a.attach(&chat, vec![place(&path)]);
        self.writing.insert(path.clone());
        let file = path.clone();
        self.away(
            move || {
                std::fs::create_dir_all(file.parent().unwrap_or(&file)).map_err(|e| e.to_string())?;
                write(&file)
            },
            move |l, a, r| {
                l.writing.remove(&path);
                let waits = l.held.iter().position(|h| h.files.contains(&path));
                if let Err(e) = r {
                    log::warn!("something that was pasted couldn't be kept as a file: {e}");
                    if let Some(i) = waits {
                        let h = l.held.remove(i);
                        l.take_back(a, &h.chat, h.was);
                    }
                    if in_box(a, &chat, &path) {
                        a.chat_mut(&chat).files.retain(|f| f.path != path);
                    }
                    forget_pasted(&l.dir, &path);
                    failed(a, &chat);
                } else if waits.is_none() && !in_box(a, &chat, &path) {
                    forget_pasted(&l.dir, &path);
                }
                l.open_files(a, vec![path], &chat);
                for h in std::mem::take(&mut l.held) {
                    l.post(a, &h.chat, h.text, h.re, h.files, h.was);
                }
            },
        );
    }

    /// Puts something that couldn't be said back into the message box.
    pub fn take_back(&mut self, a: &mut App, chat: &Id, was: Unsent) {
        let files = was.files.iter().filter(|f| f.opening && !self.writing.contains(&f.path));
        let files = files.map(|f| f.path.clone()).collect();
        a.chat_mut(chat).take_back(was);
        self.open_files(a, files, chat);
    }

    /// A long text becomes a file, too. If that fails, it goes back into the box.
    pub fn add_text(&mut self, a: &mut App, chat: Id, text: String) {
        let text = Arc::new(text);
        let back = text.clone();
        let write = move |p: &Path| std::fs::write(p, &*text).map_err(|e| e.to_string());
        self.make(a, chat, "message.txt", write, move |a, chat| a.chat_mut(chat).draft.push_str(&back));
    }

    /// A picture that was pasted becomes a file first.
    pub fn add_image(&mut self, a: &mut App, width: u32, height: u32, rgba: Vec<u8>) {
        let write = move |p: &Path| {
            let img = image::RgbaImage::from_raw(width, height, rgba).ok_or("it isn't whole")?;
            img.save_with_format(p, image::ImageFormat::Png).map_err(|e| e.to_string())
        };
        a.asks.push(Ask::Focus("composer".into(), false));
        // A name with the time in it would tell the others in which part of the world this is.
        self.make(a, a.cur.clone(), "picture.png", write, |a, _| {
            a.fault(t!("That picture can’t be opened"));
        });
    }

    // ---- files that are there ----

    fn open_or_show(&mut self, a: &mut App, chat: &Id, msg: &Id, at: usize, then: Then) {
        let Some((_, f, have)) = self.file_ref(chat, msg, at) else { return };
        if then == Then::Show && self.saved.get(&f.id).is_some_and(|p| !p.exists()) {
            // The button to save it is there again then.
            self.saved.remove(&f.id);
            self.kept.saved.remove(&super::ids::hex(&f.id).to_string());
            self.kept.dirty = true;
            a.fault(t!("{name} isn’t where you saved it any more. You can save it again.", name = f.name));
            let cur = a.cur.clone();
            return self.show_chat(a, &cur);
        }
        if have == Have::Here || self.saved.get(&f.id).is_some_and(|p| p.exists()) {
            self.take_out(a, &f, &then, chat);
        } else {
            self.when_here(chat, &f, then);
        }
    }

    fn open_path(&mut self, a: &mut App, p: std::path::PathBuf) {
        if p.to_string_lossy().ends_with(crate::links::NOTICE) {
            self.open_notice(a, p);
        } else {
            os::open_file(&p);
        }
    }

    /// Files are kept sealed. Whatever another program should see has to be written out first.
    fn take_out(&mut self, a: &mut App, f: &FileRef, then: &Then, chat: &Id) {
        if let Then::Play(msg, at) = then {
            a.playing.insert((msg.clone(), *at), crate::model::Play { chat: chat.clone(), ..Default::default() });
            return self.play_clip(a, chat, msg, *at, true);
        }
        let open = *then == Then::Open;
        if let Some(p) = self.saved.get(&f.id).filter(|p| p.exists()) {
            let p = p.clone();
            return if open { self.open_path(a, p) } else { os::show_file(&p) };
        }
        let to = if open { os::open_dir().join(super::ids::hex(&f.id[..6]).to_string()) } else { os::downloads() };
        let (dir, f) = (self.core.dir().to_owned(), f.clone());
        self.away(
            move || {
                std::fs::create_dir_all(&to)?;
                let p =
                    warble_core::open_file_to(&dir, &f, &os::free_name(&to, &f.name)).map_err(std::io::Error::other)?;
                if open {
                    // It goes away with Warble, and so would anything that is changed in it.
                    let mut may = std::fs::metadata(&p)?.permissions();
                    may.set_readonly(true);
                    std::fs::set_permissions(&p, may)?;
                }
                Ok::<_, std::io::Error>((f.id, p))
            },
            move |l, a, r| match r {
                Ok((_, p)) if open => l.open_path(a, p),
                Ok((id, p)) => {
                    os::show_file(&p);
                    l.remember_saved(a, id, p);
                }
                Err(e) => {
                    log::warn!("a file can't be written: {e}");
                    a.fault(t!("The file couldn’t be opened"));
                }
            },
        );
    }

    fn remember_saved(&mut self, a: &mut App, id: [u8; 32], p: PathBuf) {
        self.kept.saved.insert(super::ids::hex(&id).to_string(), p.clone());
        self.kept.dirty = true;
        self.saved.insert(id, p);
        let cur = a.cur.clone();
        self.show_chat(a, &cur);
    }

    /// A file that was asked for has come, or was saved.
    pub fn on_file(&mut self, a: &mut App, id: [u8; 32], saved: Option<PathBuf>) {
        self.pictures.came(&id);
        self.fresh_picture(a, &Key(hex(&id).to_string(), Size::Small));
        if let Some(p) = saved {
            self.remember_saved(a, id, p);
            a.toast(t!("Saved")).icon = Some("circle-check");
        }
        if let Some((chat, f, then)) = self.opening.remove(&id) {
            self.take_out(a, &f, &then, &chat);
        }
    }

    // ---- files to choose ----

    pub fn choose(&mut self, _: &mut App, what: Choose) {
        let (want, then): (Want, super::Picking) = match what {
            Choose::Send(pictures) => (Want::Open { pictures, many: true }, Box::new(|l, a, c| l.add_files(a, c))),
            Choose::File(then) => {
                let one = Want::Open { pictures: false, many: false };
                (
                    one,
                    Box::new(move |_, a, c| {
                        if let Some(p) = c.into_iter().next() {
                            then(a, p);
                        }
                    }),
                )
            }
            Choose::Portrait(then) => {
                let run = move |l: &mut Live, _: &mut App, c: Chosen| {
                    let Some(path) = c.into_iter().next() else { return };
                    l.framing = Some(then);
                    let opener = l.pictures.opener.clone();
                    l.away(
                        move || {
                            let f = Plain::open(&path).ok()?;
                            let p = super::pictures::shown(opener.look(&f, (FACE * 2, FACE * 2), true).ok()?)?;
                            Some((p, path))
                        },
                        move |l, a, r| match (r, l.framing.take()) {
                            (Some((p, path)), Some(then)) => then(a, Portrait::Own(p, path)),
                            _ => {
                                a.fault(t!("That picture can’t be opened"));
                            }
                        },
                    );
                };
                (Want::Open { pictures: true, many: false }, Box::new(run))
            }
            Choose::Backup => (Want::Backup, Box::new(|_, a, c| picked_backup(a, c))),
            Choose::Save { chat, msg, at, name } => {
                let save = move |_: &mut Live, a: &mut App, c: Chosen| {
                    if let Some(to) = c.into_iter().next() {
                        a.send(Cmd::SaveFile { chat, msg, at, to });
                    }
                };
                (Want::Save { name }, Box::new(save))
            }
            Choose::Export { history, pass } => {
                let name = format!("Warble {}.wbk", when::file_day(when::now()));
                let save = move |_: &mut Live, a: &mut App, c: Chosen| {
                    if let Some(path) = c.into_iter().next() {
                        a.send(Cmd::Export { path, history, pass });
                    }
                };
                (Want::Save { name }, Box::new(save))
            }
        };
        // What follows stays on this thread, and only the choice crosses over. The newest window counts.
        self.picking = Some(then);
        self.asked += 1;
        let n = self.asked;
        self.away(
            move || os::choose(want),
            move |l, a, (c, window)| {
                if n == l.asked
                    && let Some(then) = l.picking.take()
                {
                    if !window {
                        no_window(a, c.first());
                    }
                    then(l, a, c);
                }
            },
        );
    }
}

/// This system has no window for choosing files. What is saved goes to `to`.
fn no_window(a: &mut App, to: Option<&PathBuf>) {
    if let Some(folder) = to.and_then(|p| p.parent()) {
        let note = a.toast(t!("Saving to {folder}", folder = os::nice(folder)));
        note.more = t!("This system has no window for choosing another place.");
    } else {
        let note = a.toast(t!("This system has no window for choosing files"));
        (note.more, note.bad) = (t!("Install zenity, then try again."), true);
    }
}

/// A backup was picked, on the first launch or later.
fn picked_backup(a: &mut App, c: Chosen) {
    let Some(path) = c.into_iter().next() else { return };
    let Ok(m) = path.metadata() else { return };
    let saved = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(String::new, |d| when::date(d.as_millis() as i64, when::now()));
    let Some(locked) = warble_core::asks_for_passphrase(&path) else {
        a.fault(t!("That file is no Warble backup"));
        return;
    };
    if a.view == crate::app::View::Setup && !locked {
        a.filled.backup = Some((path, m.len(), saved));
        a.filled.wrong = None;
        return;
    }
    let d = Dlg::Import { path, size: m.len(), saved, locked, pass: crate::model::Secret::default(), bad: false };
    a.wishes.push(crate::app::act(move |a, c| a.ask(c, d.clone())));
}
