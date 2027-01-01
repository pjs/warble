// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

use std::cell::RefCell;
use std::rc::Rc;

use super::boards;
use super::screen;

const SIZE: (f32, f32) = (1440.0, 900.0);

/// Every state can be shown, and whatever it says to click is there.
#[test]
fn every_state_opens() {
    for name in boards::ALL {
        assert!(screen(name, SIZE, false).is_some(), "{name}");
    }
}

#[test]
fn menus_open() {
    for name in boards::ALL {
        let Some((_, Some(then))) = boards::board(name) else { continue };
        let s = screen(name, SIZE, false).unwrap();
        assert!(s.app.menu.is_some(), "{name}: {then:?}");
    }
}

/// Words that Warble's own fonts can't show are laid out again as soon as the system's fonts are there.
#[test]
fn new_fonts_count_at_once() {
    use warble_ui::text::{Fonts, Text};
    let mut s = screen("main", SIZE, false).unwrap();
    let cur = s.app.cur.clone();
    s.app.chats.get_mut(&cur).unwrap().msgs.last_mut().unwrap().text = "漢字 hello".into();
    let text = s.stage.ui.text.clone();
    *text.borrow_mut() = Text::new(false);
    let show = |s: &mut super::Screen| {
        s.stage.ui.show(crate::view::main(&s.app), s.stage.now);
        s.stage.ui.frame(s.stage.now);
        let mut all = s.stage.ui.tree.nodes.iter().flat_map(|n| &n.paras);
        all.find(|p| p.runs.iter().any(|r| r.text.contains('漢'))).unwrap().lines.clone()
    };
    let before = show(&mut s);
    assert!(text.borrow().lacks());
    assert!(Rc::ptr_eq(&before, &show(&mut s)));
    text.borrow_mut().take(Fonts::find(true));
    assert!(!Rc::ptr_eq(&before, &show(&mut s)), "the lines from the old fonts are still there");
}

/// Only what changed is styled and laid out again. Whatever happens, it has to look as if all of it was. With `ALL=1`, this
/// goes through every state there is.
#[test]
fn nothing_is_left_as_it_was() {
    use warble_ui::{Button, Event, Point, Rect};
    type Look = Vec<(String, Rect, Vec<(Rect, String)>)>;
    fn look(s: &super::Screen) -> Look {
        let nodes = &s.stage.ui.tree.nodes;
        let (mut todo, mut out) = (vec![0], vec![]);
        while let Some(i) = todo.pop() {
            let n = &nodes[i as usize];
            let words = n.paras.iter().map(|p| {
                let runs = p.runs.iter().map(|r| {
                    let of = &nodes[r.node as usize];
                    format!("{} {} {:?} {:?}", r.text, of.tag, of.text, r.face)
                });
                (p.rect, runs.collect::<String>())
            });
            let style = warble_ui::style::Style { vars: Rc::default(), ..(*n.style).clone() };
            out.push((format!("{} {:?} {:?} {style:?}", n.tag, n.classes, n.text), n.rect, words.collect()));
            todo.extend(n.flow.iter().rev());
        }
        out
    }
    fn step(s: &mut super::Screen, e: &Event, anew: bool) -> Look {
        s.stage.event(&mut s.app, e.clone());
        s.stage.now += 0.03;
        s.app.now = s.stage.now;
        for _ in 0..3 {
            if !s.stage.ui.stale && !s.stage.ui.sized(&mut s.app, s.stage.now) {
                break;
            }
            if anew {
                s.stage.ui.forget();
            }
            s.stage.ui.show(crate::view::main(&s.app), s.stage.now);
        }
        if anew {
            s.stage.ui.forget();
        }
        s.stage.ui.frame(s.stage.now);
        look(s)
    }
    let all = std::env::var("ALL").is_ok();
    for name in if all { boards::ALL } else { &["main", "live", "sgeneral", "crowd"] } {
        let (mut a, mut b) = (screen(name, SIZE, false).unwrap(), screen(name, SIZE, false).unwrap());
        for i in 0..30 {
            let at = Point::new((i * 397 % 1440) as f32, (i * 211 % 900) as f32);
            let e = match i % 6 {
                0 | 2 | 3 => Event::Move(at),
                1 => Event::Wheel(Point::new(0.0, if i % 4 == 1 { -260.0 } else { 90.0 }), i % 5 > 1),
                4 => Event::Down(if i % 4 == 0 { Button::Right } else { Button::Left }, 1),
                _ => Event::Up(if i % 4 == 1 { Button::Right } else { Button::Left }),
            };
            let (a, b) = (step(&mut a, &e, false), step(&mut b, &e, true));
            assert_eq!(a.len(), b.len(), "{name} {i} {e:?}");
            for (a, b) in a.iter().zip(&b) {
                let near =
                    |a: &Rect, b: &Rect| [a.x - b.x, a.y - b.y, a.w - b.w, a.h - b.h].iter().all(|d| d.abs() < 0.01);
                let same = a.2.len() == b.2.len() && a.2.iter().zip(&b.2).all(|(a, b)| near(&a.0, &b.0) && a.1 == b.1);
                assert!(a.0 == b.0 && near(&a.1, &b.1) && same, "{name} {i} {e:?}\nleft: {a:?}\nright: {b:?}\n");
            }
        }
    }
}

/// Where the text of the message box starts, seen from the top of the box.
fn top(s: &super::Screen) -> f32 {
    let ui = &s.stage.ui;
    let i = s.stage.find("[id=composer]").unwrap();
    ui.field_lines(i).1.y - ui.tree.nodes[i].rect.y
}

#[test]
fn a_message_box_grows_with_its_text() {
    let mut s = screen("main", SIZE, false).unwrap();
    assert!(s.click("[id=composer]"));
    let at_first = top(&s);
    s.stage.event(&mut s.app, warble_ui::Event::Text("one\ntwo\nthree\nfour".into()));
    s.show();
    assert_eq!(top(&s), at_first, "all of it fits, so nothing is cut off");
    // More than fits stays where the caret is, and the wheel gets back to the start.
    s.stage.event(&mut s.app, warble_ui::Event::Text("\nmore".repeat(40)));
    s.show();
    assert!(top(&s) < at_first - 100.0);
    assert!(s.stage.point(&mut s.app, "[id=composer]"));
    s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, -5000.0), true));
    s.show();
    assert_eq!(top(&s), at_first);
}

/// Names are found without their accents, and with any kind of large letters.
#[test]
fn names_of_any_language_are_found() {
    let mut s = screen("main", SIZE, false).unwrap();
    for (name, typed) in [
        ("İlker", "ilker"),
        ("Zoë", "zoe"),
        ("Łukasz", "lukasz"),
        ("ЮЛИЯ", "юлия"),
        ("Ελένη", "ελενη"),
        ("ガブ", "カ\u{3099}フ\u{3099}"),
    ] {
        s.app.edit("bob").name = name.into();
        s.app.find_member = typed.into();
        s.app.room_settings("people", &"owls".into());
        s.show();
        assert!(s.stage.find(&format!(".grp >> {name}")).is_some(), "{typed} finds {name}");
    }
}

/// Enter asks for the same as the button, which is off while there is a side room with that name.
#[test]
fn two_side_rooms_never_differ_by_capitals_alone() {
    use crate::dialog::Dlg;

    let mut s = screen("main", SIZE, false).unwrap();
    let (room, before) = {
        let (id, r) = s.app.rooms.iter_mut().map(|(id, r)| (id, r)).find(|(_, r)| r.sides().next().is_some()).unwrap();
        r.voice.iter_mut().find(|(n, _)| !n.is_empty()).unwrap().0 = "küche".into();
        (id.clone(), r.sides().count())
    };
    s.app.dlg = Some(Dlg::Side { room: room.clone(), side: None, name: "KÜCHE".into() });
    s.app.save_side();
    assert!(s.app.dlg.is_some());
    assert_eq!(s.app.room(&room).unwrap().sides().count(), before);
}

/// A name that starts with more than one sign for a letter keeps all of them, and nothing turns into two letters.
#[test]
fn names_of_any_language_have_a_first_letter() {
    for (name, first) in [
        ("alice", "A"),
        ("élodie", "É"),
        ("e\u{301}lodie", "E\u{301}"),
        ("किरण", "कि"),
        ("👩\u{200d}🚀 Judy", "👩\u{200d}🚀"),
        ("🇩🇪 Max", "🇩🇪"),
        ("ßen", "ß"),
        ("יעל", "י"),
        ("", "?"),
    ] {
        assert_eq!(crate::view::art::initial(name), first);
    }
}

/// However many files wait there, the message box and its button stay on the screen.
#[test]
fn many_files_scroll() {
    for size in [(1200.0, 800.0), (480.0, 480.0)] {
        let mut s = screen("manyfiles", size, false).unwrap();
        let at = |s: &super::Screen, what: &str| s.stage.ui.tree.nodes[s.stage.find(what).unwrap()].rect;
        let (list, write) = (at(&s, ".pend"), at(&s, "[id=composer]"));
        assert!(list.h <= 211.0 && list.bottom() <= write.y && write.bottom() < size.1, "{list:?} {write:?}");
        let last = "[aria-label=Remove notes 59.txt]";
        assert!(at(&s, last).y > list.bottom());
        assert!(s.stage.point(&mut s.app, "[aria-label=Remove notes 1.txt]"));
        s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, 9000.0), false));
        s.show();
        let (list, last) = (at(&s, ".pend"), at(&s, last));
        assert!(last.y > list.y && last.bottom() < list.bottom(), "{last:?} in {list:?}");
    }
}

/// The list of a crowd stays inside the window, and its end can be reached with the wheel.
#[test]
fn a_crowd_scrolls() {
    let mut s = screen("crowd", (1200.0, 800.0), false).unwrap();
    let last = |s: &super::Screen| {
        let nodes = &s.stage.ui.tree.nodes;
        let mut i = s.stage.find("[id=menu] >> Guest 28").unwrap();
        // Words have no place of their own, only what they are in.
        while !nodes[i].seen {
            i = nodes[i].parent as usize;
        }
        nodes[i].rect
    };
    let menu = s.stage.ui.tree.nodes[s.stage.find("[id=menu]").unwrap()].rect;
    assert!(menu.y + menu.h <= 800.0, "{menu:?}");
    assert!(last(&s).y > menu.y + menu.h);
    assert!(s.stage.point(&mut s.app, "[id=menu] >> Guest 1"));
    s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, 5000.0), false));
    s.show();
    let end = last(&s);
    assert!(end.y + end.h <= menu.y + menu.h, "{end:?} is below {menu:?}");
}

#[test]
fn typing_goes_to_the_chat_that_was_opened() {
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.asks.clear();
    let other = s.app.dms[0].clone();
    s.app.dm(&other);
    assert!(s.app.asks.iter().any(|a| matches!(a, warble_ui::Ask::Focus(id, _) if id == "composer")));
}

/// The player of a site is no part of the picture that Warble draws, so it has to know where it can be seen.
#[test]
fn a_player_is_cut_out_where_something_lies_over_it() {
    let mut s = screen("youtube", SIZE, false).unwrap();
    let tube = s.app.tube.clone().expect("a video plays");
    let holes = |s: &mut super::Screen| {
        s.show();
        s.stage.ui.draw(&mut warble_ui::Scene::new(1.0), 1.0)
    };
    let l = holes(&mut s);
    let [h] = &*l else { panic!("there is one player and not {l:?}") };
    assert!((h.rect.w / h.rect.h - 16.0 / 9.0).abs() < 0.02, "{h:?}");
    assert_eq!((h.seen, h.under.len()), (h.rect, 0));
    // A dialog darkens the whole window.
    s.app.dlg = Some(crate::dialog::Dlg::Quit);
    let l = holes(&mut s);
    assert_eq!(l[0].under, [l[0].seen]);
    s.app.dlg = None;
    // The whole window belongs to it, except for what still has to be said.
    s.app.tube = Some(crate::model::Tube { full: true, ..tube });
    let l = holes(&mut s);
    assert_eq!((l.len(), l[0].rect.w, l[0].rect.h), (1, SIZE.0, SIZE.1));
}

/// The sidebar of the settings is longer than a small window, so the page that is open has to be in sight.
#[test]
fn the_open_page_is_seen_in_the_sidebar() {
    let mut s = screen("sgeneral", (668.0, 520.0), false).unwrap();
    for tab in ["about", "profile", "keys"] {
        s.app.settings(tab);
        s.show();
        for ask in std::mem::take(&mut s.app.asks) {
            s.stage.ui.grant(ask, &mut s.app, 0.0);
        }
        s.show();
        let at = |what: &str| s.stage.ui.tree.nodes[s.stage.find(what).expect(what)].rect;
        let (list, button) = (at("[data-side=]"), at(&format!("[id=tab-{tab}]")));
        assert!(button.y >= list.y && button.bottom() <= list.bottom(), "{tab}: {button:?} in {list:?}");
    }
}

#[test]
fn closing_the_window_in_voice_asks_first() {
    use crate::dialog::Dlg;
    use warble_ui::window::Program;
    let mut s = screen("main", SIZE, false).unwrap();
    assert!(s.app.voice.is_some());
    s.app.dlg = None;
    s.app.prefs.background = false;
    s.app.close("main");
    s.show();
    assert!(!s.app.quit && matches!(s.app.dlg, Some(Dlg::Quit)));
    // Whoever closes it once more means it.
    s.app.close("main");
    assert!(s.app.quit);
}

/// While someone looks for a room, the one behind the dialog is out of reach.
#[test]
fn nobody_joins_the_old_room_by_mistake() {
    use crate::dialog::Dlg;
    let mut s = screen("joinas", SIZE, false).unwrap();
    s.app.voice = None;
    let Some(Dlg::JoinAs { step, .. }) = &mut s.app.dlg else { panic!("it is another dialog") };
    *step = 1;
    s.show();
    for what in ["[aria-label=Join voice]", "[id=composer]"] {
        s.click(what);
    }
    let old = warble_ui::Event::Text("not for here".into());
    s.stage.event(&mut s.app, old);
    s.show();
    assert!(matches!(s.app.dlg, Some(Dlg::JoinAs { step: 1, .. })), "it is still looking");
    assert!(s.app.voice.is_none());
    assert_eq!(s.app.chat(&s.app.cur).unwrap().draft, "");
}

/// An invite that nobody answers for half a minute says what may be the matter. It doesn't while the room is on its way, or
/// when someone did answer.
#[test]
fn an_invite_without_an_answer_says_so() {
    use crate::app::Waiting;
    let mut s = screen("waitmem", SIZE, false).unwrap();
    let told = |s: &super::Screen| {
        let hint =
            "Nobody has answered yet. You can close this and get in once someone is online, or ask for a new link.";
        s.stage.find(hint).is_some()
    };
    let now = s.app.now;
    s.app.waiting[0].late = now + Waiting::PATIENCE;
    s.show();
    assert!(!told(&s), "it was only just asked");
    for (at, got, strange, says) in
        [(1.0, None, false, false), (0.0, None, false, true), (0.0, Some(40), false, false), (0.0, None, true, false)]
    {
        let w = &mut s.app.waiting[0];
        (w.late, w.got, w.strange) = (s.app.now + at, got, strange);
        s.show();
        assert_eq!(told(&s), says, "{at} s left, got {got:?}, strange {strange}");
    }
}

/// An invite to a room that is here already opens the room, and looks for the others with it.
#[test]
fn an_invite_to_a_room_you_are_in() {
    use crate::dialog::Door;
    let mut s = screen("main", SIZE, false).unwrap();
    let sent = Rc::new(RefCell::new(vec![]));
    let into = sent.clone();
    s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
    let id = s.app.rooms.iter().find(|(i, r)| r.out.is_none() && *i != s.app.cur).unwrap().0.clone();
    let door = Door { link: "the link".into(), id: id.to_string(), ..Door::default() };
    s.app.at_door(&mut warble_ui::Cx::default(), door);
    assert!(s.app.cur == id && s.app.dlg.is_none());
    assert!(sent.borrow().iter().any(|c| matches!(c, crate::cmd::Cmd::LookIn(l) if l == "the link")));
}

/// The window with an invite goes on with one that works, and another person's invite has nothing to do with the link in it.
#[test]
fn turning_off_one_of_your_invites() {
    use crate::cmd::Cmd;
    use crate::dialog::Dlg;
    use crate::model::{Invite, ME};
    let mut s = screen("main", SIZE, false).unwrap();
    let sent = Rc::new(RefCell::new(vec![]));
    let into = sent.clone();
    s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
    let room = s.app.cur.clone();
    let invite = |id: &str, by: &str| Invite { id: id.into(), by: by.into(), ..Invite::default() };
    s.app.invites.insert(room.clone(), vec![invite("one", ME), invite("two", ME), invite("three", "bob")]);
    let key = (room.clone(), false);
    s.app.invite_links.insert(key.clone(), "the link".into());
    s.app.dlg = Some(Dlg::Invite { room: room.clone(), history: false, all: true, fresh: false });
    let asks = || sent.borrow().iter().filter(|c| matches!(c, Cmd::Invite { history: false, .. })).count();
    s.app.turn_off_invite(&room, &"three".into());
    assert!(s.app.invite_links.contains_key(&key) && asks() == 0);
    s.app.turn_off_invite(&room, &"one".into());
    assert!(!s.app.invite_links.contains_key(&key) && asks() == 1);
    // The last one is off because they want it to be, so no other takes its place by itself.
    s.app.turn_off_invite(&room, &"two".into());
    assert_eq!(asks(), 1);
}

/// On Wayland the desktop has the last word about the shortcuts, and says so.
#[test]
fn a_desktop_that_gives_out_shortcuts() {
    use warble_ui::{Key, Mods, Press};

    use crate::app::DeskKeys;
    let mut s = screen("sptt", SIZE, false).unwrap();
    s.app.prefs.push = true;
    s.app.toasts.clear();
    // Not every system has that from the start.
    s.app.prefs.keys.iter_mut().filter(|k| k.0 == "Push to talk").for_each(|k| k.1 = "Mouse 4".into());
    assert_eq!(s.app.key("Push to talk"), "Mouse 4");
    s.app.desk_keys = Some(DeskKeys::default());
    assert_eq!(s.app.key("Push to talk"), "", "it takes no buttons of the mouse");
    s.app.capture = Some("Push to talk");
    s.app.captured("F8");
    assert_eq!((s.app.key("Push to talk"), s.app.by_desk("Push to talk")), ("F8", None));
    for _ in 0..2 {
        s.app.given_keys(vec![("Push to talk", String::new()), ("Mute", "Press <Control><Shift>m".into())], true);
    }
    assert_eq!(s.app.toasts.len(), 1, "it is said once");
    assert!(s.app.by_desk("Push to talk").is_some() && s.app.by_desk("Mute").is_none());
    s.app.given_keys(vec![("Push to talk", "F9".into())], true);
    assert!(s.app.by_desk("Push to talk").unwrap().contains("F9"));
    // It said no, so the key works at least while Warble is in front.
    s.app.given_keys(vec![("Mute", String::new())], true);
    let mods = Mods { ctrl: !cfg!(target_os = "macos"), meta: cfg!(target_os = "macos"), shift: true, alt: false };
    let mute = Press { key: Key::Char("m".into()), plain: Some('m'), mods, repeat: false, text: None };
    let was = s.app.mute;
    s.key(mute.clone());
    assert_ne!(s.app.mute, was);
    s.app.given_keys(vec![("Mute", "Ctrl+Shift+M".into())], true);
    s.key(mute.clone());
    assert_ne!(s.app.mute, was);
    s.app.settings("keys");
    s.show();
}

/// While the system still asks what to share, nothing is shared.
#[test]
fn a_stream_counts_once_it_is_on() {
    let mut s = screen("sharing", SIZE, false).unwrap();
    assert!(s.app.streams());
    s.app.share.as_mut().unwrap().asking = true;
    s.show();
    assert!(!s.app.streams() && s.app.share.is_some());
}

/// The setup is empty again once it is over, whatever page is open then.
#[test]
fn nothing_typed_stays_after_signing_in() {
    use crate::app::View;
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.view = View::Setup;
    s.app.filled.words = vec!["abandon".into(); 24].into();
    assert!(!s.app.is_inside());
    s.app.signed_in();
    assert!(s.app.filled.words.is_empty());
    for view in [View::App, View::Settings, View::Room] {
        s.app.view = view;
        assert!(s.app.is_inside());
    }
}

/// What is typed on one page of the setup isn't there when that page opens again.
#[test]
fn each_page_of_the_setup_starts_empty() {
    use crate::view::setup::Step;
    let mut s = screen("words", SIZE, false).unwrap();
    for (from, to) in [(Step::Code, Step::Back), (Step::Code, Step::Backup), (Step::Bot, Step::Back)] {
        s.app.step = from;
        s.app.filled.words = vec!["abandon".into(); 24].into();
        s.app.filled.bot = "K7QM".to_owned().into();
        let mut c = warble_ui::Cx::default();
        s.app.setup_step(&mut c, to);
        assert!(s.app.filled.words.iter().all(String::is_empty) && s.app.filled.bot.is_empty());
    }
}

/// What only an open dialog shows goes with it, also if it comes after that was closed.
#[test]
fn codes_go_with_their_dialog() {
    let mut s = screen("recovery", SIZE, false).unwrap();
    s.app.forget_codes();
    assert!(!s.app.seed.is_empty() && s.app.link_words.is_empty());
    s.app.shut();
    s.app.forget_codes();
    assert!(s.app.seed.is_empty());
}

