// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Takes every right away from the helper.

#[cfg(target_os = "linux")]
pub fn down() -> Result<(), String> {
    use std::collections::BTreeMap;

    use landlock::{ABI, Access, AccessFs, AccessNet, Ruleset, RulesetAttr, Scope};
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen as Len, SeccompCmpOp as Op, SeccompCondition, SeccompFilter,
        SeccompRule,
    };

    // Where memory runs out, a picture that doesn't open is better than a Warble that is gone.
    let _ = std::fs::write("/proc/self/oom_score_adj", "800");
    let limit = |what, n| {
        let l = libc::rlimit { rlim_cur: n, rlim_max: n };
        // SAFETY: it reads the structure and nothing else.
        unsafe { libc::setrlimit(what, &l) };
    };
    limit(libc::RLIMIT_CORE, 0);
    limit(libc::RLIMIT_FSIZE, 0);
    limit(libc::RLIMIT_AS, 6 << 30);
    // SAFETY: these take plain numbers. Nobody can look into this process, and it can't gain rights.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err("it could still gain rights".into());
        }
    }
    // No rule allows anything, so no file and no port can be opened. Older kernels don't have this, and the filter
    // below is enough by itself.
    let shut = || -> Result<_, landlock::RulesetError> {
        Ruleset::default()
            .handle_access(AccessFs::from_all(ABI::V5))?
            .handle_access(AccessNet::from_all(ABI::V5))?
            .scope(Scope::from_all(ABI::V6))?
            .create()?
            .restrict_self()
    };
    if let Err(e) = shut() {
        eprintln!("no Landlock: {e}");
    }

    // Reading and writing what is open already, memory, and going away. Everything else ends the process.
    let mut may: BTreeMap<i64, Vec<SeccompRule>> = [
        libc::SYS_read,
        libc::SYS_readv,
        libc::SYS_write,
        libc::SYS_writev,
        libc::SYS_close,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_brk,
        libc::SYS_futex,
        libc::SYS_clock_gettime,
        libc::SYS_clock_nanosleep,
        libc::SYS_nanosleep,
        libc::SYS_getrandom,
        libc::SYS_sched_yield,
        libc::SYS_sched_getaffinity,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_tgkill,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
        libc::SYS_restart_syscall,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ]
    .into_iter()
    .map(|n| (n, vec![]))
    .collect();
    // Memory never becomes code.
    for call in [libc::SYS_mmap, libc::SYS_mprotect] {
        let exec = libc::PROT_EXEC as u64;
        let not = SeccompCondition::new(2, Len::Dword, Op::MaskedEq(exec), 0).map_err(|e| e.to_string())?;
        may.insert(call, vec![SeccompRule::new(vec![not]).map_err(|e| e.to_string())?]);
    }
    let arch = std::env::consts::ARCH.try_into().map_err(|e| format!("{e}"))?;
    let filter = SeccompFilter::new(may, SeccompAction::KillProcess, SeccompAction::Allow, arch);
    let program: BpfProgram = filter.and_then(TryInto::try_into).map_err(|e| e.to_string())?;
    seccompiler::apply_filter(&program).map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
pub fn down() -> Result<(), String> {
    use std::ffi::{CStr, c_char, c_int};

    unsafe extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
        fn sandbox_free_error(error: *mut c_char);
    }
    // What is open already stays open. Everything else is refused.
    let profile = c"(version 1)(deny default)(allow sysctl-read)";
    let mut error = std::ptr::null_mut();
    // SAFETY: the profile lives through the call, and the error is copied before it is freed.
    unsafe {
        if sandbox_init(profile.as_ptr(), 0, &mut error) == 0 {
            return Ok(());
        }
        let why = if error.is_null() { String::new() } else { CStr::from_ptr(error).to_string_lossy().into_owned() };
        if !error.is_null() {
            sandbox_free_error(error);
        }
        Err(why)
    }
}

/// On Windows the process is born in its container, so this only makes sure of that.
#[cfg(windows)]
pub fn down() -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let (mut token, mut inside, mut n) = (HANDLE::default(), 0u32, 0u32);
    // SAFETY: the answer is one number of four bytes, and the token is closed again.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|e| e.to_string())?;
        let r = GetTokenInformation(token, TokenIsAppContainer, Some((&raw mut inside).cast()), 4, &mut n);
        let _ = CloseHandle(token);
        r.map_err(|e| e.to_string())?;
    }
    if inside == 1 { Ok(()) } else { Err("it isn't in its container".into()) }
}
