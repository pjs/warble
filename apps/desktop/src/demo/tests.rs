// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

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

/// On Wayland the desktop has the last word about the shortcuts, and says so.
#[test]
fn a_desktop_that_gives_out_shortcuts() {
    use crate::app::DeskKeys;
    let mut s = screen("sptt", SIZE, false).unwrap();
    s.app.prefs.push = true;
    s.app.toasts.clear();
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
