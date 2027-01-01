// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The app's side: starts helpers, hands them files bit by bit, and ends the ones that take too long.

use std::io::{BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::wire::{Job, Say};
use crate::{Fail, Image, MOST_PIXELS, Source, What};

/// The most that a helper gets at a time.
const PIECE: u32 = 1 << 20;
/// How long a helper waits for more work.
const IDLE: Duration = Duration::from_secs(20);

/// A running helper.
pub(crate) struct Helper {
    to: Option<Box<dyn Write + Send>>,
    from: Box<dyn Read + Send>,
    pub kill: Arc<Kill>,
}

/// Ends a helper, from any thread.
pub(crate) struct Kill {
    due: Mutex<Option<Instant>>,
    #[cfg(unix)]
    child: Mutex<std::process::Child>,
    #[cfg(windows)]
    child: crate::host::box_::Child,
}

impl Kill {
    pub fn now(&self) {
        #[cfg(unix)]
        {
            let mut c = self.child.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = c.kill();
            let _ = c.wait();
        }
        #[cfg(windows)]
        self.child.end();
    }

    /// How it ended, for the log.
    fn how(&self) -> String {
        // It closes its end a moment before it is gone.
        std::thread::sleep(Duration::from_millis(20));
        #[cfg(unix)]
        let end = self.child.lock().unwrap_or_else(PoisonError::into_inner).try_wait().ok().flatten();
        #[cfg(windows)]
        let end = self.child.code().map(|c| format!("code {c:#x}"));
        end.map_or_else(String::new, |e| format!(": {e}"))
    }

    fn due(&self, at: Option<Instant>) {
        *self.due.lock().unwrap_or_else(PoisonError::into_inner) = at;
    }

    fn is_due(&self) -> bool {
        self.due.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|d| d <= Instant::now())
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // Closing its input lets it leave by itself, but nobody waits for that.
        self.to = None;
        self.kill.now();
    }
}

impl Helper {
    pub fn send(&mut self, j: &Job) -> Result<(), Fail> {
        j.send(self.to.as_mut().ok_or(Fail::Gone)?).map_err(|_| Fail::Gone)
    }

    /// The next thing the helper says. Its questions for more of the file are answered on the way.
    pub fn next(&mut self, of: &dyn Source) -> Result<Say, Fail> {
        loop {
            match Say::read(&mut self.from).map_err(|_| Fail::Gone)? {
                Say::Want { at, len } => {
                    let mut b = vec![0; len.min(PIECE) as usize];
                    let mut n = 0;
                    while n < b.len() {
                        match of.read_at(at.saturating_add(n as u64), &mut b[n..]) {
                            Ok(0) | Err(_) => break,
                            Ok(more) => n += more,
                        }
                    }
                    b.truncate(n);
                    self.send(&Job::Bytes(b))?;
                }
                Say::Fail(1) => return Err(Fail::Huge),
                Say::Fail(_) => return Err(Fail::Broken),
                other => return Ok(other),
            }
        }
    }
}

struct Inner {
    exe: PathBuf,
    args: Vec<String>,
    idle: Mutex<Vec<(Helper, Instant)>>,
    out: Mutex<Vec<Weak<Kill>>>,
    watched: Mutex<bool>,
}

/// Opens files from other people. Every call waits for its answer, so it belongs in a thread that has time.
#[derive(Clone)]
pub struct Opener(Arc<Inner>);

impl Opener {
    /// `exe` with these arguments has to end up in [`helper`](crate::helper).
    pub fn new(exe: PathBuf, args: Vec<String>) -> Self {
        Self(Arc::new(Inner { exe, args, idle: Mutex::default(), out: Mutex::default(), watched: Mutex::default() }))
    }

