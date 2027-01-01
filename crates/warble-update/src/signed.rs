// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The texts that are signed. They are plain lines, so that anyone can read them, and the list of a release is one that
//! `sha256sum --check` understands.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::Path;

use data_encoding::{BASE64, HEXLOWER};
use semver::Version;
use sha2::{Digest, Sha256};
use warble_crypto::release::{ReleaseKey, SIGNATURE};

use crate::Res;

/// Stands between a text and its signatures.
const MARK: &str = "\nsignature\n";

/// No signed text is anywhere near this long.
pub const LONGEST: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Stable,
    Dev,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Dev => "dev",
        }
    }
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A text whose signatures were right.
#[derive(Clone, Debug)]
pub struct Signed {
    pub text: String,
    /// The text as it came, with its signatures, for passing it on.
    pub whole: String,
}

impl Signed {
    /// Puts a text together with its signatures, which are two files on the web.
    pub fn join(text: &str, signatures: &[u8]) -> String {
        format!("{}{MARK}{}\n", text.strip_suffix('\n').unwrap_or(text), BASE64.encode(signatures))
    }

    /// Checks a text that says it is `what`, such as `warble release 1`. Nothing of it is looked at before that.
    pub fn open(whole: &str, what: &str, key: &ReleaseKey) -> Res<Self> {
        if whole.len() as u64 > LONGEST {
            return Err("it is too long".into());
        }
        let at = whole.rfind(MARK).ok_or("it isn't signed")?;
        let (text, sig) = (&whole[..=at], &whole[at + MARK.len()..]);
        let sig: String = sig.split_ascii_whitespace().collect();
        let sig = BASE64.decode(sig.as_bytes()).map_err(|_| "its signature is damaged")?;
        if sig.len() != SIGNATURE {
            return Err("its signature is damaged".into());
        }
        key.check(what, text.as_bytes(), &sig)?;
        if text.lines().next() != Some(what) {
            return Err("it is something else".into());
        }
        Ok(Self { text: text.to_owned(), whole: whole.to_owned() })
    }

    /// Its lines after the first: a word, and what comes after it.
    fn lines(&self) -> impl Iterator<Item = (&str, &str)> {
        words(&self.text).skip(1)
    }

    fn channel(&self, channel: Channel) -> Res {
        match self.lines().find(|(k, _)| *k == "channel") {
            Some((_, c)) if c == channel.name() => Ok(()),
            _ => Err("it is for another channel".into()),
        }
    }

    fn number(&self) -> Res<u64> {
        let n = self.lines().find(|(k, _)| *k == "number").ok_or("it has no number")?;
        Ok(n.1.parse()?)
    }
}

fn words(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let lines = text.lines().filter(|l| !l.is_empty());
    lines.map(|l| l.strip_prefix("# ").unwrap_or(l)).map(|l| l.split_once(' ').unwrap_or((l, "")))
}

/// One file of a release.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct File {
    pub sha256: String,
}

impl File {
    /// Whether what is on the disk is exactly this.
    pub fn is(&self, path: &Path) -> Res {
        let mut f = std::fs::File::open(path)?;
        let (mut hash, mut b) = (Sha256::new(), vec![0; 1 << 16]);
        loop {
            match f.read(&mut b)? {
                0 => break,
                n => hash.update(&b[..n]),
            }
        }
        if HEXLOWER.encode(&hash.finalize()) == self.sha256 { Ok(()) } else { Err("it isn't what was signed".into()) }
    }

    pub fn is_bytes(&self, b: &[u8]) -> bool {
        HEXLOWER.encode(&Sha256::digest(b)) == self.sha256
    }
}

/// What this copy runs on, as the lists call it: `windows` and its build, `macos` and its version, or `glibc` and its
/// version on Linux.
#[derive(Clone, Debug, Default)]
pub struct System {
    pub name: &'static str,
    pub version: String,
}

/// What a release is made of.
#[derive(Clone, Debug)]
pub struct List {
    pub signed: Signed,
    pub version: Version,
    pub files: BTreeMap<String, File>,
    /// The oldest layout of someone's data that it opens. The first lists don't say.
    pub opens: Option<u32>,
    /// The oldest systems that it runs on, such as `windows` and `26100`. Each is about one kind of computer only.
    pub needs: BTreeMap<String, String>,
}

impl List {
    /// The first line. What isn't a file is a comment for `sha256sum`.
    pub const WHAT: &str = "# warble release 1";
    /// Its name among the files of a release. The signatures are next to it, one after the other.
    pub const FILE: &str = "SHA256SUMS.txt";
    pub const SIGNATURES: &str = "SHA256SUMS.txt.sigs";

    pub fn open(whole: &str, channel: Channel, key: &ReleaseKey) -> Res<Self> {
        Self::of(Signed::open(whole, Self::WHAT, key)?, channel)
    }

