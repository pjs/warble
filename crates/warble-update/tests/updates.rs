// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Updates from a pretend website, with pretend keys.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use data_encoding::BASE64;
use libcrux_ml_dsa::ml_dsa_87 as mldsa;
use slh_dsa::{Sha2_256s, SigningKey};
use warble_crypto::release::ReleaseKey;
use warble_update::{Book, Channel, List, News, Notice, Place, Res, Signed, System, Web};

const DAY: i64 = 86_400_000;

/// Signs the way the release workflow does.
struct Signer {
    lattice: mldsa::MLDSA87KeyPair,
    hash: SigningKey<Sha2_256s>,
}

impl Signer {
    fn new(n: u8) -> Self {
        let hash = SigningKey::<Sha2_256s>::slh_keygen_internal(&[n; 32], &[n + 1; 32], &[n + 2; 32]);
        Self { lattice: mldsa::generate_key_pair([n; 32]), hash }
    }

    fn pem(&self) -> String {
        let lattice = [
            &[0x30, 0x82, 0x0a, 0x32, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13][..],
            &[0x03, 0x82, 0x0a, 0x21, 0x00],
            self.lattice.verification_key.as_ref(),
        ];
        let hash = [
            &[0x30, 0x50, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x18][..],
            &[0x03, 0x41, 0x00],
            &self.hash.as_ref().to_vec(),
        ];
        let one = |b: Vec<u8>| {
            let t = BASE64.encode(&b);
            let l: Vec<&str> = t.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap()).collect();
            format!("-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n", l.join("\n"))
        };
        one(lattice.concat()) + &one(hash.concat())
    }

    fn sign(&self, text: &str) -> String {
        let what = text.lines().next().unwrap().as_bytes();
        let l = mldsa::sign(&self.lattice.signing_key, text.as_bytes(), what, [7; 32]).unwrap();
        let h = self.hash.try_sign_with_context(text.as_bytes(), what, None).unwrap();
        format!("{text}signature\n{}\n", BASE64.encode(&[l.as_ref().as_slice(), &h.to_vec()].concat()))
    }
}

fn root() -> &'static Signer {
    static S: OnceLock<Signer> = OnceLock::new();
    S.get_or_init(|| Signer::new(1))
}

fn stable() -> &'static Signer {
    static S: OnceLock<Signer> = OnceLock::new();
    S.get_or_init(|| Signer::new(11))
}

#[derive(Default)]
struct Pretend(RefCell<HashMap<String, Vec<u8>>>, RefCell<Vec<String>>);

impl Web for Pretend {
    fn get(&self, address: &str, _: u64) -> Res<Vec<u8>> {
        self.1.borrow_mut().push(address.into());
        self.0.borrow().get(address).cloned().ok_or_else(|| format!("there is nothing at {address}").into())
    }
}

impl Pretend {
    fn put(&self, address: &str, text: String) {
        self.0.borrow_mut().insert(address.into(), text.into_bytes());
    }

    /// A release is on the web as two files.
    fn put_list(&self, version: &str, of: &str) {
        self.put_whole("https://a/files", version, &list(of));
    }

    fn put_whole(&self, files: &str, version: &str, whole: &str) {
        let (text, signatures) = whole.split_once("signature\n").unwrap();
        self.put(&format!("{files}/v{version}/{}", List::FILE), text.into());
        let signatures = BASE64.decode(signatures.trim().as_bytes()).unwrap();
        self.0.borrow_mut().insert(format!("{files}/v{version}/{}", List::SIGNATURES), signatures);
    }
}

