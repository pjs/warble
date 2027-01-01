// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What this copy of Warble knows about versions, kept in a file from one start to the next.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use semver::Version;
use serde::{Deserialize, Serialize};
use warble_crypto::release::ReleaseKey;

use crate::signed::{Channel, List, News, Notice, Signed};
use crate::{LONGEST, Res};

/// The public halves of the root key and the update keys, which the maintainer keeps. Without them a copy trusts no update
/// at all.
const ROOT: &str = include_str!("../keys/root.pem");
const STABLE: &str = include_str!("../keys/stable.pem");
const DEV: &str = include_str!("../keys/dev.pem");

const DAY: i64 = 86_400_000;
/// How long the website may not mention a version that a friend has.
const LATE: i64 = DAY;
/// How long no check may work out before Warble says so.
const DEAF: i64 = 30 * DAY;
/// How long a version that couldn't be put in place waits at least, and how often a start tries it.
const PAUSE: i64 = 10 * 60_000;
const TRIES: u32 = 3;

/// How this crate reaches the web.
pub trait Web {
    /// Gets a file of at most so many bytes.
    fn get(&self, address: &str, most: u64) -> Res<Vec<u8>>;

    fn text(&self, address: &str, most: u64) -> Res<String> {
        Ok(String::from_utf8(self.get(address, most)?)?)
    }
}

/// Where updates come from.
#[derive(Clone, Debug)]
pub struct Place {
    /// The folder of the news on the website.
    pub news: String,
    /// The folder with a folder for each release.
    pub files: String,
    /// GitHub's list of releases, which is where Warble Dev finds its newest build.
    pub releases: String,
}

impl Default for Place {
    fn default() -> Self {
        Self {
            news: "https://pjs.github.io/warble/updates".into(),
            files: "https://github.com/pjs/warble/releases/download".into(),
            releases: "https://api.github.com/repos/pjs/warble/releases?per_page=30".into(),
        }
    }
}

/// A newer version, and where its files are.
#[derive(Clone, Debug)]
pub struct Found {
    pub list: List,
    pub folder: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// This copy's own number, from 0 to 99. A release that is offered to 10 people out of 100 goes to those below 10.
    /// Nobody else ever learns it.
    number: Option<u8>,
    notice: Option<String>,
    /// The number of the last news, and the versions it named.
    news: u64,
    offered: Vec<String>,
    /// When a check last worked out.
    checked: i64,
    /// The signed list of the version that runs here, for friends whose Warble is older.
    own: Option<String>,
    /// Versions that friends have, and when they were first heard of.
    seen: BTreeMap<String, i64>,
    /// The signed list of the version that is ready to be installed.
    ready: Option<String>,
    /// The version that was last put in place, how often that was tried, and when. One that fails isn't tried forever.
    tried: String,
    tries: u32,
    tried_at: i64,
}

pub struct Book {
    path: PathBuf,
    state: State,
    channel: Channel,
    version: Version,
    root: Option<ReleaseKey>,
    key: Option<ReleaseKey>,
    place: Place,
}

impl Book {
    pub fn open(dir: &Path, channel: Channel, version: &str, now: i64) -> Res<Self> {
        let key = if channel == Channel::Dev { DEV } else { STABLE };
        Self::with(dir, channel, version, now, (ROOT, key), Place::default())
    }

    /// The same with other keys and addresses.
    pub fn with(
        dir: &Path,
        channel: Channel,
        version: &str,
        now: i64,
        (root, key): (&str, &str),
        place: Place,
    ) -> Res<Self> {
        let path = dir.join("updates.json");
        let state: State = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let version = Version::parse(version)?;
        let read = |t: &str| ReleaseKey::from_pem(t).ok();
        let mut me = Self { path, state, channel, version, root: read(root), key: read(key), place };
        if me.state.number.is_none() {
            me.state.number = Some((u16::from_le_bytes(warble_crypto::random()) % 100) as u8);
            me.state.checked = now;
        }
        if let Some(t) = me.state.notice.clone() {
            match me.root.as_ref().map(|r| Notice::open(&t, r)) {
                Some(Ok(n)) => me.follow(n),
                _ => me.state.notice = None,
            }
        }
        // What was ready is installed by now, or something newer is. Its list goes to friends from now on.
        if let Some(t) = me.state.ready.clone()
            && let Ok(l) = me.list(&t)
            && l.version <= me.version
        {
            me.state.ready = None;
            if l.version == me.version {
                me.state.own = Some(t);
            }
        }
        if me.own().is_none() {
            me.state.own = None;
        }
        let version = me.version.clone();
        me.state.seen.retain(|v, _| Version::parse(v).is_ok_and(|v| v > version));
        me.save();
        Ok(me)
    }

