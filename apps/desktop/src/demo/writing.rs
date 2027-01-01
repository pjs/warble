// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Writing, changing and finding messages, with the keys that people press.

use warble_sync::log::TEXT;
use warble_ui::{Button, Event, Key, Mods, Point, Press};

use super::{Screen, screen};
use crate::view::chat::Called;

/// Presses what does the same on each system: what goes with Ctrl elsewhere goes with Option on a Mac if it moves by words, and
/// otherwise with Command.
fn press(s: &mut Screen, key: Key, mods: &str) {
    let by_words = matches!(key, Key::Left | Key::Right | Key::Backspace | Key::Delete);
    let old = mods.to_owned();
    let mods = match key {
        _ if cfg!(not(target_os = "macos")) => old,
        Key::Home | Key::End if old.contains("Ctrl") => {
            let key = if key == Key::Home { Key::Up } else { Key::Down };
            return send(s, key, &old.replace("Ctrl", "Meta"));
        }
        _ => old.replace("Ctrl", if by_words { "Alt" } else { "Meta" }),
    };
    send(s, key, &mods);
}

fn send(s: &mut Screen, key: Key, mods: &str) {
    let plain = if let Key::Char(c) = &key { c.chars().next() } else { None };
    let mods = Mods {
        ctrl: mods.contains("Ctrl"),
        shift: mods.contains("Shift"),
        alt: mods.contains("Alt"),
        meta: mods.contains("Meta"),
    };
    s.key(Press { key, plain, mods, repeat: false, text: None });
}

fn write(s: &mut Screen, text: &str) {
    s.stage.event(&mut s.app, Event::Text(text.into()));
    s.show();
}

fn draft(s: &Screen) -> String {
    s.app.chat(&s.app.cur).unwrap().draft.clone()
}

/// The chat is open, and the message box is empty and has the keyboard.
fn fresh() -> Screen {
    let mut s = screen("main", (1440.0, 900.0), false).unwrap();
    s.app.menu = None;
    let id = s.app.cur.clone();
    s.app.chat_mut(&id).draft.clear();
    s.show();
    assert!(s.click("[id=composer]"));
    s
}

#[cfg(not(target_os = "macos"))]
#[test]
fn the_older_keys_cut_copy_and_paste() {
    use warble_ui::Ask;
    let mut s = fresh();
    write(&mut s, "one two three");
    let copied = |s: &mut Screen| {
        let c = s.stage.left.iter().find_map(|a| if let Ask::Copy(t) = a { Some(t.clone()) } else { None });
        s.stage.left.clear();
        c
    };
    press(&mut s, Key::Left, "Ctrl+Shift");
    press(&mut s, Key::Insert, "Ctrl");
    assert_eq!(copied(&mut s).as_deref(), Some("three"));
    assert_eq!(draft(&s), "one two three");
    press(&mut s, Key::Delete, "Shift");
    assert_eq!(copied(&mut s).as_deref(), Some("three"));
    assert_eq!(draft(&s), "one two ");
    press(&mut s, Key::Insert, "Shift");
    assert!(s.stage.left.contains(&Ask::Paste));
    // With nothing picked, it deletes the next letter as it does alone.
    press(&mut s, Key::Home, "");
    s.stage.left.clear();
    press(&mut s, Key::Delete, "Shift");
    assert_eq!((draft(&s).as_str(), copied(&mut s)), ("ne two ", None));
}

#[test]
fn a_change_that_is_too_long_stays_in_its_box() {
    let mut s = fresh();
    let id = s.app.cur.clone();
    let msg = s.app.chat(&id).unwrap().msgs.iter().rfind(|m| !m.text.is_empty()).unwrap().clone();
    s.app.chat_mut(&id).edit = Some((msg.id.clone(), "a".into()));
    s.show();
    assert!(s.click("[id=edit]"));
    press(&mut s, Key::Char("a".into()), "Ctrl");
    let long = "a word ".repeat(700);
    write(&mut s, &long);
    press(&mut s, Key::Enter, "");
    let chat = s.app.chat(&id).unwrap();
    assert_eq!(chat.edit, Some((msg.id.clone(), long)), "nothing of it is lost");
    assert_eq!(chat.msg(&msg.id).unwrap().text, msg.text);
    let why = &s.app.toasts.last().expect("it says why").text;
    assert!(why.contains(&TEXT.to_string()) && why.contains("4899"), "{why}");
}

