// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What this copy of Warble knows about versions, kept in a file from one start to the next.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use semver::Version;
use serde::{Deserialize, Serialize};
use warble_crypto::release::ReleaseKey;

use crate::signed::{Channel, List, News, Notice, Signed, System};
use crate::{LONGEST, Res};

/// The public halves of the root key and the update keys, which the maintainer keeps. Without them a copy trusts no update
/// at all.
const ROOT: &str = include_str!("../keys/root.pem");
const STABLE: &str = include_str!("../keys/stable.pem");
const DEV: &str = include_str!("../keys/dev.pem");

/// The second address for everything, on another service than the first. `.github/second.py` fills it. It is the package
/// registry of a project, by its number, because someone else could get its name one day. Empty means that there is none.
const SECOND: &str = "";

const DAY: i64 = 86_400_000;
/// How long the website may not mention a version that a friend has.
const LATE: i64 = DAY;
/// How long no check may work out before Warble says so.
const DEAF: i64 = 30 * DAY;
/// How long a version that couldn't be put in place waits at least, and after how many tries that gets a day.
const PAUSE: i64 = 10 * 60_000;
const TRIES: u32 = 3;
/// How long a check of this version's own may keep newer ones out.
const ENOUGH: i64 = 3 * DAY;
/// How long after the last check a version may have been withdrawn without this copy knowing.
const LONG: i64 = DAY;

/// How this crate reaches the web.
pub trait Web {
    /// Gets a file of at most so many bytes.
    fn get(&self, address: &str, most: u64) -> Res<Vec<u8>>;

    fn text(&self, address: &str, most: u64) -> Res<String> {
        Ok(String::from_utf8(self.get(address, most)?)?)
    }
}

/// How many lists a check reads at most, from the newest version down.
const LOOKS: usize = 8;
/// How old news may be before the other addresses are asked, too. An address that nobody takes care of any more goes on
/// answering.
const QUIET: i64 = 14 * DAY;

/// Where updates come from. There can be several of each address, which is safe because of the signatures. What is built in
/// stays when a notice names another one, so that neither a wrong notice nor a lost address cuts this copy off.
#[derive(Clone, Debug)]
pub struct Place {
    /// The folders of the news. Later ones are only asked if those before them don't answer, or have been quiet for long.
    pub news: Vec<String>,
    /// The folders with a folder for each release.
    pub files: Vec<String>,
    /// GitHub's list of releases, which is where Warble Dev finds its newest build.
    pub releases: String,
}

impl Default for Place {
    fn default() -> Self {
        let with_second = |first: &str, second: &str| {
            let second = (!SECOND.is_empty()).then(|| format!("{SECOND}/{second}"));
            [first.to_owned()].into_iter().chain(second).collect()
        };
        Self {
            news: with_second("https://pjs.github.io/warble/updates", "updates/1"),
            files: with_second("https://github.com/pjs/warble/releases/download", "warble"),
            releases: "https://api.github.com/repos/pjs/warble/releases?per_page=30".into(),
        }
    }
}

/// A newer version, and where its files are. All of the folders hold the same.
#[derive(Clone, Debug)]
pub struct Found {
    pub list: List,
    pub folders: Vec<String>,
}

/// A newer version that this computer's system is too old for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Above {
    pub version: String,
    /// The oldest system that it runs on.
    pub needs: String,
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
    /// The version that was started once, and runs here.
    runs: String,
    /// The version that was last put in place, how often that was tried, and when. One that fails isn't tried forever.
    tried: String,
    tries: u32,
    tried_at: i64,
    /// The version in which something keeps newer ones out, whichever they are, and since when.
    kept_out: Option<(String, i64)>,
    /// The version that wasn't installed at a start, so that a check could come first.
    waited: String,
}