    fn save(&self) {
        let new = self.path.with_extension("new");
        let r = serde_json::to_vec(&self.state)
            .map_err(std::io::Error::other)
            .and_then(|b| {
                let mut f = std::fs::File::create(&new)?;
                f.write_all(&b)?;
                // Otherwise there may be an empty file with the right name after a power cut.
                f.sync_all()
            })
            .and_then(|()| std::fs::rename(&new, &self.path));
        if let Err(e) = r {
            log::warn!("what is known about updates couldn't be saved: {e}");
        }
    }

    /// Whether this copy has a key to check updates with.
    pub fn trusts(&self) -> bool {
        self.key.is_some()
    }

    fn list(&self, text: &str) -> Res<List> {
        List::open(text, self.channel, self.key.as_ref().ok_or("this copy knows no update key")?)
    }

    // ---- the root key ----

    fn follow(&mut self, n: Notice) {
        // Warble Dev has a key of its own, which no notice names.
        if self.channel == Channel::Stable
            && let Some(k) = n.key
        {
            self.key = Some(k);
        }
        if let Some(a) = n.news {
            self.place.news = a;
        }
        if let Some(a) = n.files {
            self.place.files = a;
        }
    }

    /// A notice from the website, a friend or a file. Returns whether it was news.
    pub fn notice(&mut self, text: &str) -> Res<bool> {
        let root = self.root.as_ref().ok_or("this copy knows no root key")?;
        let n = Notice::open(text, root)?;
        let had = self.state.notice.as_ref().and_then(|t| Notice::open(t, root).ok()).map_or(0, |n| n.number);
        if n.number <= had {
            return Ok(false);
        }
        log::info!("notice {} names where updates come from now", n.number);
        self.state.notice = Some(text.to_owned());
        self.follow(n);
        // Whatever the old key signed doesn't count any more.
        self.state.ready = self.state.ready.take().filter(|t| self.list(t).is_ok());
        self.state.own = self.state.own.take().filter(|t| self.list(t).is_ok());
        self.state.seen.clear();
        self.save();
        Ok(true)
    }

    // ---- friends ----

    /// The signed list of the version that runs here, for a friend whose Warble is older.
    pub fn own(&self) -> Option<&str> {
        let t = self.state.own.as_deref()?;
        self.list(t).is_ok_and(|l| l.version == self.version).then_some(t)
    }

    pub fn newest_notice(&self) -> Option<&str> {
        self.state.notice.as_deref()
    }

    /// A friend's Warble passed on the list of its release. Returns whether it is one that this copy hadn't heard of.
    pub fn heard(&mut self, text: &str, now: i64) -> Res<bool> {
        let l = self.list(text)?;
        if l.version <= self.version || self.state.seen.contains_key(&l.version.to_string()) {
            return Ok(false);
        }
        self.state.seen.insert(l.version.to_string(), now);
        self.save();
        Ok(true)
    }

    // ---- looking ----

    /// Looks for a newer version. This waits for the web.
    pub fn check(&mut self, web: &dyn Web, now: i64) -> Res<Option<Found>> {
        // There is hardly ever one.
        if let Ok(t) = web.text(&format!("{}/notice.txt", self.place.news), LONGEST)
            && let Err(e) = self.notice(&t)
        {
            log::warn!("the notice on the website isn't right: {e}");
        }
        if self.key.is_none() {
            return Err("this copy knows no update key".into());
        }
        let best = match self.channel {
            Channel::Stable => self.read_news(web)?,
            Channel::Dev => self.read_releases(web)?,
        };
        self.state.checked = now;
        self.save();
        if self.own().is_none()
            && let Ok(f) = self.get(web, &self.version)
        {
            self.state.own = Some(f.list.signed.whole);
            self.save();
        }
        best.filter(|v| *v > self.version).map(|v| self.get(web, &v)).transpose()
    }

