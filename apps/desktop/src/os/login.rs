// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Starting together with the computer, and opening Warble's own links.

use std::path::PathBuf;
use std::sync::OnceLock;

/// Tells a start with the computer from one by hand. The window stays closed then.
pub const QUIET: &str = "--quiet";

/// The program to start. An `AppImage` runs from a temporary place, so its own file is what counts. It is asked for once,
/// as Warble starts, because the system gives another name for a program that was replaced since, as by an update.
pub fn exe() -> Option<PathBuf> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| image().or_else(|| std::env::current_exe().ok())).clone()
}

/// The `AppImage` that this copy runs from, if it does. What another `AppImage` has started knows the name of that one, so
/// this program has to be inside of it.
pub fn image() -> Option<PathBuf> {
    let var = |n| std::env::var_os(n).filter(|v| cfg!(target_os = "linux") && !v.is_empty()).map(PathBuf::from);
    let (image, inside) = (var("APPIMAGE")?, var("APPDIR")?.canonicalize().ok()?);
    std::env::current_exe().ok()?.starts_with(inside).then_some(image)
}

/// Whether macOS runs a copy of the app from a temporary place, because it was opened where it was downloaded. That place is
/// gone after a restart, so nothing may lead there, and nothing can be replaced there.
pub fn is_in_passing() -> bool {
    cfg!(target_os = "macos") && exe().is_some_and(|e| e.components().any(|c| c.as_os_str() == "AppTranslocation"))
}

/// Whether the app runs from where it was built, or from a folder that a test made. Then it leaves the system alone.
fn is_trial() -> bool {
    std::env::var_os("WARBLE_DIR").is_some()
}

#[cfg(target_os = "windows")]
pub use sys::{drop_value, flush, release, write};