/// A picture of a room's own that was deleted comes back to its place.
#[test]
fn a_deleted_emoji_can_come_back() {
    let mut s = screen("remoji", SIZE, false).unwrap();
    let names =
        |s: &super::Screen| s.app.room("owls").unwrap().emoji.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    let all = names(&s);
    s.app.delete_emoji(&"owls".into(), &all[1]);
    assert_eq!(names(&s).len(), all.len() - 1);
    let (_, undo) = s.app.toasts.last().unwrap().button.clone().unwrap();
    undo(&mut s.app, &mut warble_ui::Cx::default());
    assert_eq!(names(&s), all);
}

/// Your own link says why it isn't there yet.
#[test]
fn a_link_that_waits_says_so() {
    let mut s = screen("mylink", SIZE, false).unwrap();
    s.show();
    let why = "Your link isn’t ready yet. Warble can’t reach the servers that keep your IP address out of it, and keeps trying.";
    assert!(s.stage.find(why).is_none());
    s.app.my_link.clear();
    s.app.link_waits = true;
    s.show();
    assert!(s.stage.find(why).is_some());
}

/// Where the system gives out no sound, nothing offers to turn it on.
#[test]
fn no_sound_to_turn_on() {
    let mut s = screen("sharing", SIZE, false).unwrap();
    let all = |s: &super::Screen| crate::view::shell::share_items(&s.app).len();
    let with = all(&s);
    s.app.no_stream_sound = true;
    assert_eq!(all(&s), with - 1);
}

/// Whoever has a name like another's can't hide that behind a status.
#[test]
fn a_status_hides_no_warning() {
    let mut s = screen("samename", SIZE, false).unwrap();
    s.app.edit("heidi").note = "raiding".into();
    for on in [true, false] {
        s.app.edit("heidi").on = on;
        s = super::Screen::new(s.app, SIZE, |a| crate::view::people::members(a, &"owls".into(), ""));
        s.show();
        assert!(s.stage.find("Same name as someone else").is_some(), "{on}");
    }
}

/// What was wrong with an invite goes once the next try begins. Other messages stay.
#[test]
fn a_new_try_forgets_the_old_one() {
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.toasts.clear();
    s.app.didnt_join(&"thu".into(), "You weren’t let in".into());
    s.app.didnt_join(&"den".into(), "The Den is full".into());
    s.app.toast("Invite copied").icon = Some("link");
    s.app.joins_anew(&"thu".into());
    let left: Vec<_> = s.app.toasts.iter().map(|t| &*t.text).collect();
    assert_eq!(left, ["The Den is full", "Invite copied"], "what another room said still counts");
}

/// Changing a message goes by the same setting as writing one.
#[test]
fn enter_in_a_message_that_changes() {
    use warble_ui::{Key, Mods, Press};
    let enter = |mods: Mods| Press { key: Key::Enter, plain: None, mods, repeat: false, text: None };
    let all = [(true, Mods::default(), true), (false, Mods::default(), false), (false, Mods::only_main(false), true)];
    for (sends, mods, saves) in all {
        let mut s = screen("main", SIZE, false).unwrap();
        s.app.prefs.enter_sends = sends;
        let id = s.app.cur.clone();
        let c = s.app.chat_mut(&id);
        let m = c.msgs.iter().rfind(|m| !m.text.is_empty()).unwrap();
        c.edit = Some((m.id.clone(), m.text.clone()));
        s.show();
        assert!(s.click("[id=edit]"));
        s.key(enter(mods));
        assert_eq!(s.app.chat(&id).unwrap().edit.is_none(), saves, "{sends} {mods:?}");
    }
}

/// The next pop-out is as see-through as the last one was made.
#[test]
fn pop_outs_stay_see_through() {
    let mut s = screen("popped", (440.0, 248.0), false).unwrap();
    s.app.set_opacity(&"bob".into(), 40);
    s.app.pops.clear();
    assert_eq!(s.app.pop(&"bob".into()).opacity, 40);
}

/// Settings don't head a list that has nothing in it.
#[test]
fn no_heading_without_a_list() {
    let mut s = screen("snotif", SIZE, false).unwrap();
    let heads = |s: &super::Screen| s.stage.ui.tree.nodes.iter().filter(|n| n.tag == "h3").count();
    let with = heads(&s);
    s.app.rooms.clear();
    s.show();
    assert!(heads(&s) < with);
}

/// A list of devices is as wide as their names, which often differ only at the end.
#[test]
fn a_list_shows_whole_names() {
    let mut s = screen("mic", SIZE, false).unwrap();
    s.app.mics = vec!["CABLE Output (VB-Audio Virtual Cable)".into(), "CABLE Output (VB-Audio Virtual Cable B)".into()];
    s.show();
    let wide = |s: &super::Screen, what: &str| s.stage.ui.tree.nodes[s.stage.find(what).expect(what)].rect.w;
    assert!(s.click("[aria-haspopup=menu]"));
    let long = wide(&s, "[id=menu]");
    s.app.mics.truncate(1);
    s.app.mics[0].truncate(5);
    s.app.menu = None;
    s.show();
    assert!(s.click("[aria-haspopup=menu]"));
    assert!(long > wide(&s, "[id=menu]") + 60.0, "{long}");
}

/// What was marked while writing looks the same once it is sent.
#[test]
fn marks_stay_after_sending() {
    let mut s = screen("main", SIZE, false).unwrap();
    let chat = s.app.cur.clone();
    s.app.chat_mut(&chat).msgs.push(super::say(
        "marks",
        "alice",
        super::at(0, 23, 0),
        "*slanted* ~~gone, and **bold**~~",
    ));
    s.show();
    let looks = |t: &str| {
        let n = s.stage.ui.tree.nodes.iter().find(|n| n.text.as_deref() == Some(t));
        let st = &n.unwrap_or_else(|| panic!("{t}")).style;
        (st.italic, st.strike)
    };
    assert_eq!((looks("slanted"), looks("gone, and "), looks("bold")), ((true, false), (false, true), (false, true)));
}

/// A link is part of the text around it. It goes over as many lines as it needs, and only its own words open it.
#[test]
fn a_long_link_wraps() {
    let mut s = screen("main", (480.0, 480.0), false).unwrap();
    let chat = s.app.cur.clone();
    let link = format!("https://a.example/{}", "long/".repeat(40));
    let text = format!("Look at this: {link} and tell me");
    s.app.chat_mut(&chat).msgs.push(super::say("link", "alice", super::at(0, 23, 0), &text));
    s.show();
    let ui = &s.stage.ui;
    let i = s.stage.find(".url").expect("the link");
    let n = &ui.tree.nodes[i];
    assert!(n.rect.right() <= 480.0 && n.rect.h > 60.0, "{:?}", n.rect);
    let at = |x: f32, y: f32| ui.at(warble_ui::Point::new(x, y));
    assert_eq!(at(n.rect.x + 40.0, n.rect.center().y), Some(i));
    assert_ne!(at(n.rect.x + 4.0, n.rect.y + 6.0), Some(i), "the words before it are not the link");
}

#[test]
fn what_opens_takes_the_keyboard() {
    let mut s = screen("main", SIZE, false).unwrap();
    let has = |s: &super::Screen| {
        let ui = &s.stage.ui;
        let n = &ui.tree.nodes[ui.tree.index(ui.focus?)?];
        n.attr("id").or(n.attr("aria-label")).map(str::to_owned)
    };
    assert!(s.click("[id=composer]"));
    assert!(s.click("[aria-label=Emoji]"));
    assert_eq!(has(&s).as_deref(), Some("find-emoji"));
    let draft = |s: &super::Screen| s.app.chat(&s.app.cur).unwrap().draft.clone();
    s.stage.event(&mut s.app, warble_ui::Event::Text("tada".into()));
    s.show();
    assert_eq!(draft(&s), "");
    s.app.menu = None;
    s.show();
    assert_eq!(has(&s).as_deref(), Some("composer"), "whoever was writing goes on with that");
    // A window that opens from another one goes back to that one.
    let room = s.app.cur.clone();
    assert!(s.click("[aria-label=Emoji]"));
    s.app.menu = None;
    s.app.dlg = Some(crate::dialog::Dlg::Invite { room, history: false, all: false, fresh: false });
    s.show();
    assert_eq!(has(&s).as_deref(), Some("dialog"));
    s.app.dlg = None;
    s.show();
    assert_eq!(has(&s).as_deref(), Some("composer"));
    // Making a room opens its invite, and nothing is typed behind that.
    let room = s.app.cur.clone();
    s.app.dlg = Some(crate::dialog::Dlg::Invite { room: room.clone(), history: false, all: false, fresh: true });
    s.app.go(&room);
    s.show();
    assert_eq!(has(&s).as_deref(), Some("dialog"));
}

/// A button that goes away when it's pressed doesn't send the keyboard back to the window's first corner.
#[test]
fn the_keyboard_stays_where_a_button_was() {
    use warble_ui::{Key, Mods, Press};
    let tab = |shift: bool| {
        let mods = Mods { shift, ..Mods::default() };
        Press { key: Key::Tab, plain: None, mods, repeat: false, text: None }
    };
    let at = |s: &super::Screen| s.stage.ui.focus.and_then(|f| s.stage.ui.tree.index(f));
    let mut s = screen("main", SIZE, false).unwrap();
    (s.app.menu, s.app.voice) = (None, None);
    s.show();
    // Forward from there comes what stands after the button, and back from there what stands before it.
    for back in [false, true] {
        let mut passed = vec![];
        while at(&s).is_none_or(|i| s.stage.ui.tree.nodes[i].attr("aria-label") != Some("Join voice")) {
            s.key(tab(false));
            passed.push(at(&s).and_then(|i| s.stage.ui.tree.nodes[i].attr("aria-label").map(str::to_owned)));
            assert!(passed.len() < 200, "no way to the button: {passed:?}");
        }
        let was = s.stage.ui.tree.nodes[at(&s).unwrap()].rect;
        let room = s.app.cur.clone();
        s.app.join(&room, &"".into());
        s.show();
        assert!(at(&s).is_none(), "the button is gone");
        s.key(tab(back));
        let n = &s.stage.ui.tree.nodes[at(&s).unwrap()];
        assert!((n.rect.y - was.y).abs() < 48.0, "{:?} isn't in the bar with {was:?}", n.rect);
        assert!(back || n.rect.x + n.rect.w > was.x, "{:?} is before {was:?}", n.rect);
        s.app.voice = None;
        s.show();
    }
}

#[test]
fn a_stranger_with_a_familiar_name() {
    let mut s = screen("request", SIZE, false).unwrap();
    assert!(s.stage.find(".rqk").is_none());
    // With a zero in it.
    s.app.people.get_mut("eve").unwrap().name = "B0b".into();
    s.show();
    assert!(s.stage.find(".rqk").is_some());
    // The name that someone goes by in a room is the one you know, and yours is familiar too.
    let before = s.app.rooms[0].1.nicks.len();
    s.app.rooms[0].1.nicks.push(("carol".into(), "Caz from work".into(), None));
    s.app.people.get_mut("eve").unwrap().name = "Caz from w0rk".into();
    s.show();
    assert!(s.stage.find(".rqk").is_some());
    s.app.rooms[0].1.nicks.truncate(before);
    let mine = s.app.name(crate::model::ME);
    s.app.people.get_mut("eve").unwrap().name = mine;
    s.show();
    assert!(s.stage.find(".rqk").is_some());
    // Another stranger isn't someone you know.
    s.app.people.get_mut("eve").unwrap().name = "Mallory".into();
    s.app.requests.push("mallory".into());
    s.show();
    assert!(s.stage.find(".rqk").is_none());
}

/// From the box to write in, the messages are one step back, and the arrows go from one to the next.
#[test]
fn messages_can_be_reached_with_the_keyboard() {
    use warble_ui::{Key, Mods, Press};
    let press = |key: Key, shift: bool| {
        let mods = Mods { shift, ..Mods::default() };
        Press { key, plain: None, mods, repeat: false, text: None }
    };
    let at = |s: &super::Screen| {
        let ui = &s.stage.ui;
        let mut i = ui.tree.index(ui.focus?)?;
        while ui.tree.nodes[i].attr("data-roam").is_none() {
            i = usize::try_from(ui.tree.nodes[i].parent).ok().filter(|p| *p < ui.tree.nodes.len())?;
        }
        ui.tree.nodes[i].attr("id").map(str::to_owned)
    };
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.menu = None;
    assert!(s.click("[id=composer]"));
    let mut left = 12;
    while at(&s).is_none() {
        s.key(press(Key::Tab, true));
        left -= 1;
        assert!(left > 0, "no message on the way back");
    }
    let last = s.app.chat(&s.app.cur).unwrap().msgs.iter().rev().find(|m| m.notice.is_none()).unwrap().id.clone();
    assert_eq!(at(&s), Some(format!("m-{last}")));
    s.key(press(Key::Up, false));
    let before = at(&s).unwrap();
    assert_ne!(before, format!("m-{last}"));
    s.key(press(Key::Enter, false));
    assert!(s.app.menu.is_some());
    s.key(press(Key::Escape, false));
    assert_eq!(at(&s).as_ref(), Some(&before));
    s.key(press(Key::End, false));
    assert_eq!(at(&s), Some(format!("m-{last}")));
    // A click on a message leaves the keyboard where it is.
    assert!(s.click("[id=composer]"));
    assert!(s.click(&format!("[id=m-{last}] >> .txt")));
    assert_eq!(at(&s), None);
}

/// Tab stops at one message and what is in it, and not at everything in all of them.
#[test]
fn tab_goes_past_the_messages() {
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.menu = None;
    s.show();
    let tab = |s: &mut super::Screen| {
        s.key(Press { key: Key::Tab, plain: None, mods: Mods::default(), repeat: false, text: None });
        let tree = &s.stage.ui.tree;
        let i = s.stage.ui.focus.and_then(|f| tree.index(f)).unwrap();
        let mut at = i;
        let entry = loop {
            match tree.nodes.get(at) {
                Some(n) if n.attr("data-roam").is_some() => break n.attr("id").map(str::to_owned),
                Some(n) => at = n.parent as usize,
                None => break None,
            }
        };
        (tree.nodes[i].attr("id").map(str::to_owned), entry)
    };
    let (mut seen, mut left) = (std::collections::BTreeSet::new(), 200);
    loop {
        let (id, entry) = tab(&mut s);
        seen.extend(entry);
        if id.as_deref() == Some("composer") {
            break;
        }
        left -= 1;
        assert!(left > 0, "the box to write in never came");
    }
    assert_eq!(seen.len(), 1, "{seen:?}");
}

/// What fills the window with a stream hides everything else from the keyboard as well.
#[test]
fn tab_stays_in_front_of_a_stream_that_fills_the_screen() {
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("main", SIZE, false).unwrap();
    (s.app.menu, s.app.full) = (None, Some("bob".into()));
    s.show();
    assert!(s.stage.find(".fullv").is_some());
    for _ in 0..12 {
        s.key(Press { key: Key::Tab, plain: None, mods: Mods::default(), repeat: false, text: None });
        let tree = &s.stage.ui.tree;
        let mut at = s.stage.ui.focus.and_then(|f| tree.index(f)).unwrap();
        while tree.nodes[at].attr("data-cover").is_none() {
            at = tree.nodes[at].parent as usize;
            assert!(at < tree.nodes.len(), "something behind the stream has the keyboard");
        }
    }
}

/// Whatever opens over the chat gives the keyboard back to where it was opened from, also if that only shows while the
/// keyboard or the mouse is there.
#[test]
fn closing_goes_back_to_where_it_was() {
    use warble_ui::{Key, Mods, Press};
    let press = |key: Key| Press { key, plain: None, mods: Mods::default(), repeat: false, text: None };
    let on = |s: &super::Screen| {
        let ui = &s.stage.ui;
        ui.focus.and_then(|f| ui.tree.index(f)).map(|i| {
            let n = &ui.tree.nodes[i];
            n.attr("id").or(n.attr("aria-label")).unwrap_or("something else").to_owned()
        })
    };
    for keys in [false, true] {
        let mut s = screen("main", SIZE, false).unwrap();
        s.app.menu = None;
        s.show();
        for button in [".img", "[aria-label=Invite]"] {
            let i = s.stage.find(button).expect(button);
            let id = s.stage.ui.tree.nodes[i].id;
            if keys {
                s.stage.ui.focus = Some(id);
                s.stage.ui.ring = true;
                s.key(press(Key::Enter));
            } else {
                assert!(s.click(button));
            }
            assert!(s.app.dlg.is_some() && s.stage.ui.focus != Some(id), "{button}");
            s.key(press(Key::Escape));
            assert!(s.app.dlg.is_none());
            assert_eq!((s.stage.ui.focus, s.stage.ui.ring), (Some(id), keys), "{button}, {:?}", on(&s));
        }
        // A question that a menu leads to goes back to what the menu was for.
        let (chat, m) = (s.app.cur.clone(), "m-mine".to_owned());
        s.app.chat_mut(&chat).msgs.push(super::say("mine", crate::model::ME, super::at(0, 23, 0), "Oops"));
        s.show();
        let i = s.stage.find(&format!("[id={m}]")).unwrap();
        s.stage.ui.focus = Some(s.stage.ui.tree.nodes[i].id);
        s.stage.ui.ring = true;
        s.key(press(Key::Enter));
        s.key(press(Key::Escape));
        assert_eq!((on(&s).as_ref(), s.stage.ui.ring), (Some(&m), true));
        s.key(press(Key::Enter));
        s.key(press(Key::End));
        s.key(press(Key::Enter));
        assert!(s.app.menu.is_none() && s.app.dlg.is_some());
        s.key(press(Key::Escape));
        assert_eq!((on(&s).as_ref(), s.stage.ui.ring), (Some(&m), true));
    }
}

/// Whoever uses no mouse gets to every menu, too.
#[test]
fn menus_open_with_the_keyboard() {
    use warble_ui::{Key, Mods, Press};
    let press = |key: Key, shift: bool| {
        let mods = Mods { shift, ..Mods::default() };
        Press { key, plain: None, mods, repeat: false, text: None }
    };
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.menu = None;
    for key in [press(Key::F(10), true), press(Key::Menu, false)] {
        let i = s.stage.find("[data-room=owls]").unwrap();
        s.stage.ui.focus = Some(s.stage.ui.tree.nodes[i].id);
        s.key(key);
        assert!(s.app.menu.is_some());
        // What it belongs to stays lit until it closes.
        assert_eq!(s.stage.find("[data-open=]"), s.stage.find("[data-room=owls]"));
        s.key(press(Key::Escape, false));
        assert!(s.app.menu.is_none() && s.stage.find("[data-open=]").is_none());
    }
    s.key(press(Key::F(10), false));
    assert!(s.app.menu.is_none());
    // A menu inside a menu opens to the right, and going left leads back.
    let i = s.stage.find("[data-room=owls]").unwrap();
    s.stage.ui.focus = Some(s.stage.ui.tree.nodes[i].id);
    s.key(press(Key::Menu, false));
    let opens = |s: &super::Screen| {
        let ui = &s.stage.ui;
        let n = &ui.tree.nodes[ui.tree.index(ui.focus.unwrap()).unwrap()];
        n.attr("aria-expanded").map(str::to_owned)
    };
    let mut left = 20;
    while opens(&s).is_none() {
        s.key(press(Key::Down, false));
        left -= 1;
        assert!(left > 0, "no menu in the menu");
    }
    let from = s.stage.ui.focus;
    s.key(press(Key::Right, false));
    assert_eq!((opens(&s), s.app.menu.as_ref().unwrap().sub.len()), (None, 1));
    let first = s.stage.ui.focus;
    s.key(press(Key::Down, false));
    assert!(s.stage.ui.focus != first && s.app.menu.is_some());
    s.key(press(Key::Left, false));
    assert_eq!((s.stage.ui.focus, s.stage.ui.ring), (from, true));
    assert!(s.app.menu.as_ref().unwrap().sub.is_empty());
}

/// From the field above it the arrows lead into the list of members, and on from one to the next.
#[test]
fn arrows_walk_through_the_members() {
    use warble_ui::{Key, Mods, Press};
    let press = |key: Key| Press { key, plain: None, mods: Mods::default(), repeat: false, text: None };
    let mut s = screen("crowd", SIZE, false).unwrap();
    let now = |s: &super::Screen| {
        let ui = &s.stage.ui;
        ui.focus.and_then(|f| ui.tree.index(f)).map(|i| ui.tree.nodes[i].rect.y).unwrap()
    };
    let field = now(&s);
    let mut at = vec![field];
    for _ in 0..30 {
        s.key(press(Key::Down));
        at.push(now(&s));
    }
    assert!(at[0] < at[1] && at[1] < at[2], "{at:?}");
    let rest = s.stage.ui.tree.nodes[s.stage.find("[id=menu]").unwrap()].rect;
    assert!(at.iter().all(|y| *y >= rest.y && *y < rest.bottom()), "each of them is in sight: {at:?}");
    s.key(press(Key::Enter));
    assert!(matches!(s.app.menu.as_ref().unwrap().what, crate::app::Popup::Person { .. }));
}

/// A button says what it is while the pointer rests on it, and not again once it was clicked.
#[test]
fn a_click_ends_the_hint() {
    let mut s = screen("rail", SIZE, false).unwrap();
    s.app.settings("devices");
    s.show();
    let rest = |s: &mut super::Screen| {
        for _ in 0..4 {
            s.stage.step(&mut s.app, |a| crate::view::main(a), 0.3);
        }
        s.stage.find(".tip").is_some()
    };
    for what in ["[id=tab-voice]", "[id=tab-look]"] {
        assert!(s.stage.point(&mut s.app, what));
        assert!(rest(&mut s), "{what}");
        s.click(what);
        assert!(!rest(&mut s), "{what} was clicked");
    }
    assert!(s.stage.point(&mut s.app, "[id=tab-voice]"));
    assert!(rest(&mut s), "it does so again later");
}

