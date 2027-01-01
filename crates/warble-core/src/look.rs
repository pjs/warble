// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Looks into a data folder without starting anything: no network, no bots, no window. It is for developers who want to
//! know how a new version reads old data. Opening the rooms may tidy up a little, so give it a copy.

use std::fmt::Write;
use std::path::Path;

use warble_crypto::{Hash, pack, unpack};
use warble_sync::members::{Members, Role, SignedChange};
use warble_sync::room::{Cx, Room};
use warble_sync::store::Store;

use crate::Res;
use crate::account::Account;
use crate::node::{clock, ticks};

/// The changes of the member lists of all rooms, for [`look`] on another computer.
pub fn changes(dir: &Path, key: &[u8; 32]) -> Res<Vec<u8>> {
    let store = Store::open(&dir.join("warble.db"), key)?;
    let all = store.rooms()?.into_iter().map(|(n, id)| Ok((id, store.changes(n)?.0)));
    Ok(pack(&all.collect::<Res<Vec<(Hash, Vec<SignedChange>)>>>()?))
}

/// Says what is in the rooms. With the [`changes`] of someone else, also whether the two would agree on who is in a room
/// once they meet.
pub fn look(dir: &Path, key: &[u8; 32], others: Option<&[u8]>) -> Res<String> {
    let store = Store::open(&dir.join("warble.db"), key)?;
    let me = Account::load(&store)?.ok_or("nobody is signed in")?.me()?;
    let others: Vec<(Hash, Vec<SignedChange>)> = others.map(unpack).transpose()?.unwrap_or_default();
    let mut out = String::new();
    let mut say = |s: String| writeln!(out, "{s}").expect("a string takes everything");
    say(format!("this is device {} of {}", short(&me.device), short(&me.id)));
    for (n, id) in store.rooms()? {
        let (stored, unread) = store.changes(n)?;
        let r = match Room::open(Cx { store: &store, me: &me, now: clock(), tick: ticks() }, n, id) {
            Ok(r) => r,
            Err(e) => {
                say(format!("\nroom {} can't be opened: {e}", short(&id)));
                continue;
            }
        };
        let l = r.list();
        let name = if l.is_direct() { "a direct message" } else { &l.settings.name };
        say(format!("\nroom {}: {name}", short(&id)));
        say(format!("  changes: {} stored, {} taken in, {unread} can't be read", stored.len(), r.members().len()));
        say(format!("  keys: changed {} times, {}", r.count(), if r.is_member(&me) { "in it" } else { "not in it" }));
        for (p, m) in &l.members {
            let role = match m.role {
                Role::Owner => "owner",
                Role::Admin => "admin",
                Role::Member => "member",
            };
            let name = r.profile(p).map_or("no name".to_owned(), |p| p.name);
            let bot = if m.bot.is_some() { ", a bot" } else { "" };
            say(format!("  {} {name}: {role}{bot}, {} devices", short(p), m.devices.len()));
        }
        let all: u64 = store.chains(n)?.values().flat_map(|c| &c.parts).map(|(a, b)| b - a + 1).sum();
        say(format!("  messages and the like: {all}"));
        if let Some((_, theirs)) = others.iter().find(|(o, _)| *o == id) {
            let both = |first: &[SignedChange], then: &[SignedChange]| {
                let mut m = Members::default();
                m.add_all(first.to_vec());
                m.add_all(then.to_vec());
                (m.list().fingerprint(), m.len(), m.list().members.len())
            };
            let (a, b) = (both(&stored, theirs), both(theirs, &stored));
            let same = if a == b { "agree" } else { "DON'T AGREE" };
            say(format!(
                "  with the other one's {} changes: they {same}, {} taken in, {} members",
                theirs.len(),
                a.1,
                a.2
            ));
        }
    }
    Ok(out)
}

fn short(h: &Hash) -> String {
    h.hex()[..8].to_owned()
}
