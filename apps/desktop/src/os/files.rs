// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The system's own windows for choosing files, and opening files and folders with other programs.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::t;

pub type Chosen = Vec<PathBuf>;

/// What to choose.
#[derive(Clone, Debug)]
pub enum Want {
    Open { pictures: bool, many: bool },
    Backup,
    Save { name: String },
}

/// Lets someone choose. It waits for them, so it runs on a thread of its own. Also says whether there was a window for
/// it. Without one, a file to save goes to where downloads go.
pub fn choose(w: Want) -> (Chosen, bool) {
    #[cfg(target_os = "linux")]
    if !has_window() {
        log::warn!("there is neither a desktop portal nor zenity to choose files with");
        return match w {
            Want::Save { name } => (vec![free_name(&downloads(), &name)], false),
            _ => (vec![], false),
        };
    }
    (ask(w), true)
}

/// Whether something here shows a window for choosing files: the desktop's portal, or else zenity.
#[cfg(target_os = "linux")]
fn has_window() -> bool {
    let portal = || {
        let bus = zbus::blocking::Connection::session()?;
        let (to, at) = ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop");
        let what = ("org.freedesktop.portal.FileChooser", "version");
        bus.call_method(Some(to), at, Some("org.freedesktop.DBus.Properties"), "Get", &what)
    };
    let zenity = |p: std::ffi::OsString| std::env::split_paths(&p).any(|d| d.join("zenity").is_file());
    std::env::var_os("PATH").is_some_and(zenity) || portal().is_ok()
}

fn ask(w: Want) -> Chosen {
    let d = rfd::FileDialog::new();
    #[cfg(windows)]
    let d = match above::window() {
        Some(w) => d.set_parent(&w),
        None => d,
    };
    match w {
        Want::Open { pictures, many } => {
            let d = if pictures {
                let all: &[&str] = if many {
                    &["png", "jpg", "jpeg", "gif", "webp", "bmp", "mp4", "mov", "m4v", "mkv", "webm"]
                } else {
                    &["png", "jpg", "jpeg", "gif", "webp", "bmp"]
                };
                d.add_filter(if many { t!("Pictures and videos") } else { t!("Pictures") }, all)
            } else {
                d
            };
            if many { d.pick_files().unwrap_or_default() } else { d.pick_file().into_iter().collect() }
        }
        Want::Backup => d.add_filter(t!("Warble backup"), &["wbk"]).pick_file().into_iter().collect(),
        Want::Save { name } => d.set_directory(downloads()).set_file_name(name).save_file().into_iter().collect(),
    }
}

/// Windows puts a window for choosing files into a corner of the screen, unless it knows which window it belongs to.
#[cfg(windows)]
mod above {
    use raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    pub struct Window(Win32WindowHandle);

    /// The window of Warble's that is in front.
    pub fn window() -> Option<Window> {
        // SAFETY: both only look, and a window that is gone gives no process.
        let w = unsafe {
            let w = GetForegroundWindow();
            let mut id = 0;
            GetWindowThreadProcessId(w, Some(&mut id));
            (id == GetCurrentProcessId()).then_some(w)?
        };
        std::num::NonZeroIsize::new(w.0 as isize).map(|w| Window(Win32WindowHandle::new(w)))
    }

    impl HasWindowHandle for Window {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            // SAFETY: Windows checks the handle itself, so one that is gone does no harm.
            Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(self.0)) })
        }
    }

    impl HasDisplayHandle for Window {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            Ok(DisplayHandle::windows())
        }
    }
}

/// Runs something and doesn't wait for it, except to clear up after it.
fn run(c: &mut Command) {
    match c.spawn() {
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(e) => log::warn!("{} can't be started: {e}", c.get_program().to_string_lossy()),
    }
}

/// Opens a file with the program it belongs to. The caller has made sure that it is not a program itself.
pub fn open_file(p: &Path) {
    #[cfg(target_os = "windows")]
    shell("open", p);
    #[cfg(target_os = "macos")]
    run(Command::new("open").arg(p));
    #[cfg(all(unix, not(target_os = "macos")))]
    run(Command::new("xdg-open").arg(p));
}

pub fn open_folder(p: &Path) {
    #[cfg(target_os = "windows")]
    run(Command::new("explorer").arg(p));
    #[cfg(not(target_os = "windows"))]
    open_file(p);
}