/// A list opens at what is picked, and Home and End go to both ends of it and of choices next to each other.
#[test]
fn lists_start_at_what_is_picked() {
    use warble_ui::{Key, Mods, Press};
    let press = |key: Key| Press { key, plain: None, mods: Mods::default(), repeat: false, text: None };
    let mut s = screen("svoice", SIZE, false).unwrap();
    s.app.mics = ["One", "Two", "Three", "Four"].map(String::from).to_vec();
    s.app.prefs.mic = "Three".into();
    s.show();
    fn spoken(ui: &warble_ui::Ui<super::App>, i: usize) -> String {
        let mut out = String::new();
        ui.words(i, true, &mut out);
        out.trim().to_owned()
    }
    let on = |s: &super::Screen| {
        let ui = &s.stage.ui;
        let i =
            ui.focus.and_then(|f| ui.tree.nodes.iter().position(|n| n.id == f)).expect("something has the keyboard");
        spoken(ui, i)
    };
    let named = |s: &super::Screen, start: &str| {
        let ui = &s.stage.ui;
        (0..ui.tree.nodes.len()).find(|&i| ui.tree.nodes[i].takes_focus() && spoken(ui, i).starts_with(start)).unwrap()
    };
    let i = named(&s, "Microphone, ");
    s.stage.ui.focus = Some(s.stage.ui.tree.nodes[i].id);
    s.key(press(Key::Enter));
    assert_eq!(on(&s), "Three");
    let own = "System default";
    for (key, there) in [(Key::Up, "Two"), (Key::End, "Four"), (Key::Down, own), (Key::End, "Four"), (Key::Home, own)] {
        s.key(press(key));
        assert_eq!(on(&s), there);
    }
    s.key(press(Key::Enter));
    // Whatever the system uses is taken from now on, and the field says which one that is.
    assert_eq!((s.app.prefs.mic.as_str(), s.app.menu.is_none()), ("", true));
    named(&s, "Microphone, One");

    let mut s = screen("slook", SIZE, false).unwrap();
    let ui = &s.stage.ui;
    let group = ui.tree.nodes.iter().position(|n| n.attr("role") == Some("radiogroup")).unwrap();
    let all: Vec<u64> =
        ui.tree.nodes[group..].iter().filter(|n| n.attr("role") == Some("radio")).map(|n| n.id).collect();
    let all = &all[..3];
    s.stage.ui.focus = Some(all[1]);
    for (key, there) in [(Key::End, 2), (Key::Home, 0), (Key::Left, 2)] {
        s.key(press(key));
        assert_eq!(s.stage.ui.focus, Some(all[there]));
        let i = s.stage.ui.tree.nodes.iter().position(|n| n.id == all[there]).unwrap();
        assert_eq!(s.stage.ui.tree.nodes[i].attr("aria-checked"), Some("true"));
    }
}

/// A picture that was just pasted has its place in the message box before anything is known about it.
#[test]
fn a_file_has_its_place_at_once() {
    use crate::model::{Id, Pending};
    let mut s = screen("opening", SIZE, false).unwrap();
    s.stage.find(".pend >> .shot").unwrap();
    s.stage.find("[aria-label=Remove picture.png]").unwrap();
    s.stage.find("[aria-label=Remove loadout.txt]").unwrap();
    assert!(s.stage.clicks("[aria-label=Send]"), "it goes out once they are ready");
    let owls: Id = "owls".into();
    let files = s.app.chat(&owls).unwrap().files.clone();
    let there = Pending { size: 2_000, opening: false, ..files[0].clone() };
    let c = s.app.chat_mut(&owls);
    c.files[0].path = "a".into();
    c.opened(&Pending { path: "a".into(), ..there.clone() });
    c.opened(&Pending { path: "one that was taken out".into(), ..there });
    let left: Vec<_> = c.files.iter().map(|f| (f.size, f.opening)).collect();
    assert_eq!(left, [(2_000, false), (0, true)]);
}

/// With only one or two friends around, Warble can't know whose clock is wrong, so it doesn't say so.
#[test]
fn nobody_is_blamed_for_a_clock() {
    let s = screen("clocks", SIZE, false).unwrap();
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let all: Vec<_> = all.iter().filter_map(|(_, n)| n.label().or(n.value())).collect();
    let all = all.join("\n");
    assert!(all.contains("clock and your friends’ are 2 days apart"), "{all}");
    assert!(all.contains("so others can’t see this until"), "{all}");
}

/// The start may take longer on a slow disk. Until everything is there, no room says that nobody else is in it.
#[test]
fn a_room_that_is_still_on_its_way_does_not_look_new() {
    let mut s = screen("fresh", SIZE, false).unwrap();
    let new = |s: &super::Screen| {
        let all = s.stage.ui.told("Warble", 1.0).nodes;
        all.iter().any(|(_, n)| n.label().or(n.value()).is_some_and(|l| l.contains("is ready")))
    };
    assert!(new(&s));
    s.app.told = false;
    s.show();
    assert!(!new(&s));
}

/// Enter takes what is suggested, and sends the command after that.
#[test]
fn a_command_is_sent_after_a_suggestion() {
    use warble_ui::{Key, Mods, Press};
    let press = |key: Key| Press { key, plain: None, mods: Mods::default(), repeat: false, text: None };
    let mut s = screen("botfill", SIZE, false).unwrap();
    let first = |s: &super::Screen| crate::view::bots::suggestions(s.app.form.as_ref().unwrap()).first().cloned();
    let want = first(&s).expect("there is something to pick");
    assert!(s.stage.ui.focus_on("form 0", false, 0.0));
    s.key(press(Key::Enter));
    assert_eq!((s.app.form.as_ref().unwrap().values[0].clone(), first(&s)), (want, None));
    s.key(press(Key::Enter));
    assert!(s.app.form.is_none());
    // Esc puts the suggestions away first.
    let mut s = screen("botfill", SIZE, false).unwrap();
    assert!(s.stage.ui.focus_on("form 0", false, 0.0));
    s.key(press(Key::Escape));
    assert!(s.app.form.is_some() && first(&s).is_none());
    s.key(press(Key::Escape));
    assert!(s.app.form.is_none());
}

#[test]
fn enter_answers_a_question() {
    use warble_ui::{Key, Mods, Press};

    use crate::model::Att;
    let mut s = screen("botyou", SIZE, false).unwrap();
    let sent = |s: &super::Screen| match &s.app.chats["owls"].msgs.last().unwrap().files[0] {
        Att::Ask(q) => q.sent.clone(),
        _ => None,
    };
    assert!(s.stage.ui.focus_on("q bq 0 1", false, 0.0));
    assert_eq!(sent(&s), None);
    s.key(Press { key: Key::Enter, plain: None, mods: Mods::default(), repeat: false, text: None });
    assert_eq!(sent(&s), Some(vec!["Hollow Crown".into(), String::new()]));
}

/// A linked device asks once whether it starts with the computer. It is signed in already, so there is no way back.
/// Escape, the cross and a click beside do the same as Cancel: nobody at the other end waits for an answer.
#[test]
fn closing_says_no_to_the_other_computer() {
    use crate::cmd::Cmd;
    use warble_ui::{Key, Mods, Press};
    let sent_by = |board: &str, close: &dyn Fn(&mut super::Screen)| {
        let mut s = screen(board, SIZE, false).unwrap();
        let sent = Rc::new(RefCell::new(vec![]));
        let into = sent.clone();
        s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
        close(&mut s);
        s.show();
        assert!(s.app.dlg.is_none(), "{board} stays open");
        sent.take()
    };
    let escape = |s: &mut super::Screen| {
        s.key(Press { key: Key::Escape, plain: None, mods: Mods::default(), repeat: false, text: None })
    };
    let cross = |s: &mut super::Screen| assert!(s.click("[role=dialog] >> [aria-label=Close]"));
    for close in [&escape as &dyn Fn(&mut super::Screen), &cross] {
        for board in ["link", "digits", "botcode"] {
            assert!(matches!(&sent_by(board, close)[..], [Cmd::StopLinking]), "{board}");
        }
        assert!(matches!(&sent_by("botok", close)[..], [Cmd::AllowBot(false)]));
    }
    // A yes stays a yes.
    let said = sent_by("botok", &|s| s.app.allow_bot());
    assert!(matches!(&said[..], [Cmd::AllowBot(true)]));
}

#[test]
fn a_linked_device_asks_about_its_start() {
    let mut s = screen("linkstay", SIZE, false).unwrap();
    let sent = Rc::new(RefCell::new(vec![]));
    let into = sent.clone();
    s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
    let has = |s: &mut super::Screen, x: &str| {
        let all = s.stage.ui.told("Warble", 1.0);
        all.nodes.iter().any(|(_, n)| n.label().or(n.value()).is_some_and(|l| l == x))
    };
    assert!(has(&mut s, "Start Warble when you sign in") && has(&mut s, "Finish") && !has(&mut s, "Back"));
    s.app.finish_linked();
    s.show();
    assert!(matches!(&sent.borrow()[..], [crate::cmd::Cmd::Settled]));
    assert!(s.app.view == crate::app::View::App && !has(&mut s, "Finish"));
}

/// What can't be said goes back into the message box, and the reason is given once.
#[test]
fn what_cant_be_said_comes_back() {
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("main", SIZE, false).unwrap();
    let sent = Rc::new(RefCell::new(vec![]));
    let into = sent.clone();
    s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
    let id = s.app.cur.clone();
    let draft = |s: &super::Screen| s.app.chat(&id).unwrap().draft.clone();
    let mut was = vec![];
    for text in ["  first :) ", "second"] {
        s.app.chat_mut(&id).draft = text.into();
        s.app.chat_mut(&id).reply = Some("m1".into());
        assert!(s.click("[id=composer]"));
        s.key(Press { key: Key::Enter, plain: None, mods: Mods::default(), repeat: false, text: None });
        assert_eq!(draft(&s), "");
        let Some(crate::cmd::Cmd::Post { was: w, .. }) = sent.borrow_mut().pop() else { panic!("it wasn't sent") };
        was.push(w);
    }
    for w in was.into_iter().rev() {
        s.app.chat_mut(&id).take_back(w);
    }
    assert_eq!(draft(&s), "  first :) \nsecond");
    assert_eq!(s.app.chat(&id).unwrap().reply.as_deref(), Some("m1"));
    let before = s.app.toasts.len();
    for _ in 0..3 {
        s.app.didnt_work("There isn’t enough free space on this disk".into());
    }
    assert_eq!(s.app.toasts.len(), before + 1);
    // Nothing happened for a while, and then there is something to say.
    warble_ui::window::Program::at(&mut s.app, 500.0);
    assert!(s.app.toast("Saved").until.is_some_and(|t| t > 504.0));
}

/// What someone types next lands where they expect it, and is only wrong once it was tried.
#[test]
fn fields_that_wait_for_something() {
    let mut s = screen("rconn", SIZE, false).unwrap();
    s.app.asks.clear();
    assert!(s.click("[aria-label=Use your own relay]"));
    assert!(s.app.own_relay);
    let [warble_ui::Ask::Focus(id, _)] = &s.app.asks[..] else { panic!("the field isn't asked for") };
    assert!(s.stage.find(&format!("[id={id}]")).is_some());

    let mut s = screen("linkwords", SIZE, false).unwrap();
    s.app.filled.words = vec!["abandon".into(); 12].into();
    s.app.filled.wrong = Some("Those words don’t fit.".into());
    s.show();
    assert!(s.stage.find("Those words don’t fit.").is_some());
    assert!(s.click("[id=first]"));
    s.stage.event(&mut s.app, warble_ui::Event::Text("x".into()));
    assert_eq!(s.app.filled.wrong, None);
}

/// A question can't be answered any more once you are out of the room, or the bot is.
#[test]
fn nobody_answers_a_bot_that_is_gone() {
    let id: crate::model::Id = "owls".into();
    for out in [Some(false), Some(true), None] {
        let mut s = screen("botyou", SIZE, false).unwrap();
        match out {
            Some(true) => s.app.room_mut(&id).unwrap().out = Some("judy".into()),
            Some(false) => s.app.people.get_mut("planner").unwrap().bot = None,
            None => {}
        }
        s.show();
        let all = s.stage.ui.told("Warble", 1.0);
        let is = |x: &str| all.nodes.iter().any(|(_, n)| n.label().or(n.value()).is_some_and(|l| l.contains(x)));
        assert_eq!(is("Your answer goes to"), out.is_none(), "{out:?}");
        assert_eq!(is("Closed"), out.is_some(), "{out:?}");
    }
}

/// Someone who was removed and asks to come back has one line for the room, which still opens what was sent before.
#[test]
fn a_room_that_you_want_back_shows_once() {
    let mut s = screen("askedback", SIZE, false).unwrap();
    let spins = |s: &super::Screen| {
        s.stage
            .ui
            .told("Warble", 1.0)
            .nodes
            .iter()
            .filter(|(_, n)| {
                n.label().is_some_and(|l| l.starts_with("Sunday Builders") || l.starts_with("Waiting to join"))
            })
            .count()
    };
    let with = spins(&s);
    s.app.waiting.clear();
    s.show();
    assert_eq!(with, spins(&s));
    let mut s = screen("askedback", SIZE, false).unwrap();
    assert!(s.stage.find("Show request").is_some() && s.stage.find("Delete room").is_none());
    assert!(s.click("Show request"));
    assert!(s.stage.find("Stop waiting").is_some());
}

/// The mark that turns beside a room you wait for is only for the eyes, so the line says it, whether the list is folded or not.
#[test]
fn the_line_of_a_room_says_that_you_wait() {
    for folded in [false, true] {
        let mut s = screen("waitadm", SIZE, false).unwrap();
        s.app.dlg = None;
        s.app.rail = folded;
        s.show();
        assert!(s.click("[aria-label=Waiting to join Thursday squad]"), "folded: {folded}");
        assert!(s.stage.find("Stop waiting").is_some());
    }
}

#[test]
fn a_screen_reader_hears_all_of_it() {
    let s = screen("main", SIZE, false).unwrap();
    let all = s.stage.ui.told("Warble", 1.0);
    let is = |x: &str| all.nodes.iter().any(|(_, n)| n.label().or(n.value()).is_some_and(|l| l.contains(x)));
    for x in ["Bob, 11:02: gg all. same time tomorrow?", "Yesterday", "Frank joined with Alice’s invite.", "👍 3"] {
        assert!(is(x), "{x}");
    }
    // The list on the left says which chat is open, who is there and where something is new.
    let told = |f: &dyn Fn(&str) -> bool| all.nodes.iter().any(|(_, n)| n.label().is_some_and(f));
    assert!(told(&|l| l.ends_with(" Online")) && told(&|l| l.ends_with(" New messages")));
    assert!(all.nodes.iter().any(|(_, n)| n.aria_current().is_some()));
    // The arrow keys move through what was found, while the focus stays in the field.
    let mut s = screen("search", SIZE, false).unwrap();
    s.stage.ui.focus_on("first", false, 0.0);
    let mut heard = vec![];
    for _ in 0..2 {
        let all = s.stage.ui.told("Warble", 1.0);
        let node = |id| all.nodes.iter().find(|(i, _)| *i == id).map(|(_, n)| n).unwrap();
        let hit = node(node(all.focus).active_descendant().expect("one is picked"));
        assert_eq!(hit.is_selected(), None, "what counts as selected can't be pressed on Windows");
        heard.push(hit.label().unwrap().to_owned());
        let mods = warble_ui::Mods::default();
        s.key(warble_ui::Press { key: warble_ui::Key::Down, plain: None, mods, repeat: false, text: None });
    }
    assert_ne!(heard[0], heard[1]);
    // What happened is one thing to say, with the time, but without what can be done about it.
    let mut s = screen("remove", SIZE, false).unwrap();
    s.app.dlg = None;
    s.show();
    let all = s.stage.ui.told("Warble", 1.0);
    let last = all.nodes.iter().rfind(|(_, n)| format!("{:?}", n.role()) == "Article").unwrap();
    assert_eq!(last.1.label(), Some("Walter joined with Frank’s invite. Now"));
    let mut mute = vec![];
    for name in boards::ALL {
        let s = screen(name, SIZE, false).unwrap();
        each_is_told_once(&s);
        for (_, n) in s.stage.ui.told("Warble", 1.0).nodes {
            let kind = format!("{:?}", n.role());
            let named = ["Button", "Switch", "Slider", "TextInput", "Dialog", "MenuItem", "RadioButton", "Tab"];
            if named.contains(&kind.as_str()) && n.label().is_none_or(str::is_empty) {
                mute.push(format!("{name}: {kind} {:?}", n.bounds()));
            }
        }
    }
    assert!(mute.is_empty(), "{mute:#?}");
}

/// What is picked from a list under a text field with a screen reader does the same as with the mouse, also if the arrow keys
/// are at another one.
#[test]
fn a_screen_reader_picks_from_a_list() {
    let mut s = screen("botcmd", SIZE, false).unwrap();
    s.stage.ui.focus_on("composer", false, 0.0);
    let all = crate::view::bots::commands(&s.app, &s.app.cur);
    let (bot, last) = all.last().unwrap().clone();
    assert!(all.len() > 1 && s.app.hi == 0);
    assert!(s.stage.press_told(&mut s.app, &format!("/{}", last.name)));
    s.show();
    let form = s.app.form.as_ref().expect("the command asks for more");
    assert_eq!((&form.bot, &form.command.name), (&bot, &last.name));
}

/// Every stream in the window for all of them can be made large with the keyboard and a screen reader too.
#[test]
fn a_stream_is_brought_into_focus_without_a_mouse() {
    let mut s = screen("grid", SIZE, false).unwrap();
    let first = s.app.grid_order().into_iter().find(|u| s.app.watch.contains(u)).unwrap();
    let l = format!("[aria-label=Focus {}]", s.app.name(&first));
    assert!(s.stage.press_told(&mut s.app, &l), "{l}");
    s.show();
    assert_eq!(s.app.grid.as_ref().unwrap().focus, Some(first));
    assert!(s.stage.press_told(&mut s.app, "[aria-label=Back to grid]"));
    s.show();
    assert_eq!(s.app.grid.as_ref().unwrap().focus, None);
}

/// The others may still want what this person sent, so clearing leaves it alone.
#[test]
fn clearing_keeps_what_you_sent() {
    use crate::model::ME;
    let mut a = screen("main", SIZE, false).unwrap().app;
    let of = |a: &crate::app::App, who: &str| a.usage.parts[1].iter().find(|(w, _)| &**w == who).unwrap().1;
    let (total, mine, bobs) = (a.usage.total, of(&a, ME), of(&a, "bob"));
    a.clear_space(1, &ME.into());
    assert_eq!((a.usage.total, of(&a, ME)), (total, mine));
    a.clear_space(1, &"bob".into());
    assert_eq!((a.usage.total, of(&a, "bob").all), (total - bobs.all, 0));
}

/// With many rooms, the one that opens comes into sight in the list too.
#[test]
fn the_open_room_can_be_seen_in_the_list() {
    let mut s = screen("main", (1000.0, 460.0), false).unwrap();
    // The part of its line that isn't scrolled away.
    let sight = |s: &mut super::Screen| {
        let all = s.stage.ui.told("Warble", 1.0).nodes;
        let line = all
            .iter()
            .map(|(_, n)| n)
            .find(|n| format!("{:?}", n.role()) == "Button" && n.label().is_some_and(|l| l.starts_with("Grace")));
        line.and_then(|n| n.bounds()).map_or(0.0, |b| b.y1 - b.y0)
    };
    assert!(sight(&mut s) < 10.0);
    s.app.go(&crate::app::dm("grace"));
    for _ in 0..40 {
        s.show();
    }
    assert!(sight(&mut s) > 25.0, "{}", sight(&mut s));
}

/// Only the main window fills the screen with a stream. Escape in another one leads back from there as well.
#[test]
fn escape_leaves_full_screen_from_any_window() {
    let mut a = screen("grid", SIZE, false).unwrap().app;
    a.full = Some("bob".into());
    let mut c = warble_ui::Cx::default();
    crate::view::streams::leave_full(&mut a, &mut c);
    assert!(a.full.is_some());
    let mods = warble_ui::Mods::default();
    c.press = Some(warble_ui::Press { key: warble_ui::Key::Escape, plain: None, mods, repeat: false, text: None });
    crate::view::streams::leave_full(&mut a, &mut c);
    assert!(a.full.is_none());
}

/// A button says that it opens a menu, and the menu what it belongs to.
#[test]
fn menus_have_names() {
    let mut s = screen("main", SIZE, false).unwrap();
    assert!(s.click("[id=title]"));
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let menu = all.iter().map(|(_, n)| n).find(|n| format!("{:?}", n.role()) == "Menu").unwrap();
    assert_eq!(menu.label(), Some(s.app.room(&s.app.cur).unwrap().name.as_str()));
}

/// What lies behind a dialog can't be pressed, so nobody hears of it either until the dialog is gone.
#[test]
fn nothing_behind_a_dialog_is_told() {
    let mut s = screen("idle", SIZE, false).unwrap();
    let has = |s: &super::Screen, x: &str| {
        s.stage.ui.told("Warble", 1.0).nodes.iter().any(|(_, n)| n.label().is_some_and(|l| l == x))
    };
    assert!(has(&s, "Join voice"));
    s.app.dlg = Some(crate::dialog::Dlg::Quit);
    s.show();
    assert!(!has(&s, "Join voice") && has(&s, "Cancel"));
    s.app.dlg = None;
    s.show();
    assert!(has(&s, "Join voice"));
}