#[cfg(target_os = "windows")]
mod sys {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegFlushKey,
        RegGetValueW, RegSetKeyValueW,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    use super::{QUIET, exe};
    use crate::os::{APP_ID, NAME, SCHEME};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub fn write(key: &str, name: Option<&str>, value: &str) {
        let v: Vec<u16> = value.encode_utf16().chain([0]).collect();
        let (key, name) = (HSTRING::from(key), name.map(HSTRING::from));
        let name = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
        // SAFETY: the buffers live until the call returns, and the size counts their bytes.
        let r = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, &key, name, REG_SZ.0, Some(v.as_ptr().cast()), (v.len() * 2) as u32)
        };
        if r != ERROR_SUCCESS {
            log::warn!("the registry can't be written: {r:?}");
        }
    }

    /// Puts what was written on the disk now. Windows would do it some seconds later, which is too late if the computer
    /// goes off before.
    pub fn flush() {
        // SAFETY: this key is always open.
        let _ = unsafe { RegFlushKey(HKEY_CURRENT_USER) };
    }

    /// The half year that this Windows is from, such as `25H2`.
    pub fn release() -> String {
        let mut v = [0u16; 16];
        let mut size = size_of_val(&v) as u32;
        // SAFETY: the buffer lives until the call returns, and the size counts its bytes.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
                w!("DisplayVersion"),
                RRF_RT_REG_SZ,
                None,
                Some(v.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        let end = v.iter().position(|c| *c == 0).unwrap_or(v.len());
        if r == ERROR_SUCCESS { String::from_utf16_lossy(&v[..end]) } else { String::new() }
    }

    pub fn is_on() -> bool {
        let (key, name) = (HSTRING::from(RUN), HSTRING::from(NAME));
        // SAFETY: it only asks whether the value is there.
        unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
    }

    fn entry() -> Option<String> {
        Some(format!("\"{}\" {QUIET}", exe()?.display()))
    }

    pub fn is_right() -> bool {
        entry().is_none_or(|e| read(RUN, Some(NAME)) == e)
    }

    pub fn set(on: bool) {
        if on {
            if let Some(e) = entry() {
                write(RUN, Some(NAME), &e);
            }
        } else {
            drop_value(RUN, NAME);
        }
    }

    pub fn drop_value(key: &str, name: &str) {
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        // SAFETY: both strings live until the call returns.
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name) };
    }

    /// A text in the part of the registry that belongs to this user, or nothing if there is none.
    fn read(key: &str, name: Option<&str>) -> String {
        let mut v = [0u16; 1024];
        let mut size = size_of_val(&v) as u32;
        let (key, name) = (HSTRING::from(key), name.map(HSTRING::from));
        let name = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
        let to = Some(v.as_mut_ptr().cast());
        // SAFETY: the buffers live until the call returns, and the size counts their bytes.
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, name, RRF_RT_REG_SZ, None, to, Some(&mut size)) };
        let end = v.iter().position(|c| *c == 0).unwrap_or(v.len());
        if r == ERROR_SUCCESS { String::from_utf16_lossy(&v[..end]) } else { String::new() }
    }

    /// Takes back what [`set`] and [`links`] wrote, before this copy is uninstalled. What belongs to another one stays.
    pub fn forget() {
        let Some(e) = exe().map(|e| e.display().to_string().to_lowercase()) else { return };
        let ours = |v: String| v.to_lowercase().contains(&e);
        if ours(read(RUN, Some(NAME))) {
            set(false);
        }
        let k = format!(r"Software\Classes\{SCHEME}");
        if ours(read(&format!(r"{k}\shell\open\command"), None)) {
            for k in [k, format!(r"Software\Classes\AppUserModelId\{}", crate::os::APP_ID)] {
                // SAFETY: the string lives until the call returns.
                let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(k)) };
            }
        }
    }

    pub fn links() {
        let Some(e) = exe() else { return };
        let k = &format!(r"Software\Classes\{SCHEME}");
        write(k, None, &format!("URL:{NAME}"));
        write(k, Some("URL Protocol"), "");
        write(&format!(r"{k}\DefaultIcon"), None, &format!("\"{}\",0", e.display()));
        write(&format!(r"{k}\shell\open\command"), None, &format!("\"{}\" \"%1\"", e.display()));
        // Notifications go by this name, and show it.
        let id = format!(r"Software\Classes\AppUserModelId\{}", crate::os::APP_ID);
        write(&id, Some("DisplayName"), NAME);
        // Windows shows it 16 points wide, and a large picture made that small can't be made out any more.
        let icon = crate::os::data_dir().join("small.png");
        if !icon.exists() {
            let _ = std::fs::write(&icon, crate::os::SMALL_ICON);
            let _ = std::fs::remove_file(icon.with_file_name("warble.png"));
        }
        write(&id, Some("IconUri"), &icon.display().to_string());
        last_log();
    }

    const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

    /// What the installer writes down while it uninstalls Warble would stay for good. In Warble's folder, it goes with that.
    /// Each update sets these entries anew.
    fn last_log() {
        let Some(root) = crate::os::rescue::root() else { return };
        let key = format!(r"{UNINSTALL}\{APP_ID}");
        for name in ["UninstallString", "QuietUninstallString"] {
            if let Some(line) = super::with_log(&read(&key, Some(name)), &root.display().to_string()) {
                write(&key, Some(name), &line);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::io::ErrorKind;
    use std::path::PathBuf;

    use super::{QUIET, exe};
    use crate::os::{APP_ID, home};

    fn file() -> PathBuf {
        home().join("Library/LaunchAgents").join(format!("{APP_ID}.plist"))
    }

    pub fn is_on() -> bool {
        file().exists()
    }

    fn entry() -> Option<String> {
        let e = exe()?.display().to_string().replace('&', "&amp;").replace('<', "&lt;");
        Some(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{APP_ID}</string>
<key>ProgramArguments</key><array><string>{e}</string><string>{QUIET}</string></array>
<key>RunAtLoad</key><true/>
<key>LimitLoadToSessionType</key><string>Aqua</string>
</dict></plist>
"#
        ))
    }

    pub fn is_right() -> bool {
        entry().is_none_or(|e| std::fs::read_to_string(file()).is_ok_and(|t| t == e))
    }

    pub fn set(on: bool) {
        let r = if on {
            let Some(text) = entry() else { return };
            std::fs::create_dir_all(home().join("Library/LaunchAgents")).and_then(|()| std::fs::write(file(), text))
        } else {
            std::fs::remove_file(file())
        };
        // Nothing to take away is fine, too.
        if let Err(e) = r.or_else(|e| if e.kind() == ErrorKind::NotFound && !on { Ok(()) } else { Err(e) }) {
            log::warn!("starting with the computer can't be changed: {e}");
        }
    }

    /// The app's own `Info.plist` names the links it opens.
    pub fn links() {}
}

#[cfg(all(unix, not(target_os = "macos")))]
mod sys {
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};

    use super::{QUIET, exe, image};
    use crate::os::{APP_ID, NAME, SCHEME, home};

    fn config() -> PathBuf {
        let d = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|d| d.is_absolute());
        d.unwrap_or_else(|| home().join(".config"))
    }

    fn file() -> PathBuf {
        config().join("autostart").join(format!("{APP_ID}.desktop"))
    }

    /// The command that starts this program, written the way desktop files want it: once for the quotes, and once more for
    /// the file.
    pub fn command(p: &Path) -> String {
        let s = p.display().to_string();
        let mut out = String::new();
        for c in s.chars() {
            match c {
                '\\' => out += r"\\\\",
                '"' | '$' | '`' => out.extend([r"\\", c.encode_utf8(&mut [0; 4])]),
                '%' => out += "%%",
                c => out.push(c),
            }
        }
        // GNOME and systemd look for the program before they make one of two, so that one can't be the first word.
        format!("{}\"{out}\"", if s.contains('%') { "env " } else { "" })
    }

    /// Desktops leave out what is gone, such as after someone has deleted an `AppImage`.
    fn entry(program: &Path, args: &str, more: &str) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName={NAME}\nExec={} {args}\n{TRY}{}\nIcon={SCHEME}\nTerminal=false\n{more}",
            command(program),
            program.display().to_string().replace('\\', r"\\"),
        )
    }

    /// Names the program that has to be there.
    const TRY: &str = "TryExec=";

    /// The program that such a file is for, if that is gone.
    pub fn gone(entry: &str) -> Option<PathBuf> {
        let p = PathBuf::from(entry.lines().find_map(|l| l.strip_prefix(TRY))?.replace(r"\\", r"\"));
        (p.is_absolute() && !p.exists()).then_some(p)
    }

    /// Some desktops leave the file there and only write into it that it is off.
    pub fn is_on() -> bool {
        std::fs::read_to_string(file()).is_ok_and(|t| !is_off(&t))
    }

    pub fn is_off(entry: &str) -> bool {
        let is = |l: &str, name: &str, value: &str| {
            l.split_once('=').is_some_and(|(n, v)| n.trim() == name && v.trim().eq_ignore_ascii_case(value))
        };
        entry.lines().any(|l| is(l, "Hidden", "true") || is(l, "X-GNOME-Autostart-enabled", "false"))
    }

    /// The desktop may have added something of its own, so only what it starts counts.
    pub fn is_right() -> bool {
        let Some(e) = exe() else { return true };
        let line = format!("Exec={} {QUIET}", command(&e));
        std::fs::read_to_string(file()).is_ok_and(|t| t.lines().any(|l| l == line))
    }

    pub fn set(on: bool) {
        let r = if on {
            let Some(e) = exe() else { return };
            std::fs::create_dir_all(config().join("autostart"))
                .and_then(|()| std::fs::write(file(), entry(&e, QUIET, "")))
        } else {
            std::fs::remove_file(file())
        };
        // Nothing to take away is fine, too.
        if let Err(e) = r.or_else(|e| if e.kind() == ErrorKind::NotFound && !on { Ok(()) } else { Err(e) }) {
            log::warn!("starting with the computer can't be changed: {e}");
        }
    }

    /// A package brings its own desktop file. An `AppImage` has none, so it makes one that opens Warble's links.
    pub fn links() {
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|d| d.is_absolute());
        let data = data.unwrap_or_else(|| home().join(".local/share"));
        let more = format!(
            "Comment=Voice and text chat for groups\nCategories=Network;InstantMessaging;AudioVideo;\n\
             MimeType=x-scheme-handler/{SCHEME};\nStartupNotify=true\nStartupWMClass={SCHEME}\n"
        );
        let (apps, icons) = (data.join("applications"), data.join("icons/hicolor/256x256/apps"));
        let (to, icon) = (apps.join(format!("{APP_ID}.desktop")), icons.join(format!("{SCHEME}.png")));
        let refresh = || {
            let _ = std::process::Command::new("update-desktop-database").arg(&apps).status();
        };
        let Some(e) = image() else {
            // One that an `AppImage` has left would hide the one of the package.
            if std::fs::read_to_string(&to).is_ok_and(|t| gone(&t).is_some()) {
                let _ = std::fs::remove_file(&to);
                let _ = std::fs::remove_file(&icon);
                refresh();
            }
            return;
        };
        let text = entry(&e, "%u", &more);
        if std::fs::read_to_string(&to).is_ok_and(|t| t == text) {
            return;
        }
        let r = std::fs::create_dir_all(&apps)
            .and_then(|()| std::fs::create_dir_all(&icons))
            .and_then(|()| std::fs::write(&icon, crate::os::ICON))
            .and_then(|()| std::fs::write(&to, text));
        match r {
            Ok(()) => refresh(),
            Err(e) => log::warn!("Warble's links can't be opened from other programs: {e}"),
        }
    }
}

