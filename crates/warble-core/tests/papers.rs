// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use common::Pc;
use warble_core::papers::Shelf;
use warble_core::{Cmd, Event};

/// Every sign of life names the newest notice, and a new status is sent at once. Without one it takes half a minute.
fn passes_on(from: &Pc, to: &mut Pc) -> String {
    from.send(Cmd::Status { text: "here".into(), until: None });
    to.hear("a notice comes", |e| if let Event::Notice(t) = e { Some(t.clone()) } else { None })
}

/// A notice about updates goes from friend to friend, also to someone who doesn't know who had it first.
#[test]
fn a_notice_goes_around() {
    common::log();
    let (mut alice, mut bob, mut carol) = (Pc::person("Alice"), Pc::person("Bob"), Pc::person("Carol"));
    // More than one piece on the way, and with letters of more than one byte.
    let text = format!("warble notice 1\nnumber 7\n{}", "ä signature\n".repeat(20_000));
    let has = || Shelf { release: None, notice: Some((7, text.clone())) };
    alice.core.has_papers(has());

    let room = alice.make_room("Lounge");
    let link = alice.invite(room, false);
    bob.join(&link);
    assert_eq!(passes_on(&alice, &mut bob), text);

    // Bob's app has checked it, and keeps it.
    bob.core.has_papers(has());
    let other = bob.make_room("Garden");
    let link = bob.invite(other, false);
    carol.join(&link);
    assert_eq!(passes_on(&bob, &mut carol), text);
}
