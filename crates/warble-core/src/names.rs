// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Who took a name first. Anyone can take any name, so what this device has seen itself says who is the real one.

use serde::{Deserialize, Serialize};
use warble_crypto::Hash;
use warble_sync::members::{Did, List, Member, Role};
use warble_sync::room::Room;

use crate::Res;
use crate::api::{MsgView, Notice};
use crate::chat::blank;
use crate::node::Node;
use crate::people::{clean, plain};

/// So many earlier names of one person are remembered.
const EACH: usize = 20;
/// So many lines about new names a room has. The oldest go first.
const LINES: usize = 200;
/// Whoever changes their name again this soon, as after a slip, has one line for all of that. Later on each change has its
/// own, so that whoever writes under another name leaves a trace.
const AGAIN: i64 = 60_000;

#[derive(Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct Names {
    /// What everyone was called when this device last looked.
    now: Vec<(Hash, String)>,
    /// Since when someone has had a name, in the form that names are compared in. The first name of theirs that this device
    /// has seen counts from when they came into the room for the first time.
    since: Vec<(Hash, String, i64)>,
    /// Who took another name, which one they had, which one they took, and when.
    lines: Vec<(Hash, String, String, i64)>,
}

impl Names {
    /// Says whether that is another name than before. Someone came at that time, and now it is this time.
    fn note(&mut self, who: &Hash, name: &str, came: i64, at: i64) -> bool {
        let was = self.now.iter_mut().find(|(w, _)| w == who);
        let first = was.is_none();
        let old = match was {
            Some((_, n)) if n == name => return false,
            Some((_, n)) => std::mem::replace(n, name.to_owned()),
            None => {
                self.now.push((*who, name.to_owned()));
                String::new()
            }
        };
        let like = plain(name);
        if !self.since.iter().any(|(w, n, _)| w == who && *n == like) {
            let mine = |x: &(Hash, String, i64)| x.0 == *who;
            // The first one stays.
            if self.since.iter().filter(|x| mine(x)).count() >= EACH
                && let Some(i) = self.since.iter().enumerate().filter(|(_, x)| mine(x)).nth(1).map(|(i, _)| i)
            {
                self.since.remove(i);
            }
            self.since.push((*who, like, if first { came } else { at }));
        }
        if first {
            return true;
        }
        match self.lines.iter().rposition(|l| l.0 == *who).filter(|i| at.abs_diff(self.lines[*i].3) < AGAIN as u64) {
            Some(i) if self.lines[i].1 == name => drop(self.lines.remove(i)),
            Some(i) => {
                let (.., was, _, _) = self.lines.remove(i);
                self.lines.push((*who, was, name.to_owned(), at));
            }
            None => self.lines.push((*who, old, name.to_owned(), at)),
        }
        let more = self.lines.len().saturating_sub(LINES);
        self.lines.drain(..more);
        true
    }

    fn since(&self, l: &List, who: &Hash, like: &str) -> i64 {
        let theirs = self.since.iter().filter(|(w, n, _)| n == like && l.now(w) == *who);
        theirs.map(|x| x.2).min().unwrap_or(i64::MAX)
    }
}

fn key(room: &Hash) -> String {
    format!("names {}", room.hex())
}

/// Which change of the member list let someone in for the first time, and when that was.
fn came(l: &List, who: &Hash) -> (usize, i64) {
    let is = |w: &Hash| l.now(w) == *who;
    let first = l.events.iter().enumerate().find(|(_, e)| match &e.did {
        Did::Made { by } => is(by),
        Did::Joined { who, .. } | Did::Bot { who, .. } => is(who),
        _ => false,
    });
    let joined = l.members.get(who).map_or(i64::MAX, |m| m.joined.ms);
    first.map_or((usize::MAX, joined), |(i, e)| (i, e.time))
}

impl Node {
    fn names(&self, room: &Hash) -> Names {
        self.store.get(&key(room)).ok().flatten().unwrap_or_default()
    }

