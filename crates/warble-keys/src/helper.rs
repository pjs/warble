// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The talk key helper: setting it up, running it, and hearing from it.
//!
//! It lives in a folder that ordinary programs can't change, next to the shortcuts it watches. A scheduled task without
//! a schedule starts it, which is how Windows lets an ordinary program start something as administrator that an
//! administrator has allowed before. It writes to a pipe which shortcut went down or up, and never reads from it.

use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW, PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT, SetNamedPipeHandleState,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::combo::{Combo, Watch};
use crate::raw::Listener;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// The nightly builds have a helper of their own, because each one watches the shortcuts of one app.
const DEV: bool = matches!(option_env!("WARBLE_CHANNEL"), Some(c) if c.eq_ignore_ascii_case("dev"));
const FOLDER: &str = if DEV { "Warble Dev Talk Key" } else { "Warble Talk Key" };
const PROGRAM: &str = "warble-keys.exe";
const LIST: &str = "shortcuts.txt";
const TASK: &str = if DEV { "Warble Dev talk key" } else { "Warble talk key" };
/// Takes the helper away again. It is set up together with it, so that Windows doesn't have to ask a second time.
const LEAVE: &str = if DEV { "Warble Dev talk key removal" } else { "Warble talk key removal" };
/// Doesn't open a console window.
const NO_WINDOW: u32 = 0x0800_0000;
/// Sent every second, so that each side notices when the other one is gone.
const STILL_HERE: u8 = 0xff;

fn folder() -> Result<PathBuf, Error> {
    // SAFETY: the system hands out a string that ends with a zero, and it is given back.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
        let s = p.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0.cast()));
        Ok(PathBuf::from(s?).join(FOLDER))
    }
}

pub fn is_there() -> bool {
    folder().is_ok_and(|f| f.join(PROGRAM).exists() && f.join(LIST).exists())
}

/// The shortcuts the helper was set up with.
fn list() -> Result<Vec<Combo>, Error> {
    Ok(std::fs::read_to_string(folder()?.join(LIST))?.lines().map(Combo::read).collect())
}

/// Whether the helper watches just these.
pub fn watches(want: &[Combo]) -> bool {
    list().is_ok_and(|l| l == want)
}

fn write(c: &Combo) -> String {
    let m = [(c.ctrl, "Ctrl+"), (c.alt, "Alt+"), (c.shift, "Shift+")];
    m.iter().filter(|m| m.0).map(|m| m.1).collect::<String>() + &c.key
}

/// The pipe of whoever is signed in here.
fn pipe(user: &str) -> String {
    format!(r"\\.\pipe\warble-{}keys-{user}", if DEV { "dev-" } else { "" })
}

/// The id Windows gave this user.
pub fn user() -> Result<String, Error> {
    // SAFETY: the buffer is as large as the system asked for, and both the token and the string are given back.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut n = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut n);
        // Whole words, because the struct in it wants that.
        let mut buf = vec![0u64; (n as usize).div_ceil(8)];
        let r = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), n, &mut n);
        let _ = CloseHandle(token);
        r?;
        let sid = (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut s)?;
        let out = s.to_string();
        LocalFree(Some(HLOCAL(s.0.cast())));
        Ok(out?)
    }
}

// ---- what Warble does ----

/// Runs the helper that came with Warble as administrator. Windows asks about it.
fn as_admin(args: &str) -> Result<(), Error> {
    let exe = std::env::current_exe()?.with_file_name(PROGRAM);
    let (exe, args) = (HSTRING::from(exe.as_os_str()), HSTRING::from(args));
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings live until the call returns, and the process handle is closed.
    unsafe {
        ShellExecuteExW(&mut i)?;
        WaitForSingleObject(i.hProcess, INFINITE);
        let mut code = 1;
        let r = GetExitCodeProcess(i.hProcess, &mut code);
        let _ = CloseHandle(i.hProcess);
        r?;
        if code == 0 { Ok(()) } else { Err(format!("it ended with {code}").into()) }
    }
}

/// Puts the helper in place, or changes its shortcuts.
pub fn ask_to_install(want: &[Combo]) -> Result<(), Error> {
    // Written as numbers, so that no key can be mistaken for an end of a word.
    let hex = |c: &Combo| write(c).bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let all: Vec<String> = want.iter().map(|c| format!("x{}", hex(c))).collect();
    as_admin(&format!("install {} {}", user()?, all.join(" ")))
}

