// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The key of the database. The system's password store keeps it: Credential Manager, the Keychain, or on Linux the
//! desktop's keyring.
//!
//! On a Mac, the Keychain lets only the very build that stored a key read it without a question. After an update that
//! would be the question for the password of the Mac. So the version that goes hands the key over, and the one that
//! comes stores it anew under its own name.

use std::path::Path;
use std::sync::Mutex;

use zeroize::Zeroizing;

/// Why there is no key.
#[derive(Debug)]
pub enum Fail {
    /// The store is there, but it is locked or doesn't answer. Trying again may help.
    Shut(String),
    /// Warble has a database here, but its key is gone.
    Lost,
}

type Key = Zeroizing<[u8; 32]>;

pub const FILE: &str = "database.key";

/// Whether there is a database here that needs its key.
fn is_old(dir: &Path) -> bool {
    dir.join("warble.db").exists()
}

/// A test, or a computer without a keyring, keeps it in a file that only this user can read.
pub fn is_in_file(dir: &Path) -> bool {
    std::env::var_os("WARBLE_DIR").is_some() || dir.join(FILE).exists()
}

/// Gets the key, or makes one when nothing is here yet.
#[cfg(target_os = "macos")]
pub fn key(dir: &Path) -> Result<Key, Fail> {
    if is_in_file(dir) { from_file(dir, is_old(dir)) } else { find(&mac::Keychain, is_old(dir)) }
}

/// Gets the key, or makes one when nothing is here yet.
#[cfg(not(target_os = "macos"))]
pub fn key(dir: &Path) -> Result<Key, Fail> {
    let old = is_old(dir);
    if is_in_file(dir) {
        return from_file(dir, old);
    }
    // Two data folders have two keys.
    let entry = keyring::Entry::new(super::APP_ID, "database").map_err(|e| Fail::Shut(e.to_string()));
    let entry = match entry {
        Ok(e) => e,
        Err(_) if cfg!(target_os = "linux") && !old => {
            log::warn!("there is no keyring, so the key goes into a file: {:?}", keyring::Entry::store_status());
            return from_file(dir, old);
        }
        Err(e) => return Err(e),
    };
    match entry.get_secret() {
        Ok(k) => {
            let k = Zeroizing::new(k);
            k.as_slice().try_into().map(Zeroizing::new).map_err(|_| Fail::Lost)
        }
        Err(keyring::Error::NoEntry) if old => Err(Fail::Lost),
        Err(keyring::Error::NoEntry) => {
            let k: Zeroizing<[u8; 32]> = Zeroizing::new(warble_crypto::random());
            match entry.set_secret(&*k) {
                Ok(()) => Ok(k),
                Err(e) if cfg!(target_os = "linux") => {
                    log::warn!("the keyring takes no key, so it goes into a file: {e}");
                    from_file(dir, old)
                }
                Err(e) => Err(Fail::Shut(e.to_string())),
            }
        }
        Err(e) if cfg!(target_os = "linux") && !old => {
            log::warn!("there is no keyring, so the key goes into a file: {e}");
            from_file(dir, old)
        }
        Err(e) => Err(Fail::Shut(e.to_string())),
    }
}

/// Whether another key took the place of the one that Warble started with. Only one of the two is stored at a time.
static RENEWED: Mutex<bool> = Mutex::new(false);

/// Puts another key in its place, for a database that begins anew. It returns the one that is there afterwards, which is
/// the old one if that doesn't work.
pub fn new_key(dir: &Path) -> warble_core::NewKey {
    let dir = dir.to_owned();
    std::sync::Arc::new(move || {
        let mut renewed = RENEWED.lock().expect("nobody panics here");
        let k = Zeroizing::new(warble_crypto::random());
        let r = if is_in_file(&dir) { replace_file(&dir, &k) } else { replace(&k) };
        if let Err(e) = &r {
            log::warn!("a new key can't be stored: {e}");
        }
        *renewed = true;
        let there = if is_in_file(&dir) { from_file(&dir, true).ok() } else { stored() };
        if there.as_ref().is_none_or(|t| **t != *k) {
            log::warn!("the new key isn't what is stored now");
        }
        next_key(k, r.is_ok(), there).map(|k| *k)
    })
}