/// A button for bold letters in an empty message box puts something there, but nothing that anyone could want to send.
#[test]
fn marks_alone_arent_sent() {
    let mut s = screen("main", SIZE, false).unwrap();
    let sent = Rc::new(RefCell::new(0));
    let count = sent.clone();
    s.app.core = Some(Rc::new(move |c| *count.borrow_mut() += u32::from(matches!(c, crate::cmd::Cmd::Post { .. }))));
    for (text, n) in [("****", 0), ("> ", 0), ("**a**", 1)] {
        let id = s.app.cur.clone();
        s.app.chat_mut(&id).draft = text.into();
        let mut c = warble_ui::Cx::default();
        s.app.post(&mut c);
        assert_eq!(*sent.borrow(), n, "{text}");
    }
}

/// Many people click everything twice. The second click doesn't undo the first one, but a later one does.
#[test]
fn a_double_click_opens_things_once() {
    use crate::app::View;
    use warble_ui::{Button, Event};
    let labels = ["New room", "New message", "Invite", "Settings", "Emoji", "Add a picture or file"];
    for what in labels.map(|l| format!("[aria-label={l}]")).iter().map(|l| &**l).chain(["[id=title]"]) {
        let mut s = screen("main", SIZE, false).unwrap();
        let open = |s: &super::Screen| s.app.menu.is_some() || s.app.dlg.is_some() || s.app.view != View::App;
        assert!(s.stage.point(&mut s.app, what), "{what}");
        for n in 1..=3 {
            s.stage.event(&mut s.app, Event::Down(Button::Left, n));
            s.show();
            s.stage.event(&mut s.app, Event::Up(Button::Left));
            s.show();
            assert!(open(&s), "{what} is open after click {n}");
        }
        s.stage.event(&mut s.app, Event::Down(Button::Left, 1));
        s.stage.event(&mut s.app, Event::Up(Button::Left));
        s.show();
        assert!(!open(&s) || what.contains("Settings"), "{what} closes with a click of its own");
    }
}

/// A button that opens a menu can be pressed without the mouse. On Windows, one that says so only offers to be opened.
#[test]
fn menus_open_when_they_are_told_to() {
    let mut s = screen("main", SIZE, false).unwrap();
    // The name over a direct chat opens a card.
    let room = std::mem::replace(&mut s.app.cur, "@alice".into());
    s.show();
    #[cfg(not(target_os = "macos"))]
    assert!(s.stage.open_told(&mut s.app, "[id=title]"));
    s.show();
    #[cfg(not(target_os = "macos"))]
    assert!(s.stage.close_told(&mut s.app, "[id=title]") && s.app.menu.is_none());
    s.app.cur = room;
    s.show();
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let opens: Vec<_> = all.iter().filter(|(_, n)| n.has_popup().is_some()).collect();
    assert!(opens.len() > 3);
    #[cfg(not(target_os = "macos"))]
    assert!(opens.iter().all(|(_, n)| n.is_expanded() == Some(false)));
    assert!(s.stage.open_told(&mut s.app, "[id=title]"));
    let was = s.app.menu.as_ref().unwrap().serial;
    s.show();
    // Only this one says that it is open, and opening it once more changes nothing.
    #[cfg(not(target_os = "macos"))]
    {
        let all = s.stage.ui.told("Warble", 1.0).nodes;
        assert_eq!(all.iter().filter(|(_, n)| n.has_popup().is_some() && n.is_expanded() == Some(true)).count(), 1);
        s.stage.open_told(&mut s.app, "[id=title]");
        assert_eq!(s.app.menu.as_ref().unwrap().serial, was);
        s.stage.close_told(&mut s.app, "[id=title]");
        assert!(s.app.menu.is_none());
    }
    let _ = was;
}

/// Words that stand apart on the screen aren't read as one.
#[test]
fn lines_are_read_with_their_gaps() {
    let mut s = screen("notices", SIZE, false).unwrap();
    s.show();
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let said = all.iter().filter_map(|(_, n)| n.label().or(n.value()));
    let seen: Vec<_> = said.filter_map(|s| s.split_once("Can see earlier messages")).collect();
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|(_, after)| after.is_empty() || after.starts_with(' ')), "{seen:?}");
}

/// A shortcut never takes what Warble does already, nor a key that people type with, unless it is held to talk.
#[test]
fn shortcuts_leave_room_to_type() {
    let mut a = screen("sptt", SIZE, false).unwrap().app;
    for k in ["Ctrl+K", "M"] {
        a.capture = Some("Mute");
        let was = a.key("Mute").to_owned();
        a.captured(k);
        assert_eq!((a.key("Mute"), a.capture), (was.as_str(), Some("Mute")), "it waits for another one");
    }
    a.captured("Ctrl+J");
    assert_eq!((a.key("Mute"), a.capture), ("Ctrl+J", None));
    a.capture = Some("Push to talk");
    a.captured("T");
    assert_eq!(a.key("Push to talk"), "T");
}

/// A button puts marks around the words that are picked, a second click takes them away, and each step can be undone. What
/// was typed in one chat never comes back in another one.
#[test]
fn marks_come_and_go() {
    let mut s = screen("main", SIZE, false).unwrap();
    let press = |c: char| {
        let mac = cfg!(target_os = "macos");
        let mods = warble_ui::Mods { ctrl: !mac, meta: mac, ..warble_ui::Mods::default() };
        warble_ui::Press { key: warble_ui::Key::Char(c.into()), plain: Some(c), mods, repeat: false, text: None }
    };
    let draft = |s: &super::Screen| s.app.chat(&s.app.cur).unwrap().draft.clone();
    assert!(s.click("[id=composer]"));
    s.stage.event(&mut s.app, warble_ui::Event::Text("two words".into()));
    s.show();
    s.key(press('a'));
    for want in ["**two words**", "two words", "**two words**"] {
        assert!(s.click("[aria-label=Bold]"));
        assert_eq!(draft(&s), want);
    }
    // The same through a screen reader, which moves the focus to the button.
    assert!(s.stage.press_told(&mut s.app, "[aria-label=Italic]"));
    s.show();
    assert_eq!(draft(&s), "***two words***");
    s.click("[id=composer]");
    for want in ["**two words**", "two words"] {
        s.key(press('z'));
        assert_eq!(draft(&s), want);
    }

    let other = s.app.rooms.iter().map(|(id, _)| id.clone()).find(|id| *id != s.app.cur).unwrap();
    s.app.go(&other);
    s.show();
    s.show();
    let was = draft(&s);
    s.key(press('z'));
    assert_eq!(draft(&s), was);
}

/// The microphone isn't open any longer than the page that shows it.
#[test]
fn the_mic_test_ends_with_its_page() {
    let mut a = screen("main", SIZE, false).unwrap().app;
    a.settings("voice");
    a.toggle_mic_test();
    assert!(!a.end_mic_test() && a.mic_test.is_some());
    a.settings("profile");
    assert!(a.end_mic_test() && a.mic_test.is_none());
    a.settings("voice");
    a.toggle_mic_test();
    a.go(&a.cur.clone());
    assert!(a.end_mic_test() && !a.end_mic_test());
    a.settings("voice");
    a.toggle_mic_test();
    a.covered = true;
    assert!(a.end_mic_test() && a.mic_test.is_none());
}

/// Whatever is being edited, and however wide the window is, the box for it stays clear of the next message.
#[test]
fn an_edited_message_keeps_its_place() {
    let word = "Donaudampfschifffahrtselektrizitaetenhauptbetriebswerkb";
    for wide in (360..1240).step_by(20) {
        let mut s = screen("main", (wide as f32, 800.0), false).unwrap();
        let id = s.app.cur.clone();
        let c = s.app.chat_mut(&id);
        let i = c.msgs.len() - 2;
        c.msgs[i].text = word.into();
        c.edit = Some((c.msgs[i].id.clone(), word.into()));
        s.show();
        let Some(edit) = s.stage.find("[id=edit]") else { continue };
        let nodes = &s.stage.ui.tree.nodes;
        let has = |i: usize, class: &str| nodes[i].classes.contains(&warble_ui::css::atom(class));
        let up = |i: usize| nodes[i].parent as usize;
        let end = |i: usize| nodes[i].rect.y + nodes[i].rect.h;
        let mut at = edit;
        while !has(at, "m") {
            assert!(end(at) <= end(up(at)) + 0.5, "{wide}: {:?} in {:?}", nodes[at].rect, nodes[up(at)].rect);
            at = up(at);
        }
        let next = (0..nodes.len()).filter(|i| has(*i, "m") && nodes[*i].rect.y > nodes[at].rect.y);
        let top = next.map(|i| nodes[i].rect.y).fold(f32::MAX, f32::min);
        assert!(end(at) <= top + 0.5, "{wide}: {:?} until {top}", nodes[at].rect);
        let save = up(s.stage.find("Save").unwrap());
        assert!(nodes[save].rect.y >= end(edit) - 0.5, "{wide}: {:?} {:?}", nodes[edit].rect, nodes[save].rect);
    }
}

/// Someone pastes a long log, with words in every line that the dictionary doesn't know, and goes on typing.
#[test]
fn a_long_text_stays_quick() {
    let mut s = screen("main", SIZE, false).unwrap();
    let line = "2026-12-31 12:00:00 INFO teh thing went throuhg after 12 ms, and nobody noticed\n";
    for w in ["teh", "throuhg"] {
        s.app.spelled.insert(w.into(), Some(vec![]));
    }
    s.app.prefs.spelling = true;
    let id = s.app.cur.clone();
    s.app.chat_mut(&id).draft = line.repeat(600);
    s.show();
    assert!(s.click("[id=composer]"));
    let write = |s: &mut super::Screen, text: &str| {
        let start = std::time::Instant::now();
        s.stage.event(&mut s.app, warble_ui::Event::Text(text.into()));
        s.show();
        s.stage.ui.draw(&mut warble_ui::paint::Scene::new(1.0), 1.0);
        start.elapsed()
    };
    let took = write(&mut s, "a");
    println!("{took:?}");
    let c = s.app.chat(&id).unwrap();
    assert!(c.draft.len() == line.len() * 600 + 1 && c.files.is_empty());
    assert!(took.as_secs_f32() < 1.0, "{took:?}");
    // What doesn't fit any more goes along as a file, and what was there stays.
    let took = write(&mut s, &line.repeat(4_000));
    let c = s.app.chat(&id).unwrap();
    assert_eq!((c.draft.len(), c.files.len()), (line.len() * 600 + 1, 1));
    assert_eq!((c.files[0].name.as_str(), c.files[0].size), ("message.txt", line.len() as u64 * 4_000));
    assert!(took.as_secs_f32() < 5.0, "{took:?}");
}

/// Return presses the button that a dialog is about. A red one takes a click or the Tab key first.
#[test]
fn return_answers_a_dialog() {
    use crate::dialog::Dlg;
    let mods = warble_ui::Mods::default();
    let enter = warble_ui::Press { key: warble_ui::Key::Enter, plain: None, mods, repeat: false, text: None };
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.wishes.push(crate::app::act(|a, c| a.ask(c, Dlg::Quit)));
    s.show();
    assert!(s.app.dlg.is_some() && !s.app.quit);
    s.key(enter.clone());
    assert!(s.app.quit);

    let mut s = screen("main", SIZE, false).unwrap();
    let room = s.app.cur.clone();
    s.app.wishes.push(crate::app::act(move |a, c| a.ask(c, Dlg::leave(&room))));
    s.show();
    s.key(enter);
    assert!(s.app.dlg.is_some(), "leaving takes more than that");
}

/// A picture that isn't here says so, and a click gets it.
#[test]
fn a_missing_picture_loads_with_a_click() {
    use crate::cmd::Cmd;
    use crate::model::{Att, Have};
    let mut s = screen("main", SIZE, false).unwrap();
    let mut found = None;
    for m in &mut s.app.chat_mut(&s.app.cur.clone()).msgs {
        if let Some(Att::Picture(f)) = m.files.first_mut() {
            (f.picture, f.have) = (None, Have::There);
            found = Some((m.id.clone(), f.name.clone()));
        }
    }
    let (msg, name) = found.unwrap();
    s.show();
    let sent = Rc::new(RefCell::new(None));
    let to = sent.clone();
    s.app.core = Some(Rc::new(move |x| {
        if let Cmd::GetFile { msg, at, .. } = x {
            *to.borrow_mut() = Some((msg, at));
        }
    }));
    assert!(s.stage.press_told(&mut s.app, &format!("[aria-label=Download {name}]")));
    assert_eq!(*sent.borrow(), Some((msg, 0)));
}

/// A picture that is too large to open by itself says so and opens with a click. One that can't be opened can be saved.
#[test]
fn a_picture_that_doesnt_show_says_why() {
    use crate::cmd::Cmd;
    use crate::model::{Att, Shut};
    let mut s = screen("main", SIZE, false).unwrap();
    let shut = |s: &mut super::Screen, why| {
        let mut name = None;
        for m in &mut s.app.chat_mut(&s.app.cur.clone()).msgs {
            if let Some(Att::Picture(f)) = m.files.first_mut() {
                (f.picture, f.shut) = (None, Some(why));
                name = Some(f.name.clone());
            }
        }
        s.show();
        name.unwrap()
    };
    let asked = Rc::new(RefCell::new(0));
    let n = asked.clone();
    s.app.core = Some(Rc::new(move |x| *n.borrow_mut() += usize::from(matches!(x, Cmd::GetFile { .. }))));
    let name = shut(&mut s, Shut::Huge);
    assert!(s.stage.press_told(&mut s.app, &format!("[aria-label=Show {name}]")));
    assert_eq!(*asked.borrow(), 1);
    let name = shut(&mut s, Shut::Broken);
    assert!(s.stage.press_told(&mut s.app, &format!("[aria-label=Save {name}]")));
    assert_eq!((*asked.borrow(), s.app.choose.len()), (1, 1));
}

/// A screen reader can't take the same thing twice, and that would end the app.
fn each_is_told_once(s: &super::Screen) {
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let mut seen = std::collections::HashSet::new();
    assert!(all.iter().all(|(id, _)| seen.insert(*id)));
    let mut under = std::collections::HashSet::new();
    assert!(all.iter().flat_map(|(_, n)| n.children()).all(|k| seen.contains(k) && under.insert(*k)));
}

/// In a narrow window the list on the left lies over the chat. Whoever points at it there has to find it, not the chat.
#[test]
fn a_screen_reader_finds_what_is_on_top() {
    let mut s = screen("main", (600.0, 700.0), false).unwrap();
    s.app.rail = false;
    s.show();
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let node = |id| all.iter().find(|(i, _)| *i == id).map(|(_, n)| n).unwrap();
    let in_bar = |id| {
        let up = |id: &_| all.iter().find(|(_, n)| n.children().contains(id)).map(|(i, _)| *i);
        std::iter::successors(Some(id), up).any(|i| node(i).label() == Some("Rooms and messages"))
    };
    let mut found = 0;
    for (id, n) in all.iter().filter(|(i, n)| format!("{:?}", n.role()) == "Button" && in_bar(*i)) {
        let b = n.bounds().unwrap();
        if b.y1 - b.y0 <= 1.0 {
            continue; // It is scrolled out of sight.
        }
        let (x, y) = ((b.x0 + b.x1) / 2.0, (b.y0 + b.y1) / 2.0);
        // As screen readers do it: the last one there, then the last one in that.
        let mut at = all.last().unwrap().0;
        while let Some(k) = node(at)
            .children()
            .iter()
            .rfind(|k| node(**k).bounds().is_some_and(|b| (b.x0..b.x1).contains(&x) && (b.y0..b.y1).contains(&y)))
        {
            at = *k;
        }
        assert_eq!(node(at).label(), n.label(), "{id:?}");
        found += 1;
    }
    assert!(found > 5, "{found}");
}

/// Someone's clock was wrong, so the days in a chat go back and forth.
#[test]
fn a_day_can_come_twice() {
    let mut s = screen("main", SIZE, false).unwrap();
    let (now, day) = (s.app.clock, 86_400_000);
    let msgs = &mut s.app.chat_mut("owls").msgs;
    let from = msgs.len() - 4;
    for (i, m) in msgs[from..].iter_mut().enumerate() {
        m.at = now - day * (i as i64 % 2);
    }
    s.show();
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let days = |x: &str| all.iter().filter(|(_, n)| n.value() == Some(x)).count();
    assert!(days("Yesterday") >= 2 && days("Today") >= 2);
    each_is_told_once(&s);
}

#[test]
fn copied_text_is_whole() {
    let mut s = screen("main", SIZE, false).unwrap();
    let own = s.app.room("owls").unwrap().emoji[0].name.clone();
    let text = format!("look :{own}: at https://example.com/a now");
    s.app.chat_mut("owls").msgs.last_mut().unwrap().text.clone_from(&text);
    s.show();
    let words = s.stage.find("look ").unwrap();
    let nodes = &s.stage.ui.tree.nodes;
    let at = nodes[nodes[words].parent as usize].rect;
    s.stage.event(&mut s.app, warble_ui::Event::Move(warble_ui::Point::new(at.x + 5.0, at.y + 8.0)));
    s.stage.event(&mut s.app, warble_ui::Event::Down(warble_ui::Button::Left, 3));
    s.stage.event(&mut s.app, warble_ui::Event::Up(warble_ui::Button::Left));
    assert_eq!(s.stage.ui.picked().as_deref(), Some(text.as_str()));
}

/// Whoever you call is offered for watching as in a room, also in the window that holds all streams.
#[test]
fn a_stream_in_a_call_can_be_watched() {
    let mut s = screen("incall", SIZE, false).unwrap();
    s.app.edit("alice").stream = Some(super::stream("The Lantern Coast", "sea", "1080p, 60 fps", true, &[]));
    s.show();
    assert!(s.click("1 stream") || s.click("[aria-label=1 stream]"));
    assert!(s.app.panel);
    assert!(s.click("Watch"), "it is there to be watched");
    let alice: crate::model::Id = "alice".into();
    assert_eq!(s.app.watch, std::slice::from_ref(&alice));
    s.app.unwatch(&alice);
    s.app.open_streams_window();
    assert_eq!(s.app.grid_order(), std::slice::from_ref(&alice));
    assert_eq!(s.app.title_of(&s.app.grid.as_ref().unwrap().room), Some(s.app.name(&alice)));
    // It says so only where the call is.
    s.app.grid = None;
    s.app.go(&"owls".into());
    assert!(!s.app.live("owls").contains(&alice));
    s.app.call = None;
    assert!(s.app.live("@alice").is_empty());
}

/// Over a game, a call has a window of its own that fits the card and doesn't bring the big one up.
#[test]
fn a_call_over_a_game() {
    let mut s = screen("ringgame", crate::view::dialogs::RING, false).unwrap();
    let nodes = &s.stage.ui.tree.nodes;
    let r = nodes[s.stage.find("[role=alertdialog]").unwrap()].rect;
    let (w, h) = crate::view::dialogs::RING;
    assert!(r.x >= 0.0 && r.y >= 0.0 && r.x + r.w == w - 16.0 && r.y + r.h == h - 16.0, "{r:?} in {w} by {h}");
    s.app.hidden = true;
    assert!(s.click("[aria-label=Answer]"));
    assert!(s.app.ringing.is_none() && s.app.call.is_some() && s.app.hidden);
}

/// What lies over a stream that fills the screen goes away while the pointer rests, but not from under the keyboard.
#[test]
fn a_full_stream_is_left_alone() {
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("full", SIZE, false).unwrap();
    let seen = |s: &super::Screen| s.stage.ui.tree.nodes[s.stage.find(".ov").unwrap()].style.opacity;
    assert!(s.stage.point(&mut s.app, ".vid"));
    s.show();
    assert_eq!(seen(&s), 1.0);
    s.app.still.1 = true;
    s.show();
    assert_eq!((seen(&s), s.stage.ui.cursor), (0.0, warble_ui::style::Cursor::None));
    s.key(Press { key: Key::Tab, plain: None, mods: Mods::default(), repeat: false, text: None });
    assert_eq!(seen(&s), 1.0);
    s.stage.ui.focus = None;
    s.show();
    assert_eq!(seen(&s), 0.0);
    s.stage.event(&mut s.app, warble_ui::Event::Move(warble_ui::Point::new(300.0, 300.0)));
    s.show();
    assert_eq!((seen(&s), s.app.still.1), (1.0, false));
}

/// Whoever opens a chat with more new messages than fit into the window sees how many there are, and one click leads to
/// the first of them.
#[test]
fn the_first_new_message_is_a_click_away() {
    let mut s = screen("catchup", (1000.0, 600.0), false).unwrap();
    let id = s.app.cur.clone();
    let bar = |s: &super::Screen| s.stage.find(".late").is_some();
    let inside = |s: &super::Screen, what: &str| {
        let rect = |x: &str| s.stage.find(x).map(|i| s.stage.ui.tree.nodes[i].rect).unwrap();
        let (r, list) = (rect(what), rect("[id=messages]"));
        r.y >= list.y && r.bottom() <= list.bottom()
    };
    assert!(bar(&s) && !inside(&s, ".new"));
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    assert!(all.iter().any(|(_, n)| n.label().is_some_and(|l| l.starts_with("36 new messages"))));
    assert!(s.click(".late"));
    s.show();
    assert!(!bar(&s) && inside(&s, ".new"));
    // It doesn't come back on the way down.
    s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, 5000.0), false));
    s.show();
    assert!(!bar(&s) && !inside(&s, ".new"));

    // Going up by hand does the same.
    s.app.chat_mut(&id).missed = 36;
    s.show();
    assert!(bar(&s));
    assert!(s.stage.point(&mut s.app, "[id=messages]"));
    s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, -5000.0), false));
    s.show();
    assert!(!bar(&s) && s.app.chat(&id).unwrap().missed == 0);

    // With enough room, there is nothing to say.
    let mut s = screen("catchup", (1000.0, 3000.0), false).unwrap();
    s.show();
    assert!(!bar(&s) && inside(&s, ".new"));
}