fn place() -> Place {
    Place {
        news: vec!["https://a/news".into()],
        files: vec!["https://a/files".into()],
        releases: "https://a/list".into(),
    }
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("warble-update-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn list(version: &str) -> String {
    list_with(version, "")
}

fn list_with(version: &str, more: &str) -> String {
    let hash = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    stable().sign(&format!("{}\n# channel stable\n# version {version}\n{more}{hash}  a file.txt\n", List::WHAT))
}

fn news(number: u32, offers: &str) -> String {
    stable().sign(&format!("{}\nchannel stable\nnumber {number}\n{offers}", News::WHAT))
}

#[test]
fn it_finds_what_the_website_offers() {
    let d = dir("finds");
    let keys = (root().pem(), stable().pem());
    let open = |v: &str, now| Book::with(&d, Channel::Stable, v, now, (&keys.0, &keys.1), place()).unwrap();
    let web = Pretend::default();
    let mut b = open("0.1.0", 0);
    assert!(b.check(&web, 1).is_err() && !b.is_sure(1));

    // One is paused, so everyone gets the one before it.
    web.put("https://a/news/stable.txt", news(4, "offer 0.1.0 100\noffer 0.1.1 100\noffer 0.1.2 0\n"));
    web.put_list("0.1.0", "0.1.0");
    web.put_list("0.1.1", "0.1.1");
    let f = b.check(&web, 2).unwrap().unwrap();
    assert_eq!((f.list.version.to_string().as_str(), f.folders[0].as_str()), ("0.1.1", "https://a/files/v0.1.1"));
    assert!(b.own().is_some());
    let file = d.join("a file.txt");
    std::fs::write(&file, "test").unwrap();
    f.list.file("a file.txt").unwrap().is(&file).unwrap();
    std::fs::write(&file, "tesT").unwrap();
    assert!(f.list.file("a file.txt").unwrap().is(&file).is_err());
    assert!(f.list.file("another").is_err());

    // It stays ready over a restart, and is what friends get once it runs.
    b.set_ready(&f.list);
    let mut b = open("0.1.0", 3);
    assert_eq!(b.ready().unwrap().version.to_string(), "0.1.1");
    assert!(!b.has_failed() && b.try_ready(3).is_some());
    // It failed, for example because another program had a file open.
    let mut b = open("0.1.0", 4);
    assert!(b.has_failed() && b.try_ready(5).is_none());
    let later = |n: i64| 3 + n * 11 * 60_000;
    assert!(b.try_ready(later(1)).is_some() && b.try_ready(later(2)).is_some() && b.try_ready(later(3)).is_none());
    // The installer took it away because it is no good. When it comes once more, that is still known.
    b.lose_ready();
    assert!(!b.has_failed() && b.ready().is_none());
    b.set_ready(&f.list);
    assert!(b.has_failed() && b.try_ready(later(4)).is_none());
    assert!(b.try_ready(later(4) + DAY).is_some() && b.try_ready(later(5) + DAY).is_none(), "once a day");
    // If what was downloaded is damaged, it comes once more, and gets another try.
    b.drop_ready();
    assert!(open("0.1.0", 3).ready().is_none());
    b.set_ready(&f.list);
    let mut b = open("0.1.0", 3);
    assert!(!b.has_failed());
    // Someone pressed the button, so the next start doesn't do the same again.
    b.tries(&f.list, 4);
    assert!(open("0.1.0", 5).try_ready(5).is_none());
    let b = open("0.1.1", 4);
    assert!(b.is_sure(4) && !b.is_sure(DAY));
    assert!(b.ready().is_none() && b.own().unwrap().contains("version 0.1.1"));
    drop(b);
    // Someone installs the older one again, and the newer one is offered as if it were the first time.
    let mut again = open("0.1.0", 6);
    again.set_ready(&f.list);
    assert!(!again.has_failed() && again.try_ready(6).is_some());
    drop(again);
    let b = open("0.1.1", 4);

    // Old news doesn't come back, and neither does a list of something else.
    let mut b = b;
    web.put("https://a/news/stable.txt", news(3, "offer 0.1.9 100\n"));
    assert!(b.check(&web, 5).is_err());
    web.put("https://a/news/stable.txt", news(5, "offer 0.1.9 100\n"));
    web.put_list("0.1.9", "0.1.1");
    assert!(b.check(&web, 5).is_err());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn nothing_keeps_newer_versions_out_for_good() {
    let d = dir("insists");
    let keys = (root().pem(), stable().pem());
    let open = |v: &str, now| Book::with(&d, Channel::Stable, v, now, (&keys.0, &keys.1), place()).unwrap();
    let mut b = open("0.1.0", 0);
    let v = |s: &str| s.parse().unwrap();
    assert!(!b.runs(&v("0.1.1")));
    b.set_runs(&v("0.1.1"));
    assert!(open("0.1.0", 0).runs(&v("0.1.1")) && !b.runs(&v("0.1.2")));
    assert!(!b.insists(9 * DAY), "nothing was kept out");
    b.kept_out(DAY);
    // It doesn't matter how often, or which version it is now.
    b.kept_out(3 * DAY);
    let mut b = open("0.1.0", 3 * DAY);
    assert!(!b.insists(4 * DAY - 1) && b.insists(4 * DAY));
    // The clock was ahead.
    b.kept_out(0);
    assert!(!b.insists(DAY) && b.insists(3 * DAY));
    // The version that was kept out is withdrawn. So the next one isn't let in at once if it is broken, too.
    let web = Pretend::default();
    web.put_list("0.1.0", "0.1.0");
    web.put_list("0.1.1", "0.1.1");
    web.put("https://a/news/stable.txt", news(4, "offer 0.1.0 100\noffer 0.1.1 100\n"));
    assert!(b.check(&web, 5 * DAY).unwrap().is_some() && b.insists(5 * DAY));
    web.put("https://a/news/stable.txt", news(5, "offer 0.1.0 100\n"));
    assert!(b.check(&web, 5 * DAY).unwrap().is_none() && !b.insists(5 * DAY));
    b.kept_out(6 * DAY);
    assert!(!b.insists(7 * DAY) && b.insists(9 * DAY));
    // Another version runs, and what is wrong there is another matter.
    assert!(!open("0.1.1", 9 * DAY).insists(9 * DAY));
}

#[test]
fn a_list_says_which_data_stays() {
    let key = ReleaseKey::from_pem(&stable().pem()).unwrap();
    let open = |more: &str| {
        let t = format!("{}\n# channel stable\n# version 0.2.0\n{more}", List::WHAT);
        List::open(&stable().sign(&t), Channel::Stable, &key)
    };
    let l = open("# opens 3\n").unwrap();
    assert_eq!([2, 3, 4].map(|n| l.keeps(n)), [Some(false), Some(true), Some(true)]);
    assert_eq!(open("").unwrap().keeps(3), None, "the first lists don't say");
    assert!(open("# opens much\n").is_err());
}

#[test]
fn nobody_else_can_sign() {
    let d = dir("forged");
    let keys = (root().pem(), stable().pem());
    let mut b = Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), place()).unwrap();
    let good = list("0.1.1");
    assert!(!b.heard(&good.replace("version 0.1.1", "version 0.1.2"), 0).unwrap_or(false));
    assert!(b.heard(&root().sign(&format!("{}\nchannel stable\nversion 0.1.1\n", List::WHAT)), 0).is_err());
    // News never passes for a list, and one for Dev never for Stable.
    assert!(b.heard(&news(1, "offer 0.1.1 100\n"), 0).is_err());
    assert!(b.heard(&stable().sign(&format!("{}\nchannel dev\nversion 0.1.1\n", List::WHAT)), 0).is_err());
    assert!(b.heard(&good, 0).unwrap());
    // Without keys nothing is trusted.
    let mut none = Book::with(&d, Channel::Stable, "0.1.0", 0, ("", "no key yet"), place()).unwrap();
    assert!(!none.trusts() && none.heard(&good, 0).is_err() && none.check(&Pretend::default(), 0).is_err());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn it_says_when_updates_are_held_back() {
    let d = dir("behind");
    let keys = (root().pem(), stable().pem());
    let mut b = Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), place()).unwrap();
    assert!(!b.behind(29 * DAY) && b.behind(31 * DAY));
    let web = Pretend::default();
    web.put("https://a/news/stable.txt", news(1, "offer 0.1.0 100\n"));
    b.check(&web, 40 * DAY).unwrap();
    assert!(b.heard(&list("0.1.1"), 40 * DAY).unwrap());
    assert!(!b.heard(&list("0.1.1"), 40 * DAY).unwrap());
    assert!(!b.behind(40 * DAY + DAY / 2) && b.behind(41 * DAY + 1));
    // Once the news names it, even if it is paused, nothing is hidden.
    web.put("https://a/news/stable.txt", news(2, "offer 0.1.0 100\noffer 0.1.1 0\n"));
    assert!(b.check(&web, 41 * DAY).unwrap().is_none());
    assert!(!b.behind(43 * DAY));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_notice_names_another_key() {
    let d = dir("notice");
    let keys = (root().pem(), stable().pem());
    let open = || Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), place()).unwrap();
    let mut b = open();
    let next = Signer::new(21);
    let n = format!("{}\nnumber 1\nnews https://b/news\n{}", Notice::WHAT, next.pem());
    assert!(b.notice(&stable().sign(&n)).is_err());
    let n = root().sign(&n);
    assert!(b.notice(&n).unwrap());
    assert!(!b.notice(&n).unwrap());
    // The old key counts for nothing any more, also after a restart.
    let mut b = open();
    assert_eq!(b.newest_notice(), Some(n.as_str()));
    assert!(b.heard(&list("0.1.1"), 0).is_err());
    let web = Pretend::default();
    web.put("https://b/news/stable.txt", next.sign(&format!("{}\nchannel stable\nnumber 1\n", News::WHAT)));
    assert!(b.check(&web, 0).unwrap().is_none());

    // The website can have a newer one, with yet another address.
    web.put(
        "https://b/news/notice.txt",
        root().sign(&format!("{}\nnumber 2\nnews https://c/news\n{}", Notice::WHAT, next.pem())),
    );
    web.put("https://c/news/stable.txt", next.sign(&format!("{}\nchannel stable\nnumber 2\n", News::WHAT)));
    assert!(b.check(&web, 0).unwrap().is_none());
    assert!(b.newest_notice().unwrap().contains("number 2"));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn news_starts_anew_with_another_key() {
    let d = dir("anew");
    let keys = (root().pem(), stable().pem());
    let open = || Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), place()).unwrap();
    let web = Pretend::default();
    let mut b = open();
    let top = format!("{}\nchannel stable\nnumber {}\n", News::WHAT, u64::MAX);
    web.put("https://a/news/stable.txt", stable().sign(&top));
    b.check(&web, 0).unwrap();

    // The same key and another address change nothing about the numbers.
    let same = format!("{}\nnumber 1\nfiles https://a/files\n{}", Notice::WHAT, stable().pem());
    assert!(b.notice(&root().sign(&same)).unwrap());
    web.put("https://a/news/stable.txt", news(7, ""));
    assert!(b.check(&web, 1).is_err());

    let next = Signer::new(21);
    assert!(b.notice(&root().sign(&format!("{}\nnumber 2\n{}", Notice::WHAT, next.pem()))).unwrap());
    web.put("https://a/news/stable.txt", next.sign(&format!("{}\nchannel stable\nnumber 7\n", News::WHAT)));
    b.check(&web, 2).unwrap();
    let mut b = open();
    b.check(&web, 3).unwrap();
    web.put("https://a/news/stable.txt", next.sign(&format!("{}\nchannel stable\nnumber 6\n", News::WHAT)));
    assert!(b.check(&web, 4).is_err(), "older news of the new key doesn't come back either");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn what_is_withdrawn_is_not_installed() {
    let d = dir("withdrawn");
    let keys = (root().pem(), stable().pem());
    let mut b = Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), place()).unwrap();
    let web = Pretend::default();
    web.put_list("0.1.1", "0.1.1");
    for (number, after) in [(1, "offer 0.1.0 100\noffer 0.1.1 0\n"), (3, "offer 0.1.0 100\n")] {
        web.put("https://a/news/stable.txt", news(number, "offer 0.1.1 100\n"));
        let f = b.check(&web, 1).unwrap().unwrap();
        b.set_ready(&f.list);
        b.check(&web, 2).unwrap();
        assert!(b.ready().is_some());
        // Without an answer it stays, because most of the time that is only a bad connection.
        assert!(b.check(&Pretend::default(), 3).is_err() && b.ready().is_some());
        web.put("https://a/news/stable.txt", news(number + 1, after));
        assert!(b.check(&web, 4).unwrap().is_none());
        assert!(b.ready().is_none() && b.try_ready(5).is_none());
    }

    // After a long time the first start leaves room for a check. The second installs it, with or without one.
    web.put("https://a/news/stable.txt", news(5, "offer 0.1.1 100\n"));
    let f = b.check(&web, 6).unwrap().unwrap();
    b.set_ready(&f.list);
    assert!(!b.wants_check(DAY));
    assert!(b.wants_check(2 * DAY) && !b.wants_check(2 * DAY + 1));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_clock_that_was_ahead_hides_nothing() {
    let d = dir("clock");
    let keys = (root().pem(), stable().pem());
    let open = |now| Book::with(&d, Channel::Stable, "0.1.0", now, (&keys.0, &keys.1), place()).unwrap();
    let web = Pretend::default();
    web.put("https://a/news/stable.txt", news(1, "offer 0.1.0 100\n"));
    let years = 4000 * DAY;
    let mut b = open(years);
    b.check(&web, years).unwrap();
    assert!(b.heard(&list("0.1.1"), years).unwrap());
    // The clock is right again.
    let b = open(10 * DAY);
    assert!(!b.behind(10 * DAY + 1) && b.behind(11 * DAY + 1), "a friend's version counts from now on");
    std::fs::remove_dir_all(&d).unwrap();

    let d = dir("clock2");
    let open = |now| Book::with(&d, Channel::Stable, "0.1.0", now, (&keys.0, &keys.1), place()).unwrap();
    open(years).check(&web, years).unwrap();
    let b = open(10 * DAY);
    assert!(!b.is_old(10 * DAY) && !b.behind(10 * DAY) && b.is_old(12 * DAY) && b.behind(41 * DAY));
    // A few seconds are nothing.
    open(50 * DAY).check(&web, 50 * DAY + 5_000).unwrap();
    assert!(!open(50 * DAY).wants_check(50 * DAY));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_version_that_was_pulled_doesnt_keep_out_the_one_before() {
    let d = dir("pulled");
    let keys = (root().pem(), stable().pem());
    let mut b = Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), place()).unwrap();
    let web = Pretend::default();
    web.put("https://a/news/stable.txt", news(1, "offer 0.1.1 100\noffer 0.1.2 100\noffer 0.1.3 100\n"));
    assert!(b.check(&web, 1).is_err(), "none of them can be had");
    web.put_list("0.1.2", "0.1.2");
    // The list of this one is another one's.
    web.put_list("0.1.3", "0.1.1");
    assert_eq!(b.check(&web, 2).unwrap().unwrap().list.version.to_string(), "0.1.2");
    web.put_list("0.1.3", "0.1.3");
    assert_eq!(b.check(&web, 3).unwrap().unwrap().list.version.to_string(), "0.1.3");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_replaced_key_stays_replaced() {
    let d = dir("replaced");
    let keys = (root().pem(), stable().pem());
    let open = || Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), place()).unwrap();
    let n = |number: u32| root().sign(&format!("{}\nnumber {number}\n{}", Notice::WHAT, Signer::new(21).pem()));
    let refuses = |mut b: Book| b.heard(&list("0.1.1"), 0).is_err();
    let (rest, own) = (d.join("updates.json"), d.join("updates-notice.txt"));
    assert!(open().notice(&n(1)).unwrap());
    for damaged in ["", "{", "{}"] {
        std::fs::write(&rest, damaged).unwrap();
        assert!(refuses(open()));
    }
    // Either file is enough, as for someone who comes from a version that had only one.
    for damaged in [None, Some("no notice")] {
        std::fs::remove_file(&own).unwrap();
        if let Some(t) = damaged {
            std::fs::write(&own, t).unwrap();
        }
        assert!(refuses(open()));
        assert!(std::fs::read_to_string(&own).unwrap() == n(1));
    }
    // The newer one counts.
    std::fs::write(&own, n(2)).unwrap();
    assert!(open().newest_notice().unwrap().contains("number 2"));
    assert!(!open().notice(&n(1)).unwrap());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_notice_names_another_key_for_dev() {
    let d = dir("dev");
    let (dev, next) = (Signer::new(31), Signer::new(41));
    let keys = (root().pem(), dev.pem());
    let open = || Book::with(&d, Channel::Dev, "0.1.0-dev.1", 0, (&keys.0, &keys.1), place()).unwrap();
    let from = |s: &Signer, v: u8| s.sign(&format!("{}\n# channel dev\n# version 0.1.0-dev.{v}\n", List::WHAT));
    let mut b = open();
    // The key for Stable is none of its business.
    assert!(b.notice(&root().sign(&format!("{}\nnumber 1\n{}", Notice::WHAT, next.pem()))).unwrap());
    assert!(b.heard(&from(&dev, 2), 0).unwrap());
    let lines = next.pem().replace('\n', "").replace("-----BEGIN PUBLIC KEY-----", " ");
    let line = lines.replace("-----END PUBLIC KEY-----", "");
    let n = root().sign(&format!("{}\nnumber 2\ndev{line}\n{}", Notice::WHAT, stable().pem()));
    assert!(b.notice(&n).unwrap());
    for mut b in [b, open()] {
        assert!(b.heard(&from(&dev, 3), 0).is_err());
        assert!(b.heard(&from(&next, 3), 0).is_ok());
    }
    let damaged = n.replace("dev M", "dev ");
    assert!(open().notice(&damaged).is_err());
    std::fs::remove_dir_all(&d).unwrap();
}

