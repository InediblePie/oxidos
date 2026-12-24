//! In-kernel self tests. Built with `--features selftest` and run by
//! `cargo xtask test`: boots in QEMU, runs every test, exits via isa-debug-exit.
//! (Stable Rust has no custom test frameworks, so this is a plain registry.)

use crate::qemu::{self, ExitCode};

type Test = (&'static str, fn());

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

static BREAKPOINTS: AtomicU32 = AtomicU32::new(0);

const TESTS: &[Test] = &[
    ("breakpoint exception is handled and returns", || {
        crate::idt::register(3, |_| {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        });
        // SAFETY: `int3` triggers the breakpoint handler registered above.
        unsafe { core::arch::asm!("int3") };
        assert_eq!(BREAKPOINTS.load(Ordering::Relaxed), 1);
    }),
    ("lapic timer ticks at roughly 100 Hz", || {
        let start = crate::time::uptime_ms();
        crate::time::sleep_ms(100);
        let elapsed = crate::time::uptime_ms() - start;
        assert!((90..=200).contains(&elapsed), "elapsed {elapsed} ms");
    }),
    ("acpi found a cpu and an io-apic", || {
        let m = crate::acpi::madt();
        assert!(m.cpu_count >= 1);
        assert!(m.ioapics[0].is_some());
    }),
    ("random: the generator is seeded, never repeats, and /dev/urandom reads and accepts writes", || {
        assert!(crate::entropy::seeded());
        let (mut a, mut b) = ([0u8; 64], [0u8; 64]);
        crate::entropy::fill(&mut a);
        crate::entropy::fill(&mut b);
        assert_ne!(a, b);
        assert!(a.iter().any(|&x| x != 0) && b.iter().any(|&x| x != 0));
        // 64 KiB: about half of the bits are set, every byte value turns up.
        let mut big = alloc::vec![0u8; 65536];
        crate::entropy::fill(&mut big);
        let ones: u32 = big.iter().map(|x| x.count_ones()).sum();
        assert!(ones.abs_diff(65536 * 4) < 2000, "{ones} bits set of {}", 65536 * 8);
        let mut seen = [false; 256];
        big.iter().for_each(|&x| seen[x as usize] = true);
        assert!(seen.iter().all(|&s| s));
        // The device nodes: both give random bytes (different from each other).
        let mut x = [0u8; 32];
        let mut y = [0u8; 32];
        for (node, buf) in [("/dev/random", &mut x), ("/dev/urandom", &mut y)] {
            let inode = crate::vfs::resolve(abi::perm::Cred::ROOT, "/", node).unwrap_or_else(|e| panic!("{node}: {e:?}"));
            assert_eq!(inode.read_at(0, buf).unwrap(), 32);
        }
        assert_ne!(x, y);
        let report = crate::entropy::report();
        assert!(report.contains("seeded yes") && report.contains("jitter yes"), "{report}");
        // Mixing in bytes is counted and changes the stream.
        let before = crate::entropy::u64();
        crate::entropy::mix_in(b"selftest");
        assert!(crate::entropy::report().contains("written_bytes 8"));
        assert_ne!(before, crate::entropy::u64());
    }),
    ("clock: /dev/clock sets the wall clock (root only) and /sys/clock says where it came from", || {
        use abi::perm::Cred;
        let user = Cred { uid: 1000, gid: 1000 };
        assert!(crate::vfs::open_path(user, "/", "/dev/clock", abi::open::WRITE).is_err(), "a user opened /dev/clock for writing");
        let clock = crate::vfs::resolve(Cred::ROOT, "/", "/dev/clock").unwrap();
        let before = crate::rtc::unix_ns();
        // Garbage is refused, dates before 1971 too.
        assert!(clock.write_at(0, b"set banana").is_err() && clock.write_at(0, b"nonsense").is_err() && clock.write_at(0, b"set 1000").is_err());
        let wanted: u64 = 1_900_000_000 * 1_000_000_000;
        clock.write_at(0, alloc::format!("set {wanted}").as_bytes()).unwrap();
        let now = crate::rtc::unix_ns().unwrap();
        assert!(now >= wanted && now < wanted + 5_000_000_000, "{now}");
        let mut buf = [0u8; 32];
        let n = clock.read_at(0, &mut buf).unwrap();
        let read: u64 = core::str::from_utf8(&buf[..n]).unwrap().trim().parse().unwrap();
        assert!(read >= wanted && read < wanted + 5_000_000_000);
        let report = crate::rtc::describe();
        assert!(report.contains("wall_source set") && report.contains("wall_sets 1"), "{report}");
        // Put the real time back for the tests that follow.
        if let Some(b) = before {
            clock.write_at(0, alloc::format!("set {b}").as_bytes()).unwrap();
        }
    }),
    ("base revision supported", || {
        assert!(crate::boot::BASE_REVISION.is_supported());
    }),
    ("net: dhcpcd gets a lease through the e1000e and the gateway answers ping", || {
        // Frees the socket (and so port 68) when it returns, with the address left configured.
        run_ok("/bin/dhcpcd", &["dhcpcd", "--once", "--timeout", "20"]);
        let lease = crate::net::status().expect("no ethernet controller").config.expect("dhcpcd configured nothing");
        let gateway = lease.gateway.expect("lease without a gateway");
        assert!(crate::net::report().contains("ipv4 10.0.2."), "{}", crate::net::report());
        assert!(crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/etc/resolv.conf", abi::perm::R).is_ok_and(|c| c.starts_with(b"# written by dhcpcd\nnameserver ")), "no resolv.conf");
        // Enough round trips to wrap both descriptor rings (256 receive, 32 transmit).
        for i in 0..300 {
            assert!(crate::net::ping(gateway, 2000).is_some(), "ping {i} unanswered: {}", crate::net::report());
        }
        // The transmit diagnosis restarts the running controller: it must work again afterwards.
        let text = crate::net::diagnose().expect("no ethernet controller");
        assert!(text.contains("sent 4"), "{text}");
        let end = crate::time::uptime_ms() + 20_000;
        while crate::net::status().unwrap().link.is_none() {
            assert!(crate::time::uptime_ms() < end, "no link after a restart: {}", crate::net::report());
            crate::sched::sleep_ms(50);
        }
        run_ok("/bin/dhcpcd", &["dhcpcd", "--once", "--timeout", "20"]);
        for i in 0..40 {
            assert!(crate::net::ping(gateway, 2000).is_some(), "ping {i} after a restart: {}", crate::net::report());
        }
    }),
    ("net: a link setup on trial is kept if the gateway answers and undone if not", || {
        let short = linkguard::Timing { link: 5000, settle: 200, confirm: 3000, total: 15_000, probe: 100, replies: 3 };
        let wait_for = |text: &str| {
            let end = crate::time::uptime_ms() + 20_000;
            while !crate::net::log().contains(text) {
                assert!(crate::time::uptime_ms() < end, "no {text:?} in:\n{}", crate::net::log());
                crate::sched::sleep_ms(50);
            }
        };
        let lease = crate::net::status().unwrap().config.unwrap();
        let gateway = lease.gateway.unwrap();
        crate::net::try_gigabit(short).unwrap();
        wait_for("setup confirmed");
        // A gateway nobody answers for: the trial fails and the card is set up again.
        let mut nowhere = abi::NetConfig { addr: lease.address.address().octets(), gateway: [10, 0, 2, 99], prefix: lease.address.prefix_len(), ..Default::default() };
        crate::net::configure(nowhere).unwrap();
        crate::net::try_gigabit(short).unwrap();
        wait_for("gave up the new setup (the gateway does not answer)");
        nowhere.gateway = gateway.octets();
        crate::net::configure(nowhere).unwrap();
        for i in 0..40 {
            assert!(crate::net::ping(gateway, 5000).is_some(), "ping {i} after falling back: {}", crate::net::report());
        }
    }),
    ("hhdm is in the higher half", || {
        let hhdm = crate::boot::HHDM.get_response().expect("no HHDM response");
        assert!(hhdm.offset() >= 0xffff_8000_0000_0000);
    }),
    ("memory map has usable ram", || {
        let map = crate::boot::MEMORY_MAP.get_response().expect("no memmap response");
        let usable: u64 = map
            .entries()
            .iter()
            .filter(|e| e.entry_type == limine::memory_map::EntryType::USABLE)
            .map(|e| e.length)
            .sum();
        assert!(usable > 16 * 1024 * 1024);
    }),
    ("pmm allocates distinct zeroed frames and reuses freed ones", || {
        let before = crate::pmm::free_frames();
        let a = crate::pmm::alloc_frame().unwrap();
        let b = crate::pmm::alloc_frame().unwrap();
        assert_ne!(a, b);
        assert_eq!(crate::pmm::free_frames(), before - 2);
        // SAFETY: `a` is a frame we own, mapped in the HHDM.
        let page = unsafe { core::slice::from_raw_parts(crate::mem::phys_to_virt(a) as *const u8, 4096) };
        assert!(page.iter().all(|&x| x == 0));
        crate::pmm::free_frame(a);
        crate::pmm::free_frame(b);
        assert_eq!(crate::pmm::free_frames(), before);
    }),
    ("vmm map/translate/protect/unmap round trip", || {
        use x86_64::structures::paging::PageTableFlags as F;
        use crate::vmm;
        const V: u64 = 0xffff_d000_0000_0000;
        let frame = crate::pmm::alloc_frame().unwrap();
        assert_eq!(vmm::translate(V), None);
        vmm::map(V, frame, F::WRITABLE | F::NO_EXECUTE).unwrap();
        assert_eq!(vmm::map(V, frame, F::WRITABLE), Err(vmm::MapError::AlreadyMapped));
        assert_eq!(vmm::translate(V + 0x123), Some(frame + 0x123));
        // SAFETY: V is mapped writable to a frame we own.
        unsafe {
            (V as *mut u64).write_volatile(0xdead_beef);
            assert_eq!(((crate::mem::phys_to_virt(frame)) as *const u64).read_volatile(), 0xdead_beef);
        }
        vmm::protect(V, F::NO_EXECUTE).unwrap();
        assert_eq!(vmm::unmap(V), Ok(frame));
        assert_eq!(vmm::translate(V), None);
        assert_eq!(vmm::unmap(V), Err(vmm::UnmapError::NotMapped));
        crate::pmm::free_frame(frame);
    }),
    ("vmm translates the hhdm (huge pages) correctly", || {
        let p = 0x20_0000 + 0x1234;
        assert_eq!(crate::vmm::translate(crate::mem::phys_to_virt(p)), Some(p));
    }),
    ("kernel heap supports Box, Vec and BTreeMap", || {
        use alloc::{boxed::Box, collections::BTreeMap, vec::Vec};
        // `heap::used` is global: other CPUs' kernel tasks (rfs-flush, tty-pump) allocate too. A
        // leak here repeats every round, that noise does not, so one exact round trip in five
        // proves there is none.
        let mut deltas = [0isize; 5];
        for d in deltas.iter_mut() {
            let before = crate::heap::used();
            let b = Box::new(42u64);
            assert_eq!(*b, 42);
            let mut v: Vec<u64> = Vec::new();
            for i in 0..10_000 {
                v.push(i);
            }
            assert_eq!(v.iter().sum::<u64>(), 10_000 * 9_999 / 2);
            let mut m = BTreeMap::new();
            for i in 0..500u32 {
                m.insert(i, alloc::format!("v{i}"));
            }
            assert_eq!(m[&250], "v250");
            drop((b, v, m));
            *d = crate::heap::used() as isize - before as isize;
            if *d == 0 {
                return;
            }
        }
        panic!("heap leaked: used() changed by {deltas:?} bytes in every round");
    }),
    ("threads run concurrently and join", || {
        use alloc::sync::Arc;
        let counter = Arc::new(AtomicU32::new(0));
        let tasks: alloc::vec::Vec<_> = (0..4)
            .map(|_| {
                let c = counter.clone();
                crate::sched::spawn("inc", move || {
                    for _ in 0..1000 {
                        c.fetch_add(1, Ordering::Relaxed);
                        crate::sched::yield_now();
                    }
                })
            })
            .collect();
        for t in &tasks {
            t.join();
        }
        assert_eq!(counter.load(Ordering::Relaxed), 4000);
    }),
    ("sleeping threads wake on time", || {
        let start = crate::time::uptime_ms();
        let t = crate::sched::spawn("sleeper", || crate::sched::sleep_ms(50));
        t.join();
        let e = crate::time::uptime_ms() - start;
        assert!((40..=150).contains(&e), "elapsed {e}");
    }),
    ("timer preempts a spinning thread", || {
        use alloc::sync::Arc;
        use core::sync::atomic::AtomicBool;
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let spinner = crate::sched::spawn("spinner", move || while !s2.load(Ordering::Relaxed) {
            core::hint::spin_loop();
        });
        crate::sched::sleep_ms(50); // only returns if the spinner is preempted
        stop.store(true, Ordering::Relaxed);
        spinner.join();
    }),
    ("blocking mutex serialises critical sections", || {
        use alloc::sync::Arc;
        let m = Arc::new(crate::sync::Mutex::new(0u64));
        let tasks: alloc::vec::Vec<_> = (0..4)
            .map(|_| {
                let m = m.clone();
                crate::sched::spawn("mtx", move || {
                    for _ in 0..200 {
                        let mut g = m.lock();
                        let v = *g;
                        crate::sched::yield_now(); // hold the lock across a reschedule
                        *g = v + 1;
                    }
                })
            })
            .collect();
        for t in &tasks {
            t.join();
        }
        assert_eq!(*m.lock(), 800);
    }),
    ("wait queue wakes a blocked thread", || {
        use alloc::sync::Arc;
        use core::sync::atomic::AtomicBool;
        let wq = Arc::new(crate::sync::WaitQueue::new());
        let flag = Arc::new(AtomicBool::new(false));
        let (w2, f2) = (wq.clone(), flag.clone());
        let waiter = crate::sched::spawn("waiter", move || { w2.wait_until(|| f2.load(Ordering::Relaxed)); });
        crate::sched::sleep_ms(20);
        flag.store(true, Ordering::Relaxed);
        wq.wake_all();
        waiter.join();
    }),
    ("exited threads release their stacks", || {
        let before = crate::heap::used();
        for _ in 0..20 {
            crate::sched::spawn("short", || {}).join();
        }
        crate::sched::sleep_ms(20); // let the reaper run
        assert!(crate::heap::used() <= before + 1024, "leaked {} bytes", crate::heap::used() - before);
    }),
    ("smp: every cpu the firmware lists came online", || {
        let listed = crate::boot::SMP.get_response().map_or(1, |r| r.cpus().len());
        assert_eq!(crate::percpu::online_count(), listed);
        assert_eq!(listed, crate::acpi::madt().cpu_count);
    }),
    ("smp: tasks really run on several cpus at once", || {
        use alloc::sync::Arc;
        let online = crate::percpu::online_count();
        if online < 2 {
            return;
        }
        // Each task spins until every task has started, which is only possible if they all run
        // simultaneously, i.e. on distinct CPUs.
        let n = online.min(4);
        let started = Arc::new(AtomicU32::new(0));
        let seen = Arc::new(AtomicU64::new(0));
        let tasks: alloc::vec::Vec<_> = (0..n)
            .map(|_| {
                let (st, se) = (started.clone(), seen.clone());
                crate::sched::spawn("par", move || {
                    se.fetch_or(1 << crate::percpu::this_cpu().id, Ordering::SeqCst);
                    st.fetch_add(1, Ordering::SeqCst);
                    let t0 = crate::time::uptime_ms();
                    while st.load(Ordering::SeqCst) < n as u32 {
                        assert!(crate::time::uptime_ms() - t0 < 2000, "tasks did not run in parallel");
                        core::hint::spin_loop();
                    }
                })
            })
            .collect();
        for t in &tasks {
            t.join();
        }
        assert!(seen.load(Ordering::SeqCst).count_ones() as usize >= 2, "all tasks ran on one cpu");
    }),
    ("smp: locks and atomics hold up under parallel stress", || {
        use alloc::sync::Arc;
        let spin = Arc::new(spin::Mutex::new(0u64));
        let blocking = Arc::new(crate::sync::Mutex::new(0u64));
        let irq = Arc::new(crate::sync::IrqLock::new(0u64));
        let atomic = Arc::new(AtomicU32::new(0));
        let tasks: alloc::vec::Vec<_> = (0..8)
            .map(|i| {
                let (s, b, q, a) = (spin.clone(), blocking.clone(), irq.clone(), atomic.clone());
                crate::sched::spawn("stress", move || {
                    for k in 0..2000 {
                        *s.lock() += 1;
                        *q.lock() += 1;
                        a.fetch_add(1, Ordering::Relaxed);
                        if k % 10 == 0 {
                            *b.lock() += 1;
                            if (k + i) % 50 == 0 {
                                crate::sched::yield_now();
                            }
                        }
                    }
                })
            })
            .collect();
        for t in &tasks {
            t.join();
        }
        assert_eq!(*spin.lock(), 16_000);
        assert_eq!(*irq.lock(), 16_000);
        assert_eq!(atomic.load(Ordering::Relaxed), 16_000);
        assert_eq!(*blocking.lock(), 1_600);
    }),
    ("smp: wait queues do not lose wakeups across cpus (ping-pong)", || {
        use alloc::sync::Arc;
        let wq_a = Arc::new(crate::sync::WaitQueue::new());
        let wq_b = Arc::new(crate::sync::WaitQueue::new());
        let turn = Arc::new(AtomicU32::new(0));
        const ROUNDS: u32 = 2000;
        let mk = |me: u32, mine: Arc<crate::sync::WaitQueue>, other: Arc<crate::sync::WaitQueue>, turn: Arc<AtomicU32>| {
            crate::sched::spawn("pingpong", move || {
                for _ in 0..ROUNDS {
                    mine.wait_until(|| turn.load(Ordering::SeqCst) == me);
                    turn.store(1 - me, Ordering::SeqCst);
                    other.wake_all();
                }
            })
        };
        let a = mk(0, wq_a.clone(), wq_b.clone(), turn.clone());
        let b = mk(1, wq_b, wq_a, turn);
        a.join();
        b.join();
    }),
    ("smp: tlb shootdown reaches a cpu that cached a kernel mapping", || {
        use alloc::sync::Arc;
        use core::sync::atomic::AtomicBool;
        use x86_64::structures::paging::PageTableFlags as F;
        if crate::percpu::online_count() < 2 {
            return;
        }
        const V: u64 = 0xffff_d000_0010_0000;
        let (fa, fb) = (crate::pmm::alloc_frame().unwrap(), crate::pmm::alloc_frame().unwrap());
        // SAFETY: both frames are ours and mapped in the HHDM.
        unsafe {
            (crate::mem::phys_to_virt(fa) as *mut u64).write(0xAAAA);
            (crate::mem::phys_to_virt(fb) as *mut u64).write(0xBBBB);
        }
        crate::vmm::map(V, fa, F::WRITABLE | F::NO_EXECUTE).unwrap();
        let me = crate::percpu::this_cpu().id;
        let cached = Arc::new(AtomicBool::new(false));
        let go = Arc::new(AtomicBool::new(false));
        let result = Arc::new(AtomicU64::new(0));
        let remote_cpu = Arc::new(AtomicU64::new(u64::MAX));
        let (c2, g2, r2, rc2) = (cached.clone(), go.clone(), result.clone(), remote_cpu.clone());
        let remote = crate::sched::spawn("tlb-remote", move || {
            rc2.store(crate::percpu::this_cpu().id as u64, Ordering::SeqCst);
            // SAFETY: V is mapped (and later remapped) readable.
            assert_eq!(unsafe { (V as *const u64).read_volatile() }, 0xAAAA);
            c2.store(true, Ordering::SeqCst); // the translation is now in this CPU's TLB
            while !g2.load(Ordering::SeqCst) {
                core::hint::spin_loop();
            }
            // SAFETY: V has been remapped to the second frame.
            r2.store(unsafe { (V as *const u64).read_volatile() }, Ordering::SeqCst);
        });
        let t0 = crate::time::uptime_ms();
        while !cached.load(Ordering::SeqCst) {
            assert!(crate::time::uptime_ms() - t0 < 2000, "remote task never ran");
            core::hint::spin_loop();
        }
        assert_ne!(remote_cpu.load(Ordering::SeqCst), me as u64, "remote task shares our cpu; test is meaningless");
        assert_eq!(crate::vmm::unmap(V), Ok(fa));
        crate::vmm::map(V, fb, F::WRITABLE | F::NO_EXECUTE).unwrap();
        go.store(true, Ordering::SeqCst);
        remote.join();
        assert_eq!(result.load(Ordering::SeqCst), 0xBBBB, "remote cpu used a stale translation");
        crate::vmm::unmap(V).unwrap();
        crate::pmm::free_frame(fa);
        crate::pmm::free_frame(fb);
    }),
    ("tasks woken while still leaving their cpu do not deadlock the scheduler", || {
        // A wake that lands while the sleeper is still switching away once let another cpu take
        // it and wait, and cpus waiting like that for each other in a ring never moved again.
        // So: many tasks going to sleep at odd moments, all woken at once, again and again.
        use alloc::sync::Arc;
        use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        fn jitter(seed: &mut u64, most: u64) {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            for _ in 0..*seed % most {
                core::hint::spin_loop();
            }
        }
        let cpus = crate::percpu::count();
        for tasks in [cpus + 1, 2 * cpus, 4 * cpus] {
            let shared = Arc::new((crate::sync::WaitQueue::new(), AtomicU64::new(0), AtomicBool::new(false), AtomicU64::new(0)));
            let sleepers: alloc::vec::Vec<_> = (0..tasks)
                .map(|n| {
                    let shared = shared.clone();
                    crate::sched::spawn("churn", move || {
                        let (wq, round, stop, woken) = &*shared;
                        let mut seed = n as u64 + 1;
                        while !stop.load(Ordering::SeqCst) {
                            let seen = round.load(Ordering::SeqCst);
                            jitter(&mut seed, 300);
                            wq.wait_until_uninterruptible(|| round.load(Ordering::SeqCst) != seen || stop.load(Ordering::SeqCst));
                            woken.fetch_add(1, Ordering::Relaxed);
                        }
                    })
                })
                .collect();
            let (wq, round, stop, woken) = &*shared;
            let (end, mut seed) = (crate::time::uptime_ms() + 1000, 99);
            while crate::time::uptime_ms() < end {
                jitter(&mut seed, 500);
                round.fetch_add(1, Ordering::SeqCst);
                wq.wake_all();
            }
            stop.store(true, Ordering::SeqCst);
            wq.wake_all();
            for t in sleepers {
                t.join();
            }
            assert!(woken.load(Ordering::Relaxed) > 100, "the tasks hardly ran");
        }
        assert_eq!(crate::sched::taken_too_early(), 0, "a task was taken while another cpu still ran it");
    }),
    ("watchdog: a cpu spinning with interrupts off is noticed and reported", || {
        use alloc::sync::Arc;
        use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
        if crate::percpu::count() == 1 {
            return;
        }
        assert_eq!(crate::watchdog::report(), "none\n", "a cpu was already reported stuck");
        let stop = Arc::new(AtomicBool::new(false));
        // Not on the boot processor: it keeps the clock, without which nothing here would wake.
        let spinner = loop {
            let (stop2, placed) = (stop.clone(), Arc::new(AtomicU8::new(0)));
            let placed2 = placed.clone();
            let task = crate::sched::spawn("stuck", move || {
                let _irq = crate::sync::IrqGuard::new();
                let elsewhere = crate::percpu::this_cpu().id != 0;
                placed2.store(if elsewhere { 1 } else { 2 }, Ordering::SeqCst);
                while elsewhere && !stop2.load(Ordering::Relaxed) {
                    // Others must still be able to change page tables meanwhile.
                    crate::smp::service_tlb();
                    core::hint::spin_loop();
                }
            });
            while placed.load(Ordering::SeqCst) == 0 {
                crate::sched::sleep_ms(10);
            }
            if placed.load(Ordering::SeqCst) == 1 {
                break task;
            }
            task.join();
        };
        let t0 = crate::time::uptime_ms();
        while crate::watchdog::report() == "none\n" && crate::time::uptime_ms() - t0 < 15000 {
            crate::sched::sleep_ms(100);
        }
        let report = crate::watchdog::report();
        stop.store(true, Ordering::Relaxed);
        spinner.join();
        assert!(report.contains("stopped ticking") && report.contains("interrupts off"), "no report: {report}");
    }),
    ("initramfs contains /bin/hello as an ELF", || {
        let f = crate::initramfs::find("/bin/hello").expect("no /bin/hello");
        assert_eq!(&f[..4], b"\x7fELF");
    }),
    ("user program runs in ring 3, makes syscalls and exits", || {
        use alloc::string::String;
        let console = crate::vfs::open_path(abi::perm::Cred::ROOT, "/", "/dev/console", abi::open::READ | abi::open::WRITE).unwrap();
        let image = crate::initramfs::find("/bin/hello").unwrap();
        let p = crate::proc::spawn(
            image,
            crate::proc::SpawnSpec {
                name: "hello",
                args: &[String::from("hello"), String::from("a b")],
                env: &[],
                ppid: 0,
                cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT,
                handles: alloc::vec![(0, console.clone()), (1, console.clone()), (2, console)],
            },
        )
        .unwrap();
        assert_eq!(p.wait_exit(), Some(42));
    }),
    ("a position-independent program relocates itself and loads at a different base each run", || {
        use alloc::string::String;
        let image = crate::initramfs::find("/bin/pie").expect("no /bin/pie");
        let run = || {
            let (r, w) = crate::vfs::pipe::create();
            let p = crate::proc::spawn(
                image,
                crate::proc::SpawnSpec { name: "pie", args: &[String::from("pie")], env: &[], ppid: 0, cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w)] },
            )
            .unwrap();
            let mut out = alloc::vec::Vec::new();
            let mut buf = [0u8; 128];
            loop {
                let n = r.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            assert_eq!(p.wait_exit(), Some(7), "pie output: {}", String::from_utf8_lossy(&out));
            String::from_utf8(out).unwrap()
        };
        let (a, b) = (run(), run());
        assert!(a.contains("ok=true") && b.contains("ok=true"), "{a} / {b}");
        assert_ne!(a, b, "two runs of a PIE got the same base");
    }),
    ("a dynamically linked program: interpreter, shared libraries, dlopen and TLS", || {
        use alloc::string::String;
        let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/bin/dyntest", abi::perm::X).expect("no /bin/dyntest");
        let run = || {
            let (r, w) = crate::vfs::pipe::create();
            let p = crate::proc::spawn(
                &image,
                crate::proc::SpawnSpec { name: "dyntest", args: &[String::from("dyntest")], env: &[], ppid: 0, cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
            )
            .unwrap();
            let mut out = alloc::vec::Vec::new();
            let mut buf = [0u8; 128];
            loop {
                let n = r.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            let out = String::from_utf8_lossy(&out).into_owned();
            assert_eq!(p.wait_exit(), Some(9), "dyntest output: {out}");
            out
        };
        let (a, b) = (run(), run());
        assert!(a.contains("dyntest ok") && b.contains("dyntest ok"), "{a} / {b}");
        assert_ne!(a, b, "two runs got the same base");
    }),
    ("a std program dlopens a std cdylib plugin", || {
        use alloc::string::String;
        let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/bin/dltest", abi::perm::X).expect("no /bin/dltest");
        let (r, w) = crate::vfs::pipe::create();
        let p = crate::proc::spawn(
            &image,
            crate::proc::SpawnSpec { name: "dltest", args: &[String::from("dltest")], env: &[], ppid: 0, cwd: String::from("/"),
            cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
        )
        .unwrap();
        let mut out = alloc::vec::Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let out = String::from_utf8_lossy(&out).into_owned();
        assert_eq!(p.wait_exit(), Some(11), "dltest output: {out}");
        assert!(out.contains("hello world #2") && out.contains("unwound through the plugin") && out.contains("dltest ok"), "{out}");
    }),
    ("a std program linked with libc.a: unwinding, C environment and threads (rustc's setup)", || {
        use alloc::string::String;
        let (inode, path) = crate::vfs::open_exec(abi::perm::Cred::ROOT, "/", "/bin/libcmix").expect("no /bin/libcmix");
        let image = crate::proc::FileImage(inode, path);
        let (r, w) = crate::vfs::pipe::create();
        let p = crate::proc::spawn(
            &image,
            crate::proc::SpawnSpec { name: "libcmix", args: &[String::from("libcmix"), String::from("/bin/libcmix")], env: &[String::from("LIBCMIX=from-the-kernel")], ppid: 0,
            cwd: String::from("/"), cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
        )
        .unwrap();
        let mut out = alloc::vec::Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let out = String::from_utf8_lossy(&out).into_owned();
        assert_eq!(p.wait_exit(), Some(0), "libcmix output: {out}");
        assert!(out.contains("libcmix ok"), "{out}");
    }),
    ("C programs run against the Rust libc, statically and dynamically linked", || {
        use alloc::string::String;
        for (path, want) in [("/bin/ctest-static", "ctest ok (static)"), ("/bin/ctest-dyn", "ctest ok (dynamic)")] {
            // From the file, as `spawn` does it, so that the program knows its own path.
            let (inode, canon) = crate::vfs::open_exec(abi::perm::Cred::ROOT, "/", path).expect("C test program missing");
            let image = crate::proc::FileImage(inode, canon);
            let (r, w) = crate::vfs::pipe::create();
            let p = crate::proc::spawn(
                &image,
                crate::proc::SpawnSpec { name: "ctest", args: &[String::from("ctest")], env: &[], ppid: 0, cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
            )
            .unwrap();
            let mut out = alloc::vec::Vec::new();
            let mut buf = [0u8; 256];
            loop {
                let n = r.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            let out = String::from_utf8_lossy(&out).into_owned();
            assert_eq!(p.wait_exit(), Some(5), "{path} output: {out}");
            assert!(out.contains(want) && out.contains("atexit handler"), "{path}: {out}");
        }
    }),
    ("C++ runtime: libc++, exceptions, RTTI, threads (only if built with RUSTOS_CXX_RT)", || {
        use alloc::string::String;
        let Ok(image) = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/bin/cxxtest", abi::perm::X) else {
            crate::println!("skipped: no /bin/cxxtest");
            return;
        };
        let (r, w) = crate::vfs::pipe::create();
        let p = crate::proc::spawn(
            &image,
            crate::proc::SpawnSpec { name: "cxxtest", args: &[String::from("cxxtest")], env: &[], ppid: 0, cwd: String::from("/"),
            cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
        )
        .unwrap();
        let mut out = alloc::vec::Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let out = String::from_utf8_lossy(&out).into_owned();
        assert_eq!(p.wait_exit(), Some(3), "cxxtest output: {out}");
        assert!(out.contains("cxxtest ok") && out.contains("global destructor ran"), "{out}");
    }),
    ("rld: the on-target linker links the C test programs, and the results run", || {
        use alloc::string::String;
        let run = |path: &str, args: &[&str]| -> (Option<i32>, String) {
            let (inode, canon) = crate::vfs::open_exec(abi::perm::Cred::ROOT, "/", path).expect("program missing");
            let image = crate::proc::FileImage(inode, canon);
            let (r, w) = crate::vfs::pipe::create();
            let argv: alloc::vec::Vec<String> = args.iter().map(|a| String::from(*a)).collect();
            let p = crate::proc::spawn(
                &image,
                crate::proc::SpawnSpec { name: "rld-test", args: &argv, env: &[], ppid: 0, cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
            )
            .unwrap();
            let mut out = alloc::vec::Vec::new();
            let mut buf = [0u8; 256];
            loop {
                let n = r.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            (p.wait_exit(), String::from_utf8_lossy(&out).into_owned())
        };
        for (obj, out, want, code) in [("ctest.o", "/tmp/ctest-rld", "ctest ok (static)", 5), ("cfork.o", "/tmp/cfork-rld", "cfork ok (static)", 5)] {
            let o = alloc::format!("/lib/rld-test/{obj}");
            let (st, text) = run("/bin/rld", &["rld", "-pie", "--gc-sections", "-e", "_start", "/lib/rld-test/crt1.o", &o, "-L", "/lib/rld-test", "-l:libc.a", "-o", out]);
            assert_eq!(st, Some(0), "rld {obj}: {text}");
            let (st, text) = run(out, &[&obj[..obj.len() - 2]]);
            assert_eq!(st, Some(code), "{out} output: {text}");
            assert!(text.contains(want), "{out}: {text}");
            crate::vfs::unlink(abi::perm::Cred::ROOT, "/", out).unwrap();
        }
        // Shared objects: relink the interpreter and the plugin libraries on-target over the
        // ones from the build, then run the dynamically linked test programs against them.
        let t = "/lib/rld-test";
        let ok = |args: &[&str]| {
            let (st, text) = run("/bin/rld", args);
            assert_eq!(st, Some(0), "rld {args:?}: {text}");
        };
        ok(&["rld", "-shared", "-z", "defs", "-soname", "ld-rustos.so", "-e", "_start", "--whole-archive", &alloc::format!("{t}/libld.a"), "--no-whole-archive", &alloc::format!("{t}/libcb.a"), "-o", "/lib/ld-rustos.so"]);
        ok(&["rld", "-shared", "-z", "defs", "-soname", "libplug.so", "-L", "/lib", "-l:ld-rustos.so", "--whole-archive", &alloc::format!("{t}/libplug.a"), "--no-whole-archive", &alloc::format!("{t}/libcb.a"), "-o", "/lib/libplug.so"]);
        ok(&["rld", "-shared", "-z", "defs", "-soname", "libplug2.so", "-L", "/lib", "-l:libplug.so", "-l:ld-rustos.so", "--whole-archive", &alloc::format!("{t}/libplug2.a"), "--no-whole-archive", &alloc::format!("{t}/libcb.a"), "-o", "/lib/libplug2.so"]);
        ok(&["rld", "-pie", "--dynamic-linker=/lib/ld-rustos.so", "-e", "_start", &alloc::format!("{t}/crt1.o"), &alloc::format!("{t}/ctest-dyn.o"), "-L", "/lib", "-l:libc.so", "-l:ld-rustos.so", "-o", "/tmp/ctest-dyn-rld"]);
        let (st, text) = run("/tmp/ctest-dyn-rld", &["ctest"]);
        assert_eq!(st, Some(5), "ctest-dyn-rld: {text}");
        assert!(text.contains("ctest ok (dynamic)"), "{text}");
        crate::vfs::unlink(abi::perm::Cred::ROOT, "/", "/tmp/ctest-dyn-rld").unwrap();
        for (path, name, code, want) in [("/bin/dyntest", "dyntest", 9, "dyntest ok"), ("/bin/ctest-dyn", "ctest", 5, "ctest ok (dynamic)")] {
            let (st, text) = run(path, &[name]);
            assert_eq!(st, Some(code), "{path} after relinking: {text}");
            assert!(text.contains(want), "{path} after relinking: {text}");
        }
    }),
    ("fork and exec: copy-on-write isolation, threads, pipes, deaths, no leaked frames", || {
        use alloc::string::String;
        let free = || crate::bufcache::free_or_held();
        let mut round = 0;
        let mut before = 0;
        for (path, want) in [("/bin/cfork-static", "cfork ok (static)"), ("/bin/cfork-dyn", "cfork ok (dynamic)"), ("/bin/cfork-static", "cfork ok (static)")] {
            let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", path, abi::perm::X).expect("cfork missing");
            let (r, w) = crate::vfs::pipe::create();
            let p = crate::proc::spawn(
                &image,
                crate::proc::SpawnSpec { name: "cfork", args: &[String::from("cfork")], env: &[], ppid: 0, cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
            )
            .unwrap();
            let mut out = alloc::vec::Vec::new();
            let mut buf = [0u8; 256];
            loop {
                let n = r.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            let out = String::from_utf8_lossy(&out).into_owned();
            assert_eq!(p.wait_exit(), Some(5), "{path} output: {out}");
            assert!(out.contains(want), "{path}: {out}");
            drop(p);
            drop(r);
            crate::sched::sleep_ms(50);
            // The first runs warm up lazily allocated structures; the last one must not grow.
            round += 1;
            if round == 2 {
                before = free();
            }
        }
        let after = free();
        assert!(after + 8 >= before, "frames leaked by fork/exec: {before} -> {after}");
    }),
    ("process teardown returns all its memory", || {
        use alloc::string::String;
        let image = crate::initramfs::find("/bin/hello").unwrap();
        let before = crate::pmm::free_frames() + crate::kstack::frames_held();
        for _ in 0..3 {
            let p = crate::proc::spawn(
                image,
                crate::proc::SpawnSpec { name: "hello", args: &[], env: &[], ppid: 0, cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT, handles: alloc::vec![] },
            )
            .unwrap();
            // No handles: its writes fail with EBADF, but it still exits 42.
            assert_eq!(p.wait_exit(), Some(42));
        }
        crate::sched::sleep_ms(30);
        assert_eq!(crate::pmm::free_frames() + crate::kstack::frames_held(), before, "frames leaked");
    }),
    ("a process killed by a fault is torn down completely", || {
        use alloc::string::String;
        let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/bin/stdtest", abi::perm::X).unwrap();
        let run = |arg: &str, want: i32| {
            let p = crate::proc::spawn(
                &image,
                crate::proc::SpawnSpec { name: "stdtest", args: &[String::from("stdtest"), String::from(arg)], env: &[], ppid: 0,
                cwd: String::from("/"), cred: abi::perm::Cred::ROOT, handles: alloc::vec![] },
            )
            .unwrap();
            assert_eq!(p.wait_exit(), Some(want), "{arg}");
        };
        run("crash-null", 139); // warm-up: lazily allocated kernel structures
        crate::sched::sleep_ms(30);
        let before = crate::pmm::free_frames() + crate::kstack::frames_held();
        for _ in 0..3 {
            run("crash-null", 139);
            run("crash-stack", 134); // std reports the overflow and aborts
            run("crash-ud", 132);
        }
        crate::sched::sleep_ms(30);
        assert_eq!(crate::pmm::free_frames() + crate::kstack::frames_held(), before, "frames leaked");
    }),
    ("threads exiting while the process exits do not drop the active address space", || {
        use alloc::string::String;
        let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/bin/stdtest", abi::perm::X).unwrap();
        let run = |n: usize| {
            let p = crate::proc::spawn(
                &image,
                crate::proc::SpawnSpec { name: "stdtest", args: &[String::from("stdtest"), String::from("thread-race"), alloc::format!("{n}")],
                env: &[], ppid: 0, cwd: String::from("/"), cred: abi::perm::Cred::ROOT, handles: alloc::vec![] },
            )
            .unwrap();
            assert_eq!(p.wait_exit(), Some(0), "thread-race {n}");
        };
        run(0); // warm-up: lazily allocated kernel structures
        crate::sched::sleep_ms(30);
        let before = crate::pmm::free_frames() + crate::kstack::frames_held();
        for n in 0..400 {
            run(n);
        }
        crate::sched::sleep_ms(30);
        assert_eq!(crate::pmm::free_frames() + crate::kstack::frames_held(), before, "frames leaked");
    }),
    ("tmpfs: create, write, read, readdir, rename, unlink", || {
        use abi::open::*;
        use crate::vfs;
        vfs::mkdir(abi::perm::Cred::ROOT, "/", "/tmp/t").unwrap();
        let f = vfs::open_path(abi::perm::Cred::ROOT, "/", "/tmp/t/a.txt", CREATE | WRITE | READ).unwrap();
        assert_eq!(f.write(b"hello world").unwrap(), 11);
        assert_eq!(f.seek(6, abi::whence::SET).unwrap(), 6);
        let mut b = [0u8; 16];
        assert_eq!(f.read(&mut b).unwrap(), 5);
        assert_eq!(&b[..5], b"world");
        vfs::rename(abi::perm::Cred::ROOT, "/", "/tmp/t/a.txt", "/tmp/t/b.txt").unwrap();
        assert!(vfs::open_path(abi::perm::Cred::ROOT, "/", "/tmp/t/a.txt", READ).is_err());
        let d = vfs::open_path(abi::perm::Cred::ROOT, "/", "/tmp/t", READ | DIR).unwrap();
        assert_eq!(d.readdir().unwrap().unwrap().0, "b.txt");
        assert!(d.readdir().unwrap().is_none());
        assert_eq!(vfs::unlink(abi::perm::Cred::ROOT, "/", "/tmp/t"), Err(abi::Errno::NotEmpty));
        vfs::unlink(abi::perm::Cred::ROOT, "/", "/tmp/t/b.txt").unwrap();
        vfs::unlink(abi::perm::Cred::ROOT, "/", "/tmp/t").unwrap();
        assert!(vfs::read_file(abi::perm::Cred::ROOT, "/", "/etc/motd", abi::perm::R).unwrap().starts_with(b"Welcome to rust_os.\n"));
    }),
    ("devfs null/zero/random and sysfs", || {
        use abi::open::*;
        let mut b = [0xAAu8; 8];
        let z = crate::vfs::open_path(abi::perm::Cred::ROOT, "/", "/dev/zero", READ).unwrap();
        assert_eq!(z.read(&mut b).unwrap(), 8);
        assert_eq!(b, [0; 8]);
        let r = crate::vfs::open_path(abi::perm::Cred::ROOT, "/", "/dev/random", READ).unwrap();
        r.read(&mut b).unwrap();
        assert_ne!(b, [0; 8]);
        let n = crate::vfs::open_path(abi::perm::Cred::ROOT, "/", "/dev/null", WRITE).unwrap();
        assert_eq!(n.write(b"x").unwrap(), 1);
        let up = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/sys/uptime", abi::perm::R).unwrap();
        assert!(up.ends_with(b"\n"));
    }),
    ("kernel stacks: mapped, with an unmapped guard page below", || {
        let k = crate::kstack::KStack::new().unwrap();
        assert!(crate::vmm::translate(k.top() - 1).is_some(), "stack top unmapped");
        assert!(crate::vmm::translate(k.top() - crate::kstack::SIZE as u64).is_some(), "stack bottom unmapped");
        assert!(crate::vmm::translate(k.guard()).is_none(), "guard page is mapped");
        assert!(crate::kstack::is_guard_address(k.guard() + 8));
        assert!(!crate::kstack::is_guard_address(k.top() - 8));
    }),
    ("clocks: monotonic is non-decreasing and sleep_ns is precise", || {
        let a = crate::time::monotonic_ns();
        let b = crate::time::monotonic_ns();
        assert!(b >= a);
        let t0 = crate::time::monotonic_ns();
        crate::sched::sleep_ns(3_500_000);
        let d = crate::time::monotonic_ns() - t0;
        assert!(d >= 3_500_000, "slept only {d} ns");
        assert!(d < 40_000_000, "slept {d} ns");
        if crate::time::has_precise_clock() {
            let mut distinct = 0;
            let mut last = crate::time::monotonic_ns();
            for _ in 0..1000 {
                let t = crate::time::monotonic_ns();
                if t > last {
                    distinct += 1;
                }
                last = t;
            }
            assert!(distinct > 10, "TSC clock shows tick resolution");
        }
    }),
    ("rtc: wall clock is valid, after 2020 and advances with uptime", || {
        let a = crate::rtc::unix_ms().expect("no valid RTC");
        assert!(a > 1_577_836_800_000, "RTC before 2020: {a}");
        crate::sched::sleep_ms(31);
        assert!(crate::rtc::unix_ms().unwrap() >= a + 30);
    }),
    ("acpi: FADT power info and _S5 found", || {
        let p = crate::acpi::power().expect("no FADT");
        assert!(p.fadt.pm1a_cnt != 0, "no PM1a_CNT");
        assert!(p.s5.is_some(), "no \\_S5 in the DSDT");
    }),
    ("pipe: data flows between threads and EOF follows close", || {
        let (r, w) = crate::vfs::pipe::create();
        let t = crate::sched::spawn("writer", move || {
            for i in 0..100u8 {
                w.write(&[i; 100]).unwrap();
            }
        }); // dropping `w` at thread exit closes the write end
        let mut total = 0;
        let mut buf = [0u8; 300];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            total += n;
        }
        assert_eq!(total, 10_000);
        t.join();
    }),
    ("shell script exercises utilities, pipes, redirects and kill", || {
        use alloc::string::String;
        let (r, w) = crate::vfs::pipe::create();
        let sh = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/bin/sh", abi::perm::X).unwrap();
        // Keep fd 0 occupied: without it `pipe()` returns the read end as fd 0 and the first stage of
        // a pipeline inherits its own pipe, so `yes | head` would never see EPIPE.
        let null = crate::vfs::open_path(abi::perm::Cred::ROOT, "/", "/dev/null", abi::open::READ).unwrap();
        let p = crate::proc::spawn(
            &sh,
            crate::proc::SpawnSpec {
                name: "sh",
                args: &[String::from("sh"), String::from("/etc/selftest.sh")],
                env: &[],
                ppid: 0,
                cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT,
                handles: alloc::vec![(0, null), (1, w.clone()), (2, w)],
            },
        )
        .unwrap();
        let mut out = alloc::vec::Vec::new();
        let mut buf = [0u8; 512];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(p.wait_exit(), Some(0));
        let text = String::from_utf8_lossy(&out);
        // Job-start lines like "[7]" carry a pid; drop them.
        let got: alloc::vec::Vec<&str> = text.lines().filter(|l| !l.starts_with('[')).collect();
        let want = [
            "hello world",
            "1 3 14 ",
            "data",
            "a",
            "c",
            "2 2 10 ",
            "2 2 10 ",
            "ls: /nonexistent: no such file or directory",
            "status 1",
            "done",
            "Welcome to rust_os.",
            "Welcome to rust_os.",
            "y",
            "y",
            "4 ",
            "head: /nonexistent: no such file or directory",
            "x is 5 single $X",
            "sh: nosuchcmd: command not found",
            "127",
            "/sys",
            "/",
            "1",
        ];
        assert_eq!(got, want, "script output:\n{text}");
    }),
    ("std port: threads, TLS, futex sync, fs, pipes and spawn all work (stdtest)", || {
        use alloc::string::String;
        let (r, w) = crate::vfs::pipe::create();
        let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/bin/stdtest", abi::perm::X).unwrap();
        let frames_before = crate::bufcache::free_or_held();
        let (f0, h0) = (crate::pmm::free_frames(), crate::kstack::frames_held());
        let p = crate::proc::spawn(
            &image,
            crate::proc::SpawnSpec {
                name: "stdtest",
                args: &[String::from("stdtest")],
                env: &[],
                ppid: 0,
                cwd: String::from("/"),
                cred: abi::perm::Cred::ROOT,
                handles: alloc::vec![(1, w.clone()), (2, w)],
            },
        )
        .unwrap();
        let mut out = alloc::vec::Vec::new();
        let mut buf = [0u8; 512];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let text = String::from_utf8_lossy(&out);
        assert_eq!(p.wait_exit(), Some(0), "stdtest output:\n{text}");
        assert!(text.trim_end().ends_with("stdtest: all passed"), "stdtest output:\n{text}");
        // Threads, stacks, TLS blocks and child processes must all be released.
        drop(p);
        crate::sched::sleep_ms(100);
        // A few frames may be taken once for lazily built kernel structures (page tables);
        // a real leak per thread or process would be far larger.
        // Teardown of the last threads/zombies finishes asynchronously: poll for a while.
        for _ in 0..60 {
            if frames_before.abs_diff(crate::bufcache::free_or_held()) <= 4 {
                break;
            }
            crate::sched::sleep_ms(50);
        }
        let after = crate::bufcache::free_or_held();
        assert!(frames_before.abs_diff(after) <= 4, "frames leaked by multithreaded process: free {f0}->{} held {h0}->{}", crate::pmm::free_frames(), crate::kstack::frames_held());
    }),
    ("memory above 4 GiB is usable (skipped on small machines)", || {
        let Some(f) = crate::pmm::alloc_frame_from(4 << 30) else {
            info!("no RAM above 4 GiB on this machine; skipped");
            return;
        };
        assert!(f >= 4 << 30);
        let p = crate::mem::phys_to_virt(f) as *mut u64;
        // SAFETY: an exclusively owned frame, mapped in the HHDM.
        unsafe {
            for i in 0..512 {
                p.add(i).write_volatile(0x1234_5678_0000_0000 | i as u64);
            }
            for i in 0..512 {
                assert_eq!(p.add(i).read_volatile(), 0x1234_5678_0000_0000 | i as u64);
            }
        }
        crate::pmm::free_frame(f);
    }),
    ("oom: a process that eats all memory is killed, the system survives", || {
        use alloc::string::String;
        if crate::pmm::total_frames() > 512 * 1024 / 4 * 4 {
            info!("oom test skipped: more than 2 GiB of RAM would take too long to fill");
            return;
        }
        let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", "/bin/stdtest", abi::perm::X).unwrap();
        let free0 = crate::bufcache::free_or_held();
        let kills0 = crate::oom::OOM_KILLS.load(core::sync::atomic::Ordering::Relaxed);
        let start = |mode: &str| {
            let (r, w) = crate::vfs::pipe::create();
            let child = crate::proc::spawn(
                &image,
                crate::proc::SpawnSpec {
                    name: "oom-child",
                    args: &[String::from("stdtest"), String::from(mode)],
                    env: &[],
                    ppid: 0,
                    cwd: String::from("/"),
                    cred: abi::perm::Cred::ROOT,
                    handles: alloc::vec![(1, w.clone()), (2, w)],
                },
            )
            .unwrap();
            (child, r)
        };
        // One that offered to go first and holds far less than the hog will.
        let (volunteer, said) = start("oom-volunteer");
        let mut buf = [0u8; 256];
        let mut heard = 0;
        while heard < 6 {
            let n = said.read(&mut buf[heard..]).unwrap();
            assert!(n != 0, "the volunteer ended early");
            heard += n;
        }
        assert_eq!(&buf[..6], b"ready\n");
        let (p, r) = start("oom");
        while r.read(&mut buf).unwrap() != 0 {}
        assert_eq!(p.wait_exit(), Some(137), "the memory hog must be killed (137)");
        assert!(crate::oom::OOM_KILLS.load(core::sync::atomic::Ordering::Relaxed) >= kills0 + 2, "expected the volunteer and then the hog to be killed");
        if volunteer.exit.lock().is_none() && !volunteer.is_exiting() {
            let _ = crate::proc::kill(volunteer.pid);
            panic!("the volunteer survived the hog");
        }
        assert_eq!(volunteer.wait_exit(), Some(-9), "the volunteer must be killed");
        drop(volunteer);
        drop(p);
        for _ in 0..100 {
            if free0.abs_diff(crate::bufcache::free_or_held()) <= 8 {
                return;
            }
            crate::sched::sleep_ms(50);
        }
        panic!("memory not returned after the OOM kill");
    }),
    ("pci: enumeration finds the host bridge and the virtio-blk disk", || {
        let devs = crate::pci::enumerate();
        assert!(devs.iter().any(|d| d.class == 0x06 && d.subclass == 0x00), "no host bridge");
        assert!(devs.iter().any(|d| d.vendor == 0x1AF4 && d.device == 0x1042), "no modern virtio-blk device");
    }),
    ("rfs on virtio-blk: big file round trip, rename, unlink while open", || {
        use abi::open::*;
        use abi::perm::Cred;
        use crate::vfs;
        let root = Cred::ROOT;
        vfs::mkdir(root, "/", "/var/tmp/t").unwrap();
        // 600 KB: larger than the 1 MiB-block cache working set of a single call chain, spans many blocks.
        let data: alloc::vec::Vec<u8> = (0..600_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        let f = vfs::open_path(root, "/", "/var/tmp/t/big.bin", CREATE | WRITE | READ).unwrap();
        let mut off = 0;
        while off < data.len() {
            off += f.write(&data[off..(off + 8192).min(data.len())]).unwrap();
        }
        assert_eq!(f.seek(0, abi::whence::SET).unwrap(), 0);
        let mut back = alloc::vec![0u8; data.len()];
        let mut got = 0;
        while got < back.len() {
            let n = f.read(&mut back[got..]).unwrap();
            assert!(n > 0);
            got += n;
        }
        assert!(back == data, "data mismatch");
        assert_eq!(vfs::stat_path(root, "/", "/var/tmp/t/big.bin").unwrap().size, 600_000);
        vfs::sync_all().unwrap();

        // Rename within the volume keeps the contents; across volumes it is refused.
        vfs::rename(root, "/", "/var/tmp/t/big.bin", "/var/tmp/t/moved.bin").unwrap();
        assert!(vfs::stat_path(root, "/", "/var/tmp/t/big.bin").is_err());
        assert_eq!(vfs::stat_path(root, "/", "/var/tmp/t/moved.bin").unwrap().size, 600_000);
        assert_eq!(vfs::rename(root, "/", "/var/tmp/t/moved.bin", "/tmp/moved.bin"), Err(abi::Errno::XDev));

        // The open handle `f` still refers to the (renamed) file; unlink it and keep reading.
        vfs::unlink(root, "/", "/var/tmp/t/moved.bin").unwrap();
        assert_eq!(f.seek(100, abi::whence::SET).unwrap(), 100);
        let mut b = [0u8; 4];
        assert_eq!(f.read(&mut b).unwrap(), 4);
        assert_eq!(&b, &data[100..104]);
        drop(f); // last handle: the blocks are freed now
        assert_eq!(vfs::unlink(root, "/", "/var/tmp/t"), Ok(()));
    }),
    ("rfs: directories and readdir on disk", || {
        use abi::open::*;
        use abi::perm::Cred;
        let root = Cred::ROOT;
        crate::vfs::mkdir(root, "/", "/var/tmp/dirs").unwrap();
        for i in 0..40 {
            let p = alloc::format!("/var/tmp/dirs/file-{i}");
            crate::vfs::open_path(root, "/", &p, CREATE | WRITE).unwrap().write(p.as_bytes()).unwrap();
        }
        let d = crate::vfs::open_path(root, "/", "/var/tmp/dirs", READ | DIR).unwrap();
        let mut n = 0;
        while let Some((name, kind, _)) = d.readdir().unwrap() {
            assert!(name.starts_with("file-"));
            assert_eq!(kind, abi::FileKind::File);
            n += 1;
        }
        assert_eq!(n, 40);
        assert_eq!(crate::vfs::unlink(root, "/", "/var/tmp/dirs"), Err(abi::Errno::NotEmpty));
        for i in 0..40 {
            crate::vfs::unlink(root, "/", &alloc::format!("/var/tmp/dirs/file-{i}")).unwrap();
        }
        crate::vfs::unlink(root, "/", "/var/tmp/dirs").unwrap();
    }),
    ("permissions: mode bits, ownership and root bypass on tmpfs and rfs", || {
        use abi::open::*;
        use abi::perm::{self, Cred};
        use abi::Errno;
        use crate::vfs;
        const ROOT: Cred = Cred::ROOT;
        const ALICE: Cred = Cred { uid: 1000, gid: 100 };
        const BOB: Cred = Cred { uid: 1001, gid: 100 };
        const EVE: Cred = Cred { uid: 1002, gid: 200 };
        for base in ["/tmp", "/var/tmp"] {
            let dir = alloc::format!("{base}/perm");
            vfs::mkdir(ALICE, "/", &dir).unwrap();
            let st = vfs::stat_path(ALICE, "/", &dir).unwrap();
            assert_eq!((st.uid, st.gid, st.mode), (1000, 100, 0o755), "{base}");

            // Alice creates a private file; the others see the mode bits.
            let file = alloc::format!("{dir}/secret");
            vfs::open_path(ALICE, "/", &file, CREATE | WRITE).unwrap().write(b"s3cret").unwrap();
            vfs::chmod(ALICE, "/", &file, 0o640).unwrap();
            assert!(vfs::open_path(ALICE, "/", &file, READ | WRITE).is_ok());
            assert!(vfs::open_path(BOB, "/", &file, READ).is_ok(), "group read");
            assert_eq!(vfs::open_path(BOB, "/", &file, WRITE).err(), Some(Errno::Acces), "group write");
            assert_eq!(vfs::open_path(EVE, "/", &file, READ).err(), Some(Errno::Acces), "other read");
            assert!(vfs::open_path(ROOT, "/", &file, READ | WRITE).is_ok(), "root bypass");

            // Only the owner or root may chmod; only root may chown.
            assert_eq!(vfs::chmod(BOB, "/", &file, 0o777), Err(Errno::Perm));
            assert_eq!(vfs::chown(ALICE, "/", &file, 1001, abi::ID_UNCHANGED), Err(Errno::Perm));
            vfs::chown(ROOT, "/", &file, 1001, abi::ID_UNCHANGED).unwrap();
            let st = vfs::stat_path(ROOT, "/", &file).unwrap();
            assert_eq!((st.uid, st.gid, st.mode), (1001, 100, 0o640));
            assert_eq!(vfs::open_path(ALICE, "/", &file, WRITE).err(), Some(Errno::Acces), "no longer the owner");

            // Directory permissions: without w, no new entries; without x, no traversal.
            vfs::chmod(ALICE, "/", &dir, 0o555).unwrap();
            assert_eq!(vfs::open_path(ALICE, "/", &alloc::format!("{dir}/new"), CREATE | WRITE).err(), Some(Errno::Acces));
            assert_eq!(vfs::unlink(ALICE, "/", &file), Err(Errno::Acces));
            vfs::chmod(ALICE, "/", &dir, 0o700).unwrap();
            assert_eq!(vfs::stat_path(EVE, "/", &file).err(), Some(Errno::Acces), "search permission");
            assert!(vfs::stat_path(ALICE, "/", &file).is_ok());
            assert!(vfs::open_path(ROOT, "/", &file, READ).is_ok());
            vfs::unlink(ALICE, "/", &file).unwrap();
            vfs::unlink(ALICE, "/", &dir).unwrap();
        }
        // Executables need the x bit; root cannot run plain data files either.
        assert!(vfs::read_file(ALICE, "/", "/bin/hello", perm::X).is_ok());
        assert_eq!(vfs::read_file(ALICE, "/", "/etc/motd", perm::X).err(), Some(Errno::Acces));
        assert_eq!(vfs::read_file(ROOT, "/", "/etc/motd", perm::X).err(), Some(Errno::Acces));
        // The system files are root's: others cannot modify them.
        assert_eq!(vfs::open_path(ALICE, "/", "/etc/motd", WRITE).err(), Some(Errno::Acces));
        assert_eq!(vfs::unlink(ALICE, "/", "/etc/motd"), Err(Errno::Acces));
        assert_eq!(vfs::mkdir(ALICE, "/", "/newdir"), Err(Errno::Acces));
    }),
    ("spawned processes carry the given credentials and may run root-owned 0755 binaries", || {
        use alloc::string::String;
        use abi::perm::Cred;
        // /bin/hello exits 42 whatever its credentials are; what we check is that a non-root
        // process can be started from a root-owned 0755 binary and inherits its parent's cred.
        let image = crate::vfs::read_file(Cred::ROOT, "/", "/bin/hello", abi::perm::X).unwrap();
        let p = crate::proc::spawn(
            &image,
            crate::proc::SpawnSpec {
                name: "hello",
                args: &[],
                env: &[],
                ppid: 0,
                cwd: String::from("/"),
                cred: Cred { uid: 1000, gid: 100 },
                handles: alloc::vec![],
            },
        )
        .unwrap();
        assert_eq!(*p.cred.lock(), Cred { uid: 1000, gid: 100 });
        assert_eq!(p.wait_exit(), Some(42));
    }),
    ("root filesystem: the disk volume is / and the boot counter survives reboots (checked by xtask)", || {
        use abi::open::*;
        use abi::perm::Cred;
        let root = Cred::ROOT;
        // ADR 0012: the RFS volume is the root, with the system on it and a tmpfs at /tmp.
        assert!(crate::vfs::root_on_disk(), "the root is not the disk volume");
        let vol = |p: &str, flags: u32| crate::vfs::open_path(root, "/", p, READ | flags).unwrap().inode().unwrap().volume();
        assert_eq!(vol("/", DIR), vol("/bin/init", 0), "/bin is not on the root volume");
        assert_eq!(vol("/", DIR), vol("/etc/passwd", 0), "/etc is not on the root volume");
        assert_ne!(vol("/", DIR), vol("/tmp", DIR), "/tmp is not a separate tmpfs");
        assert!(crate::vfs::stat_path(root, "/", "/data").is_err(), "the old /data mount point still exists");
        let n = match crate::vfs::read_file(root, "/", "/var/boots", abi::perm::R) {
            Ok(b) => core::str::from_utf8(&b).unwrap().trim().parse::<u32>().unwrap(),
            Err(abi::Errno::NoEnt) => 0,
            Err(e) => panic!("reading /var/boots: {e:?}"),
        };
        let f = crate::vfs::open_path(root, "/", "/var/boots", CREATE | WRITE | TRUNC).unwrap();
        f.write(alloc::format!("{}\n", n + 1).as_bytes()).unwrap();
    }),
];

/// Run a program (stdout and stderr on a pipe) and require exit status 0.
fn run_ok(path: &str, args: &[&str]) {
    use alloc::string::String;
    let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", path, abi::perm::X).expect("program missing");
    let (r, w) = crate::vfs::pipe::create();
    let args: alloc::vec::Vec<String> = args.iter().map(|a| String::from(*a)).collect();
    let p = crate::proc::spawn(
        &image,
        crate::proc::SpawnSpec { name: "selftest", args: &args, env: &[], ppid: 0, cwd: String::from("/"), cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
    )
    .expect("spawn failed");
    let mut out = alloc::vec::Vec::new();
    let mut buf = [0u8; 512];
    while let Ok(n @ 1..) = r.read(&mut buf) {
        out.extend_from_slice(&buf[..n]);
    }
    let status = p.wait_exit();
    assert_eq!(status, Some(0), "{path}: {}", String::from_utf8_lossy(&out));
}

pub fn run_all() -> ! {
    crate::println!("running {} tests", TESTS.len());
    for (name, test) in TESTS {
        crate::print!("test {name} ... ");
        test();
        crate::println!("ok");
    }
    // Everything written to the root disk must be durable before the VM goes away.
    crate::vfs::sync_all().expect("final sync");
    crate::println!("all tests passed");
    qemu::exit(ExitCode::Success)
}
