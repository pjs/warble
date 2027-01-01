// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Memory that is free, but still counts as used.

/// How much more than after the last time Warble has to take before it is worth it, in bytes.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const MORE: usize = 16 << 20;

/// Gives the memory that is free back to the system, if there may be much of it. By itself glibc only does that at the end
/// of each of its areas, so after many people have come and gone, most of what they took would stay with Warble.
///
/// It can take some 15 milliseconds, in which everyone else has to wait for memory. So it is only for a moment in which
/// nobody uses Warble, and not during a call.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn give_back() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static LAST: AtomicUsize = AtomicUsize::new(0);
    if taken().is_none_or(|now| now < LAST.load(Ordering::Relaxed) + MORE) {
        return;
    }
    // SAFETY: It may be called at any time and from any thread, and touches nothing that is in use.
    unsafe { libc::malloc_trim(0) };
    LAST.store(taken().unwrap_or(0), Ordering::Relaxed);
}

/// The memory that Warble has to itself, in bytes.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn taken() -> Option<usize> {
    let all = std::fs::read_to_string("/proc/self/statm").ok()?;
    let mut all = all.split(' ').skip(1).map(|n| n.parse::<usize>().ok());
    let (here, shared) = (all.next()??, all.next()??);
    Some(here.saturating_sub(shared) * rustix::param::page_size())
}

/// Other systems do it by themselves.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn give_back() {}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    use super::*;

    #[test]
    fn free_memory_goes_back() {
        // Other tests run beside this one and take memory of their own meanwhile, so a single look can be wrong.
        for left in (0..20).rev() {
            // Every hundredth of them stays, so that nothing at the end is free as a whole.
            let mut all: Vec<Option<Vec<u8>>> = (0..100_000).map(|_| Some(vec![1; 1000])).collect();
            let most = taken().unwrap();
            all.iter_mut().enumerate().filter(|(i, _)| i % 100 != 0).for_each(|(_, b)| *b = None);
            give_back();
            let now = taken().unwrap();
            assert!(all.iter().flatten().all(|b| b[999] == 1));
            if now + (50 << 20) < most {
                return;
            }
            assert!(left > 0, "{most} {now}");
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
}
