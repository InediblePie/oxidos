//! Signal handlers from Rust: handler + raise, masks, sigaltstack, a handler for a fault that
//! rewrites the saved registers to skip the faulting instruction, EINTR, and the std stack
//! overflow report (checked through a child process).

use std::io::ErrorKind;
use std::os::rustos::signal::{self, SigAction, SigContext, SigInfo, sig};
use std::sync::atomic::{AtomicU64, Ordering};

static HITS: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU64 = AtomicU64::new(0);
static FAULT_ADDR: AtomicU64 = AtomicU64::new(0);

extern "C" fn on_signal(s: i32, _info: *const SigInfo, _ctx: *mut SigContext) {
    HITS.fetch_add(1, Ordering::SeqCst);
    LAST.store(s as u64, Ordering::SeqCst);
}

/// Skips the faulting instruction (`mov [rax], ecx`: 2 bytes) by editing the saved context.
extern "C" fn on_fault(_s: i32, info: *const SigInfo, ctx: *mut SigContext) {
    // SAFETY: the kernel passes valid pointers; the context is ours to edit.
    unsafe {
        FAULT_ADDR.store((*info).addr, Ordering::SeqCst);
        (*ctx).rip += 2;
        (*ctx).rax = 0; // flag for the code after the fault
    }
    HITS.fetch_add(1, Ordering::SeqCst);
}

fn install(s: u32, f: extern "C" fn(i32, *const SigInfo, *mut SigContext), flags: u32) {
    let act = SigAction { handler: f as usize as u64, flags: flags | sig::SA_SIGINFO, mask: 0, ..Default::default() };
    // SAFETY: `f` is an async-signal-safe extern "C" handler.
    unsafe { signal::sigaction(s, Some(&act), None).unwrap() };
}

pub fn run() {
    // handler + raise: runs before raise returns; masked while running
    install(sig::USR1, on_signal, 0);
    HITS.store(0, Ordering::SeqCst);
    signal::raise(sig::USR1).unwrap();
    assert_eq!(HITS.load(Ordering::SeqCst), 1);
    assert_eq!(LAST.load(Ordering::SeqCst), sig::USR1 as u64);

    // blocked signals stay pending until unblocked
    let old = signal::sigprocmask(sig::SIG_BLOCK, 1 << sig::USR1).unwrap();
    signal::raise(sig::USR1).unwrap();
    assert_eq!(HITS.load(Ordering::SeqCst), 1);
    assert_eq!(signal::sigpending().unwrap() & (1 << sig::USR1), 1 << sig::USR1);
    signal::sigprocmask(sig::SIG_SETMASK, old).unwrap();
    assert_eq!(HITS.load(Ordering::SeqCst), 2);

    // a fault handler that edits the registers and resumes after the instruction
    install(sig::SEGV, on_fault, 0);
    let flag: u64;
    // SAFETY: deliberately faults; the handler skips the 2-byte store and zeroes rax.
    unsafe {
        std::arch::asm!("mov rax, 0x10", "mov ecx, 1", ".byte 0x89, 0x08", "mov {0}, rax", out(reg) flag, out("rax") _, out("rcx") _);
    }
    assert_eq!(flag, 0);
    assert_eq!(FAULT_ADDR.load(Ordering::SeqCst), 0x10);
    // SAFETY: restoring the default action.
    unsafe { signal::sigaction(sig::SEGV, Some(&SigAction::default()), None).unwrap() };

    // a sleeping thread is interrupted with Interrupted
    HITS.store(0, Ordering::SeqCst);
    install(sig::USR2, on_signal, 0);
    let me = signal::gettid();
    let t = std::thread::spawn(move || {
        signal::sigprocmask(sig::SIG_BLOCK, 1 << sig::USR2).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        signal::tkill(me, sig::USR2).unwrap();
    });
    let (mut r, mut w) = std::io::pipe().unwrap();
    use std::io::Read;
    let e = r.read(&mut [0u8; 1]).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Interrupted);
    assert_eq!(HITS.load(Ordering::SeqCst), 1);
    t.join().unwrap();
    drop(&mut w);

    // a panic inside a signal-interrupted region still unwinds normally
    let r = std::panic::catch_unwind(|| {
        let _ = signal::raise(sig::USR1);
        panic!("after signal");
    });
    assert!(r.is_err());

    // SIGCHLD with SA_RESTART: the handler runs when a child exits and `wait` still succeeds
    HITS.store(0, Ordering::SeqCst);
    install(sig::CHLD, on_signal, sig::SA_RESTART);
    let mut c = std::process::Command::new("/bin/sleep").arg("0").stdin(std::process::Stdio::null()).spawn().unwrap();
    let st = c.wait().unwrap();
    assert!(st.success());
    for _ in 0..100 {
        if HITS.load(Ordering::SeqCst) > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(HITS.load(Ordering::SeqCst), 1, "SIGCHLD handler");
    assert_eq!(LAST.load(Ordering::SeqCst), sig::CHLD as u64);
    // SAFETY: back to the default action.
    unsafe { signal::sigaction(sig::CHLD, Some(&SigAction::default()), None).unwrap() };

    // stack overflow: the child reports it and aborts (134) instead of dying silently
    let st = std::process::Command::new("/bin/stdtest").arg("overflow").output().unwrap();
    assert_eq!(st.status.code(), Some(134), "overflow status");
    assert!(String::from_utf8_lossy(&st.stderr).contains("overflowed its stack"), "stderr: {}", String::from_utf8_lossy(&st.stderr));
    let st = std::process::Command::new("/bin/stdtest").arg("overflow-thread").output().unwrap();
    assert_eq!(st.status.code(), Some(134), "thread overflow status");
    assert!(String::from_utf8_lossy(&st.stderr).contains("overflowed its stack"));
    println!("ok signals");
}

#[inline(never)]
fn recurse(n: u64) -> u64 {
    let pad = [n as u8; 1024];
    std::hint::black_box(&pad);
    recurse(n + 1) + pad[3] as u64
}

pub fn child(mode: &str) -> bool {
    match mode {
        "overflow" => {
            recurse(0);
            true
        }
        "overflow-thread" => {
            std::thread::spawn(|| recurse(0)).join().ok();
            true
        }
        _ => false,
    }
}
