//! Exercises the ported `std` on rustos: allocation, TLS, threads, futex-based sync, fs, pipes,
//! process spawning. Prints `ok <name>` per check and exits non-zero on the first failure.
mod fstest;
mod memtest;
mod net;
mod posix;
mod signals;
mod unwind;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

fn ok(name: &str) {
    println!("ok {name}");
}

thread_local! {
    static COUNTER: Cell<u32> = const { Cell::new(0) };
    static NAME: RefCell<String> = RefCell::new(String::from("main"));
}

static DROPS: AtomicUsize = AtomicUsize::new(0);
struct DropMe;
impl Drop for DropMe {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
thread_local! { static D: DropMe = const { DropMe }; }

/// Run (as uid 1000 / gid 100) by the permission section of `main`.
fn user_checks() {
    use std::os::rustos::fs::{MetadataExt, chmod, chown};
    use std::os::rustos::process::{getgid, getuid, setgid, setuid};
    assert_eq!((getuid(), getgid()), (1000, 100));
    assert!(std::fs::read("/tmp/rootfile").is_err(), "0600 root file must be unreadable");
    assert!(std::fs::write("/etc/motd", b"x").is_err(), "cannot modify root's files");
    std::fs::write("/tmp/userfile", b"mine").unwrap();
    let md = std::fs::metadata("/tmp/userfile").unwrap();
    assert_eq!((md.uid(), md.gid(), md.mode()), (1000, 100, 0o644));
    chmod("/tmp/userfile", 0o600).unwrap();
    assert_eq!(std::fs::metadata("/tmp/userfile").unwrap().mode(), 0o600);
    assert!(chmod("/tmp/rootfile", 0o666).is_err(), "not the owner");
    assert!(chown("/tmp/userfile", Some(0), None).is_err(), "only root may chown");
    assert!(setuid(0).is_err(), "no way back to root");
    assert!(setgid(0).is_err());
    // /tmp is sticky: write permission on it is not enough to delete root's file.
    assert!(std::fs::remove_file("/tmp/rootfile").is_err(), "sticky /tmp protects other users' files");
    // A set-user-id program (owned by uid 1001) runs with effective uid 1001, real uid 1000.
    let out = std::process::Command::new("/tmp/suid-stdtest").arg("ids").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ids 1000 1001", "set-user-id exec");
    std::fs::remove_file("/tmp/userfile").unwrap();
    println!("stdtest-user: ok");
}

#[inline(never)]
fn recurse(n: u64) -> u64 {
    let buf = [n as u8; 512];
    let r = if n == u64::MAX { 0 } else { recurse(n + 1) };
    r + std::hint::black_box(buf)[(n % 512) as usize] as u64
}

fn main() {
    if let Some(mode) = std::env::args().nth(1) {
        if mode == "posix-child" {
            posix::child(&std::env::args().nth(2).unwrap_or_default());
            return;
        }
        if memtest::child(&mode) || signals::child(&mode) {
            return;
        }
        if mode == "thread-race" {
            // Detached threads that exit while the main thread exits the process (the kernel must
            // keep a departing thread joinable until it can no longer touch the address space).
            let n: usize = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(0);
            for t in 0..4usize {
                thread::spawn(move || {
                    for _ in 0..(n + t) % 5 {
                        thread::yield_now();
                    }
                });
            }
            for _ in 0..n % 7 {
                thread::yield_now();
            }
            std::process::exit(0);
        }
        if mode == "ids" {
            use std::os::rustos::process::{geteuid, getuid};
            println!("ids {} {}", getuid(), geteuid());
            return;
        }
        if mode == "fsstress" {
            let secs = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(3600);
            fstest::stress(secs);
            return;
        }
        if mode == "memstress" {
            let secs = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(10);
            let threads = std::env::args().nth(3).and_then(|s| s.parse().ok()).unwrap_or(8);
            memtest::stress(threads, secs);
            println!("memstress: ok");
            return;
        }
    }
    // Children that crash on purpose: the kernel must kill them, not itself.
    match std::env::args().nth(1).as_deref() {
        Some("crash-null") => {
            // SAFETY: deliberately invalid.
            unsafe { std::ptr::null_mut::<u8>().write_volatile(1) };
            return;
        }
        Some("crash-stack") => {
            println!("{}", recurse(0));
            return;
        }
        Some("crash-ud") => {
            // SAFETY: deliberately invalid instruction.
            unsafe { std::arch::asm!("ud2") };
            return;
        }
        Some("crash-kernel") => {
            // A kernel address from user mode: protection fault, not a kernel read.
            // SAFETY: deliberately invalid.
            unsafe { (0xffff_8000_0000_0000u64 as *const u8).read_volatile() };
            return;
        }
        _ => {}
    }
    if std::env::args().nth(1).as_deref() == Some("service-user") {
        net::user_checks();
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("user") {
        user_checks();
        return;
    }
    // --- allocation
    let mut v: Vec<u64> = (0..100_000).collect();
    v.retain(|x| x % 3 == 0);
    assert_eq!(v.len(), 33_334);
    let big = vec![7u8; 1 << 20];
    assert!(big.iter().all(|&b| b == 7));
    let mut m = HashMap::new();
    for i in 0..1000 {
        m.insert(format!("key{i}"), i);
    }
    assert_eq!(m["key777"], 777);
    ok("alloc+hashmap");
    fstest::run();
    posix::run();
    unwind::run();
    signals::run();
    memtest::run();
    ok("memory");

    // --- thread-local storage on the main thread
    COUNTER.with(|c| c.set(41));
    COUNTER.with(|c| c.set(c.get() + 1));
    assert_eq!(COUNTER.with(Cell::get), 42);
    ok("tls-main");

    // --- threads: spawn/join, return values, per-thread TLS
    let hs: Vec<_> = (0..4u32)
        .map(|i| {
            thread::spawn(move || {
                COUNTER.with(|c| c.set(i * 10));
                NAME.with(|n| *n.borrow_mut() = format!("t{i}"));
                thread::yield_now();
                (COUNTER.with(Cell::get), NAME.with(|n| n.borrow().clone()))
            })
        })
        .collect();
    for (i, h) in hs.into_iter().enumerate() {
        let (c, n) = h.join().unwrap();
        assert_eq!((c, n.as_str()), (i as u32 * 10, format!("t{i}").as_str()));
    }
    assert_eq!(COUNTER.with(Cell::get), 42, "main TLS clobbered by threads");
    assert_eq!(NAME.with(|n| n.borrow().clone()), "main");
    ok("threads+tls");

    // --- TLS destructors run at thread exit
    thread::spawn(|| D.with(|_| {})).join().unwrap();
    assert_eq!(DROPS.load(Ordering::SeqCst), 1);
    ok("tls-dtor");

    // --- floating point: SSE state must survive preemption, yields and migration between CPUs
    let hs: Vec<_> = (1..=6u32)
        .map(|k| {
            thread::spawn(move || {
                let mut x = k as f64 * 0.5;
                let mut v = [k as f32, 2.0 * k as f32, 0.25, -1.5];
                for i in 0..200_000u32 {
                    x = x * 1.0000001 + (i % 7) as f64 * 1e-9;
                    v[(i % 4) as usize] += 0.5;
                    if i % 20_000 == 0 {
                        thread::yield_now();
                    }
                }
                (x, v)
            })
        })
        .collect();
    for (k, h) in (1..=6u32).zip(hs) {
        let (x, v) = h.join().unwrap();
        let mut ex = k as f64 * 0.5;
        let mut ev = [k as f32, 2.0 * k as f32, 0.25, -1.5];
        for i in 0..200_000u32 {
            ex = std::hint::black_box(ex) * 1.0000001 + (i % 7) as f64 * 1e-9;
            ev[(i % 4) as usize] += 0.5;
        }
        // The reference loop runs on one thread; any register corruption elsewhere would differ.
        assert_eq!(x.to_bits(), ex.to_bits(), "f64 state corrupted in thread {k}");
        assert_eq!(v, ev, "f32 state corrupted in thread {k}");
    }
    assert!((2.0f64.sqrt() - 1.4142135623730951).abs() < 1e-15 && (1.0f64).exp() > 2.718 && (0.5f64).sin() > 0.479);
    ok("float");

    // --- clocks: sub-tick resolution, sleep precision, realtime sanity
    let t0 = Instant::now();
    let mut distinct = 0;
    let mut last = t0;
    for _ in 0..1000 {
        let t = Instant::now();
        assert!(t >= last, "monotonic clock went backwards");
        if t > last {
            distinct += 1;
        }
        last = t;
    }
    // Only machines with a trusted TSC have a clock finer than the 10 ms tick.
    let precise = std::fs::read_to_string("/sys/clock").map_or(true, |c| c.contains("precise yes"));
    assert!(!precise || distinct > 10, "Instant has tick resolution only ({distinct} distinct readings)");
    let s0 = Instant::now();
    thread::sleep(Duration::from_micros(2500));
    let slept = s0.elapsed();
    assert!(slept >= Duration::from_micros(2500) && slept < Duration::from_millis(60), "sleep(2.5ms) took {slept:?}");
    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    assert!(wall.as_secs() > 1_577_836_800, "realtime clock before 2020: {wall:?}");
    ok("clocks");

    // --- faulting children are killed (status 128 + signal) while the system keeps running
    for (arg, code) in [("crash-null", 139), ("crash-stack", 134), ("crash-ud", 132), ("crash-kernel", 139)] {
        let st = std::process::Command::new("/bin/stdtest").arg(arg).output().unwrap().status;
        assert_eq!(st.code(), Some(code), "{arg}");
    }
    ok("user-faults");

    // --- mutex + condvar + barrier
    let counter = Arc::new(Mutex::new(0u64));
    let hs: Vec<_> = (0..4)
        .map(|_| {
            let c = counter.clone();
            thread::spawn(move || {
                for _ in 0..500 {
                    *c.lock().unwrap() += 1;
                    if *c.lock().unwrap() % 97 == 0 {
                        thread::yield_now();
                    }
                }
            })
        })
        .collect();
    hs.into_iter().for_each(|h| h.join().unwrap());
    assert_eq!(*counter.lock().unwrap(), 2000);
    ok("mutex");

    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let p2 = pair.clone();
    let h = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        *p2.0.lock().unwrap() = true;
        p2.1.notify_all();
    });
    let mut ready = pair.0.lock().unwrap();
    while !*ready {
        ready = pair.1.wait(ready).unwrap();
    }
    drop(ready);
    h.join().unwrap();
    ok("condvar");