/// Takes the helper away. Windows only asks about it if the helper can't do that by itself.
pub fn ask_to_remove() -> Result<(), Error> {
    if schtasks(&["/run", "/tn", LEAVE]).is_ok() {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if !is_there() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    as_admin("remove")
}

/// What the helper tells.
pub enum Said {
    Key(usize, bool),
    /// It has nothing to tell, and says so every second.
    StillHere,
}

/// Hears from the helper until it is dropped.
pub struct Line(Arc<AtomicBool>);

impl Line {
    /// `lost` is called when the helper can't be reached.
    pub fn start(mut tell: impl FnMut(Said) + Send + 'static, lost: impl FnOnce() + Send + 'static) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let end = stop.clone();
        let run = move || {
            let mut down = std::collections::BTreeSet::new();
            let r = hear(&end, |what| {
                match what {
                    Said::Key(i, true) => _ = down.insert(i),
                    Said::Key(i, false) => _ = down.remove(&i),
                    Said::StillHere => {}
                }
                tell(what);
            });
            for i in down {
                tell(Said::Key(i, false));
            }
            if r.is_err() && !end.load(Ordering::Relaxed) {
                lost();
            }
        };
        std::thread::Builder::new().name("helper".into()).spawn(run).ok()?;
        Some(Self(stop))
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn hear(end: &AtomicBool, mut tell: impl FnMut(Said)) -> Result<(), Error> {
    let name = pipe(&user()?);
    let until = Instant::now() + Duration::from_secs(10);
    let mut asked: Option<Instant> = None;
    let mut pipe = loop {
        if end.load(Ordering::Relaxed) {
            return Ok(());
        }
        // One that ran for the last call notices only within a second that nobody listens any more. Until it is gone,
        // Windows doesn't start another one.
        if asked.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
            let run = Command::new("schtasks").args(["/run", "/tn", TASK]).creation_flags(NO_WINDOW).output()?;
            if !run.status.success() {
                return Err("Windows doesn't start it".into());
            }
            asked = Some(Instant::now());
        }
        match File::open(&name) {
            Ok(f) => break f,
            Err(e) if Instant::now() > until => return Err(e.into()),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let mut b = [0; 1];
    while !end.load(Ordering::Relaxed) {
        pipe.read_exact(&mut b)?;
        if end.load(Ordering::Relaxed) {
            break;
        }
        tell(match b[0] {
            STILL_HERE => Said::StillHere,
            b => Said::Key(usize::from(b >> 1), b & 1 != 0),
        });
    }
    Ok(())
}

// ---- what the helper does ----

pub fn main(args: &[String]) -> Result<(), Error> {
    match args {
        [what, user, keys @ ..] if what == "install" => install(user, keys),
        [what] if what == "remove" => remove(),
        [what] if what == "leave" => leave(),
        [what] if what == "run" => run(),
        _ => Err("This belongs to Warble, which starts it by itself.".into()),
    }
}

fn schtasks(args: &[&str]) -> Result<(), Error> {
    let r = Command::new("schtasks").args(args).creation_flags(NO_WINDOW).output()?;
    if r.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&r.stderr).trim().into()) }
}

