// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Reads what every start needs from the disk in one go. Otherwise it comes in many small pieces, each of which something
//! waits for, and the first start after the computer was restarted takes several times as long.

use std::fs::File;
use std::path::PathBuf;

/// Larger databases hold mostly what is old, and nothing waits for that.
const MOST: u64 = 64 << 20;

/// Begins to read. Nothing waits for it, and what the system still has in memory isn't read again.
pub fn read(database: PathBuf) {
    let all = move || {
        program();
        let small = database.metadata().is_ok_and(|m| m.len() <= MOST);
        if let Some(f) = small.then(|| File::open(&database).ok()).flatten() {
            fetch(&f);
        }
    };
    // Without it, the start only takes longer.
    let _ = std::thread::Builder::new().name("disk".into()).spawn(all);
}

#[cfg(not(windows))]
fn program() {
    if let Some(f) = std::env::current_exe().ok().and_then(|p| File::open(p).ok()) {
        fetch(&f);
    }
}

#[cfg(target_os = "linux")]
fn fetch(f: &File) {
    use std::os::fd::AsRawFd;
    // SAFETY: the file is open, and this only gives the system a hint.
    unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_WILLNEED) };
}

#[cfg(target_os = "macos")]
fn fetch(f: &File) {
    use std::os::fd::AsRawFd;
    let len = f.metadata().map_or(0, |m| m.len());
    let what = libc::radvisory { ra_offset: 0, ra_count: i32::try_from(len).unwrap_or(i32::MAX) };
    // SAFETY: the file is open, and this only gives the system a hint.
    unsafe { libc::fcntl(f.as_raw_fd(), libc::F_RDADVISE, &raw const what) };
}

#[cfg(windows)]
fn program() {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
    use windows::Win32::System::ProcessStatus::{GetModuleInformation, MODULEINFO};
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the program itself stays where it is for as long as it runs, and this only gives the system a hint.
    unsafe {
        let (me, mut about) = (GetCurrentProcess(), MODULEINFO::default());
        let Ok(program) = GetModuleHandleW(None) else { return };
        if GetModuleInformation(me, program, &raw mut about, size_of::<MODULEINFO>() as u32).is_ok() {
            let all = WIN32_MEMORY_RANGE_ENTRY {
                VirtualAddress: about.lpBaseOfDll,
                NumberOfBytes: about.SizeOfImage as usize,
            };
            let _ = PrefetchVirtualMemory(me, &[all], 0);
        }
    }
}

/// Windows has no hint for files, but keeps what was read.
#[cfg(windows)]
fn fetch(mut f: &File) {
    use std::io::Read;
    let mut piece = vec![0; 1 << 20];
    while f.read(&mut piece).is_ok_and(|n| n > 0) {}
}