/// The key that the next start gets: whatever is there, no matter what the store said about the new one. If that can't be
/// read right now, it is the new one, unless that wasn't stored.
fn next_key(new: Key, is_stored: bool, there: Option<Key>) -> Option<Key> {
    there.or_else(|| is_stored.then_some(new))
}

#[cfg(target_os = "macos")]
fn replace(k: &[u8; 32]) -> Result<(), String> {
    renew(&mac::Keychain, k)
}

#[cfg(target_os = "macos")]
fn stored() -> Option<Key> {
    own(&mac::Keychain)
}

#[cfg(not(target_os = "macos"))]
fn replace(k: &[u8; 32]) -> Result<(), String> {
    keyring::Entry::new(super::APP_ID, "database").and_then(|e| e.set_secret(k)).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
fn stored() -> Option<Key> {
    let k = Zeroizing::new(keyring::Entry::new(super::APP_ID, "database").and_then(|e| e.get_secret()).ok()?);
    k.as_slice().try_into().ok().map(Zeroizing::new)
}

fn replace_file(dir: &Path, k: &[u8; 32]) -> Result<(), String> {
    let new = dir.join("database.key.new");
    let _ = std::fs::remove_file(&new);
    write(&new, k).and_then(|()| std::fs::rename(&new, dir.join(FILE))).map_err(|e| e.to_string())?;
    warble_core::settle(dir);
    Ok(())
}

/// Writes a key into a new file that only this user can read.
fn write(p: &Path, k: &[u8; 32]) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(p)?;
    f.write_all(k)?;
    f.sync_all()
}

fn from_file(dir: &Path, old: bool) -> Result<Key, Fail> {
    let p = dir.join(FILE);
    match std::fs::read(&p) {
        Ok(k) => {
            let k = Zeroizing::new(k);
            return k.as_slice().try_into().map(Zeroizing::new).map_err(|_| Fail::Lost);
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Fail::Shut(e.to_string())),
        Err(_) if old => return Err(Fail::Lost),
        Err(_) => {}
    }
    let k: Zeroizing<[u8; 32]> = Zeroizing::new(warble_crypto::random());
    std::fs::create_dir_all(dir).and_then(|()| write(&p, &k)).map_err(|e| Fail::Shut(e.to_string()))?;
    Ok(k)
}

// ---- where every build has to store its own ----

/// The names that the key is stored under. The second one is used only while the first one changes, and stays if a
/// start broke off just then.
#[cfg(any(target_os = "macos", test))]
const NAMES: [&str; 2] = ["database", "database, next"];

/// A store that tells apart which build put something there.
#[cfg(any(target_os = "macos", test))]
trait Store {
    /// What is under a name. If only a question to the person would get it, that is an error unless it may ask.
    fn get(&self, name: &str, ask: bool) -> Result<Option<Key>, String>;
    /// This and the next one never ask.
    fn set(&self, name: &str, key: &[u8; 32]) -> Result<(), String>;
    /// That nothing is there is fine.
    fn delete(&self, name: &str) -> Result<(), String>;
}

/// The key that this build can read without a question.
#[cfg(any(target_os = "macos", test))]
fn own(s: &impl Store) -> Option<Key> {
    NAMES.iter().find_map(|n| s.get(n, false).ok().flatten())
}

