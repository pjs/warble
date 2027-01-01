// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Hands the key of the database to the next version on a Mac. The Keychain lets only the very build that stored a key
//! read it without a question, as long as no developer whom Apple knows signs Warble. So the version that goes leaves
//! the key for the one that comes, in memory that only this user can open and that is never a file. The next start
//! takes it away, whether it can use it or not, and so does a restart of the computer.

use std::ffi::{CStr, CString};
use std::io;
use std::ptr::null_mut;

use zeroize::{Zeroize, Zeroizing};

/// How long an update may take. A key that is older isn't used any more.
const LONGEST: u64 = 5 * 60;

/// What it starts with, so that nothing else is taken for a key.
const MARK: [u8; 8] = *b"warble 1";
const TIME: usize = MARK.len();
const VERSION: usize = TIME + 8;
const KEY: usize = VERSION + 48;
const ALL: usize = KEY + 32;

/// The place of this user and this kind of Warble. A Mac allows 31 letters.
fn name() -> CString {
    // SAFETY: It takes nothing and can't fail.
    let user = unsafe { libc::geteuid() };
    CString::new(format!("/{}-key-{user}", super::SCHEME)).expect("it has no zero in it")
}

/// Seconds that no change of the clock can touch. Every program sees the same ones.
fn now() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: It writes only to `t`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut t) };
    t.tv_sec.unsigned_abs()
}

/// The memory, for as long as it is used here.
struct Page(*mut u8);

impl Page {
    fn new(of: &CStr, make: bool) -> io::Result<Self> {
        let how = libc::O_RDWR | if make { libc::O_CREAT | libc::O_EXCL } else { 0 };
        // SAFETY: The name ends with a zero. What it returns is checked, and closed once below.
        let f = unsafe { libc::shm_open(of.as_ptr(), how, 0o600 as libc::c_uint) };
        if f < 0 {
            return Err(io::Error::last_os_error());
        }
        let page = Self::of(f, make);
        // SAFETY: It is open, and what is mapped stays.
        unsafe { libc::close(f) };
        page
    }

    fn of(f: libc::c_int, make: bool) -> io::Result<Self> {
        // SAFETY: `f` is open, and both only look at it or set its size.
        let s = unsafe {
            if make && libc::ftruncate(f, ALL as libc::off_t) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut s = std::mem::zeroed::<libc::stat>();
            if libc::fstat(f, &raw mut s) != 0 {
                return Err(io::Error::last_os_error());
            }
            s
        };
        // Another user could have put something there under this name.
        // SAFETY: It takes nothing and can't fail.
        let mine = s.st_uid == unsafe { libc::geteuid() } && s.st_mode & 0o077 == 0;
        if !mine || s.st_size < ALL as libc::off_t {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // SAFETY: It is at least this large, as was just checked, and only this user can change that.
        let p = unsafe { libc::mmap(null_mut(), ALL, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, f, 0) };
        if p == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(Self(p.cast())) }
    }

    fn read(&self) -> Zeroizing<[u8; ALL]> {
        // SAFETY: That much is mapped, and bytes can hold anything.
        Zeroizing::new(unsafe { self.0.cast::<[u8; ALL]>().read_volatile() })
    }

    fn write(&self, all: &[u8; ALL]) {
        // SAFETY: That much is mapped, and it may be written to.
        unsafe { self.0.cast::<[u8; ALL]>().write_volatile(*all) };
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: It was mapped with this size, and nothing uses it after this.
        unsafe { libc::munmap(self.0.cast(), ALL) };
    }
}

fn remove(at: &CStr) {
    // SAFETY: The name ends with a zero. That nothing is there is fine.
    unsafe { libc::shm_unlink(at.as_ptr()) };
}

fn leave_at(at: &CStr, key: &[u8; 32], version: &str) -> io::Result<()> {
    take_at(at, "", 0);
    let mut all = Zeroizing::new([0; ALL]);
    let v = version.as_bytes();
    let place = all[VERSION..KEY].get_mut(..v.len()).ok_or(io::ErrorKind::InvalidInput)?;
    place.copy_from_slice(v);
    all[..TIME].copy_from_slice(&MARK);
    all[TIME..VERSION].copy_from_slice(&now().to_le_bytes());
    all[KEY..].copy_from_slice(key);
    let page = Page::new(at, true).inspect_err(|_| remove(at))?;
    page.write(&all);
    Ok(())
}