/// The files here were made with `.github/release.py` and OpenSSL, which sign the real releases. Their private keys are
/// gone.
#[test]
fn it_trusts_what_openssl_signs() {
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/openssl");
    let read = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap();
    let key = ReleaseKey::from_pem(&read("key.pem")).unwrap();

    let whole = Signed::join(&read(List::FILE), &std::fs::read(folder.join(List::SIGNATURES)).unwrap());
    let list = List::open(&whole, Channel::Stable, &key).unwrap();
    assert_eq!(list.version.to_string(), "0.1.0");
    assert!(list.file("one.bin").unwrap().is_bytes(b"one\n"));
    assert!(!list.file("two.bin").unwrap().is_bytes(b"one\n"));
    assert!(List::open(&whole, Channel::Dev, &key).is_err());
    assert!(List::open(&whole.replace("one.bin", "two.bin"), Channel::Stable, &key).is_err());

    let news = News::open(&read("news.txt"), Channel::Stable, &key).unwrap();
    assert_eq!(news.best(50).unwrap().to_string(), "0.1.0");
    assert_eq!(news.best(5).unwrap().to_string(), "0.1.1");

    let root = ReleaseKey::from_pem(&read("root.pem")).unwrap();
    let notice = Notice::open(&read("notice.txt"), &root).unwrap();
    assert!(notice.key.is_some());
    assert_eq!(notice.news.as_deref(), Some("https://b/news"));
    assert!(Notice::open(&read("notice.txt"), &key).is_err());
}

