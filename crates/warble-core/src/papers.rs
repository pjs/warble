// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What friends tell each other about updates. A device whose Warble is newer passes on the signed list of its release,
//! so that nobody can keep an update from the others. Notices about the update key travel the same way.
//!
//! Nothing here checks a signature. That is up to whoever gets the paper.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use warble_crypto::{Hash, pack};
use warble_net::Request;

use crate::api::Event;
use crate::files::Wanted;
use crate::node::Node;

/// The three numbers of a version, and the number of the build, which only Warble Dev has.
pub type Version = (u16, u16, u16, u16);

const fn number(s: &str) -> u16 {
    let (b, mut n, mut i) = (s.as_bytes(), 0, 0);
    while i < b.len() && b[i].is_ascii_digit() {
        n = n * 10 + (b[i] - b'0') as u16;
        i += 1;
    }
    n
}

/// The number of a nightly build, such as 7 in `0.2.0-dev.7`.
const fn nightly(s: &str) -> u16 {
    let b = s.as_bytes();
    let mut i = b.len();
    while i > 0 && b[i - 1].is_ascii_digit() {
        i -= 1;
    }
    if i < 5 {
        return 0;
    }
    match b.split_at(i).0.split_at(i - 5).1 {
        b"-dev." => number(s.split_at(i).1),
        _ => 0,
    }
}

/// The version that runs here.
pub const VERSION: Version = (
    number(env!("CARGO_PKG_VERSION_MAJOR")),
    number(env!("CARGO_PKG_VERSION_MINOR")),
    number(env!("CARGO_PKG_VERSION_PATCH")),
    match option_env!("WARBLE_VERSION") {
        Some(v) => nightly(v),
        None => 0,
    },
);

/// A signed text is never longer than this.
const LONGEST: usize = 512 * 1024;
/// How long to leave a device alone that was asked already.
const AGAIN: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum Paper {
    /// The list of files of the release it runs.
    Release,
    Notice,
}

/// What this device has for friends. The app fills it in.
#[derive(Clone, Debug, Default)]
pub struct Shelf {
    /// The signed list of the release that runs here.
    pub release: Option<String>,
    /// The newest notice, and its number.
    pub notice: Option<(u64, String)>,
}

pub type Shared = Arc<Mutex<Shelf>>;

pub struct Papers {
    shelf: Shared,
    asked: HashMap<(Hash, Paper), Instant>,
}

impl Papers {
    pub fn new(shelf: Shared) -> Self {
        Self { shelf, asked: HashMap::new() }
    }

    fn shelf(&self) -> std::sync::MutexGuard<'_, Shelf> {
        self.shelf.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The number of the newest notice here.
    pub fn notice(&self) -> u64 {
        self.shelf().notice.as_ref().map_or(0, |n| n.0)
    }
}

impl Node {
    /// Someone's device said which version it runs, and which notice it has.
    pub fn look_at_papers(&mut self, d: &Hash, version: Version, notice: u64) {
        // Warble Dev and the usual one don't update each other.
        if version > VERSION && (version.3 == 0) == (VERSION.3 == 0) {
            self.ask_paper(d, Paper::Release);
        }
        if notice > self.papers.notice() {
            self.ask_paper(d, Paper::Notice);
        }
    }

    fn ask_paper(&mut self, d: &Hash, p: Paper) {
        if self.papers.asked.get(&(*d, p)).is_some_and(|t| t.elapsed() < AGAIN) {
            return;
        }
        let Some(l) = self.net.link(d) else { return };
        self.papers.asked.insert((*d, p), Instant::now());
        let from = self.known.get(d).map_or(*d, |k| k.person);
        let out = self.out.clone();
        tokio::spawn(async move {
            let got = async {
                let mut r = l.ask(&pack(&Wanted::Paper(p)), 0).await.map_err(io::Error::other)?;
                r.recv.read_to_end(LONGEST).await.map_err(io::Error::other)
            };
            let got = tokio::time::timeout(Duration::from_secs(60), got).await;
            if let Ok(Ok(b)) = got
                && let Ok(text) = String::from_utf8(b)
                && !text.is_empty()
            {
                let _ = out.send(match p {
                    Paper::Release => Event::NewerSeen { from, list: text },
                    Paper::Notice => Event::Notice(text),
                });
            }
        });
    }

    pub fn give_paper(&self, p: Paper, r: Request) {
        let text = match p {
            Paper::Release => self.papers.shelf().release.clone(),
            Paper::Notice => self.papers.shelf().notice.as_ref().map(|n| n.1.clone()),
        };
        tokio::spawn(async move {
            let Request { mut send, .. } = r;
            let _ = send.write_all(text.unwrap_or_default().as_bytes()).await;
            let _ = send.finish();
            let _ = send.stopped().await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_builds() {
        for (version, build) in [
            ("0.2.0-dev.7", 7),
            ("0.1.0-dev.12", 12),
            ("0.1.0", 0),
            ("0.0.1-test", 0),
            ("10", 0),
            ("0.1.0-dev.", 0),
            ("", 0),
        ] {
            assert_eq!(nightly(version), build, "{version}");
        }
    }
}
