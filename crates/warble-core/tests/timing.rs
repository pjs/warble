// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Things that happen at an unlucky moment.

mod common;

use std::path::Path;
use std::time::Duration;

use common::Pc;
use warble_core::Cmd;
use warble_core::api::Attach;
use warble_crypto::Hash;
use warble_sync::log::FileKind;

/// Two people in a room, who see each other.
fn two() -> (Pc, Pc, Hash) {
    common::log();
    let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let room = alice.make_room("Lounge");
    bob.join(&alice.invite(room, true));
    alice.until("he is online", |p| p.people.get(&bob.id()).is_some_and(|b| b.online));
    bob.until("she is online", |p| p.people.get(&alice.id()).is_some_and(|a| a.online));
    (alice, bob, room)
}

/// A file that takes a moment to encrypt.
fn film(dir: &Path) -> Attach {
    let path = dir.join("film.bin");
    let f = std::fs::File::create(&path).unwrap();
    f.set_len(200 << 20).unwrap();
    Attach { path, name: "film.bin".into(), kind: FileKind::Other }
}

/// Warble is closed while it still encrypts the file of a message. What was written is either sent or back in the box.
#[test]
fn closing_while_a_file_is_on_its_way_into_a_message() {
    let (alice, _bob, room) = two();
    let a = film(&alice.dir);
    alice.send(Cmd::Say { chat: room, text: "look at this".into(), re: None, files: vec![a], post: 1 });
    std::thread::sleep(Duration::from_millis(30));
    let mut alice = alice.again();
    alice.until("the chat is there", |p| p.chats.contains_key(&room));
    let c = &alice.chats[&room];
    assert!(c.draft == "look at this" || alice.msg(room, "look at this").is_some(), "it is gone: {:?}", c.draft);
}
