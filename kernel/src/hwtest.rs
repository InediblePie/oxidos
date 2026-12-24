//! On-machine hardware tests (`--features hwtest`, built into the `hwtest-installer` image only).
//!
//! Runs after the drivers are up and before `/bin/init`. Unlike the QEMU self-tests, a failing
//! check does not stop the machine: every test returns an [`Outcome`], the result is printed on the
//! console and serial port as it happens (the name first, so a hang shows which test hung), and a
//! full report is saved to `/var/log/hwtest-report.txt` (on the root disk, when the system runs
//! from one) and `/tmp/hwtest-report.txt`. Afterwards the system boots to the shell as usual.
//!
//! Tests must be safe on real machines: no raw disk writes, no power transitions. The root-disk
//! test writes one scratch file in `/var/tmp` and removes it.

use alloc::{format, string::String, vec::Vec};
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub enum Outcome {
    Pass(String),
    Fail(String),
    Skip(String),
    Info(String),
}
use Outcome::*;

type Test = (&'static str, fn() -> Outcome);

const TESTS: &[Test] = &[
    ("cpu: features and state", cpu_features),
    ("apic: mode and cpus", apic_cpus),
    ("acpi: power-off and reset data", acpi_power),
    ("rtc: valid date", rtc_valid),
    ("clock: monotonic and sleeps", clock_basic),
    ("clock: accuracy vs the RTC (3 s)", clock_accuracy),
    ("smp: tasks run on all cpus", smp_parallel),
    ("memory: kernel stack guard pages", kstack_guard),
    ("memory: inventory (RAM, heap, slab, page cache)", memory_inventory),
    ("memory: per-cpu frame caches stay consistent", frame_caches),
    ("memory: slab allocator and heap churn", slab_churn),
    ("memory: RAM above 4 GiB is usable", high_memory),
    ("memory: DMA buffers sit below 4 GiB", dma_low),
    ("pci: device inventory", pci_inventory),
    ("storage: disks and the root volume", storage_info),
    ("root disk: write, sync and read back", root_disk_roundtrip),
    ("net: ethernet controller and link", net_link),
    ("net: DHCP lease (dhcpcd) and gateway ping", net_dhcp),
    ("net: transmit diagnosis (only without a lease; about 40 s)", net_transmit),
    ("userland: /bin/stdtest (SSE, threads, faults, ...)", userland),
    ("userland: PIE/ASLR, interpreter, dlopen, TLS", dynamic_linking),
    ("userland: C library, static + dynamic (float, scanf, spawn, pthreads)", c_library),
    ("userland: fork/exec, copy-on-write, no leaked frames", fork_exec),
];

/// Wait up to `secs` for the network status to satisfy `f`.
fn net_wait<T>(secs: u64, f: impl Fn(&crate::net::Status) -> Option<T>) -> Option<T> {
    let end = crate::time::uptime_ms() + secs * 1000;
    loop {
        if let Some(v) = crate::net::status().as_ref().and_then(&f) {
            return Some(v);
        }
        if crate::time::uptime_ms() > end {
            return None;
        }
        crate::sched::sleep_ms(100);
    }
}

fn net_summary() -> String {
    crate::net::report().trim_end().replace('\n', ", ")
}

fn net_link() -> Outcome {
    if crate::net::status().is_none() {
        return Skip("no supported ethernet controller (or nonet)".into());
    }
    // Auto-negotiation takes a few seconds after the driver starts.
    match net_wait(10, |s| s.link) {
        Some(_) => Pass(net_summary()),
        None => Skip(format!("no link (is a cable plugged in?): {}", net_summary())),
    }
}

/// Ask for a lease with the system's DHCP client.
fn dhcp_lease() -> Result<crate::net::Address, String> {
    // Long enough for a gigabit setup that carries nothing to be given up (`net/mod.rs`).
    let (status, text) = run_user("/bin/dhcpcd", &["dhcpcd", "--once", "--timeout", "60"])?;
    match crate::net::status().and_then(|s| s.config) {
        Some(lease) if status == Some(0) => Ok(lease),
        _ => Err(format!("dhcpcd exit {status:?}: {}", tail(&text))),
    }
}

fn net_dhcp() -> Outcome {
    if crate::net::status().and_then(|s| s.link).is_none() {
        return Skip("no link".into());
    }
    let lease = match dhcp_lease() {
        Ok(l) => l,
        Err(e) => return Fail(format!("link up but no DHCP lease: {e}; {}", net_summary())),
    };
    // Some routers drop pings, so only the lease decides pass or fail.
    let ping = match lease.gateway {
        Some(g) => match (0..3).find_map(|_| crate::net::ping(g, 1000)) {
            Some(us) => format!("gateway {g} answered ping in {us} us"),
            None => format!("gateway {g} did not answer ping"),
        },
        None => "no gateway".into(),
    };
    Pass(format!("{}; {ping}", lease.address))
}

fn net_transmit() -> Outcome {
    match crate::net::status() {
        None => return Skip("no controller".into()),
        Some(s) if s.config.is_some() => return Skip("the network works".into()),
        Some(_) => {}
    }
    let Some(text) = crate::net::diagnose() else { return Fail("no controller".into()) };
    if net_wait(10, |s| s.link).is_none() {
        return Info(format!("no link\n{text}"));
    }
    match dhcp_lease() {
        Ok(lease) => Pass(format!("got {} after changing the setup\n{text}", lease.address)),
        Err(e) => Info(format!("still no lease ({e})\n{text}")),
    }
}

fn cpu_features() -> Outcome {
    use x86_64::registers::control::{Cr0, Cr4, Cr4Flags};
    let cr4 = Cr4::read();
    let mut missing = Vec::new();
    for (f, n) in [(Cr4Flags::OSFXSR, "OSFXSR"), (Cr4Flags::OSXMMEXCPT_ENABLE, "OSXMMEXCPT")] {
        if !cr4.contains(f) {
            missing.push(n);
        }
    }
    let _ = Cr0::read();
    if missing.is_empty() {
        Pass(format!("{} (cr4 {:#x})", crate::cpustate::report(), cr4.bits()))
    } else {
        Fail(format!("CR4 lacks {missing:?}"))
    }
}

fn apic_cpus() -> Outcome {
    let listed = crate::acpi::madt().cpu_count;
    let online = crate::percpu::online_count();
    let mode = if crate::apic::is_x2apic() { "x2apic" } else { "xapic" };
    if online == listed {
        Pass(format!("{mode}, {online} of {listed} cpus online"))
    } else {
        Fail(format!("{mode}, only {online} of {listed} cpus came online"))
    }
}

fn acpi_power() -> Outcome {
    let Some(p) = crate::acpi::power() else { return Fail("no FADT".into()) };
    let f = &p.fadt;
    let reset = if f.reset_supported() { format!("reset reg space {} addr {:#x} val {:#x}", f.reset_reg.space, f.reset_reg.addr, f.reset_value) } else { "no RESET_REG".into() };
    let msg = format!("pm1a {:#x} pm1b {:#x} s5 {:?}; {reset}", f.pm1a_cnt, f.pm1b_cnt, p.s5);
    if p.s5.is_some() && f.pm1a_cnt != 0 { Pass(msg) } else { Fail(msg) }
}

fn rtc_valid() -> Outcome {
    let (raw, unix) = crate::rtc::read_now();
    match unix {
        Some(s) => {
            let (y, mo, d) = acpitab::civil_from_days(s.div_euclid(86400));
            let t = s.rem_euclid(86400);
            Pass(format!("{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02} UTC", t / 3600, t / 60 % 60, t % 60))
        }
        None => Fail(format!("invalid registers {raw:?} (dead CMOS battery?)")),
    }
}

fn clock_basic() -> Outcome {
    let mut last = crate::time::monotonic_ns();
    let mut distinct = 0u32;
    for _ in 0..100_000 {
        let t = crate::time::monotonic_ns();
        if t < last {
            return Fail(format!("monotonic clock went backwards: {last} -> {t}"));
        }
        distinct += (t > last) as u32;
        last = t;
    }
    // 20 sleeps of 1 ms: must never be short, and should not be far too long.
    let mut worst = 0u64;
    let t0 = crate::time::monotonic_ns();
    for _ in 0..20 {
        let a = crate::time::monotonic_ns();
        crate::sched::sleep_ns(1_000_000);
        let d = crate::time::monotonic_ns() - a;
        if d < 1_000_000 {
            return Fail(format!("sleep_ns(1ms) returned after {d} ns"));
        }
        worst = worst.max(d);
    }
    let avg = (crate::time::monotonic_ns() - t0) / 20;
    let detail = format!("{}; {distinct} distinct readings per 100k; 1 ms sleep avg {avg} ns, worst {worst} ns", crate::time::describe().replace('\n', " "));
    if worst > 25_000_000 { Fail(detail) } else { Pass(detail) }
}

/// Wait for the RTC seconds to change; returns the monotonic time of the edge.
fn rtc_edge(last: i64) -> Option<(i64, u64)> {
    let start = crate::time::monotonic_ns();
    loop {
        let (_, s) = crate::rtc::read_now();
        let now = crate::time::monotonic_ns();
        match s {
            Some(s) if s != last => return Some((s, now)),
            None => return None,
            _ => {}
        }
        if now - start > 3_000_000_000 {
            return None;
        }
    }
}

fn clock_accuracy() -> Outcome {
    let (_, Some(s0)) = crate::rtc::read_now() else { return Skip("no valid RTC".into()) };
    let Some((s1, t1)) = rtc_edge(s0) else { return Fail("RTC seconds do not advance".into()) };
    let ticks1 = crate::time::ticks();
    let (mut s, mut t) = (s1, t1);
    for _ in 0..3 {
        match rtc_edge(s) {
            Some((ns, nt)) => (s, t) = (ns, nt),
            None => return Fail("RTC stopped advancing".into()),
        }
    }
    let elapsed_rtc = (s - s1) as u64 * 1_000_000_000;
    let elapsed_mono = t - t1;
    let ticks = crate::time::ticks() - ticks1;
    let err_ppm = (elapsed_mono as i64 - elapsed_rtc as i64) * 1_000_000 / elapsed_rtc as i64;
    let tick_err_ppm = (ticks as i64 * (1_000_000_000 / crate::time::TICK_HZ as i64) - elapsed_rtc as i64) * 1_000_000 / elapsed_rtc as i64;
    let msg = format!("monotonic {err_ppm:+} ppm, lapic tick {tick_err_ppm:+} ppm vs RTC over {} s", s - s1);
    // Edges are only as sharp as the clock: allow two resolution steps on top of 0.5 %.
    let res_ns = if crate::time::has_precise_clock() { 1_000 } else { 1_000_000_000 / crate::time::TICK_HZ as i64 };
    let slack_ppm = 2 * res_ns * 1_000_000 / elapsed_rtc as i64;
    if err_ppm.abs() < 5000 + slack_ppm && tick_err_ppm.abs() < 10_000 + slack_ppm { Pass(msg) } else { Fail(msg) }
}

fn smp_parallel() -> Outcome {
    use alloc::sync::Arc;
    let online = crate::percpu::online_count();
    if online < 2 {
        return Skip("single cpu".into());
    }
    let n = online;
    let started = Arc::new(AtomicU32::new(0));
    let seen = Arc::new(AtomicU64::new(0));
    let tasks: Vec<_> = (0..n)
        .map(|_| {
            let (st, se) = (started.clone(), seen.clone());
            crate::sched::spawn("hw-par", move || {
                se.fetch_or(1 << crate::percpu::this_cpu().id, Ordering::SeqCst);
                st.fetch_add(1, Ordering::SeqCst);
                let t0 = crate::time::monotonic_ns();
                while st.load(Ordering::SeqCst) < n as u32 && crate::time::monotonic_ns() - t0 < 3_000_000_000 {
                    core::hint::spin_loop();
                }
            })
        })
        .collect();
    for t in &tasks {
        t.join();
    }
    let cpus = seen.load(Ordering::SeqCst).count_ones() as usize;
    let msg = format!("{n} tasks ran on {cpus} distinct cpus");
    if cpus == n { Pass(msg) } else { Fail(msg) }
}

fn kstack_guard() -> Outcome {
    let Some(k) = crate::kstack::KStack::new() else { return Outcome::Fail("no memory for a kernel stack".into()) };
    let ok = crate::vmm::translate(k.top() - 1).is_some() && crate::vmm::translate(k.guard()).is_none();
    if ok { Pass("stack mapped, guard page unmapped".into()) } else { Fail("guard page missing".into()) }
}

fn memory_inventory() -> Outcome {
    let total = crate::pmm::total_frames() as u64 * 4;
    let free = crate::pmm::free_frames() as u64 * 4;
    Info(format!(
        "{} MiB usable, {} MiB free, heap in use {} KiB, slab {} KiB, page cache {} KiB, {} OOM kills",
        total / 1024,
        free / 1024,
        crate::heap::used() / 1024,
        crate::heap::slab_pages() * 4,
        crate::pagecache::cached_frames() * 4,
        crate::oom::OOM_KILLS.load(Ordering::Relaxed)
    ))
}

/// Allocate and free a few hundred frames: the free count (which includes the per-cpu caches)
/// must drop and recover by exactly that many, frames must be distinct and zeroed, and running
/// the same on every cpu must not lose or duplicate any.
fn frame_caches() -> Outcome {
    const N: usize = 300;
    let before = crate::pmm::free_frames();
    let mut frames = Vec::with_capacity(N);
    for _ in 0..N {
        match crate::pmm::alloc_frame() {
            Some(f) => frames.push(f),
            None => return Fail("out of frames".into()),
        }
    }
    let during = crate::pmm::free_frames();
    let mut sorted = frames.clone();
    sorted.sort_unstable();
    sorted.dedup();
    // SAFETY: frames we own, mapped in the HHDM.
    let dirty = frames.iter().any(|&f| unsafe { (crate::mem::phys_to_virt(f) as *const u64).read() != 0 });
    for f in frames {
        crate::pmm::free_frame(f);
    }
    let after = crate::pmm::free_frames();
    // Other tasks (usb, flush) may take or return a handful of frames meanwhile.
    let slack = 16;
    if sorted.len() != N {
        return Fail("the same frame was handed out twice".into());
    }
    if dirty {
        return Fail("alloc_frame returned a non-zero frame".into());
    }
    if before.abs_diff(during + N) > slack || before.abs_diff(after) > slack {
        return Fail(format!("free frames {before} -> {during} -> {after} (expected -{N}, then back)"));
    }
    // Every cpu does the same concurrently.
    let n = crate::percpu::count();
    let bad = alloc::sync::Arc::new(AtomicU32::new(0));
    let mut tasks = Vec::new();
    for i in 0..n {
        let bad = bad.clone();
        tasks.push(crate::sched::spawn(&format!("hwtest-frames{i}"), move || {
            for _ in 0..50 {
                let fs: Vec<u64> = (0..100).filter_map(|_| crate::pmm::alloc_frame()).collect();
                let mut s = fs.clone();
                s.sort_unstable();
                s.dedup();
                if fs.len() != 100 || s.len() != 100 {
                    bad.fetch_add(1, Ordering::SeqCst);
                }
                for f in fs {
                    crate::pmm::free_frame(f);
                }
            }
        }));
    }
    for t in tasks {
        t.join();
    }
    let end = crate::pmm::free_frames();
    if bad.load(Ordering::SeqCst) != 0 || before.abs_diff(end) > slack {
        return Fail(format!("concurrent churn: {} bad rounds, free {before} -> {end}", bad.load(Ordering::SeqCst)));
    }
    Pass(format!("{N} frames: free {before} -> {during} -> {after}; {n} cpus churned 5000 frames each"))
}

fn slab_churn() -> Outcome {
    let (used0, slab0) = (crate::heap::used(), crate::heap::slab_pages());
    let mut live: Vec<Vec<u8>> = Vec::new();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for i in 0..20_000usize {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        if live.len() < 4000 && seed % 3 != 0 {
            let size = 1 + (seed >> 8) as usize % 1500; // spans the slab classes and the big heap
            live.push(alloc::vec![(i % 251) as u8; size]);
        } else if !live.is_empty() {
            let k = (seed >> 16) as usize % live.len();
            let v = live.swap_remove(k);
            if v.iter().any(|&b| b != v[0]) {
                return Fail("heap memory was overwritten".into());
            }
        }
    }
    let peak = crate::heap::slab_pages();
    drop(live);
    let (used1, slab1) = (crate::heap::used(), crate::heap::slab_pages());
    // Allow for allocations by other tasks while we ran.
    if used1.abs_diff(used0) > 64 * 1024 {
        return Fail(format!("heap in use {used0} -> {used1} bytes"));
    }
    if slab1 > slab0 + 16 {
        return Fail(format!("slab pages {slab0} -> {peak} (peak) -> {slab1}: empty slabs were not returned"));
    }
    Pass(format!("heap in use {used0} -> {used1} bytes; slab pages {slab0} -> {peak} (peak) -> {slab1}"))
}

fn high_memory() -> Outcome {
    let Some(f) = crate::pmm::alloc_frame_from(4 << 30) else { return Skip("no usable RAM above 4 GiB".into()) };
    let p = crate::mem::phys_to_virt(f) as *mut u64;
    let mut ok = true;
    // SAFETY: an exclusively owned frame, mapped in the HHDM.
    unsafe {
        for i in 0..512 {
            p.add(i).write_volatile(0xA5A5_0000_0000_0000 | (i as u64) << 8 | 1);
        }
        for i in 0..512 {
            ok &= p.add(i).read_volatile() == (0xA5A5_0000_0000_0000 | (i as u64) << 8 | 1);
        }
    }
    crate::pmm::free_frame(f);
    if ok { Pass(format!("frame at {f:#x} written and read back")) } else { Fail(format!("frame at {f:#x} read back wrong data")) }
}

fn dma_low() -> Outcome {
    let Some(b) = crate::dma::DmaBuf::new(4) else { return Fail("no DMA buffer".into()) };
    let end = b.phys() + b.len() as u64;
    if end <= 4 << 30 {
        Pass(format!("buffer at {:#x}", b.phys()))
    } else if crate::pmm::total_frames() as u64 * 4096 <= 3 << 30 {
        Fail(format!("buffer at {:#x} is above 4 GiB although RAM is below", b.phys()))
    } else {
        Info(format!("buffer at {:#x}: no free contiguous run below 4 GiB", b.phys()))
    }
}

fn pci_inventory() -> Outcome {
    let devs = crate::pci::enumerate();
    let mut s = format!("{} devices", devs.len());
    for d in &devs {
        let _ = write!(s, "\n      {:02x}:{:02x}.{} {:04x}:{:04x} {}", d.addr.bus, d.addr.dev, d.addr.func, d.vendor, d.device, crate::pci::class_name(d.class, d.subclass));
    }
    Info(s)
}

fn storage_info() -> Outcome {
    let mut s = String::from("disks:");
    for l in crate::storage::report().lines() {
        let _ = write!(s, "\n      {l}");
    }
    Info(s)
}

fn root_disk_roundtrip() -> Outcome {
    use abi::open::*;
    use abi::perm::Cred;
    let root = Cred::ROOT;
    if !crate::vfs::root_on_disk() {
        return Skip("the system runs from RAM (no root disk)".into());
    }
    let path = "/var/tmp/.hwtest-scratch";
    let mut data = alloc::vec![0u8; 256 * 1024];
    let mut x = 0x2545F4914F6CDD1Du64;
    for b in data.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
    let f = match crate::vfs::open_path(root, "/", path, CREATE | WRITE | TRUNC) {
        Ok(f) => f,
        Err(e) => return Fail(format!("cannot create {path}: {e:?}")),
    };
    let t0 = crate::time::monotonic_ns();
    let mut off = 0;
    while off < data.len() {
        match f.write(&data[off..]) {
            Ok(n) if n > 0 => off += n,
            r => return Fail(format!("write failed at {off}: {r:?}")),
        }
    }
    drop(f);
    if let Err(e) = crate::vfs::sync_all() {
        return Fail(format!("sync failed: {e:?}"));
    }
    let back = crate::vfs::read_file(root, "/", path, abi::perm::R);
    let ms = (crate::time::monotonic_ns() - t0) / 1_000_000;
    let _ = crate::vfs::unlink(root, "/", path);
    let _ = crate::vfs::sync_all();
    match back {
        Ok(b) if b == data => Pass(format!("256 KiB written, synced and verified in {ms} ms")),
        Ok(b) => Fail(format!("data mismatch (read {} bytes)", b.len())),
        Err(e) => Fail(format!("read back failed: {e:?}")),
    }
}

/// Run a user program with stdout/stderr on a pipe; returns (exit status, output).
fn run_user(path: &str, args: &[&str]) -> Result<(Option<i32>, String), String> {
    use alloc::string::ToString;
    let image = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", path, abi::perm::X).map_err(|e| format!("{path} missing: {e:?}"))?;
    let (r, w) = crate::vfs::pipe::create();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let name = path.rsplit('/').next().unwrap_or(path);
    let p = crate::proc::spawn(
        &image,
        crate::proc::SpawnSpec { name, args: &args, env: &[], ppid: 0, cwd: "/".to_string(), cred: abi::perm::Cred::ROOT, handles: alloc::vec![(1, w.clone()), (2, w)] },
    )
    .map_err(|e| format!("spawn {path} failed: {e:?}"))?;
    let mut out = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    let status = p.wait_exit();
    Ok((status, String::from_utf8_lossy(&out).into_owned()))
}

fn tail(text: &str) -> String {
    let t: Vec<&str> = text.lines().rev().take(4).collect();
    t.into_iter().rev().collect::<Vec<_>>().join("\n      ")
}

fn userland() -> Outcome {
    let (status, text) = match run_user("/bin/stdtest", &["stdtest"]) {
        Ok(r) => r,
        Err(e) if e.contains("missing") => return Skip(e),
        Err(e) => return Fail(e),
    };
    let passed = text.lines().filter(|l| l.starts_with("ok ")).count();
    if status == Some(0) && text.trim_end().ends_with("stdtest: all passed") {
        Pass(format!("{passed} checks passed"))
    } else {
        Fail(format!("exit {status:?} after {passed} checks; last output:\n      {}", tail(&text)))
    }
}

/// Run `path` and expect exit status `want` and `marker` in the output.
fn expect_run(path: &str, args: &[&str], want: i32, marker: &str) -> Result<String, String> {
    let (status, text) = run_user(path, args)?;
    if status == Some(want) && text.contains(marker) {
        Ok(text)
    } else {
        Err(format!("{path}: exit {status:?} (want {want}); last output:\n      {}", tail(&text)))
    }
}

fn dynamic_linking() -> Outcome {
    let go = || -> Result<String, String> {
        // A PIE gets a different random base every run (ASLR works with the CPU's RNG source).
        let a = expect_run("/bin/pie", &["pie"], 7, "ok=true")?;
        let b = expect_run("/bin/pie", &["pie"], 7, "ok=true")?;
        if a == b {
            return Err(format!("two runs of /bin/pie loaded at the same base: {}", a.trim_end()));
        }
        let a = expect_run("/bin/dyntest", &["dyntest"], 9, "dyntest ok")?;
        let b = expect_run("/bin/dyntest", &["dyntest"], 9, "dyntest ok")?;
        if a == b {
            return Err("two runs of /bin/dyntest got the same base".into());
        }
        expect_run("/bin/dltest", &["dltest"], 11, "dltest ok")?;
        Ok(String::from("PIE bases differ, interpreter + libs + dlopen + TLS work (std and no_std)"))
    };
    match go() {
        Ok(m) => Pass(m),
        Err(e) if e.contains("missing") => Skip(e),
        Err(e) => Fail(e),
    }
}

fn c_library() -> Outcome {
    let go = || -> Result<String, String> {
        expect_run("/bin/ctest-static", &["ctest"], 5, "ctest ok (static)")?;
        expect_run("/bin/ctest-dyn", &["ctest"], 5, "ctest ok (dynamic)")?;
        Ok(format!("static and dynamic C programs pass on {} cpus (SSE2 floats, 4 pthreads + barrier, spawn, popen)", crate::percpu::online_count()))
    };
    match go() {
        Ok(m) => Pass(m),
        Err(e) if e.contains("missing") => Skip(e),
        Err(e) => Fail(e),
    }
}

fn fork_exec() -> Outcome {
    let free = || crate::bufcache::free_or_held();
    let go = || -> Result<String, String> {
        expect_run("/bin/cfork-static", &["cfork"], 5, "cfork ok (static)")?;
        crate::sched::sleep_ms(50);
        let before = free();
        expect_run("/bin/cfork-dyn", &["cfork"], 5, "cfork ok (dynamic)")?;
        expect_run("/bin/cfork-static", &["cfork"], 5, "cfork ok (static)")?;
        crate::sched::sleep_ms(50);
        let after = free();
        if after + 8 < before {
            return Err(format!("fork/exec leaked frames: {before} -> {after}"));
        }
        Ok(String::from("COW isolation, fork from a threaded process, exec + pipes, fault-killed children; no leaks"))
    };
    match go() {
        Ok(m) => Pass(m),
        Err(e) if e.contains("missing") => Skip(e),
        Err(e) => Fail(e),
    }
}

/// Run everything, save the report, and give the operator a moment to read the screen.
pub fn run() {
    crate::proc::set_next_pid(1000); // keep pid 1 for init
    let mut report = String::new();
    macro_rules! line {
        ($s:expr) => {{
            let s: &str = $s;
            println!("{s}");
            report.push_str(s);
            report.push('\n');
        }};
    }
    line!("==== rust_os hardware test ====");
    for l in crate::cpuinfo::report().lines().take(4) {
        line!(l);
    }
    line!(&format!("memory: {} MiB free of usable RAM", crate::pmm::free_frames() * 4 / 1024));
    line!("");

    let (mut pass, mut fail, mut skip) = (0, 0, 0);
    let mut results = Vec::new();
    for (name, test) in TESTS {
        print!("{name:<52} ");
        if name.starts_with("userland") {
            println!("\n(the 'process N: ... terminated' lines below are deliberate crash tests)");
        }
        let out = test();
        let (tag, msg) = match &out {
            Pass(m) => ("PASS", m),
            Fail(m) => ("FAIL", m),
            Skip(m) => ("SKIP", m),
            Info(m) => ("INFO", m),
        };
        match out {
            Pass(_) => pass += 1,
            Fail(_) => fail += 1,
            Skip(_) => skip += 1,
            Info(_) => {}
        }
        println!("{tag} {msg}");
        results.push(format!("{tag} {name}: {msg}"));
    }
    report.push_str("\n");
    for r in &results {
        report.push_str(r);
        report.push('\n');
    }
    let summary = format!("\n==== {pass} passed, {fail} failed, {skip} skipped ====");
    line!(&summary);
    // Repeat the failures here: the list above has scrolled off a laptop screen by now.
    for r in results.iter().filter(|r| r.starts_with("FAIL")) {
        println!("{r}");
    }

    // Save the report where it can be read later.
    let mut saved = Vec::new();
    if crate::vfs::root_on_disk() {
        let _ = crate::vfs::mkdir(abi::perm::Cred::ROOT, "/", "/var");
        let _ = crate::vfs::mkdir(abi::perm::Cred::ROOT, "/", "/var/log");
    }
    let disk_report = if crate::vfs::root_on_disk() { "/var/log/hwtest-report.txt" } else { "/tmp/hwtest-report.txt" };
    for path in [disk_report, "/tmp/hwtest-report.txt"] {
        if saved.contains(&path) {
            continue;
        }
        let f = crate::vfs::open_path(abi::perm::Cred::ROOT, "/", path, abi::open::CREATE | abi::open::WRITE | abi::open::TRUNC);
        if let Ok(f) = f {
            if f.write(report.as_bytes()).is_ok() {
                saved.push(path);
            }
        }
    }
    let _ = crate::vfs::sync_all();
    println!("report saved to: {}", if saved.is_empty() { "(nowhere: no writable file system)".into() } else { saved.join(", ") });
    println!("(on the machine: `less {disk_report}`; on a PC: `cargo xtask hwtest-report <image or device>`)");

    // Hold the screen for a key (any key, USB/PS2/serial) or 60 s.
    if crate::boot::has_flag("hwtest-nowait") {
        crate::proc::set_next_pid(1);
        return;
    }
    if !crate::vfs::tty::wait_key("Press any key to continue to the shell (it starts by itself after 60 s)...", 60_000_000_000) {
        println!("no key pressed; continuing");
    }
    crate::proc::set_next_pid(1);
}
