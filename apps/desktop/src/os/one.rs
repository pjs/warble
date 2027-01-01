// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Warble runs once. Opening it again brings up the window that is there, and hands over the link it was opened with.

use std::fs::{File, TryLockError};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
#[cfg(windows)]
use interprocess::local_socket::GenericNamespaced;
use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{Listener, ListenerOptions, Name, Stream};
use warble_ui::window::Waker;

use super::{News, tell};
use crate::live::Wake;

/// The longest link that makes sense.
const LONGEST: u64 = 16_384;

/// How long to wait for one that has the data but doesn't answer, because it is just starting or ending.
const PATIENCE: Duration = Duration::from_secs(10);

/// This one is about to end, so it takes nothing on any more. Whoever is opened now waits for the data instead.
static ENDING: AtomicBool = AtomicBool::new(false);

pub fn ending() {
    ENDING.store(true, Ordering::Relaxed);
}

pub struct One {
    door: Option<Listener>,
    /// Nobody else can use the same data for as long as this is open.
    _data: Option<File>,
}

/// What comes of being opened.
pub enum Start {
    First(One),
    /// Another one runs and knows about it.
    Second,
    /// Another one has the data, and doesn't answer.
    Stuck,
}

/// Where the one with this data can be reached, the best place first. Each data folder has places of its own.
#[cfg(windows)]
fn names(dir: &Path) -> Vec<Name<'static>> {
    // Pipes are shared by everyone at this computer, so the name has to be one that nobody else picks.
    let name = format!("warble-{}", mark(dir)).to_ns_name::<GenericNamespaced>();
    name.into_iter().collect()
}

#[cfg(unix)]
fn names(dir: &Path) -> Vec<Name<'static>> {
    // Some homes that are on another computer hold no sockets, and a socket's path can't be long. Both of these folders
    // are this user's alone.
    let own = if cfg!(target_os = "macos") {
        Some(std::env::temp_dir())
    } else {
        std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).filter(|d| d.is_absolute())
    };
    let other = own.map(|d| d.join(format!("warble-{}.sock", mark(dir))));
    let all = [Some(dir.join("open.sock")), other].into_iter().flatten();
    all.filter_map(|p| p.to_fs_name::<GenericFilePath>().map(Name::into_owned).ok()).collect()
}

fn mark(dir: &Path) -> String {
    warble_crypto::Hash::of("warble one", &[dir.to_string_lossy().as_bytes()]).short().to_string()
}

/// What the desktop gave to the program that it started, which lets it come to the front.
pub fn token() -> Option<String> {
    let t = std::env::var("XDG_ACTIVATION_TOKEN").or_else(|_| std::env::var("DESKTOP_STARTUP_ID")).ok()?;
    let fine = cfg!(target_os = "linux") && !t.is_empty() && t.len() < 1024 && !t.contains(char::is_control);
    fine.then_some(t)
}

/// Says something to the one that already runs. Returns whether there is one that answers.
pub fn hand_over(dir: &Path, what: &str) -> bool {
    let Some(mut s) = names(dir).into_iter().find_map(|n| Stream::connect(n).ok()) else { return false };
    let what = what.replace(['\n', '\r', '\t'], "");
    let (tell, told) = std::sync::mpsc::channel();
    // One that is still starting, or that shows a question instead, doesn't answer until that is over.
    std::thread::spawn(move || {
        let said = writeln!(s, "{what}\t{}", token().unwrap_or_default());
        let mut answer = [0; 1];
        let _ = tell.send(said.is_ok() && s.read_exact(&mut answer).is_ok());
    });
    told.recv_timeout(PATIENCE).unwrap_or(false)
}

/// Whether this one gets the data for itself. Where files can't be locked, nobody is kept out.
fn lock(dir: &Path) -> Result<Option<File>, ()> {
    let f = match File::options().create(true).truncate(false).write(true).open(dir.join("lock")) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("the data can't be locked: {e}");
            return Ok(None);
        }
    };
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Err(()),
        Err(TryLockError::Error(e)) => {
            log::warn!("the data can't be locked: {e}");
            Ok(None)
        }
    }
}