    let (g, to) = pair.1.wait_timeout(pair.0.lock().unwrap(), Duration::from_millis(30)).unwrap();
    assert!(to.timed_out());
    drop(g);
    ok("condvar-timeout");

    let barrier = Arc::new(Barrier::new(3));
    let hs: Vec<_> = (0..3)
        .map(|_| {
            let b = barrier.clone();
            thread::spawn(move || b.wait().is_leader())
        })
        .collect();
    let leaders = hs.into_iter().map(|h| h.join().unwrap()).filter(|&l| l).count();
    assert_eq!(leaders, 1);
    ok("barrier");

    let rw = Arc::new(RwLock::new(5));
    {
        let r1 = rw.read().unwrap();
        let r2 = rw.read().unwrap();
        assert_eq!(*r1 + *r2, 10);
    }
    *rw.write().unwrap() += 1;
    assert_eq!(*rw.read().unwrap(), 6);
    ok("rwlock");

    // --- channels and scoped threads
    let (tx, rx) = mpsc::channel();
    for i in 0..3 {
        let tx = tx.clone();
        thread::spawn(move || tx.send(i * i).unwrap());
    }
    drop(tx);
    let mut got: Vec<i32> = rx.iter().collect();
    got.sort();
    assert_eq!(got, [0, 1, 4]);
    ok("mpsc");