    fn read_news(&mut self, web: &dyn Web) -> Res<Option<Version>> {
        let key = self.key.as_ref().ok_or("this copy knows no update key")?;
        let t = web.text(&format!("{}/{}.txt", self.place.news, self.channel), LONGEST)?;
        let n = News::open(&t, self.channel, key)?;
        if n.number < self.state.news {
            return Err("the website has older news than before".into());
        }
        self.state.news = n.number;
        self.state.offered = n.offers.keys().map(Version::to_string).collect();
        Ok(n.best(self.state.number.unwrap_or(99)).cloned())
    }

    fn read_releases(&mut self, web: &dyn Web) -> Res<Option<Version>> {
        #[derive(Deserialize)]
        struct Release {
            tag_name: String,
        }
        let all: Vec<Release> = serde_json::from_str(&web.text(&self.place.releases, 4 * LONGEST)?)?;
        let of = |r: &Release| Version::parse(r.tag_name.strip_prefix('v')?).ok().filter(|v| !v.pre.is_empty());
        let mut all: Vec<Version> = all.iter().filter_map(of).collect();
        all.sort();
        self.state.offered = all.iter().map(Version::to_string).collect();
        Ok(all.pop())
    }

    fn get(&self, web: &dyn Web, v: &Version) -> Res<Found> {
        let folder = format!("{}/v{v}", self.place.files);
        let text = web.text(&format!("{folder}/{}", List::FILE), LONGEST)?;
        let signatures = web.get(&format!("{folder}/{}", List::SIGNATURES), LONGEST)?;
        let list = self.list(&Signed::join(&text, &signatures))?;
        if list.version != *v {
            return Err("the list is of another version".into());
        }
        Ok(Found { list, folder })
    }

    // ---- installing ----

    /// Everything of this version is here and was checked.
    pub fn set_ready(&mut self, list: &List) {
        self.state.ready = Some(list.signed.whole.clone());
        self.save();
    }

    /// The version that is ready. It was signed by a key that still counts, and is newer than this one.
    pub fn ready(&self) -> Option<List> {
        self.list(self.state.ready.as_ref()?).ok().filter(|l| l.version > self.version)
    }

    /// The same for putting it in place at a start. If that failed before, it is tried again only after a while, and not for
    /// ever.
    pub fn try_ready(&mut self, now: i64) -> Option<List> {
        let l = self.ready()?;
        let soon = (0..PAUSE).contains(&(now - self.state.tried_at));
        if self.has_failed() && (soon || self.state.tries >= TRIES) {
            return None;
        }
        self.tries(&l, now);
        Some(l)
    }

    /// This version is put in place now.
    pub fn tries(&mut self, l: &List, now: i64) {
        let v = l.version.to_string();
        self.state.tries = if self.state.tried == v { self.state.tries + 1 } else { 1 };
        (self.state.tried, self.state.tried_at) = (v, now);
        self.save();
    }

    /// Whether the version that is ready was put in place before and still isn't the one that runs.
    pub fn has_failed(&self) -> bool {
        self.ready().is_some_and(|l| l.version.to_string() == self.state.tried)
    }

    /// The files of what was ready are gone, so it is to be downloaded again. If they went because it can't be put in place,
    /// that isn't forgotten.
    pub fn lose_ready(&mut self) {
        self.state.ready = None;
        self.save();
    }

    /// What was ready can't be installed after all, so it is to be downloaded again.
    pub fn drop_ready(&mut self) {
        self.state.ready = None;
        (self.state.tried, self.state.tries, self.state.tried_at) = (String::new(), 0, 0);
        self.save();
    }

    /// Whether this copy may be missing updates: a friend has a version that the website keeps quiet about, or no check
    /// has worked for a month.
    pub fn behind(&self, now: i64) -> bool {
        let hidden = |(v, t): (&String, &i64)| now - t > LATE && !self.state.offered.contains(v);
        self.trusts() && (now - self.state.checked > DEAF || self.state.seen.iter().any(hidden))
    }
}
