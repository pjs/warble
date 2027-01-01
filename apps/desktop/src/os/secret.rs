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
        Ok(k) if k.len() == 32 || old => {
            let k = Zeroizing::new(k);
            k.as_slice().try_into().map(Zeroizing::new).map_err(|_| Fail::Lost)
        }
        Err(keyring::Error::NoEntry) if old => Err(Fail::Lost),
        // One that is broken is of no use either, as long as nothing was locked with it.
        Ok(_) | Err(keyring::Error::NoEntry) => {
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
            match k.as_slice().try_into() {
                Ok(k) => return Ok(Zeroizing::new(k)),
                Err(_) if old => return Err(Fail::Lost),
                // Nothing was locked with it yet, so a new one does no harm.
                Err(_) => log::warn!("the file with the key is broken, so it is made anew"),
            }
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Fail::Shut(e.to_string())),
        Err(_) if old => return Err(Fail::Lost),
        Err(_) => {}
    }
    let k: Zeroizing<[u8; 32]> = Zeroizing::new(warble_crypto::random());
    // It only gets its name once all of it is there. On a full disk, half a key would keep Warble from ever starting.
    let half = dir.join(format!("{FILE}.new"));
    let write = || {
        use std::io::Write;
        std::fs::create_dir_all(dir)?;
        let _ = std::fs::remove_file(&half);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&half)?;
        f.write_all(&*k)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&half, &p)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&half);
        Fail::Shut(e.to_string())
    })?;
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
        // Half a key opens nothing. It only gives way to a new one while there is nothing that it was for.
        std::fs::write(dir.join(FILE), &a[..7]).unwrap();
        assert!(matches!(from_file(&dir, true), Err(Fail::Lost)));
        let b = from_file(&dir, false).unwrap();
        assert_ne!(a, b);
        assert_eq!(from_file(&dir, true).unwrap(), b);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
