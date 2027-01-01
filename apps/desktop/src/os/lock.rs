// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The lock in front of the identity. The system gives the key out only to the person at this computer: Windows Hello,
//! or Touch ID and the Mac's password. Linux has nothing like it, so people pick a passphrase there, and also on a PC
//! where Windows Hello isn't set up.

use zeroize::Zeroizing;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Key = Zeroizing<[u8; 32]>;

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn file() -> std::path::PathBuf {
    super::data_dir().join("identity.lock")
}

/// Windows Hello can't keep a secret for an app. It signs, though, and always gives the same signature for the same
/// text. So Warble keeps a random text, and its signature is the key.
#[cfg(target_os = "windows")]
mod sys {
    use windows::Security::Credentials::{
        KeyCredential, KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialStatus,
    };
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow};
    use windows::core::{Array, HSTRING, w};

    use super::{Error, Key, Zeroizing, file};

    fn name() -> HSTRING {
        HSTRING::from(crate::os::NAME)
    }

    fn sign(c: &KeyCredential, text: &[u8]) -> Result<Key, Error> {
        bring_up();
        let r = c.RequestSignAsync(&CryptographicBuffer::CreateFromByteArray(text)?)?.join()?;
        if r.Status()? != KeyCredentialStatus::Success {
            return Err(format!("Windows Hello said {:?}", r.Status()?).into());
        }
        let mut b = Array::<u8>::new();
        CryptographicBuffer::CopyToByteArray(&r.Result()?, &mut b)?;
        let signature = Zeroizing::new(b.to_vec());
        Ok(Zeroizing::new(warble_crypto::derive(&signature, text, "warble windows hello")))
    }

    /// Windows opens its question behind other windows when a desktop app asks.
    fn bring_up() {
        let _ = std::thread::Builder::new().name("hello".into()).spawn(|| {
            for _ in 0..50 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                // SAFETY: it looks for the window by the name of its kind, and brings it to the front.
                unsafe {
                    if let Ok(w) = FindWindowW(w!("Credential Dialog Xaml Host"), None) {
                        let _ = SetForegroundWindow(w);
                        return;
                    }
                }
            }
        });
    }

    pub fn works() -> bool {
        KeyCredentialManager::IsSupportedAsync().and_then(|a| a.join()).unwrap_or(false)
    }

    pub fn make() -> Result<Key, Error> {
        if !works() {
            return Err("Windows Hello isn't set up".into());
        }
        bring_up();
        let r =
            KeyCredentialManager::RequestCreateAsync(&name(), KeyCredentialCreationOption::ReplaceExisting)?.join()?;
        if r.Status()? != KeyCredentialStatus::Success {
            return Err(format!("Windows Hello said {:?}", r.Status()?).into());
        }
        let text: [u8; 64] = warble_crypto::random();
        let key = sign(&r.Credential()?, &text)?;
        std::fs::write(file(), text)?;
        Ok(key)
    }

    pub fn open(_: &str) -> Result<Key, Error> {
        let text = std::fs::read(file())?;
        let r = KeyCredentialManager::OpenAsync(&name())?.join()?;
        if r.Status()? != KeyCredentialStatus::Success {
            return Err(format!("Windows Hello said {:?}", r.Status()?).into());
        }
        sign(&r.Credential()?, &text)
    }
}

/// A key in the Mac's Secure Enclave never leaves it. It agrees on a secret with a second key, whose public half is
/// kept in a file, and only after Touch ID or the password. See `mac/lock.swift`.
#[cfg(target_os = "macos")]
mod sys {
    use std::ffi::CString;

    use super::{Error, Key, Zeroizing, file};

    unsafe extern "C" {
        fn warble_lock_make(blob: *mut u8, room: usize, key: *mut u8) -> usize;
        fn warble_lock_open(blob: *const u8, size: usize, why: *const std::ffi::c_char, key: *mut u8) -> bool;
    }

    /// Every Mac that Warble runs on has it. Without a password it fails later, when the lock is made.
    pub fn works() -> bool {
        true
    }

    pub fn make() -> Result<Key, Error> {
        let (mut blob, mut key) = (vec![0; 4096], Zeroizing::new([0; 32]));
        // SAFETY: the buffers are as large as they say, and the key has 32 bytes.
        let n = unsafe { warble_lock_make(blob.as_mut_ptr(), blob.len(), key.as_mut_ptr()) };
        if n == 0 {
            return Err("this Mac has no Secure Enclave, or no password".into());
        }
        std::fs::write(file(), &blob[..n])?;
        Ok(key)
    }

    pub fn open(why: &str) -> Result<Key, Error> {
        let (blob, why, mut key) = (std::fs::read(file())?, CString::new(why)?, Zeroizing::new([0; 32]));
        // SAFETY: as above, and the text ends with a zero.
        let ok = unsafe { warble_lock_open(blob.as_ptr(), blob.len(), why.as_ptr(), key.as_mut_ptr()) };
        if ok { Ok(key) } else { Err("the Mac kept it shut".into()) }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod sys {
    use super::{Error, Key};

    pub fn works() -> bool {
        false
    }

    pub fn make() -> Result<Key, Error> {
        Err("Linux has none".into())
    }

    pub fn open(_: &str) -> Result<Key, Error> {
        Err("Linux has none".into())
    }
}

pub use sys::{make, open, works};
