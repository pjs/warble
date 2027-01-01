// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What can be set, from the environment and from `warble.toml` in the data folder.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use zeroize::Zeroizing;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    code: Option<String>,
    name: Option<String>,
    bots: Option<PathBuf>,
    bot: Option<String>,
    port: Option<u16>,
}

pub struct Settings {
    pub code: Option<String>,
    pub name: String,
    pub bots: PathBuf,
    pub bot: Option<String>,
    pub data: PathBuf,
    /// The UDP port, for a router or a container that has to know it, or 0 for any.
    pub port: u16,
    /// What is wrong with the file.
    pub wrong: Vec<String>,
}

fn home() -> PathBuf {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name).map_or_else(|| ".".into(), PathBuf::from)
}

fn usual_data() -> PathBuf {
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA").map_or_else(home, PathBuf::from).join("Warble Headless");
    }
    if cfg!(target_os = "macos") {
        return home().join("Library/Application Support/Warble Headless");
    }
    let share = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    share.unwrap_or_else(|| home().join(".local/share")).join("warble-headless")
}

impl Settings {
    pub fn load() -> Self {
        // An empty setting is one that was left out, as in the forms of many home servers.
        let env = |n: &str| std::env::var(n).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let data = env("WARBLE_DATA").map_or_else(usual_data, PathBuf::from);
        let data = std::path::absolute(&data).unwrap_or(data);
        let (file, mut wrong) = read(&data.join("warble.toml"));
        let host = || {
            let n = gethostname::gethostname().to_string_lossy().into_owned();
            n.split('.').next().filter(|n| !n.is_empty() && *n != "localhost").unwrap_or("Server").to_owned()
        };
        let port = match env("WARBLE_PORT").map(|p| p.parse()) {
            Some(Err(_)) => {
                wrong.push("WARBLE_PORT has to be a number between 1 and 65535".into());
                0
            }
            Some(Ok(p)) => p,
            None => file.port.unwrap_or(0),
        };
        Self {
            code: env("WARBLE_CODE").or(file.code),
            name: env("WARBLE_NAME").or(file.name).unwrap_or_else(host),
            bots: env("WARBLE_BOTS")
                .map(PathBuf::from)
                .or(file.bots)
                .unwrap_or_else(|| warble_core::bots::usual_folder(&home())),
            bot: env("WARBLE_BOT").or(file.bot),
            data,
            port,
            wrong,
        }
    }
}

fn read(path: &Path) -> (File, Vec<String>) {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (File::default(), vec![]),
        Err(e) => (File::default(), vec![format!("{} can't be read: {e}", path.display())]),
        Ok(s) => match toml::from_str(&s) {
            Ok(f) => (f, vec![]),
            Err(e) => (File::default(), vec![format!("There is a mistake in {}: {}", path.display(), e.message())]),
        },
    }
}

/// Lets only this user read something.
pub fn hide(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

/// The key of the database. There is nobody here to unlock a password store, so it lies next to it.
pub fn key(data: &Path) -> io::Result<Zeroizing<[u8; 32]>> {
    let path = data.join("key");
    match std::fs::read_to_string(&path).map(Zeroizing::new) {
        Ok(s) => {
            let b = Zeroizing::new(data_encoding::HEXLOWER.decode(s.trim().as_bytes()).map_err(io::Error::other)?);
            let b: [u8; 32] = b[..].try_into().map_err(io::Error::other)?;
            Ok(Zeroizing::new(b))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => write_key(&path),
        Err(e) => Err(e),
    }
}

/// Puts another key in its place, for a database that begins anew. It returns the one that is there afterwards.
pub fn new_key(data: &Path) -> warble_core::NewKey {
    let data = data.to_owned();
    std::sync::Arc::new(move || {
        let temp = data.join("key.new");
        let _ = std::fs::remove_file(&temp);
        match write_key(&temp).and_then(|_| std::fs::rename(&temp, data.join("key"))) {
            Ok(()) => warble_core::settle(&data),
            Err(e) => crate::say(&format!("The old key stays, because a new one can't be written: {e}")),
        }
        // Whatever happened, the next start gets this one.
        if data.join("key").exists() { key(&data).ok().map(|k| *k) } else { None }
    })
}

fn write_key(path: &Path) -> io::Result<Zeroizing<[u8; 32]>> {
    let key = Zeroizing::new(warble_crypto::random::<32>());
    let mut f = std::fs::File::create_new(path)?;
    hide(path, 0o600);
    f.write_all(Zeroizing::new(data_encoding::HEXLOWER.encode(&key[..])).as_bytes())?;
    f.sync_all()?;
    Ok(key)
}

/// Holds the folder for as long as the file is open.
pub fn lock(data: &Path) -> Option<std::fs::File> {
    let f = std::fs::File::options().create(true).truncate(false).write(true).open(data.join("lock")).ok()?;
    fs4::FileExt::try_lock(&f).ok()?;
    Some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_its_key() {
        let dir = std::env::temp_dir().join(format!("warble-headless-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let k = key(&dir).unwrap();
        assert_eq!(k, key(&dir).unwrap());
        let new = new_key(&dir)().unwrap();
        assert!(new != *k && *key(&dir).unwrap() == new);
        std::fs::write(dir.join("key"), "abc").unwrap();
        assert!(key(&dir).is_err());
        let first = lock(&dir);
        assert!(first.is_some() && lock(&dir).is_none());
        std::fs::write(dir.join("warble.toml"), "code = \"x\"\nbot = \"dice\"\n").unwrap();
        let (f, wrong) = read(&dir.join("warble.toml"));
        assert_eq!((f.bot.as_deref(), wrong.len()), (Some("dice"), 0));
        std::fs::write(dir.join("warble.toml"), "cde = \"x\"\n").unwrap();
        assert_eq!(read(&dir.join("warble.toml")).1.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