/// Takes what is there away in any case, and returns the key if it is for this version and not too old.
fn take_at(at: &CStr, version: &str, longest: u64) -> Option<Zeroizing<[u8; 32]>> {
    let page = Page::new(at, false);
    remove(at);
    let page = page.ok()?;
    let mut all = page.read();
    page.write(&[0; ALL]);
    let made = u64::from_le_bytes(all[TIME..VERSION].try_into().ok()?);
    let of = all[VERSION..KEY].split(|b| *b == 0).next()?;
    let fits = all[..TIME] == MARK && of == version.as_bytes() && now().checked_sub(made).is_some_and(|s| s <= longest);
    let key = fits.then(|| Zeroizing::new(all[KEY..].try_into().expect("it is that long")));
    all.zeroize();
    key
}

/// Leaves the key for this version.
pub fn leave(key: &[u8; 32], version: &str) -> io::Result<()> {
    leave_at(&name(), key, version)
}

/// Takes the key that an older version left for this one.
pub fn take() -> Option<Zeroizing<[u8; 32]>> {
    take_at(&name(), crate::app::VERSION, LONGEST)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(what: &str) -> CString {
        CString::new(format!("/w-{what}-{}", std::process::id())).unwrap()
    }

    #[test]
    fn the_next_version_gets_it_once() {
        let at = at("once");
        assert!(take_at(&at, "0.2.0", 60).is_none(), "nothing is there yet");
        leave_at(&at, &[7; 32], "0.2.0").unwrap();
        assert_eq!(take_at(&at, "0.2.0", 60).as_deref(), Some(&[7; 32]));
        assert!(take_at(&at, "0.2.0", 60).is_none());
        // What an update that broke off left is no trouble for the next one.
        leave_at(&at, &[7; 32], "0.2.0").unwrap();
        leave_at(&at, &[8; 32], "0.3.0-dev.1").unwrap();
        assert_eq!(take_at(&at, "0.3.0-dev.1", 60).as_deref(), Some(&[8; 32]));
    }

    #[test]
    fn nobody_else_gets_it() {
        let at = at("else");
        for (version, longest) in [("0.1.0", 60), ("0.2", 60), ("", 60)] {
            leave_at(&at, &[7; 32], "0.2.0").unwrap();
            assert!(take_at(&at, version, longest).is_none(), "{version}");
            assert!(Page::new(&at, false).is_err(), "it is gone all the same");
        }
        // One from long ago, one from before the computer started anew, and something else under this name.
        let set = |change: &dyn Fn(&mut [u8; ALL])| {
            leave_at(&at, &[7; 32], "0.2.0").unwrap();
            let page = Page::new(&at, false).unwrap();
            let mut all = page.read();
            change(&mut all);
            page.write(&all);
        };
        set(&|_| {});
        assert!(take_at(&at, "0.2.0", 60).is_some());
        set(&|a| a[TIME..VERSION].copy_from_slice(&(now() - 61).to_le_bytes()));
        assert!(take_at(&at, "0.2.0", 60).is_none());
        set(&|a| a[TIME..VERSION].copy_from_slice(&(now() + 1000).to_le_bytes()));
        assert!(take_at(&at, "0.2.0", 60).is_none());
        set(&|a| a[0] = 0);
        assert!(take_at(&at, "0.2.0", 60).is_none());
        // Someone else could look at it. A Mac takes the rights only when it is made.
        // SAFETY: The name ends with a zero, and the file is closed again.
        unsafe {
            let f = libc::shm_open(at.as_ptr(), libc::O_RDWR | libc::O_CREAT, 0o644 as libc::c_uint);
            assert_eq!(libc::ftruncate(f, ALL as libc::off_t), 0);
            libc::close(f);
        }
        assert!(Page::new(&at, false).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied));
        remove(&at);
        assert!(leave_at(&at, &[7; 32], &"9".repeat(49)).is_err(), "too long a version");
        remove(&at);
    }

    #[test]
    fn the_real_place() {
        // The nightly has the longer name, and there can be users with more digits.
        assert!(name().as_bytes().len() - super::super::SCHEME.len() + "warble-dev".len() + 7 <= 31);
        leave(&[7; 32], crate::app::VERSION).unwrap();
        assert_eq!(take().as_deref(), Some(&[7; 32]));
        assert!(take().is_none());
    }
}
