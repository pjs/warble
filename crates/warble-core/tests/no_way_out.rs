// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use common::Pc;
use tokio::runtime::Runtime;
use warble_core::api::Event;
use warble_net::pretend::only_dht;

/// There is a network, but nobody out there ever answers, as in a hotel where someone has to sign in first. This is alone
/// in its file because nobody in the same program has another way than the DHT after this.
#[test]
fn a_network_that_lets_nobody_through() {
    common::log();
    let rt = Runtime::new().unwrap();
    let dht = rt.block_on(only_dht());
    let mut alice = Pc::person_outside("Alice");
    alice.hear("it looks good at first", |e| matches!(e, Event::Online(true)).then_some(()));
    let _silence = rt.block_on(dht.hush());
    alice.hear("nobody answers", |e| matches!(e, Event::Online(false)).then_some(()));
}