#[cfg(target_os = "macos")]
#[test]
fn the_keys_of_a_mac_work_in_text() {
    let mut s = fresh();
    write(&mut s, "one two\nthree four\nfive");
    send(&mut s, Key::Up, "Meta");
    assert_eq!(caret(&s), 0);
    send(&mut s, Key::Down, "Meta");
    assert_eq!(caret(&s), 23);
    send(&mut s, Key::Up, "Meta+Shift");
    assert_eq!(s.stage.ui.picked().as_deref(), Some("one two\nthree four\nfive"));
    send(&mut s, Key::Down, "Meta");
    send(&mut s, Key::Up, "");
    let control = |s: &mut Screen, c: &str| send(s, Key::Char(c.into()), "Ctrl");
    control(&mut s, "a");
    assert_eq!(caret(&s), 8);
    control(&mut s, "e");
    assert_eq!(caret(&s), 18);
    control(&mut s, "h");
    assert_eq!(draft(&s), "one two\nthree fou\nfive");
    control(&mut s, "a");
    control(&mut s, "d");
    assert_eq!(draft(&s), "one two\nhree fou\nfive");
    control(&mut s, "k");
    assert_eq!(draft(&s), "one two\n\nfive");
    control(&mut s, "k");
    assert_eq!(draft(&s), "one two\nfive");
    // Other letters with Control write nothing.
    control(&mut s, "j");
    assert_eq!(draft(&s), "one two\nfive");
}

fn caret(s: &Screen) -> usize {
    s.stage.ui.typed().expect("the box has the keyboard").1
}

#[test]
fn home_and_end_stay_in_the_line_that_shows() {
    let mut s = fresh();
    let long = "word ".repeat(80);
    write(&mut s, &long);
    press(&mut s, Key::Home, "");
    let last = caret(&s);
    assert!(last > 0 && last < long.len(), "{last}");
    press(&mut s, Key::Up, "");
    press(&mut s, Key::End, "");
    assert_eq!(caret(&s), last - 1, "only the space is between this line and the next");
    press(&mut s, Key::Home, "");
    let start = caret(&s);
    assert!(start < last, "it is still in the upper line");
    press(&mut s, Key::End, "Shift");
    assert_eq!(s.stage.ui.picked().unwrap(), long[start..last - 1]);
    // A line that someone ended has its end before the break.
    let mut s = fresh();
    write(&mut s, "one\ntwo\n");
    press(&mut s, Key::Home, "Ctrl");
    press(&mut s, Key::End, "");
    assert_eq!(caret(&s), 3);
    press(&mut s, Key::Down, "");
    press(&mut s, Key::Home, "");
    assert_eq!(caret(&s), 4);
    press(&mut s, Key::End, "Ctrl");
    press(&mut s, Key::Home, "");
    press(&mut s, Key::End, "");
    assert_eq!(caret(&s), 8);
}

#[test]
fn a_page_up_and_down() {
    // With little in the box, they move the messages.
    let mut s = fresh();
    let at = |s: &Screen| s.stage.ui.tree.nodes[s.stage.find("[id=messages]").unwrap()].id;
    let scroll = |s: &Screen| s.stage.ui.tree.keep[&at(s)].goal.unwrap_or(s.stage.ui.tree.keep[&at(s)].scroll.1);
    write(&mut s, "hello");
    let end = scroll(&s);
    press(&mut s, Key::PageUp, "");
    assert!(scroll(&s) < end, "{end}");
    press(&mut s, Key::PageDown, "");
    assert!((scroll(&s) - end).abs() < 2.0);
    assert_eq!(draft(&s), "hello");
    // A long text has pages of its own.
    write(&mut s, &"\nline".repeat(100));
    let from = caret(&s);
    press(&mut s, Key::PageUp, "");
    let up = caret(&s);
    assert!(up < from - 20 && up > 0, "{from} to {up}");
    press(&mut s, Key::PageDown, "Shift");
    assert_eq!(s.stage.ui.picked().unwrap().len(), from - up);
}

