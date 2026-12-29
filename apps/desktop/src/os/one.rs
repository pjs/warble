// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Warble runs once. Opening it again brings up the window that is there, and hands over the link it was opened with.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{GenericFilePath, GenericNamespaced, Listener, ListenerOptions, Name, Stream};
use warble_ui::window::Waker;

use super::{News, tell};
use crate::live::Wake;

/// The longest link that makes sense.
const LONGEST: u64 = 16_384;

pub struct One(Listener);

/// Each data folder has one of its own.
fn name(dir: &Path) -> std::io::Result<Name<'static>> {
    if cfg!(windows) {
        // Pipes are shared by everyone at this computer, so the name has to be one that nobody else picks.
        let of = warble_crypto::Hash::of("warble one", &[dir.to_string_lossy().as_bytes()]);
        format!("warble-{}", of.short()).to_ns_name::<GenericNamespaced>()
    } else {
        dir.join("open.sock").to_fs_name::<GenericFilePath>().map(Name::into_owned)
    }
}

/// What the desktop gave to the program that it started, which lets it come to the front.
pub fn token() -> Option<String> {
    let t = std::env::var("XDG_ACTIVATION_TOKEN").or_else(|_| std::env::var("DESKTOP_STARTUP_ID")).ok()?;
    let fine = cfg!(target_os = "linux") && !t.is_empty() && t.len() < 1024 && !t.contains(char::is_control);
    fine.then_some(t)
}

/// Says something to the one that already runs. Returns whether there is one.
pub fn hand_over(dir: &Path, what: &str) -> bool {
    let Some(mut s) = name(dir).ok().and_then(|n| Stream::connect(n).ok()) else { return false };
    let what = what.replace(['\n', '\r', '\t'], "");
    if writeln!(s, "{what}\t{}", token().unwrap_or_default()).is_err() {
        return false;
    }
    let mut answer = [0; 1];
    s.read_exact(&mut answer).is_ok()
}

/// Is the first one, or hands the link to the one that already runs.
pub fn start(dir: &Path, link: &str) -> Option<Option<One>> {
    let n = match name(dir) {
        Ok(n) => n,
        Err(e) => {
            log::warn!("a second Warble can't be told apart: {e}");
            return Some(None);
        }
    };
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        // SAFETY: it only lets the other one come to the front.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    }
    if hand_over(dir, link) {
        return None;
    }
    // What is left of one that crashed is no hindrance.
    match ListenerOptions::new().name(n).try_overwrite(true).create_sync() {
        Ok(l) => Some(Some(One(l))),
        Err(e) => {
            log::warn!("a second Warble won't find this one: {e}");
            Some(None)
        }
    }
}

impl One {
    /// Listens for others that are opened from now on.
    pub fn listen(self, wake: Waker<Wake>) {
        let _ = std::thread::Builder::new().name("one".into()).spawn(move || {
            for s in self.0.incoming().flatten() {
                let mut r = BufReader::new(s);
                let mut line = String::new();
                if (&mut r).take(LONGEST).read_line(&mut line).is_ok() {
                    let _ = r.get_mut().write_all(b"!");
                    let (what, _token) = line.split_once('\t').unwrap_or((&line, ""));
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
        let one = start(&dir, "").unwrap().unwrap();
        let heard = std::thread::spawn(move || {
            let s = one.0.accept().unwrap();
            let mut r = BufReader::new(s);
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            r.get_mut().write_all(b"!").unwrap();
            l
        });
        assert!(start(&dir, "warble://room/abcdefgh").is_none());
        assert!(heard.join().unwrap().starts_with("warble://room/abcdefgh\t"));
        // It is gone now, so the next one is the first again.
        assert!(start(&dir, "").unwrap().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
