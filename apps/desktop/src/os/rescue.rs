// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Brings Warble back if the computer went off in the middle of an update. On Windows the installer moves the folder of the
//! old version away and then the one of the new version in, and there is no way to do both in one step. In between,
//! there is no Warble to start. So before each update, a second name for this program is put beside that folder, and
//! Windows runs it once at the next sign-in. It is gone again as soon as any version starts.

use std::path::{Path, PathBuf};

const PROGRAM: &str = "Warble.exe";
/// The ending of a folder that isn't whole, or isn't to be used.
pub const HALF: &str = "copy";

/// Puts a whole version back if there is none. The old one comes first, because the files of the new one may not have
/// reached the disk. Returns what was moved.
pub fn put_back(root: &Path, old: &str) -> Option<PathBuf> {
    let current = root.join("current");
    if current.exists() {
        return None;
    }
    let about = |p: &Path| std::fs::read_to_string(p.join("sq.version")).ok();
    let mut all: Vec<(bool, PathBuf)> = std::fs::read_dir(root.join("packages").join("VelopackTemp"))
        .ok()?
        .flatten()
        .map(|f| f.path())
        .filter(|p| p.join(PROGRAM).is_file() && p.extension().is_none_or(|e| e != HALF))
        .filter_map(|p| Some((about(&p)?.contains(&format!("<version>{old}</version>")), p)))
        .collect();
    all.sort();
    let (_, from) = all.pop()?;
    std::fs::rename(&from, &current).or_else(|_| copied(&from, &current)).ok()?;
    Some(from)
}

/// The program that runs is another name for a file in that folder, and Windows may refuse to move a folder with a file
/// that is open. The copy gets its name once it is whole.
fn copied(from: &Path, to: &Path) -> std::io::Result<()> {
    let half = from.with_extension(HALF);
    let _ = std::fs::remove_dir_all(&half);
    copy_all(from, &half)?;
    std::fs::rename(&half, to)
}

/// Each file is on the disk when this ends.
pub fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir(to)?;
    for f in std::fs::read_dir(from)? {
        let f = f?;
        let to = to.join(f.file_name());
        if f.file_type()?.is_dir() {
            copy_all(&f.path(), &to)?;
        } else {
            std::fs::copy(f.path(), &to)?;
            std::fs::File::options().write(true).open(&to)?.sync_all()?;
        }
    }
    Ok(())
}

#[cfg(windows)]
pub use sys::{PUT_BACK, forget, is_there, prepare, root, run};

#[cfg(windows)]
mod sys {
    use std::path::{Path, PathBuf};

    use super::put_back;
    use crate::app::VERSION;
    use crate::os::NAME;
    use crate::os::login::{drop_value, exe, flush, write};

    /// Asks for it on the command line. The version that was there before the update comes after it.
    pub const PUT_BACK: &str = "--put-back";

    const ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
    const SECOND: &str = "put-back.exe";

    /// With this sign in front, Windows only takes the entry away after the program has ended. So there is another try if
    /// the computer goes off once more.
    fn name() -> String {
        format!("!{NAME} update")
    }

    fn second(root: &Path) -> PathBuf {
        root.join(SECOND)
    }

    /// The folder that holds the one of this version. It is only asked for in a copy that was installed.
    pub fn root() -> Option<PathBuf> {
        let current = exe()?.parent()?.to_owned();
        let root = current.parent()?.to_owned();
        (current.ends_with("current") && root.join("Update.exe").is_file()).then_some(root)
    }

    /// Right before the installer starts. An update also works without it.
    pub fn prepare() {
        let (Some(root), Some(exe)) = (root(), exe()) else { return };
        let to = second(&root);
        let _ = std::fs::remove_file(&to);
        // Another name for the same file takes no space and no time. One that Windows didn't let go of does as well.
        match std::fs::hard_link(exe, &to) {
            Err(e) if !to.is_file() => log::info!("nothing would bring Warble back if the update is cut off: {e}"),
            _ => {
                write(ONCE, Some(&name()), &format!("\"{}\" {PUT_BACK} {VERSION}", to.display()));
                flush();
            }
        }
    }

    /// Whether Windows may still bring a version back at the next sign-in.
    pub fn is_there() -> bool {
        root().is_some_and(|r| second(&r).exists())
    }

    /// A version has started, or is being uninstalled, so it isn't needed any more.
    pub fn forget() {
        // The entry may be there without the file.
        drop_value(ONCE, &name());
        let Some(to) = root().map(|r| second(&r)).filter(|p| p.exists()) else { return };
        let _ = std::fs::remove_file(to).inspect_err(|e| log::info!("what would have brought Warble back stays: {e}"));
    }

    /// What Windows runs at the next sign-in.
    pub fn run(old: &str) -> i32 {
        let done = std::env::current_exe().ok().and_then(|e| put_back(e.parent()?, old));
        i32::from(done.is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_version_comes_back() {
        let root = std::env::temp_dir().join(format!("warble-rescue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let temp = root.join("packages").join("VelopackTemp");
        let make = |at: &Path, version: &str, with_program: bool| {
            std::fs::create_dir_all(at).unwrap();
            std::fs::write(at.join("sq.version"), format!("<package><version>{version}</version></package>")).unwrap();
            if with_program {
                std::fs::write(at.join(PROGRAM), version).unwrap();
            }
        };
        let now = || std::fs::read_to_string(root.join("current").join(PROGRAM)).ok();
        assert!(put_back(&root, "1.0.0").is_none());
        make(&temp.join("tmp_b"), "1.0.0", true);
        make(&temp.join("tmp_c"), "1.1.0", true);
        make(&temp.join("tmp_d"), "1.0.0", false);
        make(&temp.join("tmp_e.copy"), "1.0.0", true);

        // Nothing happens as long as there is one.
        make(&root.join("current"), "1.1.0", true);
        assert!(put_back(&root, "1.0.0").is_none());
        std::fs::remove_dir_all(root.join("current")).unwrap();
        // The old one is known to be whole.
        assert!(put_back(&root, "1.0.0").is_some());
        assert_eq!(now().as_deref(), Some("1.0.0"));
        // So does a copy of it, if the folder can't be moved.
        std::fs::create_dir(root.join("current").join("more")).unwrap();
        std::fs::write(root.join("current").join("more").join("one"), "1").unwrap();
        copied(&root.join("current"), &root.join("other")).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("other").join("more").join("one")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(root.join("other").join(PROGRAM)).unwrap(), "1.0.0");
        assert!(root.join("other").join("sq.version").is_file());
        assert!(!root.join("current.copy").exists());
        // The new one is better than none.
        std::fs::remove_dir_all(root.join("current")).unwrap();
        assert!(put_back(&root, "1.0.0").is_some());
        assert_eq!(now().as_deref(), Some("1.1.0"));
        std::fs::remove_dir_all(root.join("current")).unwrap();
        assert!(put_back(&root, "1.0.0").is_none(), "half a version is no use");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
