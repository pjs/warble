// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A room that another device of this person took off all of them is put away for a few days before it is gone for good. That
//! device may have been taken off itself by then, without this one having heard of it, and whoever has it must not be able to
//! delete anything.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use warble_crypto::file::new_key;
use warble_crypto::{Hash, random};
use warble_sync::members::List;
use warble_sync::store::Store;

use crate::Res;
use crate::files;
use crate::node::{End, Node, clock};
use crate::own::hash;

/// How far apart the clocks of two devices may be for a deletion that came without its place in the order.
const SLACK: i64 = 60 * 60 * 1000;
/// How long it stays, in milliseconds.
const STAYS: i64 = 7 * 86_400_000;
pub const AWAY: &str = "put away ";

/// Who says so.
#[derive(Clone, Copy, Debug)]
pub struct Says {
    pub by: Hash,
    /// Where in what that device wrote for the others, if it was there.
    pub place: Option<u64>,
}

/// A room that was put away. Without the key from here, nobody can read it any more.
#[derive(Serialize, Deserialize)]
struct Away {
    folder: String,
    key: [u8; 32],
    by: Hash,
    place: Option<u64>,
    at: i64,
    /// Another device of this person found out that whoever deleted it had no say.
    undone: bool,
}

fn all(dir: &Path) -> PathBuf {
    dir.join("put-away")
}

/// Deletes everything that was put away.
pub fn clear(dir: &Path) {
    let _ = std::fs::remove_dir_all(all(dir));
}

impl Node {
    /// Takes a room off this device because another one said so.
    pub fn put_away(&mut self, room: &Hash, told: Says) -> Res {
        if told.by != self.me.device
            && self.places.contains_key(room)
            && let Err(e) = self.keep_for_now(room, told)
        {
            tracing::warn!("a room that another device deleted can't be kept for a while: {e}");
        }
        self.drop_place(room)
    }

    fn keep_for_now(&self, room: &Hash, told: Says) -> Res {
        let n = self.places.get(room).ok_or("there is no such room")?.room.n;
        let name = data_encoding::HEXLOWER.encode(&random::<8>());
        let (folder, key) = (all(&self.dir).join(&name), new_key());
        std::fs::create_dir_all(&folder)?;
        let done = || -> Res {
            let other = Store::open(&folder.join("room.db"), &key)?;
            other.together(|| other.move_room(&self.store, n, room))?;
            for f in self.store.files()?.into_iter().filter(|f| f.room == n && f.here) {
                let from = files::place(&self.dir, &f.file.id);
                std::fs::rename(&from, folder.join(from.file_name().unwrap_or_default()))?;
            }
            let a = Away { folder: name, key, by: told.by, place: told.place, at: clock(), undone: false };
            Ok(self.store.set(&format!("{AWAY}{}", room.hex()), &a)?)
        };
        done().inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&folder);
        })
    }

    /// Whether the device that deleted a room had no right to do so any more.
    fn had_no_say(&self, a: &Away) -> bool {
        // The old key of a device that went on with a new one is no better, once it is known that one was taken away.
        if let (None, Some(at)) = (a.place, self.moved_at(&self.me.id, &a.by)) {
            return a.at > at && self.removed_since(&self.me.id, at);
        }
        let off = |l: &List| l.off.get(&a.by).is_some_and(|o| !o.moved);
        let lists = self.places.values().filter(|p| off(p.room.list()));
        self.is_taken_off(&self.me.id, &a.by)
            && lists.filter_map(|p| p.room.list().last.get(&a.by).map(|l| (p, l))).any(|(p, (end, at))| match a.place {
                // What was still written before counts, whenever it gets here.
                Some(place) if p.room.id == self.account.own && *end != u64::MAX => place >= *end,
                Some(_) if p.room.id != self.account.own => false,
                // The clock here may be behind that of the device that removed it.
                _ => a.at > at.saturating_sub(SLACK),
            })
    }

    /// Another device of this person has brought a room back.
    pub fn was_undeleted(&mut self, room: &Hash) -> Res {
        let name = format!("{AWAY}{}", room.hex());
        if let Some(a) = self.store.get::<Away>(&name)? {
            self.store.set(&name, &Away { undone: true, ..a })?;
            self.look_at_away();
        }
        Ok(())
    }

    /// Something changed for what was put away, so it is looked at soon.
    pub fn look_at_away(&mut self) {
        self.hold.looked = None;
    }

    /// Brings back rooms that were deleted by someone who had no say, and lets go of those that were put away for long enough.
    pub fn away_tick(&mut self) -> Res {
        for (name, a) in self.store.all::<Away>(AWAY)? {
            let Some(room) = name.strip_prefix(AWAY).and_then(hash) else { continue };
            let folder = all(&self.dir).join(&a.folder);
            let now = clock();
            let stays = now - a.at < STAYS;
            if a.undone || self.had_no_say(&a) {
                if let Err(e) = self.bring_back_room(&room, &folder, &a.key) {
                    tracing::warn!("a room that was put away can't be brought back: {e}");
                    // A full disk, for example, may have space again later.
                    if stays {
                        continue;
                    }
                }
            } else if stays {
                // The clock was ahead then, and has been put right.
                if a.at > now {
                    self.store.set(&name, &Away { at: now, ..a })?;
                }
                continue;
            }
            self.store.unset(&name)?;
            let _ = std::fs::remove_dir_all(folder);
        }
        Ok(())
    }

    fn bring_back_room(&mut self, room: &Hash, folder: &Path, key: &[u8; 32]) -> Res {
        let other = Store::open(&folder.join("room.db"), key)?;
        let Some((n, _)) = other.rooms()?.into_iter().find(|(_, id)| id == room) else { return Ok(()) };
        self.store.together(|| self.store.move_room(&other, n, room))?;
        for f in other.files()? {
            let to = files::place(&self.dir, &f.file.id);
            if to.exists() || std::fs::rename(folder.join(to.file_name().unwrap_or_default()), &to).is_ok() {
                self.store.set_file_here(&f.file.id, true, clock())?;
            }
        }
        self.keep::<i64>(&format!("left/{}", room.hex()), None)?;
        // It may have got to the others from here.
        self.keep(&format!("undeleted/{}", room.hex()), Some(&clock()))?;
        // It is read from the database like at a start.
        self.end = Some(End::Again);
        Ok(())
    }
}