    pub(crate) fn start(&self) -> Result<Helper, Fail> {
        let gone = |e: std::io::Error| {
            tracing::warn!("the helper that opens files didn't start: {e}");
            Fail::Gone
        };
        #[cfg(unix)]
        let h = {
            use std::process::{Command, Stdio};
            let mut child = Command::new(&self.0.exe)
                .args(&self.0.args)
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(if cfg!(debug_assertions) { Stdio::inherit() } else { Stdio::null() })
                .spawn()
                .map_err(gone)?;
            let (Some(to), Some(from)) = (child.stdin.take(), child.stdout.take()) else { return Err(Fail::Gone) };
            Helper {
                to: Some(Box::new(BufWriter::new(to))),
                from: Box::new(BufReader::with_capacity(1 << 20, from)),
                kill: Arc::new(Kill { due: Mutex::new(None), child: Mutex::new(child) }),
            }
        };
        #[cfg(windows)]
        let h = {
            // Now and then, the system doesn't find the container that it has just made. A moment later, it does.
            let mut tries = 0;
            let (to, from, child) = loop {
                match box_::spawn(&self.0.exe, &self.0.args) {
                    Ok(h) => break h,
                    Err(e) if tries < 4 => {
                        tracing::debug!("the helper that opens files didn't start yet: {e}");
                        std::thread::sleep(Duration::from_millis(50 << (2 * tries)));
                        tries += 1;
                    }
                    Err(e) => return Err(gone(e.into())),
                }
            };
            Helper {
                to: Some(Box::new(BufWriter::new(to))),
                from: Box::new(BufReader::with_capacity(1 << 20, from)),
                kill: Arc::new(Kill { due: Mutex::new(None), child }),
            }
        };
        let mut out = self.0.out.lock().unwrap_or_else(PoisonError::into_inner);
        out.retain(|k| k.strong_count() > 0);
        out.push(Arc::downgrade(&h.kill));
        Ok(h)
    }

    /// Ends the helpers that take too long or have nothing to do.
    fn watch(&self) {
        let mut on = self.0.watched.lock().unwrap_or_else(PoisonError::into_inner);
        if std::mem::replace(&mut *on, true) {
            return;
        }
        let me = Arc::downgrade(&self.0);
        let _ = std::thread::Builder::new().name("helpers".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let Some(me) = me.upgrade() else { return };
                let due: Vec<_> = {
                    let out = me.out.lock().unwrap_or_else(PoisonError::into_inner);
                    out.iter().filter_map(Weak::upgrade).filter(|k| k.is_due()).collect()
                };
                due.iter().for_each(|k| k.now());
                me.idle.lock().unwrap_or_else(PoisonError::into_inner).retain(|(_, since)| since.elapsed() < IDLE);
                // With no helper left there is nothing to watch. The next one that starts is watched again.
                let mut on = me.watched.lock().unwrap_or_else(PoisonError::into_inner);
                let mut out = me.out.lock().unwrap_or_else(PoisonError::into_inner);
                out.retain(|k| k.strong_count() > 0);
                if out.is_empty() {
                    *on = false;
                    return;
                }
            }
        });
    }

    fn run(&self, of: &dyn Source, j: &Job, mut each: impl FnMut(Say)) -> Result<(), Fail> {
        let kept = self.0.idle.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let mut h = match kept {
            Some((h, _)) => h,
            None => self.start()?,
        };
        // Only once it is there, or the thread that watches could find nothing to do and end.
        self.watch();
        h.kill.due(Some(Instant::now() + Duration::from_secs(20)));
        h.send(j)?;
        let r = loop {
            match h.next(of) {
                Ok(Say::Done) => break Ok(()),
                Ok(s) => each(s),
                Err(Fail::Gone) => {
                    // Without this line, nobody could tell why pictures don't show on a computer where it never runs.
                    tracing::warn!("the helper that opens files ended before it was done{}", h.kill.how());
                    return Err(Fail::Gone);
                }
                Err(e) => break Err(e),
            }
        };
        h.kill.due(None);
        let mut idle = self.0.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.len() < 2 {
            idle.push((h, Instant::now()));
        }
        r
    }

    /// Opens a picture and makes it fit into this many pixels. A moving one gives all its frames. `huge` also opens
    /// one that has more pixels than usual, because someone asked for it.
    pub fn look(&self, of: &dyn Source, fit: (u32, u32), huge: bool) -> Result<Vec<Image>, Fail> {
        let most = if huge { MOST_PIXELS * 8 } else { MOST_PIXELS };
        let mut all = vec![];
        self.run(of, &Job::Look { size: of.size(), fit, most }, |s| {
            if let Say::Image { width, height, ms, rgba } = s {
                // It says how large the frames are, and it has to stick to what it was asked for.
                if width <= fit.0.max(1) && height <= fit.1.max(1) {
                    all.push(Image { width, height, ms, rgba });
                }
            }
        })?;
        if all.is_empty() { Err(Fail::Broken) } else { Ok(all) }
    }

    /// Cuts a picture to a small square, for a person, a room or an emoji. Gives a PNG.
    pub fn shrink(&self, of: &dyn Source, side: u32) -> Result<Vec<u8>, Fail> {
        let mut png = vec![];
        self.run(of, &Job::Shrink { size: of.size(), side }, |s| {
            if let Say::Small(b) = s {
                png = b;
            }
        })?;
        if png.is_empty() { Err(Fail::Broken) } else { Ok(png) }
    }

    /// Makes a picture small enough to go along with a message, in the shape that it has. Gives a JPEG.
    pub fn still(&self, of: &dyn Source, side: u32, most: usize) -> Result<Vec<u8>, Fail> {
        let mut out = vec![];
        self.run(of, &Job::Still { size: of.size(), side, most: most as u32 }, |s| {
            if let Say::Small(b) = s {
                out = b;
            }
        })?;
        if out.is_empty() || out.len() > most { Err(Fail::Broken) } else { Ok(out) }
    }

    /// Says what a file is.
    pub fn ask(&self, of: &dyn Source) -> Result<What, Fail> {
        let mut what = What::Other;
        self.run(of, &Job::Ask { size: of.size() }, |s| {
            if let Say::What { kind, width, height, more, still } = s {
                what = match kind {
                    1 => What::Picture { width, height, frames: more },
                    2 => What::Sound { ms: more },
                    3 => What::Clip { width, height, ms: more, still },
                    _ => What::Other,
                };
            }
        })?;
        Ok(what)
    }
}