/// The way back to the newest message is only there while that is out of sight, however it came back.
#[test]
fn the_way_down_goes_away() {
    let mut s = screen("main", (1000.0, 600.0), false).unwrap();
    let wheel = |s: &mut super::Screen, by: f32| {
        assert!(s.stage.point(&mut s.app, "[id=messages]"));
        s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, by), true));
        s.show();
    };
    assert_eq!(s.app.far, 0);
    wheel(&mut s, -400.0);
    assert_eq!(s.app.far, 1);
    wheel(&mut s, 5000.0);
    assert_eq!(s.app.far, 0);
    // Another chat opens at its end.
    wheel(&mut s, -400.0);
    s.app.far = 2;
    let (first, other) = (s.app.cur.clone(), s.app.dms[0].clone());
    s.app.dm(&other);
    s.show();
    assert_eq!(s.app.far, 0);
    // So does a chat that comes back after the settings.
    s.app.go(&first);
    s.show();
    wheel(&mut s, -400.0);
    assert_eq!(s.app.far, 1);
    s.app.settings("profile");
    s.show();
    s.app.go(&first);
    s.show();
    for ask in std::mem::take(&mut s.app.asks) {
        s.stage.ui.grant(ask, &mut s.app, s.stage.now);
    }
    s.show();
    assert_eq!(s.app.far, 0);
}

/// A button that moves along between the press and the release is still the same button.
#[test]
fn a_click_survives_what_comes_and_goes() {
    use warble_ui::{Button, Event};
    let mut s = screen("missed", SIZE, false).unwrap();
    assert!(s.app.call.is_none());
    s.app.edit("alice").note = String::new();
    s.show();
    assert!(s.stage.point(&mut s.app, "Call"));
    s.stage.event(&mut s.app, Event::Down(Button::Left, 1));
    s.app.edit("alice").note = "Back soon".into();
    s.show();
    s.stage.event(&mut s.app, Event::Up(Button::Left));
    assert!(s.app.call.is_some());
}

/// What has closed can't be shared any more, and leaves its place empty.
#[test]
fn a_closed_window_is_not_shared() {
    let mut s = screen("share", SIZE, false).unwrap();
    let Some(crate::dialog::Dlg::Share { kind, at, .. }) = s.app.dlg.clone() else { panic!("the list is open") };
    let i = s.app.sources.iter().position(|x| x.kind == kind).unwrap() + at;
    s.app.sources[i].gone = true;
    s.show();
    s.app.share = None;
    s.app.start_share();
    assert!(s.app.share.is_none() && s.app.dlg.is_some());
}

/// Only a call you are in tells who talks, so nobody does any more once you have left it.
#[test]
fn nobody_goes_on_talking_after_you_left() {
    let mut s = screen("main", SIZE, false).unwrap();
    assert!(s.app.people.values().any(|p| p.talk));
    s.app.leave();
    assert!(!s.app.people.values().any(|p| p.talk) && !s.app.talking(crate::model::ME));
}

/// A chat that was opened at an early message stays where it is while the next ones are loaded, and finds its end again.
#[test]
fn an_early_message_and_the_way_back() {
    use crate::cmd::Cmd;
    let mut s = screen("main", (1000.0, 600.0), false).unwrap();
    let sent = Rc::new(RefCell::new(Vec::new()));
    let into = sent.clone();
    s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
    let id = s.app.cur.clone();
    let made = |a: &super::App, r: std::ops::Range<usize>| -> Vec<crate::model::Msg> {
        let one = |i: usize| crate::model::Msg { id: format!("n{i}").into(), text: format!("number {i}"), ..a.mine() };
        r.map(one).collect()
    };
    let grant = |s: &mut super::Screen| {
        // What was asked for meanwhile waits for the new picture.
        s.stage.ui.stale = true;
        for ask in std::mem::take(&mut s.app.asks) {
            s.stage.ui.grant(ask, &mut s.app, 0.0);
        }
        s.show();
    };
    let put = |s: &mut super::Screen, r: std::ops::Range<usize>, later: bool| {
        let msgs = made(&s.app, r);
        let c = s.app.chat_mut(&id);
        (c.msgs, c.more, c.later, c.asked) = (msgs, true, later, false);
        s.app.arrive(&id);
        grant(s);
    };
    let at = |s: &super::Screen, what: &str| s.stage.ui.tree.nodes[s.stage.find(what).expect(what)].rect;
    let inside = |s: &super::Screen, what: &str| {
        let (l, m) = (at(s, "[id=messages]"), at(s, what));
        m.y >= l.y - 1.0 && m.bottom() <= l.bottom() + 1.0
    };
    let wheel = |s: &mut super::Screen, by: f32| {
        assert!(s.stage.point(&mut s.app, "[id=messages]"));
        s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, by), false));
        s.show();
    };
    put(&mut s, 900..1000, false);
    assert!(inside(&s, "[id=m-n999]"));

    sent.borrow_mut().clear();
    s.app.jump(&mut warble_ui::Cx::default(), &id, &"n25".into());
    assert!(matches!(&sent.borrow()[..], [Cmd::Around { .. }]));
    put(&mut s, 0..240, true);
    assert!(inside(&s, "[id=m-n25]"), "it goes to the message itself");
    assert!(s.app.hit.is_some());

    // The end of what is loaded isn't the end of the chat.
    sent.borrow_mut().clear();
    wheel(&mut s, 50_000.0);
    assert!(matches!(&sent.borrow()[..], [Cmd::Newer(_)]));
    assert!(inside(&s, "[id=m-n239]"));
    let was = at(&s, "[id=m-n239]").y;
    put(&mut s, 0..300, true);
    assert!((at(&s, "[id=m-n239]").y - was).abs() < 1.0, "nothing moves under the eyes");

    // The button leads to the newest message.
    sent.borrow_mut().clear();
    assert!(s.click(".latest"));
    assert!(matches!(&sent.borrow()[..], [Cmd::Newest(_)]));
    put(&mut s, 900..1000, false);
    assert!(inside(&s, "[id=m-n999]"));
    assert!(s.stage.find(".latest").is_none());
    put(&mut s, 900..1001, false);
    assert!(inside(&s, "[id=m-n1000]"), "it follows along again");

    // Whoever goes elsewhere after a jump finds the end of the chat when they come back.
    s.app.jump(&mut warble_ui::Cx::default(), &id, &"n25".into());
    put(&mut s, 0..240, true);
    sent.borrow_mut().clear();
    s.app.go(&"build".into());
    assert!(sent.borrow().iter().any(|c| matches!(c, Cmd::Newest(chat) if *chat == id)));
    grant(&mut s);
    put(&mut s, 900..1001, false);
    sent.borrow_mut().clear();
    s.app.go(&id);
    grant(&mut s);
    assert!(inside(&s, "[id=m-n1000]"));
    assert!(!sent.borrow().iter().any(|c| matches!(c, Cmd::Newest(_))));

    // Further up, what is far below goes when more is put in above, and nothing moves for that either.
    put(&mut s, 821..1001, false);
    s.app.shown = 180;
    s.show();
    sent.borrow_mut().clear();
    wheel(&mut s, -50_000.0);
    assert!(matches!(&sent.borrow()[..], [Cmd::Older(_)]));
    let was = at(&s, "[id=m-n821]").y;
    put(&mut s, 761..941, true);
    assert!((at(&s, "[id=m-n821]").y - was).abs() < 1.0);

    // Every message that is loaded costs time with each letter, so the many above the end go once it is reached.
    put(&mut s, 700..1001, false);
    s.app.shown = 301;
    s.show();
    sent.borrow_mut().clear();
    wheel(&mut s, 50_000.0);
    assert!(matches!(&sent.borrow()[..], [Cmd::Newest(_)]), "{}", sent.borrow().len());
    put(&mut s, 941..1001, false);
    assert!(inside(&s, "[id=m-n1000]"));
    assert_eq!(s.app.shown, crate::app::SHOWN);
}

/// Names can have more than one word, and what comes after a name isn't part of it.
#[test]
fn names_after_an_at() {
    use crate::view::chat::{Offer, offer};
    let mut s = screen("main", SIZE, false).unwrap();
    let id = s.app.cur.clone();
    let who: Vec<crate::model::Id> =
        s.app.room(&id).unwrap().members.iter().map(|m| m.0.clone()).filter(|u| &**u != crate::model::ME).collect();
    for (u, name) in who.iter().zip(["Ada", "Ada Lovelace", "Jean-Luc", "O'Neil"]) {
        s.app.people.get_mut(u).unwrap().name = name.into();
    }
    let mut offered = |text: &str| -> Vec<String> {
        s.app.chat_mut(&id).draft = text.into();
        s.app.caret = text.len();
        match offer(&s.app, &id) {
            Offer::People(at, l) => {
                assert_eq!(&text[at..=at], "@");
                l.iter().map(|u| s.app.name(u)).collect()
            }
            _ => vec![],
        }
    };
    assert_eq!(offered("hi @ad"), ["Ada", "Ada Lovelace"]);
    assert_eq!(offered("@Jean-l"), ["Jean-Luc"]);
    assert_eq!(offered("@o'n"), ["O'Neil"]);
    for none in ["@Ada ", "@Ada lov", "@Jean-Luc is", "me@ad", "@ ", "@nobody"] {
        assert!(offered(none).is_empty(), "{none}");
    }
    s.app.people.get_mut(&who[0]).unwrap().name = "Bea".into();
    let mut offered = |text: &str| {
        s.app.chat_mut(&id).draft = text.into();
        s.app.caret = text.len();
        matches!(offer(&s.app, &id), Offer::People(_, l) if l.len() == 1 && l[0] == who[1])
    };
    assert!(offered("@Ada ") && offered("@ada lov") && !offered("@Ada Lovelace "));
}

/// Leaving the end of a chat changes the screen around it at once, before anything has moved.
#[test]
fn a_jump_from_the_end_gets_there() {
    use warble_ui::Ask;
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.menu = None;
    let id = s.app.cur.clone();
    let one = s.app.chat(&id).unwrap().msgs.iter().find(|m| m.notice.is_none() && m.files.is_empty()).unwrap().clone();
    let msg = |n: usize| crate::model::Msg { id: format!("n{n}").into(), re: None, reactions: vec![], ..one.clone() };
    s.app.chat_mut(&id).msgs = (0..100).map(msg).collect();
    s.stage.ui.grant(Ask::ScrollEnd("messages".into()), &mut s.app, 0.0);
    s.show();
    let view = s.view;
    s.stage.ui.stale = true;
    s.stage.ui.grant(Ask::ScrollTo("m-n40".into()), &mut s.app, 1.0);
    for _ in 0..2 {
        s.stage.ui.show(view(&s.app), 1.0);
        s.app.far = 1;
    }
    let there = |s: &super::Screen| {
        let rect = |what: &str| s.stage.ui.tree.nodes[s.stage.find(what).expect(what)].rect;
        let (l, m) = (rect("[id=messages]"), rect("[id=m-n40]"));
        assert!((l.center().y - m.center().y).abs() < 20.0, "{l:?} {m:?}");
    };
    s.stage.ui.frame(2.0);
    there(&s);
    // It also stays there when everything around it gets longer, as when pictures arrive.
    for (from, to) in [(0, 20), (20, 40), (41, 60)] {
        for m in &mut s.app.chat_mut(&id).msgs[from..to] {
            m.text = "one line\n".repeat(30);
        }
        s.show();
        there(&s);
    }
    // The settings take the place of the chat for a while.
    s.app.settings("profile");
    s.app.asks.clear();
    s.show();
    assert!(s.stage.find("[id=messages]").is_none());
    s.app.view = crate::app::View::App;
    s.show();
    there(&s);
    // Whoever scrolls on is free again.
    assert!(s.stage.point(&mut s.app, "[id=messages]"));
    s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, 900.0), false));
    s.show();
    assert!(s.stage.ui.tree.nodes[s.stage.find("[id=m-n40]").unwrap()].rect.y < 0.0);
}

/// The qualities of a stream in a window of its own are in that window, however small it is.
#[test]
fn a_menu_opens_where_its_button_is() {
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("popped", (440.0, 248.0), false).unwrap();
    s.stage.ui.name = "pop bob".into();
    assert!(s.click("[aria-label=Quality of Bob’s stream]"));
    assert_eq!(s.app.menu.as_ref().map(|m| &*m.win), Some("pop bob"));
    assert!(crate::view::menus(&s.app, "main").is_none());
    let i = s.stage.find("[id=menu]").unwrap();
    let r = s.stage.ui.tree.nodes[i].rect;
    assert!(r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= 440.0 && r.y + r.h <= 248.0, "{r:?}");
    s.key(Press { key: Key::Escape, plain: None, mods: Mods::default(), repeat: false, text: None });
    assert!(s.app.menu.is_none());
}

/// The arrow keys go from one picture of a chat to the next.
#[test]
fn pictures_in_a_row() {
    use crate::dialog::Dlg;
    use crate::model::Att;
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("image", SIZE, false).unwrap();
    let press = |s: &mut super::Screen, key| {
        s.key(Press { key, plain: None, mods: Mods::default(), repeat: false, text: None });
        let Some(Dlg::Image { msg, at, .. }) = &s.app.dlg else { panic!("it was closed") };
        (msg.clone(), *at)
    };
    let mut more = s.app.chat("owls").unwrap().msg("o9").unwrap().clone();
    more.files.push(more.files[0].clone());
    more.id = "o99".into();
    s.app.chat_mut("owls").msgs.push(more);
    s.show();
    let c = s.app.chat("owls").unwrap();
    let all: Vec<_> = c
        .msgs
        .iter()
        .flat_map(|m| (0..m.files.len()).map(move |i| (m, i)))
        .filter(|(m, i)| matches!(&m.files[*i], Att::Picture(f) if f.picture.is_some()))
        .map(|(m, i)| (m.id.clone(), i))
        .collect();
    assert!(all.len() > 1);
    for _ in 0..all.len() {
        press(&mut s, Key::Left);
    }
    assert_eq!(press(&mut s, Key::Left), all[0]);
    for x in &all[1..] {
        assert_eq!(press(&mut s, Key::Right), *x);
    }
    assert_eq!(press(&mut s, Key::Right), *all.last().unwrap(), "it stays at the last one");
    // The arrows at the edges do the same. They keep their place, and the one that turns grey leaves the keys alone.
    let place = |s: &super::Screen, what: &str| {
        let i = s.stage.find(&format!("[aria-label={what}]")).unwrap();
        s.stage.ui.tree.nodes[i].rect
    };
    let was = (place(&s, "Previous picture"), place(&s, "Next picture"));
    assert!(was.0.x < 20.0 && was.1.x + was.1.w > SIZE.0 - 20.0, "{was:?}");
    for _ in 1..all.len() {
        assert!(s.click("[aria-label=Previous picture]"));
        assert_eq!((place(&s, "Previous picture"), place(&s, "Next picture")), was);
    }
    assert_eq!(press(&mut s, Key::Left), all[0]);
    assert_eq!(press(&mut s, Key::Right), all[1], "the keys go on");
}

/// Each invite has its own entry and its own dialog, and giving up on one leaves the others alone.
#[test]
fn several_rooms_wait_beside_each_other() {
    let mut s = screen("waitadm", SIZE, false).unwrap();
    let den = crate::app::Waiting { id: "den".into(), room: "Den".into(), admin: false, ..s.app.waiting[0].clone() };
    s.app.waiting.push(den);
    s.show();
    assert!(s.app.shows_invite_to("thu") && !s.app.shows_invite_to("den"));
    assert!(s.click("Stop waiting"), "stop waiting");
    assert_eq!(s.app.waiting.iter().map(|w| &*w.id).collect::<Vec<_>>(), ["den"]);
    assert!(s.app.dlg.is_none());
}

/// What turns while something loads gets every picture of the screen at first. If it goes on for long, or nobody is at the
/// window, it takes few of them, and nothing else may keep the screen busy.
#[test]
fn a_wheel_turns_quietly() {
    let mut s = screen("waitadm", SIZE, false).unwrap();
    s.show();
    let wait = |s: &super::Screen| s.stage.ui.due(s.stage.now).unwrap() - s.stage.now;
    let turn = |s: &mut super::Screen| {
        for _ in 0..25 {
            s.stage.now += 0.9;
            s.stage.ui.frame(s.stage.now);
        }
    };
    assert!(wait(&s) <= 0.0);
    s.stage.ui.awake = false;
    assert!((0.02..0.05).contains(&wait(&s)));
    s.stage.ui.awake = true;
    turn(&mut s);
    assert!((0.02..0.05).contains(&wait(&s)));
    s.stage.ui.weak = true;
    assert!(wait(&s) > 0.05);
}

/// Once everything has come to rest, no screen asks for another picture, except for what turns on and on. What only starts to
/// move later doesn't ask for any until then.
#[test]
fn nothing_is_drawn_while_nothing_moves() {
    for name in boards::ALL {
        let mut s = screen(name, SIZE, false).unwrap();
        let (from, mut n) = (s.stage.now, 0);
        while s.stage.now < from + 30.0 {
            let Some(d) = s.stage.ui.due(s.stage.now) else { break };
            s.stage.now = d.max(s.stage.now + 1.0 / 60.0);
            if s.stage.ui.sized(&mut s.app, s.stage.now) || s.stage.ui.stale {
                s.stage.ui.show(crate::view::main(&s.app), s.stage.now);
            }
            s.stage.ui.frame(s.stage.now);
            n += 1;
        }
        // A caret blinks about twice a second.
        let caret = s.stage.ui.tree.nodes.iter().any(|n| n.is_field() && n.has(warble_ui::tree::flag::FOCUS));
        let most = if caret { 100 } else { 40 };
        assert!(s.stage.ui.goes_on() || n < most, "{name}: {n} pictures");
    }
}

/// What follows the hand is where the hand is with the very next picture, and stays there.
#[test]
fn the_hand_is_followed_at_once() {
    use warble_ui::{Button, Event, Point};
    let mut s = screen("main", SIZE, false).unwrap();
    s.show();
    let list = |s: &super::Screen| {
        let i = s.stage.find("[id=messages]").unwrap();
        let n = &s.stage.ui.tree.nodes[i];
        (n.rect, n.reach.1, s.stage.ui.tree.keep[&n.id].scroll.1)
    };
    let frame = |s: &mut super::Screen| {
        s.stage.now += 1.0 / 240.0;
        s.stage.ui.frame(s.stage.now);
        list(s).2
    };
    s.stage.event(&mut s.app, Event::Move(Point::new(800.0, 300.0)));
    let was = frame(&mut s);
    s.stage.event(&mut s.app, Event::Wheel(Point::new(0.0, -37.0), false));
    assert_eq!(frame(&mut s), was - 37.0);
    assert_eq!(frame(&mut s), was - 37.0);
    // The thumb of the scroll bar moves as far as the pointer does, and the list as much more as it is longer.
    let (r, whole, at) = list(&s);
    let (top, h) = warble_ui::draw::thumb(r.h, whole, at);
    let on = Point::new(r.right() - 5.0, r.y + top + h / 2.0);
    s.stage.event(&mut s.app, Event::Move(on));
    frame(&mut s);
    s.stage.event(&mut s.app, Event::Down(Button::Left, 1));
    for n in 1..5 {
        let to = on.y - 10.0 * n as f32;
        s.stage.event(&mut s.app, Event::Move(Point::new(on.x, to)));
        let now = frame(&mut s);
        let thumb = r.y + warble_ui::draw::thumb(r.h, whole, now).0 + h / 2.0;
        assert!((thumb - to).abs() < 0.5, "{thumb} {to}");
        assert_eq!(frame(&mut s), now);
    }
}

/// Of a long chat, only what is close to what can be seen is really there. Nobody may ever see the rest, however fast they
/// scroll, and someone who has the screen read to them gets all of it.
#[test]
fn messages_far_away_are_never_seen() {
    use warble_ui::stage::Stage;
    use warble_ui::{Event, Point, Scene};
    let (mut a, mut s) = (super::pace::app(), Stage::new(crate::sheet(), SIZE));
    a.fit(SIZE);
    let picture = |a: &mut crate::app::App, s: &mut Stage<_>| {
        for _ in 0..4 {
            if !s.ui.stale && !s.ui.sized(a, s.now) {
                break;
            }
            s.ui.show(crate::view::main(a), s.now);
        }
        s.ui.frame(s.now);
        s.ui.draw(&mut Scene::new(1.0), s.now);
        let list = s.ui.place_of("messages").unwrap();
        for n in s.ui.tree.nodes.iter().filter(|n| n.far) {
            assert!(n.rect.bottom() <= list.y || n.rect.y >= list.bottom(), "{:?} {:?}", n.attr("id"), n.rect);
        }
        s.ui.tree.nodes.iter().filter(|n| n.far).count()
    };
    for _ in 0..4 {
        s.now += 1.0;
        picture(&mut a, &mut s);
    }
    assert!(picture(&mut a, &mut s) > 60);
    s.event(&mut a, Event::Move(Point::new(800.0, 400.0)));
    for i in 0..400 {
        s.now += 1.0 / 60.0;
        let by = [-300.0, -2500.0, 1200.0, -9000.0, 40_000.0, -6000.0, -90.0][i / 9 % 7];
        if i % 3 == 0 {
            s.event(&mut a, Event::Wheel(Point::new(0.0, by), i % 2 == 0));
        }
        if i % 50 == 20 {
            s.ui.size.0 = SIZE.0 - (i % 4) as f32 * 120.0;
            a.fit(s.ui.size);
            s.ui.stale = true;
        }
        picture(&mut a, &mut s);
    }
    s.ui.told("Warble", 1.0);
    assert_eq!(picture(&mut a, &mut s), 0);
    assert!(a.away.is_empty());
}