#[test]
fn clicks_pick_words_and_lines() {
    let mut s = fresh();
    write(&mut s, "first line here\nsecond line here\nthird");
    let i = s.stage.find("[id=composer]").unwrap();
    let (lines, o) = s.stage.ui.field_lines(i);
    let at = |n: usize| {
        let (l, x) = lines.caret(n);
        Point::new(o.x + x + 2.0, o.y + lines.lines[l].top + 4.0)
    };
    let click = |s: &mut Screen, n: usize, clicks: u8, to: Option<usize>| {
        for c in 1..=clicks {
            s.stage.event(&mut s.app, Event::Move(at(n)));
            s.stage.event(&mut s.app, Event::Down(Button::Left, c));
            if let Some(to) = to.filter(|_| c == clicks) {
                s.stage.event(&mut s.app, Event::Move(at(to)));
            }
            s.stage.event(&mut s.app, Event::Up(Button::Left));
        }
        s.stage.ui.picked().unwrap_or_default()
    };
    assert_eq!(click(&mut s, 24, 2, None), "line");
    assert_eq!(click(&mut s, 24, 3, None), "second line here");
    assert_eq!(click(&mut s, 24, 2, Some(30)), "line here");
    assert_eq!(click(&mut s, 24, 2, Some(18)), "second line");
}

/// An input method shows what it puts together in the place of what is picked.
#[test]
fn composing_takes_the_place_of_what_is_picked() {
    let mut s = fresh();
    write(&mut s, "say abc now");
    press(&mut s, Key::Left, "Ctrl");
    press(&mut s, Key::Left, "");
    press(&mut s, Key::Left, "Ctrl+Shift");
    let shows = |s: &Screen| s.stage.ui.tree.nodes[s.stage.find("[id=composer]").unwrap()].edit_text.clone().unwrap();
    s.stage.event(&mut s.app, Event::Pending("に".into()));
    s.show();
    assert_eq!(shows(&s), "say に now");
    // Whoever thinks better of it has everything back.
    s.stage.event(&mut s.app, Event::Pending(String::new()));
    s.show();
    assert_eq!(shows(&s), "say abc now");
    s.stage.event(&mut s.app, Event::Pending("に".into()));
    write(&mut s, "日");
    assert_eq!(draft(&s), "say 日 now");
}

#[test]
fn a_mention_is_the_name_that_shows() {
    let mut s = fresh();
    let room = s.app.cur.clone();
    let r = &mut s.app.rooms.iter_mut().find(|(r, _)| *r == room).unwrap().1;
    r.nicks.retain(|n| &*n.0 != "alice");
    r.nicks.push(("alice".into(), "Captain".into(), None));
    for before in ["", "(", "\"", "你好"] {
        press(&mut s, Key::Char("a".into()), "Ctrl");
        write(&mut s, &format!("{before}@capt"));
        press(&mut s, Key::Enter, "");
        assert_eq!(draft(&s), format!("{before}@Captain "));
    }
    let called = Called::new(&s.app, &room);
    assert!(called.is_me("@Everyone, look"));
    assert!(!called.is_me("```\n@everyone\n```"));
}

#[test]
fn the_box_for_changes_works_like_the_message_box() {
    let mut s = fresh();
    let id = s.app.cur.clone();
    let msg = s.app.chat(&id).unwrap().msgs.iter().rfind(|m| m.files.is_empty() && !m.text.is_empty()).unwrap().clone();
    let open = |s: &mut Screen, text: &str| {
        s.app.chat_mut(&id).edit = Some((msg.id.clone(), text.into()));
        s.show();
        assert!(s.click("[id=edit]"));
        press(s, Key::Char("a".into()), "Ctrl");
    };
    let text = |s: &Screen| s.app.chat(&id).unwrap().edit.as_ref().map(|e| e.1.clone());
    open(&mut s, "word");
    press(&mut s, Key::Char("b".into()), "Ctrl");
    assert_eq!(text(&s).as_deref(), Some("**word**"));
    // Where Enter makes a new line, it does that here too.
    s.app.prefs.enter_sends = false;
    press(&mut s, Key::End, "Ctrl");
    press(&mut s, Key::Enter, "");
    assert!(text(&s).unwrap().contains('\n'));
    press(&mut s, Key::Enter, "Ctrl");
    assert_eq!(s.app.chat(&id).unwrap().msg(&msg.id).unwrap().text, "**word**");
    // With nothing left to see, it asks whether to delete the message.
    for nothing in ["****", "\u{200b}"] {
        open(&mut s, nothing);
        press(&mut s, Key::Enter, "Ctrl");
        assert!(matches!(s.app.dlg, Some(crate::dialog::Dlg::DeleteMessage { .. })), "{nothing:?}");
        assert_eq!(s.app.chat(&id).unwrap().msg(&msg.id).unwrap().text, "**word**");
        s.app.dlg = None;
        s.show();
    }
}

