// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Starts the new version once, before it takes the place of this one.
//!
//! A version that can't run here at all is never put in place. Windows also takes some seconds to look at a program that
//! it hasn't seen yet, and with this it does most of that while nobody waits for it.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use velopack::bundle::load_bundle_from_file;
use warble_update::{Res, Version};
use windows::Win32::System::Diagnostics::Debug::{
    GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode, THREAD_ERROR_MODE,
};

use super::update::Trial;

/// Doesn't open a console window.
const NO_WINDOW: u32 = 0x0800_0000;
/// A bad program, one for another kind of computer, one that Windows takes for a virus, and one that a rule forbids.
const NEVER: [i32; 5] = [193, 216, 225, 1260, 4551];
/// What a program ends with by itself is small. This and what is larger comes from Windows, because the program crashed or
/// couldn't be loaded.
const CRASH: u32 = 0xC000_0000;
/// What a program of this kind ends with after a mistake that it noticed itself.
const PANIC: u32 = 101;

/// How long a new version may take to say which one it is. A virus scanner looks at it first, which can take a while.
const LONG: Duration = Duration::from_secs(60);

/// Tries the version in this package, which has been checked already. It only fails if this version doesn't fail the
/// same way. With `stop`, someone wants to restart now, and nothing is known.
pub fn of(package: &Path, v: &Version, stop: &AtomicBool) -> Option<Trial> {
    let t = unpacked(package, stop);
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    let t = match t {
        // It says that it is another one.
        Trial::Runs(r) if r != *v => Trial::Fails { answers: true },
        Trial::Fails { .. } => t,
        _ => return Some(t),
    };
    // In the same kind of folder, because a rule or a virus scanner may only allow programs where this one is.
    let this = in_folder(
        "own",
        |dir| {
            let exe = std::env::current_exe()?;
            std::fs::remove_dir(dir)?;
            super::rescue::copy_all(exe.parent().ok_or("this program has no folder")?, dir)?;
            Ok(dir.join(exe.file_name().ok_or("this program has no name")?))
        },
        package,
        stop,
    );
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    log::warn!("version {v} was tried: {t:?}, and this one: {this:?}");
    // If this one fails there as well, that says nothing about the new one.
    Some(if matches!(this, Trial::Fails { .. }) { Trial::Unclear } else { t })
}

fn unpacked(package: &Path, stop: &AtomicBool) -> Trial {
    let unpack = |dir: &Path| {
        let name = std::env::current_exe()?.file_name().ok_or("this program has no name")?.to_owned();
        // All of it, because a later version may need files that lie beside the program.
        load_bundle_from_file(package)?.extract_lib_contents_to_path(dir, |_| {})?;
        Ok(dir.join(&name))
    };
    in_folder("trial", unpack, package, stop)
}

/// Tries the program that `fill` puts into a new folder and names, and takes the folder away again.
fn in_folder(what: &str, fill: impl FnOnce(&Path) -> Res<PathBuf>, package: &Path, stop: &AtomicBool) -> Trial {
    // If Warble is ended in between, what is in this folder goes after a day. Another copy may be trying one, too. With
    // this ending, `rescue` never takes it for a whole version.
    let dir =
        package.with_file_name("VelopackTemp").join(format!("{what}-{}.{}", std::process::id(), super::rescue::HALF));
    let ready = || -> Res<_> {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let to = fill(&dir)?;
        if to.is_file() { Ok(to) } else { Err("the program has another name there".into()) }
    };
    let r = match ready() {
        Ok(to) => try_out(&to, LONG, stop),
        Err(e) => {
            log::info!("a version can't be tried: {e}");
            Trial::Unclear
        }
    };
    // A virus scanner may still look at it.
    for _ in 0..20 {
        if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    r
}

/// Asks a program for its version.
fn try_out(exe: &Path, most: Duration, stop: &AtomicBool) -> Trial {
    let mut c = Command::new(exe);
    c.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(NO_WINDOW);
    // Windows must not open a window about a program that crashes or lacks something. A program takes this over from the
    // one that starts it, but only what is set for the whole process.
    // SAFETY: this only changes what Windows does about errors.
    unsafe { SetErrorMode(THREAD_ERROR_MODE(GetErrorMode()) | SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    let child = c.spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            log::info!("{} can't be tried: {e}", exe.display());
            let never = e.raw_os_error().is_some_and(|n| NEVER.contains(&n));
            return if never { Trial::Fails { answers: false } } else { Trial::Unclear };
        }
    };
    let until = Instant::now() + most;
    let end = loop {
        match child.try_wait() {
            Ok(Some(end)) => break end,
            Ok(None) if Instant::now() < until && !stop.load(Ordering::Relaxed) => {
                std::thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                log::info!("{} took too long to say its version", exe.display());
                return Trial::Unclear;
            }
        }
    };
    let mut said = String::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(4096).read_to_string(&mut said);
    }
    match said.split_whitespace().find_map(|w| Version::parse(w).ok()) {
        Some(v) if end.success() => Trial::Runs(v),
        _ => {
            log::info!("{} ended with {end}", exe.display());
            Trial::Fails {
                answers: end.code().is_some_and(|c| c.cast_unsigned() < CRASH && c.cast_unsigned() != PANIC),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clear_failure_counts() {
        let other = Path::new(r"C:\Windows\System32\hostname.exe");
        let (long, go) = (Duration::from_secs(20), AtomicBool::new(false));
        // This one never names a version.
        assert_eq!(try_out(other, long, &go), Trial::Fails { answers: true });
        assert_eq!(try_out(other, Duration::ZERO, &go), Trial::Unclear);
        // Someone wants to restart now, so this isn't waited for.
        assert_eq!(of(other, &Version::new(1, 0, 0), &AtomicBool::new(true)), None);
        let dir = std::env::temp_dir().join(format!("warble-trial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.exe");
        assert_eq!(try_out(&bad, long, &go), Trial::Unclear);
        std::fs::write(&bad, "nothing that runs").unwrap();
        assert_eq!(try_out(&bad, long, &go), Trial::Fails { answers: false });
        assert_eq!(unpacked(&bad, &go), Trial::Unclear);
        let ends = |with: &str| {
            let fill = |to: &Path| {
                let to = to.join("end.cmd");
                std::fs::write(&to, format!("@exit {with}\r\n"))?;
                Ok(to)
            };
            in_folder("trial", fill, &bad, &go)
        };
        // An access violation, a panic, and an answer that isn't the expected one.
        assert_eq!(ends("-1073741819"), Trial::Fails { answers: false });
        assert_eq!(ends("101"), Trial::Fails { answers: false });
        assert_eq!(ends("2"), Trial::Fails { answers: true });
        assert_eq!(std::fs::read_dir(dir.join("VelopackTemp")).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
