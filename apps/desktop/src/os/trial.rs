// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Starts the new version once, before it takes the place of this one.
//!
//! A version that can't run here at all is never put in place. Windows also takes some seconds to look at a program that
//! it hasn't seen yet, and with this it does most of that while nobody waits for it.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use velopack::bundle::load_bundle_from_file;
use warble_update::{Res, Version};
use windows::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetThreadErrorMode, THREAD_ERROR_MODE,
};

use super::update::Trial;

/// Doesn't open a console window.
const NO_WINDOW: u32 = 0x0800_0000;
/// A bad program, one for another kind of computer, one that Windows takes for a virus, and one that a rule forbids.
const NEVER: [i32; 5] = [193, 216, 225, 1260, 4551];

/// How long a new version may take to say which one it is. A virus scanner looks at it first, which can take a while.
const LONG: Duration = Duration::from_secs(60);

/// Whether the version in this package, which has been checked already, runs here. Only a clear failure counts, and only if
/// this version can be tried the same way.
pub fn runs(package: &Path, v: &Version) -> bool {
    let wrong = |t: &Trial| matches!(t, Trial::Fails) || matches!(t, Trial::Runs(r) if r != v);
    let t = unpacked(package);
    if !wrong(&t) {
        return true;
    }
    let this = std::env::current_exe().map_or(Trial::Unclear, |e| try_out(&e, LONG));
    log::warn!("version {v} was tried: {t:?}, and this one: {this:?}");
    !matches!(this, Trial::Runs(_))
}

fn unpacked(package: &Path) -> Trial {
    // If Warble is ended in between, what is in this folder goes after a day. Another copy may be trying one, too.
    let dir = package.with_file_name("VelopackTemp").join(format!("trial-{}", std::process::id()));
    let unpack = || -> Res<_> {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let name = std::env::current_exe()?.file_name().ok_or("this program has no name")?.to_owned();
        let to = dir.join(&name);
        let of = format!("lib/app/{}", name.display());
        load_bundle_from_file(package)?.extract_zip_predicate_to_path(|n| n == of, &to)?;
        Ok(to)
    };
    let r = match unpack() {
        Ok(to) => try_out(&to, LONG),
        Err(e) => {
            log::info!("the new version can't be tried: {e}");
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
fn try_out(exe: &Path, most: Duration) -> Trial {
    let mut c = Command::new(exe);
    c.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(NO_WINDOW);
    let mut before = THREAD_ERROR_MODE::default();
    // Windows must not open a window about a program that crashes or lacks something. The program takes this over.
    let quiet = SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX;
    // SAFETY: this only changes what this thread does about errors, and it is put back.
    let _ = unsafe { SetThreadErrorMode(quiet, Some(&mut before)) };
    let child = c.spawn();
    // SAFETY: as above.
    let _ = unsafe { SetThreadErrorMode(before, None) };
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            log::info!("{} can't be tried: {e}", exe.display());
            let never = e.raw_os_error().is_some_and(|n| NEVER.contains(&n));
            return if never { Trial::Fails } else { Trial::Unclear };
        }
    };
    let until = Instant::now() + most;
    let end = loop {
        match child.try_wait() {
            Ok(Some(end)) => break end,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                log::info!("{} takes too long to say its version", exe.display());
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
            Trial::Fails
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clear_failure_counts() {
        let other = Path::new(r"C:\Windows\System32\hostname.exe");
        let long = Duration::from_secs(20);
        // This one never names a version.
        assert_eq!(try_out(other, long), Trial::Fails);
        assert_eq!(try_out(other, Duration::ZERO), Trial::Unclear);
        let dir = std::env::temp_dir().join(format!("warble-trial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.exe");
        assert_eq!(try_out(&bad, long), Trial::Unclear);
        std::fs::write(&bad, "nothing that runs").unwrap();
        assert_eq!(try_out(&bad, long), Trial::Fails);
        assert_eq!(unpacked(&bad), Trial::Unclear);
        assert_eq!(std::fs::read_dir(dir.join("VelopackTemp")).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