/// A task that starts the helper. It has no schedule.
fn task(user: &str, exe: &str, to: &str, about: &str) -> String {
    let exe = exe.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>{about}</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="User">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="User">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{to}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

fn unhex(s: &str) -> Option<String> {
    let s = s.strip_prefix('x')?;
    let b: Option<Vec<u8>> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect();
    let text = String::from_utf8(b?).ok()?;
    (text.len() < 64 && !text.contains(char::is_control)).then_some(text)
}

fn install(user: &str, keys: &[String]) -> Result<(), Error> {
    if !user.starts_with("S-1-") || !user.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') || keys.len() > 8 {
        return Err("This isn't what Warble sends.".into());
    }
    let keys: Option<Vec<String>> = keys.iter().map(|k| unhex(k)).collect();
    let keys = keys.ok_or("This isn't what Warble sends.")?;
    // One that runs keeps its file from being replaced.
    let _ = schtasks(&["/end", "/tn", TASK]);
    let dir = folder()?;
    std::fs::create_dir_all(&dir)?;
    let exe = dir.join(PROGRAM);
    let from = std::env::current_exe()?;
    let until = Instant::now() + Duration::from_secs(5);
    while let Err(e) = std::fs::copy(&from, &exe) {
        if Instant::now() > until {
            return Err(e.into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::fs::write(dir.join(LIST), keys.join("\n"))?;
    let xml = dir.join("task.xml");
    let run = "Sees Warble's shortcuts in games that run as administrator. Warble starts it while you are in voice.";
    let leave = "Takes Warble's talk key helper away. Warble starts it when you remove the helper or uninstall Warble.";
    for (name, to, about) in [(LEAVE, "leave", leave), (TASK, "run", run)] {
        let text = task(user, &exe.display().to_string(), to, about);
        let wide: Vec<u8> = [0xfeffu16].into_iter().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        std::fs::write(&xml, wide)?;
        let r = schtasks(&["/create", "/f", "/tn", name, "/xml", &xml.display().to_string()]);
        let _ = std::fs::remove_file(&xml);
        r?;
    }
    Ok(())
}

/// Nothing starts the helper any more.
fn forget() {
    let _ = schtasks(&["/end", "/tn", TASK]);
    for name in [TASK, LEAVE] {
        let _ = schtasks(&["/delete", "/f", "/tn", name]);
    }
}

/// Takes the helper away from within. A program can't delete itself while it runs, so Windows does that at the next start
/// of the computer. It gets another name first, because the helper may have been set up again until then.
fn leave() -> Result<(), Error> {
    let exe = std::env::current_exe()?;
    let dir = folder()?;
    if exe.parent() != Some(&dir) {
        return Err("This isn't the helper that was set up.".into());
    }
    let at = std::time::UNIX_EPOCH.elapsed()?.as_millis();
    let old = dir.join(format!("old-{at}.exe"));
    std::fs::rename(&exe, &old)?;
    let _ = std::fs::remove_file(dir.join(LIST));
    for p in [&old, &dir] {
        let p = HSTRING::from(p.as_os_str());
        // SAFETY: the string lives until the call returns.
        unsafe { MoveFileExW(&p, None, MOVEFILE_DELAY_UNTIL_REBOOT)? };
    }
    // This comes last, because it is the only way back here without a question.
    forget();
    Ok(())
}

fn remove() -> Result<(), Error> {
    forget();
    let dir = folder()?;
    let until = Instant::now() + Duration::from_secs(5);
    while let Err(e) = std::fs::remove_dir_all(&dir) {
        if e.kind() == std::io::ErrorKind::NotFound {
            break;
        }
        if Instant::now() > until {
            return Err(e.into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Opens the pipe. Only this user may read it, and nobody may write to it.
fn open_pipe(user: &str) -> Result<File, Error> {
    let rules = HSTRING::from(format!("D:P(A;;FR;;;{user})(A;;FA;;;BA)(A;;FA;;;SY)"));
    let name = HSTRING::from(pipe(user));
    // SAFETY: the rules live until the pipe is made, and are given back. The handle belongs to the file from then on.
    unsafe {
        let mut d = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&rules, SDDL_REVISION_1, &mut d, None)?;
        let a = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: d.0,
            bInheritHandle: false.into(),
        };
        let h = CreateNamedPipeW(
            &name,
            PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            256,
            0,
            0,
            Some(&a),
        );
        let e = windows::core::Error::from_thread();
        LocalFree(Some(HLOCAL(d.0)));
        if h.is_invalid() {
            return Err(e.into());
        }
        // Waits for Warble, but not forever.
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            // 535 says that someone is connected already.
            match ConnectNamedPipe(h, None) {
                Err(e) if e.code().0 & 0xffff == 535 => break,
                _ if Instant::now() > until => {
                    let _ = CloseHandle(h);
                    return Err("Warble doesn't listen".into());
                }
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        let _ = SetNamedPipeHandleState(h, Some(&(PIPE_READMODE_BYTE | PIPE_WAIT)), None, None);
        Ok(File::from_raw_handle(h.0))
    }
}

/// Watches the shortcuts for as long as Warble listens.
fn run() -> Result<(), Error> {
    let want = list()?;
    let mut pipe = open_pipe(&user()?)?;
    let (tx, rx) = channel::<u8>();
    let (keys, mouse) = (want.iter().any(Combo::is_keyboard), want.iter().any(Combo::is_mouse));
    let mut w = Watch::default();
    w.set(want);
    let _listener = Listener::start(keys, mouse, move |name, down| {
        for (i, on) in w.key(name, down) {
            let _ = tx.send((i as u8) << 1 | u8::from(on));
        }
    })?;
    // From now on nothing is missed, so Warble doesn't have to listen any more.
    let _ = pipe.write_all(&[STILL_HERE]);
    loop {
        let b = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(b) => b,
            Err(RecvTimeoutError::Timeout) => STILL_HERE,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        if pipe.write_all(&[b]).is_err() {
            // Warble has closed, or nobody is in voice any more.
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_handed_over() {
        let c = Combo::read("Ctrl+Shift+M");
        assert_eq!(write(&c), "Ctrl+Shift+M");
        assert_eq!(unhex("x4d6f7573652034").as_deref(), Some("Mouse 4"));
        assert_eq!(unhex("x"), Some(String::new()));
        assert_eq!(unhex("x0a"), None);
        assert_eq!(unhex("4d"), None);
        assert!(install("somebody & more", &[]).is_err());
        // Only the one in its own folder takes anything away.
        assert!(leave().is_err() && std::env::current_exe().unwrap().exists());
        let t = task("S-1-5-21-1", r"C:\Program Files\Warble Talk Key\warble-keys.exe", "run", "about");
        assert!(
            t.contains("<Arguments>run</Arguments>")
                && t.contains("HighestAvailable")
                && t.contains("S-1-5-21-1")
                && !t.contains("Trigger")
        );
    }

    #[test]
    fn the_pipe_takes_one_reader() {
        let me = user().unwrap();
        assert!(me.starts_with("S-1-"), "{me}");
        let name = pipe(&me);
        let reader = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(10);
            let mut f = loop {
                match File::open(&name) {
                    Ok(f) => break f,
                    Err(e) => assert!(Instant::now() < until, "{e}"),
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            let mut b = [0; 2];
            f.read_exact(&mut b).unwrap();
            b
        });
        let mut p = open_pipe(&me).unwrap();
        p.write_all(&[STILL_HERE, 3]).unwrap();
        assert_eq!(reader.join().unwrap(), [STILL_HERE, 3]);
    }
}