    /// Remembers who took another name since the last look.
    pub fn note_names(&mut self, room: &Hash) -> Res {
        let Some(p) = self.places.get(room).filter(|p| p.is_room()) else { return Ok(()) };
        let mut names = self.names(room);
        let mut new = false;
        let l = p.room.list();
        for who in l.members.keys() {
            let name = p.room.profile(who).map(|p| clean(&p.name, 32)).unwrap_or_default();
            if !name.is_empty() && !names.now.iter().any(|(w, n)| w == who && *n == name) {
                new |= names.note(who, &name, came(l, who).1, self.now);
            }
        }
        if new {
            self.store.set(&key(room), &names)?;
            // Someone else may be the one with a name like another's now.
            self.dirty.people.extend(p.room.list().members.keys().copied());
            self.dirty.chats.insert(*room);
        }
        Ok(())
    }

    /// The member whose name someone's could be mistaken for, who had it first. The owner is never the one who copied it.
    pub fn looks_like(&self, room: &Room, who: &Hash) -> Option<String> {
        let l = room.list();
        let me = l.members.get(who)?;
        let like = plain(&room.profile(who)?.name);
        if like.is_empty() {
            return None;
        }
        let same = l.members.iter().filter(|(w, _)| *w != who).filter_map(|(w, m)| {
            let n = room.profile(w)?.name;
            (plain(&n) == like).then_some((w, m, n))
        });
        let same: Vec<(&Hash, &Member, String)> = same.collect();
        if same.is_empty() {
            return None;
        }
        let names = self.names(&room.id);
        let rank = |w: &Hash, m: &Member| (m.role != Role::Owner, names.since(l, w, &like), came(l, w).0, m.joined.ms);
        let mine = rank(who, me);
        same.into_iter().find(|(w, m, _)| rank(w, m) < mine).map(|(.., n)| clean(&n, 32))
    }

    /// The names of someone that look like another's, in the rooms you share.
    pub fn same_names(&self, who: &Hash) -> Vec<String> {
        let rooms = self.places.values().filter(|p| p.is_room() && self.looks_like(&p.room, who).is_some());
        rooms.filter_map(|p| Some(plain(&p.room.profile(who)?.name))).collect()
    }

    /// The lines about new names in a part of a chat. Someone who is blocked could say anything with theirs.
    pub fn name_lines(&self, room: &Hash, part: std::ops::RangeInclusive<i64>) -> Vec<MsgView> {
        let l = self.places[room].room.list();
        let lines = self.names(room).lines.into_iter().filter(|l| part.contains(&l.3));
        let line = |(who, old, new, at): (Hash, String, String, i64)| {
            let id = Hash::of("warble new name", &[&room.0, &who.0, &at.to_be_bytes()]);
            let who = l.now(&who);
            MsgView { notice: Some(Notice::Named { who, old, new }), ..blank(id, who, at) }
        };
        lines.filter(|(who, ..)| !self.is_blocked(&l.now(who))).map(line).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_had_a_name_first() {
        let [ben, jade] = [Hash([1; 48]), Hash([2; 48])];
        let l = List::default();
        let mut n = Names::default();
        assert!(n.note(&ben, "Ben", 7, 500) && n.note(&jade, "Jade", 5, 500));
        assert!(!n.note(&ben, "Ben", 7, 600));
        assert!(n.lines.is_empty(), "nobody has another name yet");
        assert!(n.note(&jade, "ben", 5, 1000));
        assert!(n.since(&l, &ben, &plain("Ben")) < n.since(&l, &jade, &plain("Ben")));
        // Someone who goes back to a name still had it first.
        n.note(&ben, "Benny", 7, 2000);
        n.note(&ben, "Ben", 7, 3000);
        assert_eq!(n.since(&l, &ben, &plain("Ben")), 7);
        assert_eq!(n.lines, [(jade, "Jade".into(), "ben".into(), 1000)], "and there is no line for that");
        // One line has to do for someone who changes it all the time.
        for i in 0..1000 {
            n.note(&jade, &format!("Jade {i}"), 5, 4000 + i);
        }
        assert_eq!(n.lines, [(jade, "Jade".into(), "Jade 999".into(), 4999)]);
        assert!(n.since.iter().filter(|s| s.0 == jade).count() <= EACH);
        assert_eq!(n.since(&l, &jade, &plain("Jade")), 5);
        n.note(&jade, "Kim", 5, 4999 + AGAIN);
        assert_eq!(n.lines.len(), 2);
    }
}
