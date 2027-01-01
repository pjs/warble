// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Writing, changing and finding messages, with the keys that people press.

use warble_sync::log::TEXT;
use warble_ui::{Ask, Event, Key, Mods, Press};

use super::{Screen, screen};

fn press(s: &mut Screen, key: Key, mods: &str) {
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