    pub(crate) fn of(signed: Signed, channel: Channel) -> Res<Self> {
        signed.channel(channel)?;
        let (mut version, mut files, mut opens, mut needs) = (None, BTreeMap::new(), None, BTreeMap::new());
        for (k, v) in signed.lines() {
            if k == "version" {
                version = Some(Version::parse(v)?);
            } else if k == "opens" {
                opens = Some(v.parse()?);
            } else if k == "needs" {
                let (system, oldest) = v.split_once(' ').ok_or("a line of the list is damaged")?;
                needs.insert(system.to_owned(), oldest.trim().to_owned());
            } else if k.len() == 64 {
                let name = v.strip_prefix([' ', '*']).ok_or("a line of the list is damaged")?;
                files.insert(name.to_owned(), File { sha256: k.to_owned() });
            }
        }
        Ok(Self { version: version.ok_or("the list has no version")?, files, opens, needs, signed })
    }

    /// The system that it takes, if this one is older than that.
    pub fn lacks(&self, here: &System) -> Option<&str> {
        // `14.0` and `14.0.0` are the same.
        let numbers = |t: &str| {
            let mut all: Vec<u32> = t.split('.').map(|n| n.parse().unwrap_or(0)).collect();
            all.resize(all.len().max(4), 0);
            all
        };
        // Something that isn't known doesn't keep anyone from an update.
        let oldest = self.needs.get(here.name).filter(|_| !here.version.is_empty())?;
        (numbers(&here.version) < numbers(oldest)).then_some(oldest)
    }

    /// Whether data of this layout stays after an update to it, if that is known.
    pub fn keeps(&self, layout: u32) -> Option<bool> {
        self.opens.map(|o| o <= layout)
    }

    /// The version that a list says it is of, whether that is true or not.
    pub fn version_in(whole: &str) -> Option<&str> {
        words(whole).find(|(k, _)| *k == "version").map(|(_, v)| v)
    }

    pub fn file(&self, name: &str) -> Res<&File> {
        self.files.get(name).ok_or_else(|| format!("the signed list doesn't name {name}").into())
    }
}

/// What the website offers.
#[derive(Clone, Debug)]
pub struct News {
    pub signed: Signed,
    /// Each one has a higher number than the one before, so an old one can't come back.
    pub number: u64,
    /// The versions there are, and how many people out of 100 get each. None do while it is paused.
    pub offers: BTreeMap<Version, u8>,
}

impl News {
    pub const WHAT: &str = "warble news 1";

    pub fn open(whole: &str, channel: Channel, key: &ReleaseKey) -> Res<Self> {
        Self::of(Signed::open(whole, Self::WHAT, key)?, channel)
    }

    pub(crate) fn of(signed: Signed, channel: Channel) -> Res<Self> {
        signed.channel(channel)?;
        let mut offers = BTreeMap::new();
        for (_, v) in signed.lines().filter(|(k, _)| *k == "offer") {
            let (version, share) = v.split_once(' ').ok_or("an offer is damaged")?;
            offers.insert(Version::parse(version)?, share.parse::<u8>()?.min(100));
        }
        Ok(Self { number: signed.number()?, offers, signed })
    }

    /// The newest version that someone with this number, from 0 to 99, gets.
    pub fn best(&self, number: u8) -> Option<&Version> {
        self.all(number).next_back()
    }

    /// Every version that they may have.
    pub fn all(&self, number: u8) -> impl DoubleEndedIterator<Item = &Version> {
        self.offers.iter().filter(move |(_, share)| number < **share).map(|(v, _)| v)
    }
}

/// Another update key, signed by the root key.
#[derive(Clone, Debug)]
pub struct Notice {
    pub signed: Signed,
    pub number: u64,
    /// The key that counts from now on. The one before it doesn't any more.
    pub key: Option<ReleaseKey>,
    /// The same for Warble Dev.
    pub dev: Option<ReleaseKey>,
    /// Where the news is, and where the files of a release are.
    pub news: Option<String>,
    pub files: Option<String>,
    /// Addresses that belong to someone else by now, so that nobody asks there any more.
    pub gone: Vec<String>,
}

impl Notice {
    pub const WHAT: &str = "warble notice 1";

    pub fn open(whole: &str, root: &ReleaseKey) -> Res<Self> {
        Self::of(Signed::open(whole, Self::WHAT, root)?)
    }

    pub(crate) fn of(signed: Signed) -> Res<Self> {
        let find = |k: &str| signed.lines().find(|(x, _)| *x == k).map(|(_, v)| v.to_owned());
        // The key takes the rest of the text, as the file that `openssl` writes.
        let key = signed.text.find("-----BEGIN").map(|i| ReleaseKey::from_pem(&signed.text[i..])).transpose()?;
        // This one is in a line of its own, because the first versions only understand one key at the end.
        let dev = find("dev").map(|v| {
            let pem = |k| format!("-----BEGIN PUBLIC KEY-----\n{k}\n-----END PUBLIC KEY-----\n");
            ReleaseKey::from_pem(&v.split(' ').map(pem).collect::<String>())
        });
        let (news, files) = (find("news"), find("files"));
        if [&news, &files].into_iter().flatten().any(|a| !a.starts_with("https://")) {
            return Err("an address in it isn't safe".into());
        }
        let gone =
            signed.lines().filter(|(k, _)| *k == "gone").map(|(_, v)| v.trim_end_matches('/').to_owned()).collect();
        Ok(Self { number: signed.number()?, key, dev: dev.transpose()?, news, files, gone, signed })
    }
}