pub fn is_on() -> bool {
    is_trial() || sys::is_on()
}

pub fn set(on: bool) {
    if !is_trial() && !(on && is_in_passing()) {
        sys::set(on);
    }
}

/// Whether what starts with the computer is this copy, and where it is now. It may have been moved since.
pub fn is_right() -> bool {
    is_trial() || sys::is_right()
}

/// The line that uninstalls Warble, with a place for its log. Nothing if it has one, or isn't what the installer wrote.
#[cfg(any(windows, test))]
fn with_log(line: &str, root: &str) -> Option<String> {
    let own = format!("\"{root}\\Update.exe\" --uninstall");
    let plain = line.eq_ignore_ascii_case(&own) || line.eq_ignore_ascii_case(&format!("{own} --silent"));
    plain.then(|| format!("{line} --log \"{root}\\uninstall.log\""))
}

/// The installer keeps a log for each program, and one for when it doesn't know which. That one and the folder are only
/// Warble's if no other program has a log there.
#[cfg(any(windows, test))]
fn drop_logs(dir: &std::path::Path) {
    let _ = std::fs::remove_file(dir.join(format!("velopack_{}.log", super::APP_ID)));
    let others = std::fs::read_dir(dir).into_iter().flatten().flatten();
    if others.map(|f| f.file_name()).all(|n| n == "velopack.log") {
        let _ = std::fs::remove_file(dir.join("velopack.log"));
        let _ = std::fs::remove_dir(dir);
    }
}