/// Whatever moves takes as long on a fast screen as on a slow one, and is in the same place at the same time.
#[test]
fn everything_moves_by_time() {
    use warble_ui::{Button, Event, Point};
    let run = |rate: f64| {
        let mut s = screen("main", SIZE, false).unwrap();
        s.stage.now = 50.0;
        s.show();
        let list = |s: &super::Screen| {
            let i = s.stage.find("[id=messages]").unwrap();
            s.stage.ui.tree.keep[&s.stage.ui.tree.nodes[i].id].scroll.1
        };
        s.stage.ui.period = 1.0 / rate;
        s.stage.event(&mut s.app, Event::Move(Point::new(800.0, 300.0)));
        let (start, mut seen) = (s.stage.now, vec![]);
        s.stage.ui.frame(start);
        s.stage.event(&mut s.app, Event::Wheel(Point::new(0.0, -300.0), true));
        let mut next = 0.05;
        for i in 1..=(0.5 * rate) as usize {
            s.stage.now = start + i as f64 / rate;
            s.stage.ui.frame(s.stage.now);
            if i as f64 / rate + 1e-9 >= next {
                seen.push(list(&s));
                next += 0.05;
            }
        }
        assert!(s.stage.ui.due(s.stage.now).is_none_or(|d| d > s.stage.now), "{rate}: it still moves");
        // A menu comes up in a few steps.
        s.stage.event(&mut s.app, Event::Down(Button::Right, 1));
        s.stage.event(&mut s.app, Event::Up(Button::Right));
        s.stage.ui.show(crate::view::main(&s.app), s.stage.now);
        let at = s.stage.now;
        let mut n = 0;
        while s.stage.ui.due(s.stage.now).is_some_and(|d| d <= s.stage.now) {
            n += 1;
            s.stage.now = at + f64::from(n) / rate;
            s.stage.ui.frame(s.stage.now);
        }
        (seen, s.stage.now - at)
    };
    let slow = run(60.0);
    assert!(slow.0[0] > slow.0[4]);
    for rate in [120.0, 240.0, 360.0] {
        let fast = run(rate);
        for (a, b) in slow.0.iter().zip(&fast.0) {
            assert!((a - b).abs() < 1.0, "{rate}: {:?} {:?}", slow.0, fast.0);
        }
        assert!((slow.1 - fast.1).abs() < 0.03, "{rate}: {} {}", slow.1, fast.1);
    }
}

/// Leaving full screen leads to where the stream was before the double click, though its first click already did something.
#[test]
fn a_double_click_is_not_a_click_first() {
    let mut s = screen("main", SIZE, false).unwrap();
    let two: Vec<_> = ["bob", "erin"].map(Into::into).into();
    (s.app.watch, s.app.panel) = (two, true);
    s.app.set_wide(true);
    s.show();
    assert!(s.stage.point(&mut s.app, ".vid"));
    for n in 1..=2 {
        for e in [warble_ui::Event::Down(warble_ui::Button::Left, n), warble_ui::Event::Up(warble_ui::Button::Left)] {
            s.stage.event(&mut s.app, e);
        }
        assert_eq!(s.app.large.is_some(), n == 1);
        // It doesn't have to be drawn in between.
    }
    assert!(s.app.full.is_some() && s.app.wide);
}

/// An input method puts together what someone types in Japanese, Chinese or Korean.
#[test]
fn a_word_that_is_still_put_together_stays_where_it_was_begun() {
    use warble_ui::{Event, Key, Mods, Press};
    let press = |key, mods| Event::Press(Press { key, plain: None, mods, repeat: false, text: None });
    let mut s = screen("main", SIZE, false).unwrap();
    let room = s.app.cur.clone();
    let draft = |s: &super::Screen| s.app.chat(&room).unwrap().draft.clone();
    assert!(s.click("[id=composer]"));
    s.stage.event(&mut s.app, Event::Pending("にほ".into()));
    s.show();
    assert_eq!(draft(&s), "");
    // The method needs keys like Shift itself.
    s.stage.event(&mut s.app, press(Key::Other, Mods { shift: true, ..Mods::default() }));
    assert!(!s.stage.ui.has_finished());
    s.stage.event(&mut s.app, press(Key::Down, Mods { alt: true, ..Mods::default() }));
    s.show();
    assert_ne!(s.app.cur, room);
    assert_eq!(draft(&s), "にほ");
    assert!(s.stage.ui.has_finished(), "the method hears of it");
    // Also when the mouse takes the keyboard somewhere else.
    let room = s.app.cur.clone();
    assert!(s.click("[id=composer]"));
    s.stage.event(&mut s.app, Event::Pending("하".into()));
    assert!(s.click("[aria-label=Emoji]"));
    assert!(s.app.chat(&room).unwrap().draft.ends_with('하'));
}

#[test]
fn arrow_keys_go_through_the_emoji() {
    use warble_ui::{Key, Mods, Press};
    let press = |key| Press { key, plain: None, mods: Mods::default(), repeat: false, text: None };
    let mut s = screen("main", SIZE, false).unwrap();
    let at = |s: &super::Screen| {
        let ui = &s.stage.ui;
        ui.tree.nodes[ui.tree.index(ui.focus.unwrap()).unwrap()].rect.center()
    };
    assert!(s.click("[id=composer]"));
    assert!(s.click("[aria-label=Emoji]"));
    s.key(press(Key::Down));
    let first = at(&s);
    s.key(press(Key::Right));
    let second = at(&s);
    assert!(second.x > first.x && (second.y - first.y).abs() < 1.0);
    // Below them comes the next group, whose rows are longer.
    s.key(press(Key::Down));
    let below = at(&s);
    assert!(below.y > second.y && (below.x - second.x).abs() < 1.0, "{second:?} {below:?}");
    s.key(press(Key::Up));
    assert_eq!(at(&s), second);
    // All of them together are one stop.
    s.key(press(Key::Tab));
    s.key(press(Key::Tab));
    assert_eq!(at(&s), first);
}

/// A second emoji with the same name would take the place of the first one in everything that was written with it.
#[test]
fn an_emoji_needs_a_name_of_its_own() {
    use crate::dialog::Dlg;
    use crate::model::Portrait;
    use crate::view::art::preset_picture;
    let mut s = screen("main", SIZE, false).unwrap();
    let count = |s: &super::Screen| s.app.room("owls").unwrap().emoji.len();
    let before = count(&s);
    let face = Portrait::Own(preset_picture("cat").unwrap(), Default::default());
    for (name, hint) in
        [("owl", Some("There’s already an emoji with that name.")), ("o", Some("Two letters or more.")), ("owls", None)]
    {
        s.app.dlg = Some(Dlg::NewEmoji { room: "owls".into(), name: name.into(), face: face.clone() });
        s.show();
        assert!(hint.is_none_or(|h| s.stage.find(h).is_some()), "{name}");
        s.click("Add");
        s.show();
        assert_eq!(s.app.dlg.is_none(), hint.is_none(), "{name}");
        assert_eq!(count(&s), before + usize::from(hint.is_none()), "{name}");
    }
}

/// Two change the name of a room at the same moment. Whoever comes second reads what it is called now, and not what they
/// typed.
#[test]
fn a_name_that_did_not_last() {
    use crate::app::Field;
    let mut a = screen("main", SIZE, false).unwrap().app;
    let field = Field::Room("owls".into());
    a.type_in(field.clone(), "Mine");
    a.now += 2.0;
    a.save_typed();
    // It takes a moment until the others have it.
    a.room_mut("owls").unwrap().name = "Before".into();
    assert!(!a.check_typed() && a.being_typed(&field) == Some("Mine"));
    a.room_mut("owls").unwrap().name = "Mine".into();
    a.now += 5.0;
    assert!(!a.check_typed() && a.being_typed(&field) == Some("Mine"));
    a.room_mut("owls").unwrap().name = "Theirs".into();
    assert!(a.check_typed() && a.being_typed(&field).is_none());
    // Nobody loses what they are typing right now.
    a.type_in(field.clone(), "Mine again");
    a.now += 1.5;
    assert!(!a.check_typed() && a.being_typed(&field) == Some("Mine again"));
    // An empty name isn't saved, and the field stays empty until it is left.
    a.type_in(field.clone(), "");
    a.now += 2.0;
    a.save_typed();
    a.now += 5.0;
    assert!(!a.check_typed() && a.being_typed(&field) == Some(""));
}

/// Someone deletes a message while another is answering it, or while its author is changing it on another device.
#[test]
fn a_message_that_went_away() {
    let mut a = screen("main", SIZE, false).unwrap().app;
    let chat = a.cur.clone();
    let msg = a.chat(&chat).unwrap().msgs.iter().rfind(|m| m.notice.is_none()).unwrap().clone();
    a.chat_mut(&chat).reply = Some(msg.id.clone());
    a.chat_mut(&chat).draft = "typed before".into();
    a.on_gone(&["another".into()]);
    assert_eq!(a.chat(&chat).unwrap().reply, Some(msg.id.clone()));
    a.on_gone(&[msg.id.to_string()]);
    assert_eq!(a.chat(&chat).unwrap().reply, None);
    // What wasn't changed is gone like the message.
    a.chat_mut(&chat).edit = Some((msg.id.clone(), msg.text.clone()));
    a.on_gone(&[msg.id.to_string()]);
    let c = a.chat(&chat).unwrap();
    assert!(c.edit.is_none() && c.draft == "typed before");
    // It waits in its chat while another one is open.
    let other = a.dms[0].clone();
    a.chat_mut(&chat).edit = Some((msg.id.clone(), "something better".into()));
    a.dm(&other);
    assert!(a.cur != chat && a.chat(&chat).unwrap().edit.is_some());
    a.on_gone(&[msg.id.to_string()]);
    let c = a.chat(&chat).unwrap();
    assert!(c.edit.is_none());
    assert_eq!(c.draft, "something better\ntyped before");
}

/// Whatever finds things by their place, such as a screen reader that follows the mouse, must not find messages that were
/// scrolled away where the title bar is.
#[test]
fn messages_out_of_sight_lie_over_nothing() {
    let mut s = screen("main", (1100.0, 500.0), false).unwrap();
    s.show();
    let told = s.stage.ui.told("Warble", 1.0).nodes;
    let (_, log) = told.iter().find(|(_, n)| n.label() == Some("Messages")).unwrap();
    let seen = log.bounds().unwrap();
    assert!(log.children().len() > 5);
    let mut all = log.children().to_vec();
    while let Some(id) = all.pop() {
        let (_, n) = told.iter().find(|(i, _)| *i == id).unwrap();
        all.extend(n.children());
        let Some(b) = n.bounds() else { continue };
        assert!(b.y0 >= seen.y0 && b.y1 <= seen.y1 + 1.0 && b.y1 > b.y0, "{b:?} of {n:?} in {seen:?}");
    }
}

/// A line in the menu bar of a Mac stands for a shortcut. Afterwards nobody holds Cmd, and letters are letters again.
#[test]
fn a_menu_line_holds_no_key() {
    let mut s = screen("main", SIZE, false).unwrap();
    let press = warble_ui::Press {
        key: warble_ui::Key::Char("k".into()),
        plain: Some('k'),
        mods: warble_ui::Mods::only_main(false),
        repeat: false,
        text: None,
    };
    s.stage.ui.grant(warble_ui::Ask::Press(press), &mut s.app, 0.0);
    assert_eq!(s.stage.ui.mods, warble_ui::Mods::default());
    assert!(matches!(s.app.dlg, Some(crate::dialog::Dlg::Search(_))));
}

/// A very tall message shows its start. The rest opens where it stands, even at the end of the chat.
#[test]
fn a_tall_message_is_folded() {
    let mut s = screen("idle", SIZE, false).unwrap();
    let id = s.app.cur.clone();
    let last = {
        let m = s.app.chat_mut(&id).msgs.last_mut().unwrap();
        m.text = vec!["one line"; 200].join("\n");
        format!("[id=m-{}]", m.id)
    };
    let show = |s: &mut super::Screen| {
        for a in std::mem::take(&mut s.app.asks) {
            s.stage.ui.grant(a, &mut s.app, 0.0);
        }
        s.show();
    };
    show(&mut s);
    let at = |s: &super::Screen, what: &str| s.stage.ui.tree.nodes[s.stage.find(what).expect(what)].rect;
    let (was, list) = (at(&s, &last), at(&s, "[id=messages]"));
    assert!(was.h < 560.0, "{was:?}");
    assert!(was.bottom() <= list.bottom(), "the end of the chat is in view");
    assert!(s.click("Show more"));
    show(&mut s);
    let now = at(&s, &last);
    assert!(now.h > 4000.0, "{now:?}");
    assert!((now.y - was.y).abs() < 1.0, "it goes on where it was: {was:?} {now:?}");
    s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, 50_000.0), false));
    show(&mut s);
    assert!(s.click("Show less"));
    show(&mut s);
    let now = at(&s, &last);
    assert!(now.h < 560.0 && now.y >= list.y && now.bottom() <= list.bottom(), "{now:?}");
}

/// Whoever goes through the sidebar with the keyboard can read every name, also those that were behind the card.
#[test]
fn names_come_out_from_behind_the_card() {
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("watch", (1200.0, 480.0), false).unwrap();
    let rect = |s: &super::Screen, what: &str| {
        let nodes = &s.stage.ui.tree.nodes;
        let mut i = s.stage.find(what).unwrap();
        // Words have no place of their own, only what they are in.
        while !nodes[i].seen {
            i = nodes[i].parent as usize;
        }
        nodes[i].rect
    };
    let card = rect(&s, ".vcard");
    let list = rect(&s, ".sb-list");
    assert!(list.bottom() > card.y, "the end of {list:?} is not behind {card:?}");
    for name in ["Board game night", "Low Tide Raiders", "Grace"] {
        let what = format!(".sb-list >> {name}");
        assert!(rect(&s, &what).bottom() > card.y, "{name} is out of view at first");
        let mut left = 99;
        while rect(&s, &what).bottom() > card.y {
            s.key(Press { key: Key::Tab, plain: None, mods: Mods::default(), repeat: false, text: None });
            left -= 1;
            assert!(left > 0, "{name} never comes out");
        }
    }
    // The reminder to save the recovery code is a card too.
    let mut s = screen("idle", (1200.0, 480.0), false).unwrap();
    (s.app.code_here, s.app.code_later) = (true, false);
    s.show();
    let (list, card) = (rect(&s, ".sb-list"), rect(&s, ".sb-bot >> .note"));
    assert!(list.bottom() > card.y, "the end of {list:?} is not behind {card:?}");
}

/// The smallest window. Larger text makes it larger, so as much fits into it.
const SMALLEST: (f32, f32) = (480.0, 480.0);

/// The lines of text that run out of what they are in at the side, without dots at their end.
fn cut_off(s: &super::Screen) -> Vec<String> {
    use warble_ui::Rect;
    use warble_ui::tree::NONE;
    let ui = &s.stage.ui;
    let nodes = &ui.tree.nodes;
    let mut out = vec![];
    for n in nodes.iter().filter(|n| !n.paras.is_empty() && n.style.visible) {
        let mut seen = Rect::new(0.0, 0.0, ui.size.0, ui.size.1);
        let (mut at, mut counts) = (n, true);
        loop {
            if at.style.clips() && at.text.is_none() {
                seen = seen.cross(&at.rect);
                // Words in a box of one pixel are for screen readers, and a list that scrolls sideways has more to come.
                counts &= at.rect.w > 1.5 && at.style.overflow[0] != warble_ui::style::Overflow::Scroll;
            }
            counts &= at.style.visible && at.style.opacity > 0.05;
            if at.anchor.is_some() || at.parent == NONE {
                break;
            }
            at = &nodes[at.parent as usize];
        }
        for p in n.paras.iter().filter(|_| counts) {
            for l in &p.lines.lines {
                let x = p.rect.x + warble_ui::layout::shift(p.align, p.rect.w, l.width);
                let line = Rect::new(x, p.rect.y + l.top, l.width, l.height);
                let wide = line.x < seen.x - 1.0 || line.right() > seen.right() + 1.0;
                if wide && !line.cross(&seen).is_empty() {
                    out.push(p.lines.text.get(l.range.clone()).unwrap_or_default().to_owned());
                }
            }
        }
    }
    out
}

#[test]
fn words_fit_in_the_smallest_window() {
    let mut cut = vec![];
    for name in boards::ALL {
        // What some of them click isn't there in a small window.
        let Some(s) = screen(name, SMALLEST, false) else { continue };
        cut.extend(cut_off(&s).into_iter().map(|t| format!("{name}: {t}")));
    }
    assert!(cut.is_empty(), "{cut:#?}");
}

/// The longest names there can be, in wide letters and without a space to break at, end with dots or wrap.
#[test]
fn long_names_fit() {
    let names =
        ["東京都渋谷区のゲーマー山田太郎と田中花子の部屋へようこそ皆様今日", "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW"];
    for (long, size) in names.into_iter().flat_map(|n| [(n, SMALLEST), (n, (1000.0, 700.0))]) {
        for board in ["asked", "askedback", "botdm", "dmwait", "findfiles", "full", "late", "main", "requestone"] {
            let mut s = screen(board, size, false).unwrap();
            let all: Vec<_> = s.app.people.keys().cloned().collect();
            for u in all {
                s.app.edit(&u).name = long.into();
            }
            for (_, r) in &mut s.app.rooms {
                r.name = long.into();
            }
            s.show();
            assert_eq!(cut_off(&s), Vec::<String>::new(), "{board} at {size:?}");
            // Nothing is broken into single letters either.
            for what in [".who >> time", ".title.t3"] {
                let Some(i) = s.stage.find(what) else { continue };
                let lines = s.stage.ui.tree.nodes[i].paras.iter().map(|p| p.lines.lines.len()).max();
                assert!(lines.is_none_or(|n| n == 1), "{board} at {size:?}: {what} has {lines:?} lines");
            }
        }
    }
}

/// What has the keyboard is never under a note that lies over the chat.
#[test]
fn the_focus_comes_out_from_under_a_note() {
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("unplug", SMALLEST, false).unwrap();
    let rect = |s: &super::Screen, what: &str| s.stage.ui.tree.nodes[s.stage.find(what).unwrap()].rect;
    let note = rect(&s, ".toast");
    let mut left = 99;
    loop {
        s.key(Press { key: Key::Tab, plain: None, mods: Mods::default(), repeat: false, text: None });
        let ui = &s.stage.ui;
        let i = ui.focus.and_then(|f| ui.tree.index(f)).unwrap();
        let mut words = String::new();
        ui.words(i, true, &mut words);
        if words.contains("Share earlier messages") {
            assert!(ui.tree.nodes[i].rect.y >= note.bottom(), "{:?} is under {note:?}", ui.tree.nodes[i].rect);
            break;
        }
        left -= 1;
        assert!(left > 0, "the button is never reached");
    }
}

/// The first Tab on the first page leads to its button, and not to those of the window.
#[test]
fn the_first_tab_gets_started() {
    use warble_ui::{Key, Mods, Press};
    let mut s = screen("first", SIZE, false).unwrap();
    s.key(Press { key: Key::Tab, plain: None, mods: Mods::default(), repeat: false, text: None });
    let ui = &s.stage.ui;
    let mut words = String::new();
    ui.words(ui.focus.and_then(|f| ui.tree.index(f)).unwrap(), true, &mut words);
    assert_eq!(words.trim(), "Get started");
}

/// A dialog that fills a low window has the same room above and below.
#[test]
fn tall_dialogs_stay_in_the_middle() {
    for name in ["newdm", "reset", "recovery"] {
        let s = screen(name, SMALLEST, false).unwrap();
        let r = s.stage.ui.tree.nodes[s.stage.find("[role=dialog]").unwrap()].rect;
        assert!((r.y - (SMALLEST.1 - r.bottom())).abs() <= 1.0, "{name}: {r:?}");
    }
}

/// Buttons that are there once for each person say for whom they are.
#[test]
fn buttons_say_whom_they_are_for() {
    for (board, all) in [
        ("requests", &["Accept", "Delete"][..]),
        ("knocks", &["Let in", "Don’t let in"]),
        ("sdevices", &["Remove"]),
        ("two", &["Quality", "Stop watching"]),
    ] {
        let s = screen(board, SIZE, false).unwrap();
        let told = s.stage.ui.told("Warble", 1.0).nodes;
        let same = told.iter().filter_map(|(_, n)| n.label()).find(|l| all.contains(l));
        assert_eq!(same, None, "{board}");
    }
}

/// For people who don't want things to move, every state stands still from the start.
#[test]
fn nothing_moves_with_reduced_motion() {
    let mut moving = vec![];
    for name in boards::ALL {
        let mut s = screen(name, SIZE, false).unwrap();
        s.app.prefs.calm = true;
        s.show();
        for _ in 0..3 {
            s.stage.step(&mut s.app, |a| crate::view::main(a), 0.05);
        }
        if s.stage.ui.tree.moving || s.stage.ui.tree.turning {
            moving.push(name);
        }
    }
    assert!(moving.is_empty(), "{moving:?}");
}

