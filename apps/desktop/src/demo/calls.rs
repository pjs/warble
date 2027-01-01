// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the card of a call says.

use super::screen;
use crate::app::{Net, Place};
use crate::model::{Id, ME};

const SIZE: (f32, f32) = (1100.0, 760.0);
const ALL: [&str; 4] = ["Nobody else is here yet", "Good connection", "Reconnecting", "Can’t reach"];

/// A connection is only good once there is someone at the other end. When it isn't, the card says whose it is, as far as
/// that can be known.
#[test]
fn the_card_says_how_the_connection_is() {
    let mut s = screen("main", SIZE, false).unwrap();
    s.app.dlg = None;
    s.app.net = Net::Ok;
    (s.app.slow, s.app.missing) = (false, None);
    for p in s.app.people.values_mut() {
        p.lost = false;
    }
    let (me, bob): (Id, Id) = (ME.into(), "bob".into());
    let room = s.app.voice.clone().unwrap().room;
    s.app.voice = Some(Place { room: room.clone(), side: "".into() });
    let says = |s: &mut super::Screen, who: &[&Id]| {
        let all = who.iter().map(|u| (*u).clone()).collect();
        s.app.room_mut(&room).unwrap().voice = vec![("".into(), all)];
        s.show();
        let mut words = String::new();
        s.stage.ui.words(s.stage.find(".vcard").unwrap(), true, &mut words);
        ALL.iter().filter(|t| words.contains(**t)).copied().collect::<Vec<_>>()
    };
    assert_eq!(says(&mut s, &[&me]), [ALL[0]]);
    assert_eq!(says(&mut s, &[&me, &bob]), [ALL[1]]);
    s.app.edit("bob").lost = true;
    assert_eq!(says(&mut s, &[&me, &bob]), [ALL[3]]);
    // He isn't in the list any more after a while, and can't be reached all the same.
    s.app.missing = Some(bob.clone());
    assert_eq!(says(&mut s, &[&me]), [ALL[3]]);
    s.app.missing = None;
    s.app.net = Net::Reconnecting;
    assert_eq!(says(&mut s, &[&me]), [ALL[2]]);
}