/// Starts a process in an AppContainer without any capability, in a job that ends it together with Warble.
#[cfg(windows)]
mod box_ {
    use std::fs::File;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::Path;
    use std::sync::{Mutex, PoisonError};

    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HLOCAL, LocalFree, SetHandleInformation,
    };
    use windows::Win32::Security::Authorization as auth;
    use windows::Win32::Security::Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName};
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, FreeSid, NO_INHERITANCE, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
        SECURITY_CAPABILITIES,
    };
    use windows::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
    use windows::Win32::System::Diagnostics::Debug as dbg;
    use windows::Win32::System::JobObjects as job;
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::Threading as thr;
    use windows::core::{PCWSTR, PWSTR, Result, w};

    pub struct Child {
        process: HANDLE,
        job: HANDLE,
    }

    // SAFETY: handles may be used from any thread.
    unsafe impl Send for Child {}
    // SAFETY: as above.
    unsafe impl Sync for Child {}

    impl Child {
        /// How it ended, if it has.
        pub fn code(&self) -> Option<u32> {
            let mut code = 0;
            // SAFETY: the handle is open until this is dropped.
            unsafe { thr::GetExitCodeProcess(self.process, &mut code) }.ok()?;
            (code != 259).then_some(code)
        }

        pub fn end(&self) {
            // SAFETY: both handles are open until this is dropped.
            unsafe {
                let _ = thr::TerminateProcess(self.process, 1);
            }
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            // SAFETY: nobody uses them after this.
            unsafe {
                let _ = CloseHandle(self.process);
                let _ = CloseHandle(self.job);
            }
        }
    }

    /// Lets the container read the program itself. In a folder of the user it couldn't otherwise start.
    unsafe fn allow(exe: PCWSTR, sid: PSID) -> Result<()> {
        // SAFETY: the lists come from the system and are freed after use.
        unsafe {
            let (mut old, mut all) = (std::ptr::null_mut::<ACL>(), PSECURITY_DESCRIPTOR::default());
            let what = DACL_SECURITY_INFORMATION;
            let file = auth::SE_FILE_OBJECT;
            auth::GetNamedSecurityInfoW(exe, file, what, None, None, Some(&mut old), None, &mut all).ok()?;
            let more = auth::EXPLICIT_ACCESS_W {
                grfAccessPermissions: (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).0,
                grfAccessMode: auth::GRANT_ACCESS,
                grfInheritance: NO_INHERITANCE,
                Trustee: auth::TRUSTEE_W {
                    TrusteeForm: auth::TRUSTEE_IS_SID,
                    TrusteeType: auth::TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: PWSTR(sid.0.cast()),
                    ..Default::default()
                },
            };
            let mut new = std::ptr::null_mut();
            let r = auth::SetEntriesInAclW(Some(&[more]), Some(old), &mut new)
                .ok()
                .and_then(|()| auth::SetNamedSecurityInfoW(exe, file, what, None, None, Some(new), None).ok());
            let _ = LocalFree(Some(HLOCAL(new.cast())));
            let _ = LocalFree(Some(HLOCAL(all.0)));
            r
        }
    }

    /// Whether a helper has started. The first ones would get into each other's way while the container is made.
    static KNOWN: Mutex<bool> = Mutex::new(false);

    pub fn spawn(exe: &Path, args: &[String]) -> Result<(File, File, Child)> {
        let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        let path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
        let mut line: Vec<u16> = [u16::from(b'"')]
            .into_iter()
            .chain(exe.as_os_str().encode_wide())
            .chain("\" ".encode_utf16())
            .chain(args.join(" ").encode_utf16())
            .chain([0])
            .collect();
        // SAFETY: every structure says how large it is and lives until the process has started. What is opened here is
        // closed here, unless it is handed on.
        unsafe {
            // Should it not be able to start, that goes into the log and not into a box of the system.
            dbg::SetErrorMode(dbg::THREAD_ERROR_MODE(dbg::GetErrorMode()) | dbg::SEM_FAILCRITICALERRORS);
            let name = w!("io.github.pjs.warble.open");
            let sid = if *known {
                DeriveAppContainerSidFromAppContainerName(name)?
            } else {
                CreateAppContainerProfile(name, w!("Warble"), w!("Opens files for Warble"), None)
                    .or_else(|_| DeriveAppContainerSidFromAppContainerName(name))?
            };
            // Where everyone may read programs already, this isn't needed and may be refused.
            if !*known && let Err(e) = allow(PCWSTR(path.as_ptr()), sid) {
                tracing::debug!("the helper's rights stay as they are: {e}");
            }
            let how = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                bInheritHandle: true.into(),
                ..Default::default()
            };
            let (mut in_r, mut in_w, mut out_r, mut out_w) = Default::default();
            CreatePipe(&mut in_r, &mut in_w, Some(&how), 1 << 20)?;
            CreatePipe(&mut out_r, &mut out_w, Some(&how), 1 << 20)?;
            for h in [in_w, out_r] {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
            }
            let caps = SECURITY_CAPABILITIES { AppContainerSid: sid, ..Default::default() };
            let mut size = 0;
            let _ = thr::InitializeProcThreadAttributeList(None, 2, None, &mut size);
            let mut room = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = thr::LPPROC_THREAD_ATTRIBUTE_LIST(room.as_mut_ptr().cast());
            thr::InitializeProcThreadAttributeList(Some(list), 2, None, &mut size)?;
            // The only handles it gets are its two pipes.
            let both = [in_r, out_w];
            let set = |what: u32, at: *const std::ffi::c_void, len: usize| {
                thr::UpdateProcThreadAttribute(list, 0, what as usize, Some(at), len, None, None)
            };
            set(
                thr::PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                (&raw const caps).cast(),
                size_of::<SECURITY_CAPABILITIES>(),
            )?;
            set(thr::PROC_THREAD_ATTRIBUTE_HANDLE_LIST, both.as_ptr().cast(), size_of_val(&both))?;
            let mut start = thr::STARTUPINFOEXW { lpAttributeList: list, ..Default::default() };
            start.StartupInfo.cb = size_of::<thr::STARTUPINFOEXW>() as u32;
            start.StartupInfo.dwFlags = thr::STARTF_USESTDHANDLES;
            (start.StartupInfo.hStdInput, start.StartupInfo.hStdOutput) = (in_r, out_w);
            let mut got = thr::PROCESS_INFORMATION::default();
            let flags = thr::EXTENDED_STARTUPINFO_PRESENT | thr::CREATE_NO_WINDOW | thr::CREATE_SUSPENDED;
            let started = thr::CreateProcessW(
                PCWSTR(path.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                true,
                flags,
                None,
                None,
                &start.StartupInfo,
                &mut got,
            );
            thr::DeleteProcThreadAttributeList(list);
            FreeSid(sid);
            let _ = CloseHandle(in_r);
            let _ = CloseHandle(out_w);
            // From here on both ends are closed with the files.
            let (to, from) = (File::from_raw_handle(in_w.0), File::from_raw_handle(out_r.0));
            // An update may have put another file in its place, so after a failure all of it is done again.
            *known = started.is_ok();
            started?;
            let j = job::CreateJobObjectW(None, None)?;
            let mut limits = job::JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = job::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | job::JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | job::JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
            limits.ProcessMemoryLimit = 4 << 30;
            let child = Child { process: got.hProcess, job: j };
            let r = job::SetInformationJobObject(
                j,
                job::JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
            .and_then(|()| job::AssignProcessToJobObject(j, got.hProcess));
            if r.is_err() {
                child.end();
            } else {
                thr::ResumeThread(got.hThread);
            }
            let _ = CloseHandle(got.hThread);
            r?;
            Ok((to, from, child))
        }
    }
}