pub struct Book {
    path: PathBuf,
    /// The notice has a file of its own, so that a damaged one of everything else can't bring back a key that was
    /// replaced.
    notice: PathBuf,
    state: State,
    channel: Channel,
    version: Version,
    root: Option<ReleaseKey>,
    key: Option<ReleaseKey>,
    /// Where to look, and what of it was built in.
    place: Place,
    built: Place,
    /// The system here, the layout of the data, and a file that a release for this kind of computer has.
    here: (System, u32, String),
    above: Option<Above>,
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
        let (path, notice) = (dir.join("updates.json"), dir.join("updates-notice.txt"));
        let state: State = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let version = Version::parse(version)?;
        let read = |t: &str| ReleaseKey::from_pem(t).ok();
        let (here, above) = Default::default();
        let (root, key) = (read(root), read(key));
        let mut me =
            Self { path, notice, state, channel, version, root, key, built: place.clone(), place, here, above };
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
        let kept = std::fs::read_to_string(&me.notice).ok();
        if let Some(t) = &kept
            && let Err(e) = me.notice(t)
        {
            log::warn!("the notice that was kept isn't right: {e}");
        }
        // The first versions kept it only with the rest.
        if kept != me.state.notice {
            me.keep_notice();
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
        // It did work. If someone installs an older version later, the newer one hasn't failed there.
        if Version::parse(&me.state.tried).is_ok_and(|v| v <= me.version) {
            me.forget_tries();
        }
        if me.own().is_none() {
            me.state.own = None;
        }
        // The clock was ahead once. Until that time came, no warning would show, so what it says now counts.
        if me.state.checked > now + PAUSE {
            me.state.checked = now - LONG - 1;
        }
        me.state.seen.values_mut().for_each(|t| *t = now.min(*t));
        let version = me.version.clone();
        me.state.seen.retain(|v, _| Version::parse(v).is_ok_and(|v| v > version));
        me.save();
        Ok(me)
    }

    fn save(&self) {
        let r = serde_json::to_vec(&self.state).map_err(std::io::Error::other).and_then(|b| write(&self.path, &b));
        if let Err(e) = r {
            log::warn!("what is known about updates couldn't be saved: {e}");
        }
    }

    fn keep_notice(&self) {
        if let Some(t) = &self.state.notice
            && let Err(e) = write(&self.notice, t.as_bytes())
        {
            log::warn!("the notice about updates couldn't be saved: {e}");
        }
    }

    /// Says what this copy runs on and which layout its data has, so that it finds the version that fits.
    pub fn is_on(&mut self, system: System, layout: u32, file: &str) {
        self.here = (system, layout, file.to_owned());
    }

    /// The newest version, if this system is too old for it.
    pub fn above(&self) -> Option<&Above> {
        self.above.as_ref()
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
        let key = match self.channel {
            Channel::Stable => n.key,
            Channel::Dev => n.dev,
        };
        if let Some(k) = key {
            self.key = Some(k);
        }
        // Only the newest notice counts, so a later one can bring an address back.
        let of = |named: Option<String>, built: &[String]| {
            let rest = built.iter().filter(|a| Some(*a) != named.as_ref()).cloned();
            let mut all: Vec<String> = named.clone().into_iter().chain(rest).collect();
            if all.iter().any(|a| !n.gone.contains(a)) {
                all.retain(|a| !n.gone.contains(a));
            }
            all
        };
        self.place.news = of(n.news, &self.built.news);
        self.place.files = of(n.files, &self.built.files);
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
        self.keep_notice();
        let before = self.key.clone();
        self.follow(n);
        if self.key != before {
            // The numbers of news start anew with each key. Otherwise a last one with the highest number of all would keep
            // out everything that comes after it.
            self.state.news = 0;
            self.state.offered.clear();
        }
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
        let offered = match self.channel {
            Channel::Stable => self.read_news(web, now)?,
            Channel::Dev => {
                for a in self.place.news.clone() {
                    self.read_notice(web, &a);
                }
                self.read_releases(web)?
            }
        };
        self.state.checked = now;
        self.save();
        if let Some(l) = self.ready()
            && !offered.contains(&l.version)
        {
            log::info!("version {} isn't offered any more, so it isn't installed", l.version);
            self.drop_ready();
        }
        if self.own().is_none()
            && let Ok(f) = self.get(web, &self.version)
        {
            self.state.own = Some(f.list.signed.whole);
            self.save();
        }
        let found = self.best(web, &offered)?;
        if found.is_none() && self.state.kept_out.take().is_some() {
            // The one that was kept out isn't offered any more, so the next one is another matter.
            self.save();
        }
        Ok(found)
    }