/// Lets only this user in. One that runs as administrator also hears those that don't.
#[cfg(windows)]
fn for_this_user(o: ListenerOptions<'_>) -> std::io::Result<ListenerOptions<'_>> {
    use interprocess::os::windows::local_socket::ListenerOptionsExt;
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    let user = warble_keys::helper::user().map_err(std::io::Error::other)?;
    let who = format!("D:P(A;;GA;;;{user})(A;;GA;;;SY)S:(ML;;NW;;;ME)");
    let who = widestring::U16CString::from_str(who).map_err(std::io::Error::other)?;
    Ok(o.security_descriptor(SecurityDescriptor::deserialize(&who)?))
}

/// Is the first one, or hands the link to the one that already runs.
pub fn start(dir: &Path, link: &str) -> Start {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        // SAFETY: it only lets the other one come to the front.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    }
    let until = Instant::now() + PATIENCE;
    let data = loop {
        if hand_over(dir, link) {
            return Start::Second;
        }
        match lock(dir) {
            Ok(f) => break f,
            Err(()) if Instant::now() > until => return Start::Stuck,
            Err(()) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    // What is left of one that crashed is no hindrance.
    let open = |n| {
        let o = ListenerOptions::new().name(n).try_overwrite(true);
        #[cfg(windows)]
        let o = for_this_user(o)?;
        o.create_sync()
    };
    let door = names(dir).into_iter().find_map(|n| {
        open(n).inspect_err(|e: &std::io::Error| log::warn!("a second Warble won't find this one here: {e}")).ok()
    });
    Start::First(One { door, _data: data })
}

impl One {
    /// Listens for others that are opened from now on.
    pub fn listen(self, wake: Waker<Wake>) {
        let _ = std::thread::Builder::new().name("one".into()).spawn(move || {
            let Some(door) = &self.door else {
                // The data stays locked until the end.
                std::mem::forget(self);
                return;
            };
            for s in door.incoming().flatten() {
                if ENDING.load(Ordering::Relaxed) {
                    // No answer tells them to wait.
                    continue;
                }
                let mut r = BufReader::new(s);
                let mut line = String::new();
                if (&mut r).take(LONGEST).read_line(&mut line).is_ok() {
                    let (what, _token) = line.split_once('\t').unwrap_or((&line, ""));
                    if what.trim() == "quit" {
                        ending();
                    }
                    let _ = r.get_mut().write_all(b"!");
                    #[cfg(target_os = "linux")]
                    if !_token.trim().is_empty() {
                        tell(&wake, News::Token(_token.trim().to_owned()));
                    }
                    tell(
                        &wake,
                        match what.trim() {
                            "talk on" => News::Talk(Some(true)),
                            "talk off" => News::Talk(Some(false)),
                            "talk toggle" => News::Talk(None),
                            "quit" => News::End,
                            l => News::Link(l.to_owned()),
                        },
                    );
                }
            }
        });
    }
}

/// The system asks before it shuts down, so there is time to tell the others that this device goes away.
#[cfg(unix)]
pub fn end_in_order(wake: Waker<Wake>) {
    use tokio::signal::unix::{SignalKind, signal};
    let _ = std::thread::Builder::new().name("end".into()).spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_io().build() else { return };
        rt.block_on(async {
            let (Ok(mut asked), Ok(mut key)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt()))
            else {
                return;
            };
            for again in [false, true] {
                tokio::select! {
                    _ = asked.recv() => {}
                    _ = key.recv() => {}
                }
                if again {
                    // Whoever asks twice doesn't want to wait.
                    std::process::exit(1);
                }
                ending();
                tell(&wake, News::End);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_one_steps_back() {
        let dir = std::env::temp_dir().join(format!("warble-one-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = |link: &str| if let Start::First(o) = start(&dir, link) { Some(o) } else { None };
        let one = first("").unwrap();
        let heard = std::thread::spawn(move || {
            let one = one;
            let s = one.door.as_ref().unwrap().accept().unwrap();
            let mut r = BufReader::new(s);
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            r.get_mut().write_all(b"!").unwrap();
            l
        });
        assert!(matches!(start(&dir, "warble://room/abcdefgh"), Start::Second));
        assert!(heard.join().unwrap().starts_with("warble://room/abcdefgh\t"));
        // It is gone now, so the next one is the first again.
        let mut one = first("").unwrap();
        // It doesn't answer any more, but it is still there.
        one.door = None;
        assert!(matches!(start(&dir, ""), Start::Stuck));
        drop(one);
        assert!(first("").is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Some homes on another computer hold no sockets, and neither does a folder with a long path.
    #[cfg(unix)]
    #[test]
    fn a_folder_without_sockets() {
        if cfg!(target_os = "linux") && std::env::var_os("XDG_RUNTIME_DIR").is_none_or(|d| !Path::new(&d).is_dir()) {
            return;
        }
        let top = std::env::temp_dir().join(format!("warble-far-{}", std::process::id()));
        let dir = top.join("a".repeat(120));
        std::fs::create_dir_all(&dir).unwrap();
        let Start::First(one) = start(&dir, "") else { panic!("there is no other one") };
        assert!(one.door.is_some());
        let heard = std::thread::spawn(move || {
            let mut r = BufReader::new(one.door.as_ref().unwrap().accept().unwrap());
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            r.get_mut().write_all(b"!").unwrap();
            l
        });
        assert!(hand_over(&dir, "quit"));
        assert!(heard.join().unwrap().starts_with("quit\t"));
        std::fs::remove_dir_all(&top).unwrap();
    }
}