/// The ring around what has the keyboard can be seen on all four sides, also at the edge of a list or of the window.
#[test]
fn the_focus_ring_is_whole() {
    // A computer without any way to draw has nothing to show.
    let Ok(mut gpu) = warble_ui::stage::gpu() else { return };
    let size = (1000.0, 700.0);
    for (board, what) in
        [("main", "[aria-label=Close]"), ("main", ".sb-list >> .vp"), ("two", "[aria-label=Focus Bob]")]
    {
        let mut s = screen(board, size, false).unwrap();
        s.app.prefs.calm = true;
        let i = s.stage.find(what).unwrap();
        let (id, r) = (s.stage.ui.tree.nodes[i].id, s.stage.ui.tree.nodes[i].rect);
        (s.stage.ui.focus, s.stage.ui.ring) = (Some(id), true);
        s.show();
        let picture = s.stage.picture(&mut gpu, 1.0, warble_ui::Color::WHITE);
        let blue = |x: f32, y: f32| {
            let (x, y) = (x.round() as i32, y.round() as i32);
            let inside = x >= 0 && y >= 0 && x < size.0 as i32 && y < size.1 as i32;
            inside && {
                let p = picture.get_pixel(x as u32, y as u32).0;
                i32::from(p[2]) - i32::from(p[0]) > 90
            }
        };
        let c = r.center();
        for (side, x, y, dx, dy) in [
            ("left", r.x, c.y, 1.0, 0.0),
            ("right", r.right(), c.y, 1.0, 0.0),
            ("top", c.x, r.y, 0.0, 1.0),
            ("bottom", c.x, r.bottom(), 0.0, 1.0),
        ] {
            let seen = (-3..=3).any(|n| blue(x + dx * n as f32, y + dy * n as f32));
            assert!(seen, "{what} in {board} has no ring on the {side}");
        }
    }
}

/// A stream from a version that doesn't fit says so, but never over a picture that plays.
#[test]
fn a_stream_that_does_not_fit() {
    struct Plays(u64);
    impl warble_ui::el::Video for Plays {
        fn serial(&self) -> u64 {
            self.0
        }
        fn frame(&self) -> Option<warble_ui::el::Frame> {
            None
        }
    }
    let mut s = screen("watch", SIZE, false).unwrap();
    for (unfit, pictures, says) in [(false, 0, false), (true, 0, true), (true, 1, false)] {
        let bob = s.app.edit("bob").stream.as_mut().unwrap();
        bob.unfit = unfit;
        bob.video = Some(std::sync::Arc::new(Plays(pictures)));
        s.show();
        assert_eq!(
            s.stage.find("Update Warble on both computers to watch this.").is_some(),
            says,
            "{unfit} {pictures}"
        );
    }
}

/// Only the pictures close to what is on the screen are opened, also after coming back from another chat.
#[test]
fn only_close_pictures_are_wanted() {
    use warble_ui::{Event, Point};
    let mut s = screen("image", SIZE, false).unwrap();
    s.app.dlg = None;
    s.app.chat_mut("owls").msgs.retain(|m| &*m.id == "o9");
    for n in 0..30 {
        let mut m = s.app.chat("owls").unwrap().msgs[0].clone();
        m.id = format!("more{n}").into();
        s.app.chat_mut("owls").msgs.push(m);
    }
    let wanted = |s: &super::Screen, id: &str| s.app.near.iter().any(|(_, m, _)| &**m == id);
    s.app.near.clear();
    s.show();
    s.app.asks.push(warble_ui::Ask::ScrollEnd("messages".into()));
    s.show();
    s.show();
    assert!(wanted(&s, "more29") && !wanted(&s, "o9") && s.app.near.len() < 15, "{:?}", s.app.near);

    assert!(s.stage.point(&mut s.app, "[id=messages]"));
    // Older messages come as it nears the top.
    for _ in 0..4 {
        s.stage.event(&mut s.app, Event::Wheel(Point::new(0.0, -50_000.0), true));
        s.show();
    }
    assert!(wanted(&s, "o9") && !wanted(&s, "more29") && s.app.near.len() < 15, "{:?}", s.app.near);

    let (here, other) = (s.app.cur.clone(), s.app.dms[0].clone());
    s.app.dm(&other);
    s.show();
    assert!(!s.app.near.iter().any(|(c, ..)| *c == here));
    s.app.go(&here);
    s.show();
    s.show();
    assert!(s.app.near.iter().any(|(c, ..)| *c == here));
}
/// A file goes to the chat that is open. One that is let go on the list of rooms was meant for another one.
#[test]
fn the_list_of_rooms_takes_no_files() {
    for name in ["main", "rail"] {
        let s = screen(name, SIZE, false).unwrap();
        let takes = |what: &str| {
            let r = s.stage.ui.tree.nodes[s.stage.find(what).unwrap()].rect;
            s.stage.ui.takes_files(warble_ui::Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0))
        };
        assert!(!takes(".side"), "{name}");
        assert!(takes("[id=composer]"), "{name}");
    }
}

/// Whoever could be mistaken for someone else has the same mark in every list that someone is picked from.
#[test]
fn a_namesake_is_marked_wherever_people_are_picked() {
    for (board, list) in
        [("main", ".sb-list"), ("hand", ".dlg"), ("newdm", ".dlg"), ("search", ".dlg"), ("ring", "[role=alertdialog]")]
    {
        let mut s = screen(board, SIZE, false).unwrap();
        let what = format!("{list} >> New");
        s.app.code_here = false;
        for p in s.app.people.values_mut() {
            p.fresh = false;
        }
        s.show();
        assert!(s.stage.find(list).is_some(), "{board} has no {list}");
        assert!(s.stage.find(&what).is_none(), "{board} marks people without a reason");
        for p in s.app.people.values_mut() {
            p.fresh = true;
        }
        s.show();
        assert!(s.stage.find(&what).is_some(), "{board} doesn't mark them");
    }
}

/// What a room's messages say about someone uses the name they have in that room.
#[test]
fn toasts_about_a_room_use_its_names() {
    let mut s = screen("main", SIZE, false).unwrap();
    let (room, who) = (s.app.rooms[0].0.clone(), crate::model::Id::from("carol"));
    s.app.rooms[0].1.nicks.push((who.clone(), "Caz from work".into(), None));
    s.app.keep_out(&room, &who);
    s.show();
    assert!(s.stage.find("Caz from work wasn’t let in").is_some());
}

/// The card of someone in a room calls them by one name only.
#[test]
fn a_card_in_a_room_uses_its_names() {
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.rooms[0].1.nicks.push(("bob".into(), "Robert at work".into(), None));
    s.show();
    assert!(s.click(".sb-list >> Robert at work"));
    s.show();
    assert!(s.stage.find("[aria-label=Volume for Robert at work]").is_some());
    assert!(s.stage.find("[aria-label=Mute Robert at work for me]").is_some());
}

/// The picture that is open by itself is asked for in its full size, and so are those next to it.
#[test]
fn an_open_picture_is_wanted_large() {
    use crate::dialog::Dlg;
    use crate::view::dialogs::looked_at;
    let mut s = screen("image", SIZE, false).unwrap();
    let Some(Dlg::Image { chat, msg, at }) = &s.app.dlg else { panic!("no picture is open") };
    let open = (chat.clone(), msg.clone(), *at);
    let all = looked_at(&s.app);
    assert_eq!(all[0], open);
    assert!(all.len() <= 3);
    s.app.dlg = None;
    s.show();
    assert!(looked_at(&s.app).is_empty());
}

/// Pictures that are gone from the screen altogether aren't wanted any more either.
#[test]
fn pictures_that_are_gone_are_not_wanted() {
    let mut s = screen("image", SIZE, false).unwrap();
    s.app.dlg = None;
    s.show();
    let here = s.app.cur.clone();
    assert!(s.app.near.iter().any(|(c, ..)| *c == here));
    let all = std::mem::take(&mut s.app.chat_mut(&here).msgs);
    s.show();
    assert!(s.app.near.is_empty(), "{:?}", s.app.near);
    s.app.chat_mut(&here).msgs = all;
    s.show();
    assert!(!s.app.near.is_empty());
}

/// Whoever jumps through a long chat leaves no pictures behind.
#[test]
fn a_jump_leaves_no_pictures_behind() {
    use warble_ui::{Event, Point};
    let mut s = screen("image", SIZE, false).unwrap();
    s.app.dlg = None;
    s.app.chat_mut("owls").msgs.retain(|m| &*m.id == "o9");
    for n in 0..200 {
        let mut m = s.app.chat("owls").unwrap().msgs[0].clone();
        m.id = format!("more{n}").into();
        s.app.chat_mut("owls").msgs.push(m);
    }
    s.app.shown = 400;
    s.show();
    assert!(s.stage.point(&mut s.app, "[id=messages]"));
    for n in 0..40 {
        let by = [-3000.0, -9000.0, 5000.0, -20_000.0, 30_000.0][n % 5];
        s.stage.event(&mut s.app, Event::Wheel(Point::new(0.0, by), true));
        // As in a window: first everything is where it was scrolled to, and only then it is described again.
        let now = 1000.0 + n as f64;
        s.stage.ui.frame(now);
        s.stage.ui.sized(&mut s.app, now);
        s.show();
        assert!(s.app.near.len() < 15, "{n}: {}", s.app.near.len());
    }
}

/// The same for one that goes away and comes back far from the screen before anyone has looked.
#[test]
fn a_picture_that_comes_back_far_away_is_not_wanted() {
    let mut s = screen("image", SIZE, false).unwrap();
    s.app.dlg = None;
    s.app.chat_mut("owls").msgs.retain(|m| &*m.id == "o9");
    s.show();
    let wanted = |s: &super::Screen| s.app.near.iter().any(|(_, m, _)| &**m == "o9");
    assert!(wanted(&s));
    let all = std::mem::take(&mut s.app.chat_mut("owls").msgs);
    let gone = (s.view)(&s.app);
    s.stage.ui.show(gone, 50.0);
    let old = all[0].clone();
    s.app.chat_mut("owls").msgs = all;
    for n in 0..30 {
        let mut m = old.clone();
        m.id = format!("more{n}").into();
        s.app.chat_mut("owls").msgs.push(m);
    }
    s.show();
    assert!(!wanted(&s), "{:?}", s.app.near);
}

fn press(key: warble_ui::Key) -> warble_ui::Press {
    warble_ui::Press { key, plain: None, mods: warble_ui::Mods::default(), repeat: false, text: None }
}

/// What a screen reader calls the element that has the keyboard.
fn at(s: &super::Screen) -> String {
    let all = s.stage.ui.told("Warble", 1.0);
    let n = all.nodes.iter().find(|(id, _)| *id == all.focus).map(|(_, n)| n).unwrap();
    n.label().unwrap_or_default().to_owned()
}

/// What a screen reader reads out by itself once this screen is there.
fn aloud(s: &super::Screen) -> Vec<String> {
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let lines = all.iter().filter(|(_, n)| format!("{:?} {:?}", n.role(), n.live()) == "Article Some(Polite)");
    lines.map(|(_, n)| n.label().unwrap_or_default().to_owned()).collect()
}

/// A call can be answered with the keyboard while a dialog is open, and the dialog still keeps everything behind it away.
#[test]
fn a_call_is_answered_over_a_dialog() {
    let mut s = screen("ring", SIZE, false).unwrap();
    s.app.dlg = Some(crate::dialog::Dlg::Quit);
    s.show();
    let mut all = std::collections::BTreeSet::new();
    for _ in 0..12 {
        s.key(press(warble_ui::Key::Tab));
        all.insert(at(&s));
    }
    assert!(all.contains("Answer") && all.contains("Decline") && all.contains("Cancel"), "{all:?}");
    assert!(!all.contains("Settings") && !all.contains("Invite"), "{all:?}");
}

/// The words that bring someone back aren't read aloud when their dialog opens. The arrow keys go through them.
#[test]
fn secret_words_are_not_read_aloud() {
    use warble_ui::Key;
    let mut s = screen("code", SIZE, false).unwrap();
    s.app.seed = (1..=24).map(|i| format!("word{i}")).collect::<Vec<_>>().into();
    let words = s.app.seed.clone();
    s.app.dlg = Some(crate::dialog::Dlg::recovery(None));
    s.show();
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let plain = all.iter().filter(|(_, n)| format!("{:?}", n.role()) == "Label").filter_map(|(_, n)| n.value());
    let plain: Vec<_> = plain.filter(|v| words.iter().any(|w| v.contains(w.as_str()))).collect();
    assert!(plain.is_empty(), "{plain:?}");
    let first = format!("1 {}", words[0]);
    let mut left = 12;
    while at(&s) != first {
        s.key(press(Key::Tab));
        left -= 1;
        assert!(left > 0, "no way to the words");
    }
    s.key(press(Key::Right));
    assert_eq!(at(&s), format!("2 {}", words[1]));
}

/// A new message is read out once, and not again when a dialog closes or only its time or a reaction changes.
#[test]
fn a_message_is_read_out_once() {
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.menu = None;
    s.show();
    let chat = s.app.cur.clone();
    aloud(&s);
    let write = |s: &mut super::Screen, id: &str| {
        s.app.chat_mut(&chat).msgs.push(super::say(id, "bob", super::at(0, 23, 0), id));
        s.show();
    };
    write(&mut s, "one");
    let heard = aloud(&s);
    assert!(heard.len() == 1 && heard[0].ends_with("one"), "{heard:?}");
    // It stays what was read out last, so nothing is said again.
    assert_eq!(aloud(&s), heard);
    s.app.dlg = Some(crate::dialog::Dlg::Quit);
    s.show();
    assert!(aloud(&s).is_empty());
    s.app.dlg = None;
    s.show();
    assert!(aloud(&s).is_empty(), "{:?}", aloud(&s));
    // What came while the dialog was open is read after it, all of it.
    s.app.dlg = Some(crate::dialog::Dlg::Quit);
    s.show();
    aloud(&s);
    write(&mut s, "two");
    write(&mut s, "three");
    s.app.dlg = None;
    s.show();
    let heard = aloud(&s);
    assert!(heard.len() == 2 && heard[0].ends_with("two") && heard[1].ends_with("three"), "{heard:?}");
    s.app.chat_mut(&chat).msgs.last_mut().unwrap().text = "three, edited".into();
    s.show();
    assert!(aloud(&s).is_empty(), "{:?}", aloud(&s));
}

/// Every step of the setup puts the keyboard on its page, which has the step's name.
#[test]
fn each_step_says_what_it_is() {
    use crate::view::setup::Step;
    let mut s = screen("name", SIZE, false).unwrap();
    for (to, name) in [(Step::Mic, "Say something"), (Step::Reach, "Stay within reach"), (Step::Back, "Welcome back")] {
        let mut c = warble_ui::Cx::default();
        s.app.setup_step(&mut c, to);
        s.stage.wish(&mut s.app, c.asks);
        s.show();
        assert_eq!(at(&s), name);
    }
}

/// Going to a message with the keyboard puts it there, where it can be seen.
#[test]
fn a_jump_takes_the_keyboard_along() {
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.menu = None;
    s.show();
    let chat = s.app.cur.clone();
    let m = s.app.chat(&chat).unwrap().msgs.iter().find(|m| m.notice.is_none()).unwrap().id.clone();
    for keyboard in [false, true] {
        s.key(press(warble_ui::Key::Tab));
        let was = s.stage.ui.focus;
        let mut c = warble_ui::Cx { keyboard, ..warble_ui::Cx::default() };
        s.app.jump(&mut c, &chat, &m);
        c.asks.append(&mut s.app.asks);
        s.stage.wish(&mut s.app, c.asks);
        s.show();
        let there = s.stage.find(&format!("[id=m-{m}]")).map(|i| s.stage.ui.tree.nodes[i].id);
        assert_eq!(s.stage.ui.focus, if keyboard { there } else { was });
        assert!(s.stage.ui.ring);
    }
    // From another chat, too, although that one would put it in its message box.
    s.app.go(&crate::app::dm("alice"));
    s.app.asks.clear();
    s.show();
    let mut c = warble_ui::Cx { keyboard: true, ..warble_ui::Cx::default() };
    s.app.jump(&mut c, &chat, &m);
    c.asks.append(&mut s.app.asks);
    s.stage.wish(&mut s.app, c.asks);
    s.show();
    let n = s.stage.ui.tree.index(s.stage.ui.focus.unwrap()).unwrap();
    assert_eq!(s.stage.ui.tree.nodes[n].attr("id"), Some(format!("m-{m}").as_str()));
}

/// Tab goes to the choice that is picked, and on to whatever comes after all of them.
#[test]
fn choices_take_one_tab() {
    let mut s = screen("slook", SIZE, false).unwrap();
    let mut all = vec![];
    for _ in 0..60 {
        s.key(press(warble_ui::Key::Tab));
        let ui = &s.stage.ui;
        let n = &ui.tree.nodes[ui.tree.index(ui.focus.unwrap()).unwrap()];
        if n.attr("role") == Some("radio") {
            assert_eq!(n.attr("aria-checked"), Some("true"), "{}", at(&s));
            all.push(at(&s));
        }
    }
    assert!(all.len() >= 2, "{all:?}");
}

/// A note with a button stays while someone is at it, and goes when they leave.
#[test]
fn a_note_waits_for_whoever_is_at_it() {
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.menu = None;
    s.app.toasts.clear();
    s.app.toast("Blocked").button = Some(("Undo".into(), crate::app::act(|_, _| {})));
    s.show();
    let mut left = 80;
    while at(&s) != "Undo" {
        s.key(press(warble_ui::Key::Tab));
        left -= 1;
        assert!(left > 0, "no way to the button");
    }
    s.app.now += 60.0;
    assert!(!s.app.old_toasts() && s.app.toasts.len() == 1);
    s.key(press(warble_ui::Key::Tab));
    s.app.now += 3.0;
    assert!(s.app.old_toasts() && s.app.toasts.is_empty());
}

/// Less motion follows the system until someone chooses.
#[test]
fn motion_follows_the_system() {
    let mut a = screen("slook", SIZE, false).unwrap().app;
    let mut seen = vec![a.calm()];
    a.calm_system = true;
    seen.push(a.calm());
    let mut s = super::Screen::new(a, SIZE, crate::view::main);
    assert!(s.stage.find(".calm").is_some());
    assert!(s.click("[aria-label=Reduce motion]"));
    seen.push(s.app.calm());
    s.app.calm_system = false;
    assert!(s.click("[aria-label=Reduce motion]"));
    seen.push(s.app.calm());
    assert_eq!(seen, [false, true, false, true]);
}

/// Who reacted isn't only shown to the mouse.
#[test]
fn a_reaction_says_whose_it_is() {
    let s = screen("main", SIZE, false).unwrap();
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let n = all.iter().find(|(_, n)| n.label() == Some("👍 3")).unwrap();
    assert_eq!(n.1.description(), Some("Bob, Dave and 1 more"));
}

/// The code for a bot is as quiet as the recovery code, and neither stays in the clipboard's history.
#[test]
fn a_bots_code_is_a_secret() {
    use warble_ui::{Ask, Key};
    let mut s = screen("botcode", SIZE, false).unwrap();
    let code = "K7QM-4TXR-9WBN";
    let all = s.stage.ui.told("Warble", 1.0).nodes;
    let plain = |n: &str| n == "Label";
    assert!(!all.iter().any(|(_, n)| plain(&format!("{:?}", n.role())) && n.value().is_some_and(|v| v.contains(code))));
    let mut left = 12;
    while at(&s) != code {
        s.key(press(Key::Tab));
        left -= 1;
        assert!(left > 0, "no way to the code");
    }
    s.stage.left.clear();
    assert!(s.click("Copy"));
    assert!(s.stage.left.iter().any(|a| matches!(a, Ask::CopySecret(t) if t == code)));
    assert!(!s.stage.left.iter().any(|a| matches!(a, Ask::Copy(_))));
    // What was typed for it, and a passphrase, are copied in the same way. A message isn't.
    let mods =
        warble_ui::Mods { ctrl: !cfg!(target_os = "macos"), meta: cfg!(target_os = "macos"), ..Default::default() };
    for (name, hides) in [("words", true), ("main", false)] {
        let mut s = screen(name, SIZE, false).unwrap();
        s.app.menu = None;
        s.show();
        assert!(s.stage.ui.focus_on(if hides { "first" } else { "composer" }, false, 0.0));
        s.stage.event(&mut s.app, warble_ui::Event::Text("abandon".into()));
        s.show();
        for key in ['a', 'c'] {
            s.key(warble_ui::Press { mods, plain: Some(key), ..press(Key::Char(key.to_string())) });
        }
        let secret = s.stage.left.iter().any(|a| matches!(a, Ask::CopySecret(t) if t == "abandon"));
        let open = s.stage.left.iter().any(|a| matches!(a, Ask::Copy(t) if t == "abandon"));
        assert_eq!((secret, open), (hides, !hides), "{name}");
    }
}

