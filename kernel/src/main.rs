#![no_std]
#![no_main]

#[macro_use]
mod print;
mod acpi;
mod apic;
mod audio;
mod arch;
mod boot;
mod bufcache;
mod console;
mod dma;
mod ec;
mod cpuinfo;
mod cpustate;
mod kstack;
mod futex;
mod ipc;
mod gdt;
mod gpu;
mod idt;
mod initramfs;
mod i2c;
mod i2chid;
mod input;
mod heap;
mod keyboard;
mod mem;
mod mouse;
mod net;
mod pci;
mod percpu;
mod pmm;
mod entropy;
mod rtc;
mod power;
mod oom;
mod pagecache;
mod proc;
mod signal;
mod sched;
mod smp;
mod sync;
mod syscall;
mod umem;
mod usercopy;
mod vfs;
mod virtio_blk;
mod watchdog;
mod wlan;
mod qemu;
mod serial;
mod time;
mod storage;
mod nvme;
mod ahci;
mod usb;
mod vmm;
#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "hwtest")]
mod hwtest;

extern crate alloc;

use core::panic::PanicInfo;
use limine::memory_map::EntryType;

fn memmap_type_name(t: EntryType) -> &'static str {
    if t == EntryType::USABLE {
        "usable"
    } else if t == EntryType::RESERVED {
        "reserved"
    } else if t == EntryType::ACPI_RECLAIMABLE {
        "acpi reclaimable"
    } else if t == EntryType::ACPI_NVS {
        "acpi nvs"
    } else if t == EntryType::BAD_MEMORY {
        "bad"
    } else if t == EntryType::BOOTLOADER_RECLAIMABLE {
        "bootloader reclaimable"
    } else if t == EntryType::EXECUTABLE_AND_MODULES {
        "kernel/modules"
    } else if t == EntryType::FRAMEBUFFER {
        "framebuffer"
    } else {
        "unknown"
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    serial::init();

    if !boot::BASE_REVISION.is_supported() {
        // Nothing else is trustworthy without a supported protocol revision.
        println!("limine base revision not supported");
        arch::halt_forever();
    }

    let fb_ok = boot::FRAMEBUFFER
        .get_response()
        .and_then(|r| r.framebuffers().next())
        .map(|fb| console::init(&fb))
        .unwrap_or(false);

    info!("rustos kernel booting (M11)");
    if !fb_ok {
        warn!("no usable 32bpp framebuffer; serial output only");
    }
    if let Some(b) = boot::BOOTLOADER_INFO.get_response() {
        info!("bootloader: {} {}", b.name(), b.version());
    }
    if let Some(h) = boot::HHDM.get_response() {
        info!("hhdm offset: {:#x}", h.offset());
    }
    if let Some(r) = boot::RSDP.get_response() {
        info!("rsdp: {:#x}", r.address());
    }
    match boot::MODULES.get_response() {
        Some(m) => info!("modules: {}", m.modules().len()),
        None => info!("modules: none"),
    }
    if let Some(map) = boot::MEMORY_MAP.get_response() {
        let mut usable = 0u64;
        for e in map.entries() {
            debug!("  {:#012x}-{:#012x} {}", e.base, e.base + e.length, memmap_type_name(e.entry_type));
            if e.entry_type == EntryType::USABLE {
                usable += e.length;
            }
        }
        info!("usable memory: {} MiB", usable / (1024 * 1024));
    }

    init_cpu_and_interrupts();
    pmm::init();
    vmm::init_kernel_space();
    heap::init();
    pmm::init_zero_page();
    cpuinfo::init();
    info!("cpu state: {}", cpustate::report());
    rtc::init();
    entropy::init();
    sched::init();
    syscall::init();
    smp::init();
    watchdog::init();
    let pci_devices = pci::init();
    let disks = storage::probe(&pci_devices);
    vfs::init(disks);
    wlan::init(&pci_devices);
    gpu::init(&pci_devices);
    audio::init(&pci_devices);
    net::init(&pci_devices);
    if let Err(e) = serial::init_rx() {
        warn!("serial input unavailable: {e}");
    }

    #[cfg(feature = "selftest")]
    selftest::run_all();

    #[cfg(not(feature = "selftest"))]
    {
        #[cfg(feature = "hwtest")]
        hwtest::run();
        run_init();
    }
}

/// Start `/bin/init` on the console and wait for it. If init ever exits, there is nothing left to do.
#[cfg(not(feature = "selftest"))]
fn run_init() -> ! {
    use alloc::string::String;
    let console = vfs::open_path(abi::perm::Cred::ROOT, "/", "/dev/console", abi::open::READ | abi::open::WRITE).expect("open /dev/console");
    let (inode, path) = vfs::open_exec(abi::perm::Cred::ROOT, "/", "/bin/init").expect("no /bin/init on the root filesystem");
    let image = proc::FileImage(inode, path);
    let init = proc::spawn(
        &image,
        proc::SpawnSpec {
            name: "init",
            args: &[String::from("init")],
            env: &[],
            ppid: 0,
            cwd: String::from("/"),
            cred: abi::perm::Cred::ROOT,
            handles: alloc::vec![(0, console.clone()), (1, console.clone()), (2, console)],
        },
    )
    .expect("failed to start init");
    let status = init.wait_exit();
    panic!("init exited with status {status:?}");
}

fn init_cpu_and_interrupts() {
    cpustate::init_cpu();
    gdt::init();
    idt::init();
    info!("gdt and idt loaded");

    let rsdp = boot::RSDP.get_response().expect("no RSDP from bootloader");
    acpi::init(rsdp.address() as u64).expect("ACPI init failed");
    let madt = acpi::madt();
    info!(
        "acpi: {} cpu(s), lapic {:#x}, {} io-apic(s)",
        madt.cpu_count,
        madt.lapic_addr,
        madt.ioapics.iter().flatten().count()
    );

    apic::disable_pic();
    apic::init_lapic();
    info!("lapic enabled ({}), id {}", if apic::is_x2apic() { "x2apic" } else { "xapic" }, apic::lapic_id());
    time::init();
    match keyboard::init() {
        Ok(()) => info!("keyboard irq routed"),
        Err(e) => warn!("keyboard unavailable: {e}"),
    }
    x86_64::instructions::interrupts::enable();
    info!("interrupts enabled");
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Only one CPU reports; the others are stopped by NMI before we touch any lock.
    if !smp::begin_panic() {
        arch::halt_forever();
    }
    // SAFETY: we are panicking and will never run normal code again, so a
    // lock held by the interrupted code must not block the panic message.
    unsafe {
        serial::force_unlock();
        console::force_unlock();
    }
    // Put the console back on screen if a program had it.
    gpu::panic_restore();
    console::resume();
    println!("\n*** KERNEL PANIC ***\n{info}");
    #[cfg(feature = "selftest")]
    qemu::exit(qemu::ExitCode::Failed);
    #[cfg(not(feature = "selftest"))]
    arch::halt_forever()
}