    let mut data = vec![1, 2, 3, 4];
    thread::scope(|s| {
        for x in data.iter_mut() {
            s.spawn(move || *x *= 2);
        }
    });
    assert_eq!(data, [2, 4, 6, 8]);
    ok("scope");

    thread::park_timeout(Duration::from_millis(10));
    let t = thread::current();
    let h = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        t.unpark();
    });
    thread::park();
    h.join().unwrap();
    ok("park");

    // --- time
    let t0 = Instant::now();
    thread::sleep(Duration::from_millis(60));
    let dt = t0.elapsed();
    assert!(dt >= Duration::from_millis(60) && dt < Duration::from_millis(500), "{dt:?}");
    ok("time");

    // --- filesystem
    let dir = "/tmp/stdtest";
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir(dir).unwrap();
    std::fs::write(format!("{dir}/a.txt"), b"hello\nworld\n").unwrap();
    assert_eq!(std::fs::read_to_string(format!("{dir}/a.txt")).unwrap(), "hello\nworld\n");
    let mut f = std::fs::OpenOptions::new().append(true).open(format!("{dir}/a.txt")).unwrap();
    f.write_all(b"!\n").unwrap();
    drop(f);
    let md = std::fs::metadata(format!("{dir}/a.txt")).unwrap();
    assert_eq!(md.len(), 14);
    assert!(md.is_file());
    std::fs::copy(format!("{dir}/a.txt"), format!("{dir}/b.txt")).unwrap();
    std::fs::rename(format!("{dir}/b.txt"), format!("{dir}/c.txt")).unwrap();
    let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["a.txt", "c.txt"]);
    assert_eq!(std::fs::read_to_string("/nonexistent").unwrap_err().kind(), std::io::ErrorKind::NotFound);
    assert!(std::fs::create_dir(dir).unwrap_err().kind() == std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::canonicalize("/tmp/stdtest/../stdtest/./a.txt").unwrap().to_str(), Some("/tmp/stdtest/a.txt"));
    std::fs::remove_dir_all(dir).unwrap();
    assert!(!std::path::Path::new(dir).exists());
    ok("fs");

    // --- environment and cwd
    unsafe { std::env::set_var("STDTEST_VAR", "yes") };
    assert_eq!(std::env::var("STDTEST_VAR").as_deref(), Ok("yes"));
    std::env::set_current_dir("/tmp").unwrap();
    assert_eq!(std::env::current_dir().unwrap().to_str(), Some("/tmp"));
    ok("env+cwd");

    // --- pipes between threads
    let (mut r, mut w) = std::io::pipe().unwrap();
    let h = thread::spawn(move || {
        w.write_all(b"through a pipe").unwrap();
    });
    let mut s = String::new();
    r.read_to_string(&mut s).unwrap();
    h.join().unwrap();
    assert_eq!(s, "through a pipe");
    ok("pipe");

    // --- processes
    let out = std::process::Command::new("echo").args(["spawned", "child"]).output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "spawned child\n");
    let st = std::process::Command::new("false").status().unwrap();
    assert_eq!(st.code(), Some(1));
    let mut child = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"echoed back").unwrap();
    let mut s = String::new();
    child.stdout.take().unwrap().read_to_string(&mut s).unwrap();
    assert_eq!(s, "echoed back");
    assert!(child.wait().unwrap().success());
    ok("process");

    // --- killing a process with busy and blocked threads, and exiting with threads still running
    if std::env::args().nth(1).as_deref() == Some("spin") {
        for _ in 0..2 {
            thread::spawn(|| loop {
                std::hint::spin_loop();
            });
        }
        thread::spawn(thread::park);
        thread::sleep(Duration::from_secs(3600));
    }
    let mut child = std::process::Command::new("/bin/stdtest").arg("spin").spawn().unwrap();
    thread::sleep(Duration::from_millis(100));
    std::os::rustos::process::kill(child.id()).unwrap();
    assert_eq!(child.wait().unwrap().code(), None, "killed child has no exit code");
    ok("kill-threaded");

    // --- an uncaught panic in main exits with 101 (a thread's panic is only a join error);
    // `process::abort` gives 134 (the SIGABRT convention). Both checked via children.
    if std::env::args().nth(1).as_deref() == Some("panic") {
        assert!(thread::spawn(|| panic!("thread boom")).join().is_err());
        panic!("boom");
    }
    if std::env::args().nth(1).as_deref() == Some("abort") {
        std::process::abort();
    }
    let st = std::process::Command::new("/bin/stdtest").arg("panic").output().unwrap();
    assert_eq!(st.status.code(), Some(101), "panic exit status");
    let err = String::from_utf8_lossy(&st.stderr);
    assert!(err.contains("boom") && err.contains("thread boom"), "child stderr: {err}");
    let st = std::process::Command::new("/bin/stdtest").arg("abort").output().unwrap();
    // The child runs the suite up to this point first, so a failure there ends up here.
    assert_eq!(st.status.code(), Some(134), "abort exit status; child stderr: {}", String::from_utf8_lossy(&st.stderr));
    ok("panic-exit-codes");

    // --- sockets and services (needs root, so before it is given up)
    net::test();

    // --- users and permissions: drop root, then check what a plain user may and may not do
    {
        use std::os::rustos::fs::chmod;
        use std::os::rustos::process::{getgid, getuid, setgid, setuid};
        assert_eq!((getuid(), getgid()), (0, 0));
        std::fs::write("/tmp/rootfile", b"root's").unwrap();
        chmod("/tmp/rootfile", 0o600).unwrap();
        std::fs::copy("/bin/stdtest", "/tmp/suid-stdtest").unwrap();
        std::os::rustos::fs::chown("/tmp/suid-stdtest", Some(1001), Some(100)).unwrap();
        chmod("/tmp/suid-stdtest", 0o4755).unwrap();
        setgid(100).unwrap();
        setuid(1000).unwrap();
        assert_eq!((getuid(), getgid()), (1000, 100));
        let out = std::process::Command::new("/bin/stdtest").arg("user").output().unwrap();
        assert!(out.status.success(), "user-mode checks failed: {}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("stdtest-user: ok"));
        assert!(std::fs::read("/tmp/rootfile").is_err());
        assert!(setuid(0).is_err());
        ok("users-and-permissions");
    }

    // Leave threads running (one spinning, one parked): `main` returning must still end the process.
    thread::spawn(|| loop {
        std::hint::spin_loop();
    });
    thread::spawn(thread::park);
    println!("stdtest: all passed");
}
