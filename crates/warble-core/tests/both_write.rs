// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use common::Pc;
use warble_core::{Cmd, Event};
use warble_net::MemberRelay;
use warble_net::pretend::{only_dht, set_public, set_slow};

/// Each of two people writes to the other with nothing but their link while that one is off. That is a yes from both. This
/// is alone in its file because everyone in the same program uses this relay as the public one.
#[test]
fn both_write_while_the_other_is_off() {
    common::log();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    // The relay is open to everyone, as a public one is, and lets enough through.
    set_slow(10_000_000);
    let relay = rt.block_on(MemberRelay::start(0)).unwrap();
    set_public(relay.specs([[127, 0, 0, 1].into()]).remove(0));
    let mut all = ["Erin", "Frank"].map(Pc::person_outside);
    let [e, f] = all.each_mut().map(|p| {
        p.send(Cmd::MyLink);
        let link = p.hear("the link", |e| match e {
            Event::DmLink(l) => Some(l.clone()),
            _ => None,
        });
        (p.id(), link)
    });
    let [mut erin, frank] = all;
    let off = frank.off();
    erin.send(Cmd::Knock { link: f.1, text: "are you there?".into() });
    erin.until("she waits for him", |p| p.people.get(&f.0).is_some_and(|x| x.asked));
    let her = erin.off();
    let mut frank = Pc::moved(&off.0, off.1);
    frank.until("he is back", |p| p.me.is_some());
    frank.send(Cmd::Knock { link: e.1, text: "hello Erin".into() });
    frank.until("he waits for her", |p| p.people.get(&e.0).is_some_and(|x| x.asked));
    let mut erin = Pc::moved(&her.0, her.1);
    for (p, who) in [(&mut erin, f.0), (&mut frank, e.0)] {
        p.within(90, "both messages are there", |p| {
            p.msg(who, "are you there?").is_some() && p.msg(who, "hello Erin").is_some() && p.requests.is_empty()
        });
    }
}