/// What is being written stays in its chat, and so does the way back through it.
#[test]
fn each_chat_has_its_own_message_box() {
    use warble_ui::{Event, Key, Mods, Press};
    let undo = || {
        let mods = Mods { ctrl: !cfg!(target_os = "macos"), meta: cfg!(target_os = "macos"), ..Mods::default() };
        Press { key: Key::Char("z".into()), plain: Some('z'), mods, repeat: false, text: None }
    };
    let mut s = screen("main", SIZE, false).unwrap();
    let (here, there) = (s.app.cur.clone(), s.app.dms[0].clone());
    let drafts = |s: &super::Screen| [&here, &there].map(|id| s.app.chat(id).map_or("", |c| &c.draft).to_owned());
    s.app.chat_mut(&here).draft.clear();
    s.show();
    assert!(s.click("[id=composer]"));
    s.stage.event(&mut s.app, Event::Text("for the room".into()));
    s.show();
    s.app.go(&there);
    s.show();
    assert!(s.click("[id=composer]"));
    s.key(undo());
    assert_eq!(drafts(&s), ["for the room", ""], "there is nothing to take back here");
    s.stage.event(&mut s.app, Event::Text("for one".into()));
    s.show();
    s.key(undo());
    assert_eq!(drafts(&s), ["for the room", ""]);
    s.stage.event(&mut s.app, Event::Text("for one".into()));
    s.show();
    s.app.go(&here);
    s.show();
    assert!(s.click("[id=composer]"));
    s.stage.event(&mut s.app, Event::Text("!".into()));
    s.show();
    assert_eq!(drafts(&s), ["for the room!", "for one"]);
}

/// Someone looks something up in another chat while they change a message.
#[test]
fn a_change_waits_while_another_chat_is_open() {
    let mut s = screen("main", SIZE, false).unwrap();
    let (here, there) = (s.app.cur.clone(), s.app.dms[0].clone());
    s.app.chat_mut(&here).msgs.push(super::say("mine", super::ME, super::at(0, 23, 0), "see you at nine"));
    s.app.edit_message(&mut warble_ui::Cx::default(), &here, &"mine".into());
    s.show();
    assert!(s.click("[id=edit]"));
    s.stage.event(&mut s.app, warble_ui::Event::Text(", or ten".into()));
    s.show();
    let edit = |s: &super::Screen| s.app.chat(&here).and_then(|c| c.edit.clone());
    let was = edit(&s);
    assert!(was.as_ref().is_some_and(|(_, t)| t.contains(", or ten")), "{was:?}");
    s.app.go(&there);
    s.show();
    assert!(s.stage.find("[id=edit]").is_none());
    s.app.go(&here);
    s.show();
    assert!(s.stage.find("[id=edit]").is_some());
    assert_eq!(edit(&s), was);
}

/// The backup doesn't hold the recovery code, and one that nobody has written down can't open anything.
#[test]
fn a_backup_asks_for_the_code_first() {
    use crate::dialog::Dlg;
    let mut s = screen("srecovery", SIZE, false).unwrap();
    let open = || Some(Dlg::Export { history: false, pass: None, see: false });
    (s.app.code_here, s.app.code_saved, s.app.dlg) = (true, false, open());
    s.show();
    assert!(s.stage.find("Save file").is_none());
    assert!(s.click("Save recovery code"));
    assert!(!matches!(s.app.dlg, None | Some(Dlg::Export { .. })), "it shows the code or asks for the password first");
    (s.app.code_saved, s.app.dlg) = (true, open());
    s.show();
    assert!(s.stage.find("Save recovery code").is_none() && s.stage.find("Save file").is_some());
}

/// A magnifier or voice control hears where things are after they were scrolled, and then is left in peace.
#[test]
fn what_was_scrolled_is_told_again() {
    let mut s = screen("slook", (1200.0, 500.0), false).unwrap();
    let mut places = warble_ui::a11y::Places::default();
    let row = |s: &super::Screen| {
        let all = s.stage.ui.told("Warble", 1.0).nodes;
        all.iter().find(|(_, n)| n.label() == Some("Connection")).and_then(|(_, n)| n.bounds()).unwrap()
    };
    places.told(s.stage.ui.places());
    let mut told = row(&s);
    places.drawn(s.stage.ui.places(), 0.0);
    assert_eq!(places.due(), f64::INFINITY, "nothing has moved");
    assert!(s.stage.point(&mut s.app, "Devices"));
    s.stage.event(&mut s.app, warble_ui::Event::Wheel(warble_ui::Point::new(0.0, 5000.0), true));
    // Like the window does it, with a picture every 16 ms and no new description.
    let mut times = 0;
    for i in 0..120 {
        let now = 100.0 + f64::from(i) * 0.016;
        s.stage.ui.frame(now);
        places.drawn(s.stage.ui.places(), now);
        if places.due() <= now {
            places.told(s.stage.ui.places());
            (told, times) = (row(&s), times + 1);
        }
    }
    assert!(told.height() > 20.0, "{told:?}");
    assert_eq!(told, row(&s));
    assert_eq!(places.due(), f64::INFINITY);
    assert!((1..6).contains(&times), "{times} times");
}

/// What comes over the window stands in the middle of what is beside the sidebar, and of the window where there is none.
#[test]
fn notices_stand_in_the_middle() {
    let all = [("main", 264.0), ("rail", 52.0), ("slook", 264.0), ("watch", 0.0), ("share", 0.0), ("first", 0.0)];
    for size in [SIZE, (480.0, 480.0)] {
        for (name, side) in all {
            let mut s = screen(name, size, false).unwrap_or_else(|| panic!("{name}"));
            s.app.toast("This PC was signed out").until = None;
            if name == "watch" {
                s.app.full = Some("bob".into());
            }
            if name != "first" {
                s.app.ringing = Some("bob".into());
            }
            s.show();
            let side = if size == SIZE { side } else { f32::min(side, 52.0) };
            let middle = (side + size.0) / 2.0;
            for what in [".toast", ".toasts >> .toast"] {
                let i = s.stage.find(what).unwrap_or_else(|| panic!("{name} has no {what}"));
                let r = s.stage.ui.tree.nodes[i].rect;
                assert!((r.center().x - middle).abs() <= 1.0, "{name} at {size:?}: {what} {r:?}, not {middle}");
            }
        }
    }
}

/// A notice keeps its place when a dialog under it closes. The next one stands where it belongs by then.
#[test]
fn a_notice_does_not_jump() {
    let mut s = screen("share", SIZE, false).unwrap();
    let middle = |s: &super::Screen| s.stage.ui.tree.nodes[s.stage.find(".toast").unwrap()].rect.center().x;
    s.app.toast("Copied");
    s.show();
    assert!((middle(&s) - SIZE.0 / 2.0).abs() <= 1.0);
    s.app.dlg = None;
    s.show();
    assert!((middle(&s) - SIZE.0 / 2.0).abs() <= 1.0, "it jumped");
    s.app.toggle_rail();
    s.show();
    assert!((middle(&s) - SIZE.0 / 2.0).abs() <= 1.0, "it jumped");
    s.app.toggle_rail();
    s.app.toasts.clear();
    s.show();
    s.app.toast("Copied");
    s.show();
    assert!((middle(&s) - (SIZE.0 + 264.0) / 2.0).abs() <= 1.0, "the next one");
    s.stage.ui.size = (480.0, 480.0);
    s.show();
    assert!((middle(&s) - (480.0 + 52.0) / 2.0).abs() <= 1.0, "it goes along with the window");
}

/// The list of what can be picked lines up with its button, and stays in the window.
#[test]
fn a_list_hangs_on_its_button() {
    for size in [SIZE, (480.0, 480.0)] {
        for (name, left) in [("share", true), ("botyou", true), ("svoice", false)] {
            let mut s = screen(name, size, false).unwrap();
            let rect = |s: &super::Screen, what: &str| s.stage.ui.tree.nodes[s.stage.find(what).expect("it")].rect;
            let b = rect(&s, ".pick");
            assert!(s.click(".pick"));
            s.show();
            let m = rect(&s, ".menu");
            let off = if left { m.x - b.x } else { m.right() - b.right() };
            assert!(off.abs() <= 1.0, "{name} at {size:?}: {m:?} at {b:?}");
            assert!((m.y - b.bottom() - 6.0).abs() <= 1.0 || (b.y - m.bottom() - 6.0).abs() <= 1.0, "{m:?} at {b:?}");
            assert!(m.x >= 8.0 && m.y >= 8.0 && m.right() <= size.0 - 8.0 && m.bottom() <= size.1 - 8.0, "{m:?}");
        }
    }
}

/// On a computer without a browser the link can still be taken elsewhere, and trying again doesn't pile up notices.
#[test]
fn a_link_that_nothing_opens() {
    let mut s = screen("main", SIZE, false).unwrap();
    for url in ["https://example.org/1", "https://example.org/2"] {
        warble_ui::window::Program::unopened(&mut s.app, url.into());
    }
    s.show();
    assert_eq!(s.app.toasts.iter().filter(|t| t.text == "No browser opened").count(), 1);
    assert!(s.click("Copy link"));
    let copied = |a: &warble_ui::Ask| matches!(a, warble_ui::Ask::Copy(t) if t == "https://example.org/2");
    assert!(s.stage.left.iter().any(copied));
}

/// What a browser still works on is sent as it is, but not without a word.
#[test]
fn a_file_that_is_still_being_downloaded() {
    let mut s = screen("main", SIZE, false).unwrap();
    let before = s.app.toasts.len();
    s.app.half_there(&["/a/party.zip".into(), "/a/notes.txt".into()]);
    assert_eq!(s.app.toasts.len(), before);
    s.app.half_there(&["/a/notes.txt".into(), "/a/Map.zip.CRDOWNLOAD".into(), "/a/b.part".into()]);
    assert_eq!(s.app.toasts.len(), before + 1);
    assert!(s.app.toasts.iter().any(|t| t.text == "Map.zip.CRDOWNLOAD is still being downloaded"));
}

/// A line of pixels, one wide, that an edge cuts in half: from left to right, and from top to bottom.
struct Half([f32; 2], [f32; 2]);

impl Half {
    fn contains(&self, x: u32, y: u32) -> bool {
        let within = |at: u32, [from, to]: [f32; 2]| (from..to).contains(&(at as f32 + 0.5));
        within(x, self.0) && within(y, self.1)
    }
}

/// Where the edge of something lies right in the middle of pixels. Whether they belong to it is up to who draws them, so
/// either is right.
fn half_pixels(scene: &warble_ui::paint::Scene) -> Vec<Half> {
    use warble_ui::paint::kind;
    let half = |e: f32| (e.fract() - 0.5).abs() < 0.001;
    let mut all = vec![];
    // A picture or video with room beside it begins and ends inside its shape.
    let inner = scene.shapes.iter().filter(|s| matches!(s.kind, kind::PICTURE | kind::VIDEO)).map(|s| {
        let ([x, y, w, h], [u, v, du, dv]) = (s.rect, s.uv);
        [x - w * u / du, y - h * v / dv, w / du, h / dv]
    });
    for [x, y, w, h] in scene.shapes.iter().map(|s| s.rect).chain(inner) {
        let (wide, high) = ([x.floor(), (x + w).ceil()], [y.floor(), (y + h).ceil()]);
        all.extend([y, y + h].into_iter().filter(|e| half(*e)).map(|e| Half(wide, [e.floor(), e.ceil()])));
        all.extend([x, x + w].into_iter().filter(|e| half(*e)).map(|e| Half([e.floor(), e.ceil()], high)));
    }
    all
}

/// The first pictures of a start are drawn by the processor. Nobody may see when the graphics card takes over.
#[test]
fn the_processor_draws_the_same() {
    let Ok(mut gpu) = warble_ui::stage::gpu() else { return };
    let mut soft = warble_ui::soft::Soft::default();
    let mut wrong = vec![];
    for (name, dark, scale) in boards::ALL.iter().flat_map(|n| [(n, false, 1.0), (n, true, 1.5)]) {
        let mut s = screen(name, SIZE, dark).unwrap();
        let back = warble_ui::Color::from_hex(if dark { "1f1e1d" } else { "faf9f5" }).unwrap();
        let Some(ours) = s.stage.soft_picture(&mut soft, scale, back) else { continue };
        let card = s.stage.picture(&mut gpu, scale, back);
        let mut scene = warble_ui::paint::Scene::new(scale);
        s.stage.ui.draw(&mut scene, s.stage.now);
        let halves = half_pixels(&scene);
        let far = |(a, b): (&u8, &u8)| a.abs_diff(*b);
        let (mut off, mut worst) = (0, 0);
        for ((x, y, a), b) in ours.enumerate_pixels().zip(card.pixels()) {
            let d = a.0.iter().zip(&b.0).map(far).max().unwrap_or(0);
            if d > 3 && !halves.iter().any(|h| h.contains(x, y)) {
                (off, worst) = (off + 1, worst.max(d));
            }
        }
        // Cards don't round every corner alike: Windows' own stand-in for one differs in up to thirteen pixels of a picture.
        if off > 20 {
            if let Some(to) = std::env::var_os("WARBLE_PICTURES") {
                let to = std::path::Path::new(&to);
                ours.save(to.join(format!("{name}-{dark}-ours.png"))).unwrap();
                card.save(to.join(format!("{name}-{dark}-card.png"))).unwrap();
            }
            wrong.push(format!("{name}, dark {dark}: {off} pixels, by up to {worst}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Names as long as they can be, for everyone and everything.
fn with_long_names(name: &str, size: (f32, f32)) -> super::Screen {
    let mut s = screen(name, size, false).unwrap_or_else(|| panic!("{name}"));
    let long = "WWWWWWWW WWWWWWWW WWWWWWWW WWWWW";
    for u in s.app.people.keys().cloned().collect::<Vec<_>>() {
        s.app.edit(&u).name = long.into();
    }
    for (_, r) in &mut s.app.rooms {
        r.name = long.into();
    }
    s.show();
    s
}

type Node = warble_ui::tree::Node<crate::app::App>;

/// What an element is in, from the inside out, and itself first.
fn around(nodes: &[Node], i: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(Some(i), |i| {
        Some(nodes[*i].parent).filter(|p| *p != warble_ui::tree::NONE).map(|p| p as usize)
    })
}

/// The box around the letters of a line, without the room above and below them.
fn letters(n: &Node) -> Vec<warble_ui::Rect> {
    let mut all = vec![];
    for p in &n.paras {
        for l in p.lines.lines.iter().filter(|l| l.width >= 1.0) {
            let by = warble_ui::layout::shift(p.align, p.rect.w, l.width);
            let size = l.glyphs.iter().map(|g| g.size).fold(0.0, f32::max);
            let top = p.rect.y + l.baseline - size * 0.72;
            all.push(warble_ui::Rect::new(p.rect.x + by, top, l.width, size * 0.72));
        }
    }
    all
}

/// Words stand in the middle of their button and stay inside it, and a box that comes over the window stands in the
/// middle of it.
fn out_of_line(s: &super::Screen) -> Vec<String> {
    use warble_ui::style::{Display, Position};
    let nodes = &s.stage.ui.tree.nodes;
    let mut bad = vec![];
    for (i, n) in nodes.iter().enumerate() {
        let gone = |a: usize| !nodes[a].style.visible || nodes[a].style.display == Display::None;
        if !n.seen || n.rect.w < 2.0 || around(nodes, i).any(gone) {
            continue;
        }
        if n.classes.contains(&warble_ui::css::atom("dlg")) {
            let off = n.rect.center().x - s.stage.ui.size.0 / 2.0;
            if off.abs() > 1.0 {
                bad.push(format!("a dialog is {off} from the middle"));
            }
        }
        // Only what has one line, as longer texts have their own room around them.
        if n.tag != "button" || n.rect.h > 44.0 || n.style.background.is_clear() && n.style.shadows.is_empty() {
            continue;
        }
        let inside = (0..nodes.len()).filter(|k| {
            around(nodes, *k).take_while(|a| nodes[*a].style.position != Position::Absolute).any(|a| a == i)
        });
        let all: Vec<_> = inside.flat_map(|k| letters(&nodes[k])).collect();
        let most = |f: fn(&warble_ui::Rect) -> f32| all.iter().map(f).fold(f32::MIN, f32::max);
        if all.is_empty() {
            continue;
        }
        let up = (most(|l| l.bottom()) - most(|l| -l.y)) / 2.0 - n.rect.center().y;
        let (left, right) = (-most(|l| -l.x) - n.rect.x, n.rect.right() - most(|l| l.right()));
        if up.abs() > 1.5 || left < 0.0 || right < 0.0 {
            bad.push(format!("{:?} {:?}: {up} {left} {right}", n.attr("aria-label"), n.rect));
        }
    }
    bad
}

#[test]
fn nothing_stands_out_of_line() {
    let mut all = vec![];
    for size in [SIZE, SMALLEST] {
        for name in super::boards::ALL {
            let Some(s) = screen(name, size, false) else { continue };
            all.extend(out_of_line(&s).into_iter().map(|l| format!("{name} at {size:?}: {l}")));
        }
    }
    assert!(all.is_empty(), "{all:#?}");
}

#[test]
fn a_long_name_takes_one_line() {
    let size = (1000.0, 700.0);
    for (name, whole, most) in
        [("newdm", ".mi", 42.0), ("botcmd", ".sugg >> .mh", 30.0), ("live", ".in3 >> .who", 20.0)]
    {
        let s = with_long_names(name, size);
        let r = s.stage.ui.tree.nodes[s.stage.find(whole).unwrap_or_else(|| panic!("{name}"))].rect;
        assert!(r.h <= most + 1.0, "{name}: {r:?}");
    }
    // The names of those who watch go on in the next line, and the menu stays as wide as it is.
    let mut s = with_long_names("sharing", size);
    assert!(s.click(".live"));
    let m = s.stage.ui.tree.nodes[s.stage.find(".menu").unwrap()].rect;
    assert!(m.w < 300.0, "{m:?}");
}

#[test]
fn a_menu_goes_when_the_window_changes() {
    for name in ["account", "roommenu", "sharemenu", "updmenu"] {
        let mut s = screen(name, SIZE, false).unwrap();
        assert!(s.stage.find(".menu").is_some(), "{name}");
        s.show();
        assert!(s.stage.find(".menu").is_some(), "{name} closed by itself");
        s.stage.ui.size = (1000.0, 700.0);
        s.show();
        assert!(s.stage.find(".menu").is_none(), "{name} stands where its button was");
    }
}

#[test]
fn what_stands_below_each_other_begins_at_one_edge() {
    let s = screen("linkwords", SIZE, false).unwrap();
    let nodes = &s.stage.ui.tree.nodes;
    let left = |what: &str| {
        let i = s.stage.find(what).unwrap_or_else(|| panic!("{what}"));
        let b = around(nodes, i).find(|a| nodes[*a].tag == "button").unwrap();
        nodes[b].kids.iter().map(|k| &nodes[*k as usize]).find(|k| k.rect.w > 1.0).map_or(0.0, |k| k.rect.x)
    };
    let edge = nodes[s.stage.find(".stp").unwrap()].rect.x;
    assert!((left("Scan the QR code instead") - edge).abs() < 1.0, "{} {edge}", left("Scan the QR code instead"));
}

#[test]
fn a_time_stays_in_one_line() {
    for w in [1000.0, 1100.0, 1200.0, 1300.0] {
        let s = screen("notices", (w, 800.0), false).unwrap();
        for n in s.stage.ui.tree.nodes.iter().filter(|n| n.seen) {
            for p in &n.paras {
                for l in &p.lines.lines {
                    let t = p.lines.text.get(l.range.clone()).unwrap_or("").trim();
                    assert!(t != "PM" && t != "AM", "{w}");
                }
            }
        }
    }
}

/// Files show in the order in which they were added, whichever of them could be opened first.
#[test]
fn files_keep_their_order() {
    use crate::model::Pending;
    let mut a = screen("main", SIZE, false).unwrap().app;
    let id = a.cur.clone();
    let file = |n: &str, opening| Pending { name: n.into(), path: n.into(), opening, ..Pending::default() };
    let all = ["c.png", "a.zip", "b.mp4", "d.png"];
    a.chat_mut(&id).files.clear();
    a.attach(&id, all[..3].iter().map(|n| file(n, true)).collect());
    a.attach(&id, vec![file(all[3], true)]);
    for n in ["d.png", "a.zip", "c.png", "b.mp4"] {
        a.chat_mut(&id).opened(&file(n, false));
    }
    let files = &a.chat(&id).unwrap().files;
    assert!(files.iter().all(|f| !f.opening));
    assert_eq!(files.iter().map(|f| &*f.name).collect::<Vec<_>>(), all);
}

/// A hit opens its chat at the message. One that isn't loaded here is asked for first.
#[test]
fn search_goes_to_the_message() {
    use warble_ui::{Key, Mods, Press};
    let enter = || Press { key: Key::Enter, plain: None, mods: Mods::default(), repeat: false, text: None };
    let mut s = screen("findroom", SIZE, false).unwrap();
    let sent = Rc::new(RefCell::new(vec![]));
    let into = sent.clone();
    s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
    let room = s.app.cur.clone();
    assert!(s.click("[id=first]"));
    s.key(enter());
    let hit = s.app.hit.as_ref().expect("nothing is lit up").0.clone();
    assert!(s.app.chat(&room).unwrap().msg(&hit).unwrap().text.to_lowercase().contains("soup"));
    assert!(!sent.borrow().iter().any(|c| matches!(c, crate::cmd::Cmd::Around { .. })));

    let mut s = screen("findroom", SIZE, false).unwrap();
    let into = sent.clone();
    s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
    let old = s.app.chat_mut(&room).msgs.iter().position(|m| m.id == hit).unwrap();
    let old = s.app.chat_mut(&room).msgs.remove(old);
    s.app.found = vec![(room.clone(), old)];
    assert!(s.click("[id=first]"));
    s.key(enter());
    let asked = sent
        .borrow()
        .iter()
        .any(|c| matches!(c, crate::cmd::Cmd::Around { chat, msg } if (chat, msg) == (&room, &hit)));
    assert!(asked && s.app.seek.is_some(), "it isn't asked for");
}