/// Leaves nothing behind that leads to a program that is gone. What people said and who they are stays where it is.
#[cfg(target_os = "windows")]
pub fn before_uninstall(dir: &std::path::Path) {
    sys::forget();
    if let Some(d) = std::env::var_os("LOCALAPPDATA") {
        drop_logs(&std::path::Path::new(&d).join("velopack"));
    }
    // If Warble is installed again, nobody has taken it out of the programs that start with the computer.
    let mut kept = crate::live::prefs::Kept::load(dir);
    if std::mem::take(&mut kept.starts) {
        kept.save(dir);
    }
    // It takes itself away. One of an older version can't, so Windows asks about that. Warble goes either way.
    if warble_keys::helper::is_there()
        && let Err(e) = warble_keys::helper::ask_to_remove()
    {
        log::warn!("the talk key helper stays: {e}");
    }
}

/// Lets other programs open Warble's links with Warble. This runs as Warble starts, so it also asks what was started.
pub fn links() {
    exe();
    if !is_trial() {
        sys::links();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_last_log_goes_with_the_program() {
        use super::with_log;
        let root = r"C:\Users\Ana B\AppData\Local\io.github.pjs.warble";
        let plain = format!(r#""{root}\Update.exe" --uninstall"#);
        let log = format!(r#" --log "{root}\uninstall.log""#);
        assert_eq!(with_log(&plain, root), Some(format!("{plain}{log}")));
        assert_eq!(with_log(&format!("{plain} --silent"), root), Some(format!("{plain} --silent{log}")));
        // Once is enough, and what someone else wrote stays.
        for other in [format!("{plain}{log}"), String::new(), format!("{plain} --more")] {
            assert_eq!(with_log(&other, root), None);
        }
        assert_eq!(with_log(&plain, r"D:\elsewhere"), None);
    }

    #[test]
    fn logs_of_other_programs_stay() {
        let dir = std::env::temp_dir().join(format!("warble-logs-{}", std::process::id()));
        let own = format!("velopack_{}.log", crate::os::APP_ID);
        let fill = |names: &[&str]| {
            std::fs::create_dir_all(&dir).unwrap();
            names.iter().for_each(|n| std::fs::write(dir.join(n), "").unwrap());
        };
        fill(&[&own, "velopack.log", "velopack_other.log"]);
        super::drop_logs(&dir);
        assert!(!dir.join(&own).exists());
        assert!(dir.join("velopack.log").exists() && dir.join("velopack_other.log").exists());
        std::fs::remove_dir_all(&dir).unwrap();
        fill(&[&own, "velopack.log"]);
        super::drop_logs(&dir);
        assert!(!dir.exists());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_desktop_may_turn_it_off_in_the_file() {
        use super::sys::is_off;
        let on = "[Desktop Entry]\nExec=\"/usr/bin/warble\" --quiet\nHidden=false\n";
        assert!(!is_off(on));
        assert!(is_off(&on.replace("false", "true")));
        assert!(is_off(&format!("{on}X-GNOME-Autostart-enabled = False\n")));
    }

    /// What GNOME makes of these was tried with `gio launch`, and of the others with `desktop-file-validate`.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn folders_with_odd_names() {
        use super::sys::command;
        for (path, is) in [
            ("/home/pat/Warble.AppImage", r#""/home/pat/Warble.AppImage""#),
            ("/home/pat/My Äpps/W.AppImage", r#""/home/pat/My Äpps/W.AppImage""#),
            ("/a$b`c\"d", r#""/a\\$b\\`c\\"d""#),
            ("/a\\b", r#""/a\\\\b""#),
            ("/My%20Apps/W", r#"env "/My%%20Apps/W""#),
        ] {
            assert_eq!(command(path.as_ref()), is);
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn what_a_deleted_one_left() {
        use super::sys::gone;
        let me = std::env::current_exe().unwrap();
        assert_eq!(gone(&format!("[Desktop Entry]\nTryExec={}\n", me.display())), None);
        assert_eq!(gone("Exec=\"/nowhere\\\\b\"\nTryExec=/nowhere\\\\b\n"), Some("/nowhere\\b".into()));
        assert_eq!(gone("Exec=warble %u\nTryExec=warble\n"), None, "somewhere in the search path");
        assert_eq!(gone("Exec=warble %u\n"), None, "someone wrote it by hand");
    }
}