/// Finds the key, and asks for it only if it has to. With no database, it makes a new one.
#[cfg(any(target_os = "macos", test))]
fn find(s: &impl Store, old: bool) -> Result<Key, Fail> {
    if let Some(k) = own(s) {
        return Ok(k);
    }
    let mut shut = None;
    for n in NAMES {
        if s.get(n, false).is_err() {
            match s.get(n, true) {
                Ok(Some(k)) => return Ok(k),
                Ok(None) => {}
                Err(e) => shut = Some(e),
            }
        }
    }
    match shut {
        // As long as something is there that doesn't open, the key isn't lost.
        Some(e) => Err(Fail::Shut(e)),
        None if old => Err(Fail::Lost),
        None => {
            let k = Zeroizing::new(warble_crypto::random());
            s.set(NAMES[0], &k).map_err(Fail::Shut)?;
            Ok(k)
        }
    }
}

/// Stores the key as this build's own, so that it is never asked for again. It has to be the one that opens the database.
/// Wherever this breaks off, the key is still under one of the names.
#[cfg(any(target_os = "macos", test))]
fn make_own(s: &impl Store, key: &[u8; 32]) -> Result<(), String> {
    let has = |n: &str| s.get(n, false).is_ok_and(|k| k.is_some_and(|k| *k == *key));
    let is_free = |n: &str| matches!(s.get(n, false), Ok(None));
    let put = |n: &str| {
        s.set(n, key)?;
        if has(n) { Ok(()) } else { Err(format!("nothing is under \u{201c}{n}\u{201d}")) }
    };
    let [main, next] = NAMES;
    if !has(main) {
        if !is_free(main) {
            if !has(next) {
                s.delete(next)?;
                put(next)?;
            }
            s.delete(main)?;
        }
        put(main)?;
    }
    if is_free(next) { Ok(()) } else { s.delete(next) }
}

/// Stores a new key in place of the one before, which nothing needs any more. Without an error, only the new one is left.
#[cfg(any(target_os = "macos", test))]
fn renew(s: &impl Store, key: &[u8; 32]) -> Result<(), String> {
    let [main, next] = NAMES;
    // If this breaks off, one of the two keys is there, and either fits a database that is still to be made.
    s.delete(next)?;
    s.set(main, key)
}

/// The key that the version before this one left, if it is needed. Whatever was left is gone after this.
#[cfg(target_os = "macos")]
pub fn handed(dir: &Path) -> Option<Key> {
    let left = super::hand::take()?;
    // Without a database, any key would do, so nobody gets to choose it.
    (is_old(dir) && !is_in_file(dir) && own(&mac::Keychain).is_none()).then_some(left)
}

/// Leaves the key for the next version, which is about to be installed.
#[cfg(target_os = "macos")]
pub fn hand_over(dir: &Path, to: &str) {
    if is_in_file(dir) || !is_old(dir) {
        return;
    }
    match own(&mac::Keychain).map(|k| super::hand::leave(&k, to)) {
        Some(Ok(())) => {}
        Some(Err(e)) => log::warn!("the next version will ask for the key: {e}"),
        None => log::warn!("the next version will ask for the key, as this one had to"),
    }
}

/// The update doesn't begin after all, so the key doesn't stay where it was left.
#[cfg(target_os = "macos")]
pub fn take_back() {
    drop(super::hand::take());
}

