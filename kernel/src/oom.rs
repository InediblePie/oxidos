//! Out-of-memory policy: when a frame cannot be found, kill the process using the most memory
//! (resident pages; pid 1 is exempt), taking those that offered to go first (`/dev/oom`, the
//! browser's page processes) before any other: `mm::oom`. The victim exits at its next return to
//! user mode and frees its pages; the allocating thread waits and retries
//! (`Process::alloc_user_frame`).

use crate::proc;
use core::sync::atomic::Ordering::Relaxed;

/// Pick and kill a victim. Returns true if the victim is `requester` itself.
pub fn reclaim(requester: u64) -> bool {
    let list: alloc::vec::Vec<_> =
        proc::processes().into_iter().filter(|p| p.pid != 1 && p.exit.lock().is_none() && !p.is_exiting()).collect();
    let chosen = mm::oom::victim(list.iter().map(|p| (p.pid, p.rss.load(Relaxed), p.oom_first.load(Relaxed))));
    let Some(v) = list.iter().find(|p| Some(p.pid) == chosen) else { return false };
    let rss = v.rss.load(Relaxed);
    crate::println!(
        "oom: out of memory, killing pid {} ({}) using {} KiB",
        v.pid,
        v.name.lock(),
        rss * 4
    );
    OOM_KILLS.fetch_add(1, Relaxed);
    let me = v.pid == requester;
    let _ = proc::kill(v.pid);
    me
}

pub static OOM_KILLS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Before killing anything, give back clean filesystem cache blocks. Returns how many.
pub fn shrink_caches() -> usize {
    crate::bufcache::shrink_all(2048)
}