/// Shows where a file is, without opening it.
pub fn show_file(p: &Path) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // Explorer wants the quotes in just this place.
        run(Command::new("explorer").raw_arg(format!("/select,\"{}\"", p.display())));
    }
    #[cfg(target_os = "macos")]
    run(Command::new("open").arg("-R").arg(p));
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let shown = (|| {
            let bus = zbus::blocking::Connection::session()?;
            let uri = format!("file://{}", percent(&p.to_string_lossy()));
            bus.call_method(
                Some("org.freedesktop.FileManager1"),
                "/org/freedesktop/FileManager1",
                Some("org.freedesktop.FileManager1"),
                "ShowItems",
                &(vec![uri], ""),
            )
        })();
        if let (Err(e), Some(dir)) = (shown, p.parent()) {
            log::debug!("no file manager shows files: {e}");
            open_folder(dir);
        }
    }
}

#[cfg(target_os = "windows")]
fn shell(verb: &str, p: &Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::HSTRING;
    // SAFETY: the strings live until the call returns.
    unsafe {
        ShellExecuteW(None, &HSTRING::from(verb), &HSTRING::from(p.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Opens the system's own settings for the mic or the screen.
pub fn open_settings(which: &str) {
    #[cfg(target_os = "windows")]
    let to = match which {
        "mic" => "ms-settings:privacy-microphone",
        "camera" => "ms-settings:privacy-webcam",
        _ => "ms-settings:privacy",
    };
    #[cfg(target_os = "macos")]
    let to = match which {
        "mic" => "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
        "camera" => "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera",
        "network" => "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork",
        "notes" if super::DEV => {
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=io.github.pjs.warble.dev"
        }
        "notes" => "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=io.github.pjs.warble",
        _ => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
    };
    #[cfg(target_os = "windows")]
    shell("open", Path::new(to));
    #[cfg(target_os = "macos")]
    run(Command::new("open").arg(to));
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // Every desktop has its own.
        let page = if which == "mic" { "sound" } else { "privacy" };
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        if desktop.contains("kde") {
            run(Command::new("systemsettings").arg(if which == "mic" { "kcm_pulseaudio" } else { "" }));
        } else {
            run(Command::new("gnome-control-center").arg(page));
        }
    }
}

/// Where files are written that another program is about to open. It is emptied at every start.
pub fn open_dir() -> PathBuf {
    super::data_dir().join("opened")
}

/// Takes away what was written only for others to read: opened files, and the faces next to notifications.
pub fn forget_opened() {
    let _ = std::fs::remove_dir_all(super::notes::faces());
    // Windows may refuse to delete what can't be written to.
    #[cfg(windows)]
    for d in std::fs::read_dir(open_dir()).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            if let Ok(m) = f.metadata() {
                let mut may = m.permissions();
                #[expect(clippy::permissions_set_readonly_false, reason = "on Windows that is only one mark")]
                may.set_readonly(false);
                let _ = std::fs::set_permissions(f.path(), may);
            }
        }
    }
    let _ = std::fs::remove_dir_all(open_dir());
}

pub fn downloads() -> PathBuf {
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Ok(o) = Command::new("xdg-user-dir").arg("DOWNLOAD").output() {
        let d = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
        if d.is_dir() && d != super::home() {
            return d;
        }
    }
    let d = super::home().join("Downloads");
    if d.is_dir() { d } else { super::home() }
}

/// A place for a file that doesn't write over another one.
pub fn free_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let of = Path::new(name);
    let stem = of.file_stem().unwrap_or_default().to_string_lossy();
    let end = of.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..).map(|n| dir.join(format!("{stem} ({n}){end}"))).find(|p| !p.exists()).unwrap_or(first)
}

/// A path the way people write it, with `~` for the home folder where that is usual.
pub fn nice(p: &Path) -> String {
    match p.strip_prefix(super::home()) {
        Ok(r) if !cfg!(target_os = "windows") => format!("~/{}", r.display()),
        _ => p.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let dir = std::env::temp_dir().join(format!("warble-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_name(&dir, "a.png"), dir.join("a.png"));
        std::fs::write(dir.join("a.png"), "").unwrap();
        assert_eq!(free_name(&dir, "a.png"), dir.join("a (2).png"));
        std::fs::write(dir.join("a (2).png"), "").unwrap();
        assert_eq!(free_name(&dir, "a.png"), dir.join("a (3).png"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(percent("/home/c/My map.png"), "/home/c/My%20map.png");
        if !cfg!(target_os = "windows") {
            assert_eq!(nice(&crate::os::home().join("Warble/bots")), "~/Warble/bots");
        }
    }
}
