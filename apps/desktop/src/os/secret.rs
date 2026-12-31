// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The key of the database. The system's password store keeps it: Credential Manager, the Keychain, or on Linux the
//! desktop's keyring.

use std::path::Path;

use zeroize::Zeroizing;

/// Why there is no key.
#[derive(Debug)]
pub enum Fail {
    /// The store is there, but it is locked or doesn't answer. Trying again may help.
    Shut(String),
    /// Warble has a database here, but its key is gone.
    Lost,
}

pub const FILE: &str = "database.key";

/// Gets the key, or makes one when nothing is here yet.
pub fn key(dir: &Path) -> Result<Zeroizing<[u8; 32]>, Fail> {
    let old = dir.join("warble.db").exists();
    // A test, or a computer without a keyring, keeps it in a file that only this user can read.
    if std::env::var_os("WARBLE_DIR").is_some() || dir.join(FILE).exists() {
        return from_file(dir, old);
    }
    // Two data folders have two keys.
    let entry = keyring::Entry::new(super::APP_ID, "database").map_err(|e| Fail::Shut(e.to_string()));
    let entry = match entry {
        Ok(e) => e,
        Err(_) if cfg!(target_os = "linux") && !old => return from_file(dir, old),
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

fn from_file(dir: &Path, old: bool) -> Result<Zeroizing<[u8; 32]>, Fail> {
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
    let write = || {
        use std::io::Write;
        std::fs::create_dir_all(dir)?;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&p)?;
        f.write_all(&*k)?;
        f.sync_all()
    };
    write().map_err(|e| Fail::Shut(e.to_string()))?;
    Ok(k)
}

#[cfg(test)]
mod tests {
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
        std::fs::remove_file(dir.join(FILE)).unwrap();
        assert!(matches!(from_file(&dir, true), Err(Fail::Lost)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