#[test]
fn the_keys_that_ship_are_whole() {
    let all = [include_str!("../keys/root.pem"), include_str!("../keys/stable.pem"), include_str!("../keys/dev.pem")];
    for (i, text) in all.iter().enumerate() {
        ReleaseKey::from_pem(text).unwrap();
        // A key in two places would let one of them do what only the other may.
        assert!(!all[..i].contains(text));
    }
}

#[test]
fn a_lost_address_cuts_nobody_off() {
    let d = dir("addresses");
    let keys = (root().pem(), stable().pem());
    let two = Place { news: vec!["https://a/news".into(), "https://b/news".into()], ..place() };
    let two = Place { files: vec!["https://a/files".into(), "https://b/files".into()], ..two };
    let open = || Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), two.clone()).unwrap();
    let day = |n: u32| (i64::from(n) * DAY, n * 86_400);
    let (now, number) = day(100);
    let web = Pretend::default();
    let mut b = open();

    // The first one is gone, both for the news and for the files.
    web.put("https://b/news/stable.txt", news(number, "offer 0.1.1 100\n"));
    web.put_whole("https://b/files", "0.1.1", &list("0.1.1"));
    assert_eq!(b.check(&web, now).unwrap().unwrap().list.version.to_string(), "0.1.1");
    // It answers again, but with something old or something else. That one doesn't win.
    for old in [news(day(90).1, ""), "a page about a Wi-Fi".into()] {
        web.put("https://a/news/stable.txt", old);
        assert!(b.check(&web, now).unwrap().is_some());
    }
    // Nobody takes care of the first any more.
    web.put("https://a/news/stable.txt", news(number, ""));
    web.put("https://b/news/stable.txt", news(number + 1, "offer 0.1.1 100\n"));
    web.1.borrow_mut().clear();
    web.put_list("0.1.0", "0.1.0");
    assert!(b.check(&web, now).unwrap().is_none());
    assert!(!web.1.borrow().iter().any(|a| a.starts_with("https://b")), "it learns of nobody while the first is alive");
    assert!(b.check(&web, day(120).0).unwrap().is_some());

    // A notice with a wrong address can be put right at the address that is built in.
    let notice = |n: u32, at: &str| root().sign(&format!("{}\nnumber {n}\nnews {at}\nfiles {at}\n", Notice::WHAT));
    assert!(b.notice(&notice(1, "https://wrong")).unwrap());
    let mut b = open();
    assert!(b.check(&web, now).unwrap().is_some());
    web.put("https://a/news/notice.txt", notice(2, "https://c"));
    web.put("https://c/stable.txt", news(day(121).1, "offer 0.1.2 100\n"));
    web.put_whole("https://c", "0.1.2", &list("0.1.2"));
    let _ = b.check(&web, now);
    assert_eq!(b.check(&web, day(121).0).unwrap().unwrap().folders[0], "https://c/v0.1.2");

    // The second belongs to someone else by now, so nobody asks there, also when the first is gone.
    let gone = |n: u32, more: &str| root().sign(&format!("{}\nnumber {n}\n{more}", Notice::WHAT));
    let b_is = "gone https://b/news\ngone https://b/files/\n";
    assert!(b.notice(&gone(3, b_is)).unwrap());
    let mut b = open();
    web.1.borrow_mut().clear();
    web.0.borrow_mut().retain(|a, _| !a.starts_with("https://a"));
    assert!(b.check(&web, day(121).0).is_err());
    assert!(!web.1.borrow().iter().any(|a| a.starts_with("https://b")));
    web.put("https://b/news/stable.txt", news(day(122).1, "offer 0.1.1 100\n"));
    // Something is always left, and a later notice brings it back.
    assert!(b.notice(&gone(4, &format!("{b_is}gone https://a/news\n"))).unwrap());
    web.put_list("0.1.1", "0.1.1");
    assert!(b.check(&web, day(121).0).unwrap().is_some());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn it_takes_the_version_that_fits() {
    let d = dir("fits");
    let keys = (root().pem(), stable().pem());
    let mut b = Book::with(&d, Channel::Stable, "0.1.0", 0, (&keys.0, &keys.1), place()).unwrap();
    b.is_on(System { name: "macos", version: "26.1".into() }, 3, "a file.txt");
    let web = Pretend::default();
    web.put("https://a/news/stable.txt", news(1, "offer 0.2.0 100\noffer 0.3.0 100\noffer 0.4.0 100\n"));
    let put = |v: &str, more: &str| web.put_whole("https://a/files", v, &list_with(v, more));
    let get = |b: &mut Book| b.check(&web, 1).unwrap().map(|f| f.list.version.to_string());

    // The newest opens older data than this, and the one before it is the way there.
    put("0.2.0", "# opens 1\n# needs windows 99999\n# needs macos 26.1\n");
    put("0.3.0", "# opens 3\n# needs macos 26.0\n");
    put("0.4.0", "# opens 4\n");
    assert_eq!(get(&mut b).as_deref(), Some("0.3.0"));
    assert!(b.above().is_none());
    // What was ready before makes room for it.
    let newest =
        List::open(&list_with("0.4.0", "# opens 4\n"), Channel::Stable, &ReleaseKey::from_pem(&keys.1).unwrap());
    b.set_ready(&newest.unwrap());
    let f = b.check(&web, 1).unwrap().unwrap();
    assert!(b.is_better(&f));
    b.set_ready(&f.list);
    assert!(!b.is_better(&f));
    b.drop_ready();
    // If none of them opens it, the newest comes, and says so.
    put("0.3.0", "# opens 4\n");
    put("0.2.0", "# opens 4\n");
    assert_eq!(get(&mut b).as_deref(), Some("0.4.0"));

    // This Mac is too old for the newest.
    put("0.4.0", "# opens 1\n# needs macos 27.0\n");
    put("0.3.0", "# opens 1\n# needs macos 26.1.0\n");
    assert_eq!(get(&mut b).as_deref(), Some("0.3.0"));
    assert_eq!(b.above().map(|a| (a.version.as_str(), a.needs.as_str())), Some(("0.4.0", "27.0")));
    put("0.3.0", "# needs macos 26.10\n");
    put("0.2.0", "# needs macos 27\n");
    assert_eq!(get(&mut b), None);
    assert!(b.above().is_some());
    // One that was made without a file for this kind of computer is no use.
    put("0.3.0", "");
    let empty = format!("{}\n# channel stable\n# version 0.4.0\n", List::WHAT);
    web.put_whole("https://a/files", "0.4.0", &stable().sign(&empty));
    assert_eq!(get(&mut b).as_deref(), Some("0.3.0"));
    // The list of the newest can't be had, so it is the next one.
    put("0.3.0", "");
    web.0.borrow_mut().remove(&format!("https://a/files/v0.4.0/{}", List::FILE));
    assert_eq!(get(&mut b).as_deref(), Some("0.3.0"));
    std::fs::remove_dir_all(&d).unwrap();
}