#[test]
fn a_new_line_shows_at_once() {
    let mut s = fresh();
    let tall = |s: &Screen| s.stage.ui.tree.nodes[s.stage.find("[id=composer]").unwrap()].rect.h;
    write(&mut s, "one");
    let (one, was) = (s.stage.ui.caret().unwrap(), tall(&s));
    press(&mut s, Key::Enter, "Shift");
    let two = s.stage.ui.caret().unwrap();
    assert!(two.x < one.x && tall(&s) > was + 10.0, "{one:?} {two:?}");
    write(&mut s, "two");
    assert!((s.stage.ui.caret().unwrap().y - two.y).abs() < 0.5, "and stays there");
    assert_eq!(draft(&s), "one\ntwo");
}

/// Text above and below a block of code belongs to the same element, and the code is between them.
#[test]
fn copies_a_message_from_top_to_bottom() {
    let mut s = fresh();
    let id = s.app.cur.clone();
    let text = "before\n```\ncode line\n```\nmiddle **bold**\n> quote\nafter";
    s.app.chat_mut(&id).msgs.last_mut().unwrap().text = text.into();
    s.show();
    let edge = |s: &Screen, t: &str, right: bool| {
        let nodes = &s.stage.ui.tree.nodes;
        let mut all = nodes.iter().flat_map(|n| &n.paras).filter(|p| p.runs.iter().any(|r| r.text.trim() == t));
        let r = all.next_back().unwrap_or_else(|| panic!("no {t}")).rect;
        Point::new(if right { r.right() - 1.0 } else { r.x + 1.0 }, r.y + r.h / 2.0)
    };
    let pick = |s: &mut Screen, from: &str, to: &str| {
        let (a, b) = (edge(s, from, false), edge(s, to, true));
        for e in [Event::Move(a), Event::Down(Button::Left, 1), Event::Move(b), Event::Up(Button::Left)] {
            s.stage.event(&mut s.app, e);
        }
        s.stage.ui.picked().unwrap()
    };
    assert_eq!(pick(&mut s, "before", "after"), "before\ncode line\nmiddle bold\nquote\nafter");
    assert_eq!(pick(&mut s, "before", "code line"), "before\ncode line");
    assert_eq!(pick(&mut s, "quote", "after"), "quote\nafter");
}

/// A file goes into the message box only while that is there and nothing is in front of it.
#[test]
fn takes_files_only_in_the_message_box() {
    use crate::dialog::Dlg;
    let mut s = fresh();
    assert_eq!(s.stage.ui.field_id().as_deref(), Some("composer"));
    assert!(s.app.takes_files("main"));
    assert!(!s.app.takes_files("pop bob"));
    s.app.ask(&mut warble_ui::Cx::default(), Dlg::new_room());
    s.show();
    assert!(!s.app.takes_files("main"));
    assert!(s.click("[id=first]"));
    assert_eq!(s.stage.ui.field_id().as_deref(), Some("first"));
    s.app.shut();
    s.app.settings("general");
    assert!(!s.app.takes_files("main"));
}

#[test]
fn takes_recovery_words_with_numbers() {
    use crate::dialog::Dlg;
    let all = [["abandon", "ability", "able"]; 8].concat();
    let listed: Vec<String> = all.iter().enumerate().map(|(i, w)| format!("{}. {w},", i + 1)).collect();
    for text in [listed.join("\n"), listed.join(" ").replace(". ", "."), all.join(" ")] {
        let mut s = screen("main", (1440.0, 900.0), false).unwrap();
        s.app.ask(&mut warble_ui::Cx::default(), Dlg::Reset { words: vec![String::new(); 24].into() });
        s.show();
        assert!(s.click("[id=first]"));
        write(&mut s, &text);
        let Some(Dlg::Reset { words }) = &s.app.dlg else { panic!() };
        assert_eq!(words.as_slice(), all, "{text}");
    }
}
