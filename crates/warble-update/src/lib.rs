// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Finds newer versions and checks that they are genuine. Installing them is up to the app.
//!
//! Three kinds of text are signed, each with two signatures of the same pair of keys:
//!
//! - A **list** names a release's version and channel, and the size and SHA-256 of each of its files.
//! - The **news** is one small file on Warble's website. It says which versions are offered, and to how many people.
//! - A **notice** is signed by the root key, which is kept offline. It names another update key, and other addresses if
//!   those had to change. Friends pass notices on to each other, so nobody can hide one.
//!
//! A friend whose Warble is newer passes on the list of that release. If the website still doesn't mention it a day
//! later, someone may be holding updates back, and Warble says so.

mod book;
mod signed;

pub use semver::Version;

pub use book::{Above, Book, Found, Place, State, Web};
pub use signed::{Channel, File, LONGEST, List, News, Notice, Signed, System};

/// Where `fuzz/` puts its junk in. It skips the signatures, which it would never get right.
#[cfg(fuzzing)]
pub mod junk {
    use super::{Channel, List, News, Notice, Signed};

    pub fn text(s: &str) {
        let signed = || Signed { text: s.to_owned(), whole: s.to_owned() };
        let _ = List::of(signed(), Channel::Stable);
        let _ = News::of(signed(), Channel::Stable);
        let _ = Notice::of(signed());
        let _ = List::version_in(s);
        let _ = warble_crypto::release::ReleaseKey::from_pem(s).map(|k| Signed::open(s, List::WHAT, &k));
    }
}

pub type Res<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
