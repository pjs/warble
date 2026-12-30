// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use common::Pc;
use warble_core::api::Joining;
use warble_core::{Cmd, Event};
use warble_net::pretend::set_strange;

/// Two versions that don't understand each other say so, and nobody gives up because of it. This is alone in its file
/// because everyone in the same program sounds strange.
#[test]
fn versions_that_do_not_fit() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, false);
    set_strange(true);
    bob.send(Cmd::Join { link, name: None });
    bob.hear("it says why he can't come in", |e| matches!(e, Event::Joining(Joining::Strange)).then_some(()));
    set_strange(false);
    bob.until("he is in after an update", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    alice.until("she sees him", |p| p.rooms[&room].members.len() == 2);
}