/// The key opened the database, so the next start should find it without a question.
#[cfg(target_os = "macos")]
pub fn keep(dir: &Path, key: &[u8; 32]) {
    // The core runs already. If it heard that this device was signed out, the database has another key by now.
    let renewed = RENEWED.lock().expect("nobody panics here");
    if !*renewed
        && !is_in_file(dir)
        && let Err(e) = make_own(&mac::Keychain, key)
    {
        log::warn!("the key isn't stored for this version, so the next start may ask for it: {e}");
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use security_framework::os::macos::keychain::SecKeychain;
    use zeroize::Zeroizing;

    use super::{Key, Store};

    pub struct Keychain;

    impl Keychain {
        /// Does something with one entry. Where macOS would show a question, it fails instead, unless it may ask.
        fn with<T>(
            name: &str,
            ask: bool,
            what: impl FnOnce(&keyring::Entry) -> Result<T, keyring::Error>,
        ) -> Result<Option<T>, String> {
            let _quiet =
                if ask { None } else { Some(SecKeychain::disable_user_interaction().map_err(|e| e.to_string())?) };
            match keyring::Entry::new(super::super::APP_ID, name).and_then(|e| what(&e)) {
                Ok(t) => Ok(Some(t)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
    }

    impl Store for Keychain {
        fn get(&self, name: &str, ask: bool) -> Result<Option<Key>, String> {
            let k = Self::with(name, ask, |e| e.get_secret().map(Zeroizing::new))?;
            // Anything else isn't a key.
            Ok(k.and_then(|k| k.as_slice().try_into().ok().map(Zeroizing::new)))
        }

        fn set(&self, name: &str, key: &[u8; 32]) -> Result<(), String> {
            Self::with(name, false, |e| e.set_secret(key)).map(drop)
        }

        fn delete(&self, name: &str) -> Result<(), String> {
            Self::with(name, false, keyring::Entry::delete_credential).map(drop)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn a_file_keeps_it() {
        let dir = std::env::temp_dir().join(format!("warble-key-{}", std::process::id()));
        let a = from_file(&dir, false).unwrap();
        assert_eq!(from_file(&dir, true).unwrap(), a);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let b = [9; 32];
        replace_file(&dir, &b).unwrap();
        assert_eq!(*from_file(&dir, true).unwrap(), b);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let c = new_key(&dir)().unwrap();
        assert!(c != b && *from_file(&dir, true).unwrap() == c);
        // Where no new one can be written, it is still the one before.
        std::fs::create_dir(dir.join("database.key.new")).unwrap();
        assert_eq!(new_key(&dir)().unwrap(), c);
        std::fs::remove_file(dir.join(FILE)).unwrap();
        assert!(matches!(from_file(&dir, true), Err(Fail::Lost)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
    /// Stands in for the Keychain: a build gets only what it stored itself, unless the person says yes.
    #[derive(Default)]
    struct Pretend {
        build: Cell<u32>,
        items: RefCell<BTreeMap<String, (u32, [u8; 32])>>,
        /// After this many changes, the program ends.
        ends: Cell<Option<usize>>,
        yes: Cell<bool>,
        asked: Cell<usize>,
    }

    impl Pretend {
        fn goes_on(&self) -> Result<(), String> {
            match self.ends.get() {
                Some(0) => return Err("it ended".into()),
                n => self.ends.set(n.map(|n| n - 1)),
            }
            Ok(())
        }

        fn has(&self, key: &[u8; 32]) -> bool {
            self.items.borrow().values().any(|(_, k)| k == key)
        }

        fn is_tidy(&self, key: &[u8; 32]) -> bool {
            *self.items.borrow() == BTreeMap::from([(NAMES[0].to_owned(), (self.build.get(), *key))])
        }
    }

    impl Store for Pretend {
        fn get(&self, name: &str, ask: bool) -> Result<Option<Key>, String> {
            let Some((of, k)) = self.items.borrow().get(name).copied() else { return Ok(None) };
            if of != self.build.get() {
                if !ask {
                    return Err("it would have to ask".into());
                }
                self.asked.set(self.asked.get() + 1);
                if !self.yes.get() {
                    return Err("the person said no".into());
                }
            }
            Ok(Some(Zeroizing::new(k)))
        }

        fn set(&self, name: &str, key: &[u8; 32]) -> Result<(), String> {
            self.goes_on()?;
            let mut all = self.items.borrow_mut();
            if all.get(name).is_some_and(|(of, _)| *of != self.build.get()) {
                return Err("it would have to ask".into());
            }
            all.insert(name.to_owned(), (self.build.get(), *key));
            Ok(())
        }

        fn delete(&self, name: &str) -> Result<(), String> {
            self.goes_on()?;
            self.items.borrow_mut().remove(name);
            Ok(())
        }
    }

    #[test]
    fn every_build_gets_its_own() {
        let s = Pretend::default();
        let key = find(&s, false).unwrap();
        make_own(&s, &key).unwrap();
        assert!(s.is_tidy(&key));
        // The next one had it handed over.
        s.build.set(1);
        assert!(own(&s).is_none());
        make_own(&s, &key).unwrap();
        assert!(s.is_tidy(&key));
        assert_eq!(find(&s, true).unwrap(), key);
        assert_eq!(s.asked.get(), 0);
    }

    #[test]
    fn someone_who_put_a_new_one_in_place_by_hand_is_asked_once() {
        let s = Pretend::default();
        let key = find(&s, false).unwrap();
        s.build.set(1);
        assert!(matches!(find(&s, true), Err(Fail::Shut(_))), "a no doesn't mean that the key is lost");
        assert!(matches!(find(&s, false), Err(Fail::Shut(_))), "nor that there should be a new one");
        assert_eq!(s.asked.replace(0), 2);
        s.yes.set(true);
        assert_eq!(find(&s, true).unwrap(), key);
        make_own(&s, &key).unwrap();
        assert_eq!(find(&s, true).unwrap(), key);
        assert_eq!(s.asked.get(), 1);
        // Back to the one before.
        s.build.set(0);
        assert_eq!(find(&s, true).unwrap(), key);
        make_own(&s, &key).unwrap();
        assert!(s.is_tidy(&key));
        assert_eq!(s.asked.get(), 2);
    }

    #[test]
    fn the_key_is_somewhere_wherever_it_breaks_off() {
        // How far the first start got, and the second one, which may be the same build or a newer one.
        for (first, second, newer) in
            (0..7).flat_map(|a| (0..7).flat_map(move |b| [false, true].map(move |newer| (a, b, newer))))
        {
            let s = Pretend::default();
            let key = find(&s, false).unwrap();
            s.build.set(1);
            s.ends.set(Some(first));
            let whole = make_own(&s, &key).is_ok();
            assert_eq!(whole, first >= 5, "it takes five changes");
            assert!(s.has(&key), "{first}");
            s.build.set(if newer { 2 } else { 1 });
            s.ends.set(Some(second));
            let _ = make_own(&s, &key);
            assert!(s.has(&key), "{first}, {second}");
            s.ends.set(None);
            s.yes.set(true);
            assert_eq!(find(&s, true).unwrap(), key, "{first}, {second}");
            make_own(&s, &key).unwrap();
            assert!(s.is_tidy(&key), "{first}, {second}");
        }
    }

    #[test]
    fn a_new_key_takes_the_place_of_the_old_one() {
        let s = Pretend::default();
        let old = find(&s, false).unwrap();
        renew(&s, &[9; 32]).unwrap();
        assert!(s.is_tidy(&[9; 32]) && !s.has(&old));
        // What another build stored can't be changed, so everything stays as it was.
        s.build.set(1);
        assert!(renew(&s, &[8; 32]).is_err());
        assert!(s.has(&[9; 32]) && !s.has(&[8; 32]));
    }

    #[test]
    fn a_new_key_that_cant_be_read_back() {
        let (old, new) = (|| Zeroizing::new([1; 32]), || Zeroizing::new([2; 32]));
        assert_eq!(next_key(new(), true, Some(new())), Some(new()));
        assert_eq!(next_key(new(), true, None), Some(new()));
        assert_eq!(next_key(new(), false, None), None);
        for is_stored in [true, false] {
            assert_eq!(next_key(new(), is_stored, Some(old())), Some(old()));
        }
    }

    #[test]
    fn it_is_lost_only_when_nothing_is_there() {
        assert!(matches!(find(&Pretend::default(), true), Err(Fail::Lost)));
    }
}