    /// The newest version that runs here and opens what is here. After a long break that may be an older one than the
    /// newest, which then makes the way free for the next. If none of them opens it, it is the newest that runs here.
    fn best(&mut self, web: &dyn Web, offered: &[Version]) -> Res<Option<Found>> {
        let (mut fresh, mut last, mut above) = (None, None, None);
        let mut found = None;
        for v in offered.iter().rev().filter(|v| **v > self.version).take(LOOKS) {
            let f = match self.get(web, v) {
                Ok(f) => f,
                Err(e) => {
                    log::info!("version {v} is offered, but it can't be had: {e}");
                    last.get_or_insert(e);
                    continue;
                }
            };
            if let Some(needs) = f.list.lacks(&self.here.0) {
                log::info!("version {v} needs a newer system: {} {needs}", self.here.0.name);
                above.get_or_insert(Above { version: v.to_string(), needs: needs.to_owned() });
            } else if !self.here.2.is_empty() && f.list.file(&self.here.2).is_err() {
                log::info!("version {v} has nothing for this kind of computer");
            } else if f.list.keeps(self.here.1) == Some(false) {
                fresh.get_or_insert(f);
            } else {
                found = Some(f);
                break;
            }
        }
        let found = found.or(fresh);
        self.above = above;
        match (found, last) {
            (None, Some(e)) => Err(e),
            (f, _) => Ok(f),
        }
    }

    /// Whether this one is to take the place of what is ready.
    pub fn is_better(&self, f: &Found) -> bool {
        let keeps = |l: &List| l.keeps(self.here.1) != Some(false);
        self.ready().is_none_or(|r| (keeps(&f.list), &f.list.version) > (keeps(&r), &r.version))
    }

    /// There is hardly ever one.
    fn read_notice(&mut self, web: &dyn Web, address: &str) {
        if let Ok(t) = web.text(&format!("{address}/notice.txt"), LONGEST)
            && let Err(e) = self.notice(&t)
        {
            log::warn!("the notice on the website isn't right: {e}");
        }
    }

    /// The versions that this copy may get, and the newest comes last. Whoever holds an address sees who asks there, so the
    /// next one is only asked if the one before it doesn't answer, or has been quiet for long. What a notice named may be
    /// wrong, so there what is built in is asked as well.
    fn read_news(&mut self, web: &dyn Web, now: i64) -> Res<Vec<Version>> {
        let (mut best, mut last): (Option<News>, _) = (None, None);
        let mut asked = vec![];
        while let Some(a) = self.place.news.iter().find(|a| !asked.contains(*a)).cloned() {
            let is_built_in = self.built.news.contains(&a);
            asked.push(a.clone());
            let before = self.key.clone();
            self.read_notice(web, &a);
            if self.key != before {
                // What the old key signed doesn't count any more.
                best = None;
            }
            let Some(key) = &self.key else { return Err("this copy knows no update key".into()) };
            let r = web.text(&format!("{a}/{}.txt", self.channel), LONGEST);
            match r.and_then(|t| News::open(&t, self.channel, key)) {
                Ok(n) if n.number < self.state.news => {
                    last = Some("the website has older news than before".into());
                }
                Ok(n) if best.as_ref().is_none_or(|b| b.number < n.number) => best = Some(n),
                Ok(_) => {}
                Err(e) => last = Some(e),
            }
            // The numbers are the time at which the news was written, in seconds.
            let is_quiet = |n: &News| now / 1000 - i64::try_from(n.number).unwrap_or(0) > QUIET / 1000;
            if is_built_in && best.as_ref().is_some_and(|n| !is_quiet(n)) {
                break;
            }
        }
        let n = best.ok_or_else(|| last.unwrap_or_else(|| "there is no address for news".into()))?;
        self.state.news = n.number;
        self.state.offered = n.offers.keys().map(Version::to_string).collect();
        Ok(n.all(self.state.number.unwrap_or(99)).cloned().collect())
    }

    fn read_releases(&mut self, web: &dyn Web) -> Res<Vec<Version>> {
        #[derive(Deserialize)]
        struct Release {
            tag_name: String,
        }
        let all: Vec<Release> = serde_json::from_str(&web.text(&self.place.releases, 4 * LONGEST)?)?;
        let of = |r: &Release| Version::parse(r.tag_name.strip_prefix('v')?).ok().filter(|v| !v.pre.is_empty());
        let mut all: Vec<Version> = all.iter().filter_map(of).collect();
        all.sort();
        self.state.offered = all.iter().map(Version::to_string).collect();
        Ok(all)
    }

    fn get(&self, web: &dyn Web, v: &Version) -> Res<Found> {
        let mut last = "there is no address for files".into();
        let folders: Vec<String> = self.place.files.iter().map(|a| format!("{a}/v{v}")).collect();
        for folder in &folders {
            let read = || -> Res<List> {
                let text = web.text(&format!("{folder}/{}", List::FILE), LONGEST)?;
                let signatures = web.get(&format!("{folder}/{}", List::SIGNATURES), LONGEST)?;
                self.list(&Signed::join(&text, &signatures))
            };
            match read() {
                Ok(list) if list.version == *v => return Ok(Found { list, folders }),
                Ok(_) => last = "the list is of another version".into(),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    // ---- installing ----

    /// Everything of this version is here and was checked.
    pub fn set_ready(&mut self, list: &List) {
        self.state.ready = Some(list.signed.whole.clone());
        self.save();
    }

    /// This version was started once, and it runs here.
    pub fn set_runs(&mut self, v: &Version) {
        self.state.runs = v.to_string();
        self.save();
    }

    pub fn runs(&self, v: &Version) -> bool {
        self.state.runs == v.to_string()
    }

    /// The version that is ready. It was signed by a key that still counts, and is newer than this one.
    pub fn ready(&self) -> Option<List> {
        self.list(self.state.ready.as_ref()?).ok().filter(|l| l.version > self.version)
    }

    /// The same for putting it in place at a start. If that failed before, it is tried again only after a while, and from
    /// the third time on only once a day.
    pub fn try_ready(&mut self, now: i64) -> Option<List> {
        let l = self.ready()?;
        // What was in the way may be gone one day, so it gets a try now and then.
        if self.has_failed() {
            self.kept_out(now);
        }
        let pause = if self.state.tries >= TRIES { DAY } else { PAUSE };
        if self.has_failed() && (0..pause).contains(&(now - self.state.tried_at)) {
            return None;
        }
        self.tries(&l, now);
        Some(l)
    }

    /// Whether a check should come before the version that is ready is installed, because it may have been withdrawn since
    /// the last one. That is so for one start only. So the start never waits for the web, and a computer without it gets
    /// the update at the next one.
    pub fn wants_check(&mut self, now: i64) -> bool {
        let Some(v) = self.ready().map(|l| l.version.to_string()) else { return false };
        if now - self.state.checked <= LONG || self.state.waited == v {
            return false;
        }
        self.state.waited = v;
        self.save();
        true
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
        self.forget_tries();
        self.save();
    }

    fn forget_tries(&mut self) {
        (self.state.tried, self.state.tries, self.state.tried_at) = (String::new(), 0, 0);
    }

    /// A check of this version's own wants to keep a newer one out. Returns whether it may not any more.
    pub fn passes(&mut self, now: i64) -> bool {
        self.kept_out(now);
        self.insists(now)
    }

    /// A check of this version's own has kept a newer one out.
    pub fn kept_out(&mut self, now: i64) {
        if self.kept_since().is_none_or(|t| t > now) {
            self.state.kept_out = Some((self.version.to_string(), now));
            self.save();
        }
    }

    fn kept_since(&self) -> Option<i64> {
        self.state.kept_out.as_ref().filter(|(v, _)| *v == self.version.to_string()).map(|(_, t)| *t)
    }

    /// Whether that has gone on for long enough. Then the mistake may be in the check, so it doesn't count any more.
    /// Otherwise one mistake could keep people on an old version for good. It is over once another version runs, or none is
    /// offered any more.
    pub fn insists(&self, now: i64) -> bool {
        self.kept_since().is_some_and(|t| now - t >= ENOUGH)
    }

    /// Whether a check worked out just before, maybe in the version that was replaced by this one. A new copy has no list of
    /// its own version yet.
    pub fn is_sure(&self, now: i64) -> bool {
        self.state.own.is_some() && (0..3 * 60 * 60_000).contains(&(now - self.state.checked))
    }

    /// Whether nothing was looked for in a while, so that nobody knows if this is the newest version.
    pub fn is_old(&self, now: i64) -> bool {
        now - self.state.checked > 2 * DAY
    }

    /// Whether this copy may be missing updates: a friend has a version that the website keeps quiet about, or no check
    /// has worked for a month.
    pub fn behind(&self, now: i64) -> bool {
        let hidden = |(v, t): (&String, &i64)| now - t > LATE && !self.state.offered.contains(v);
        self.trusts() && (now - self.state.checked > DEAF || self.state.seen.iter().any(hidden))
    }
}

/// Writes a file that is either the old one or the new one, whatever happens.
fn write(path: &Path, b: &[u8]) -> std::io::Result<()> {
    let new = path.with_extension("new");
    let mut f = std::fs::File::create(&new)?;
    f.write_all(b)?;
    // Otherwise there may be an empty file with the right name after a power cut.
    f.sync_all()?;
    std::fs::rename(&new, path)
}
