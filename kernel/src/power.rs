//! Orderly power-off and reboot.
//!
//! Sequence (`shutdown`): refuse new processes, kill every other process and wait for them to
//! exit (so nothing writes any more), flush all filesystems to disk, stop the other CPUs, then
//! ask the platform to power off or reset. Which register does it is platform-specific; we try
//! the FADT's `PM1a_CNT`/`PM1b_CNT` with the `\_S5` sleep type (power off) and `RESET_REG`
//! (reboot) first, then the well-known legacy ports (QEMU/Bochs/VirtualBox, i8042, 0xCF9), and
//! fall back to halting.

use crate::arch::{outb, outw};
use abi::power;
use core::sync::atomic::{AtomicBool, Ordering};

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// True once a shutdown or reboot has begun; `proc::spawn` refuses new processes.
pub fn shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::Acquire)
}

/// Shut down (`power::OFF`) or restart (`power::REBOOT`). `caller_pid` is spared (it is the
/// process that asked, currently inside the syscall). Never returns. Task context only.
pub fn shutdown(kind: u64, caller_pid: u64) -> ! {
    // A second request while one is under way just waits to be taken down.
    if SHUTTING_DOWN.swap(true, Ordering::AcqRel) {
        loop {
            crate::sched::sleep_ms(1000);
        }
    }
    let what = if kind == power::REBOOT { "restarting" } else { "powering off" };
    println!("\nsystem is {what}...");

    // 1. Stop every other process, then wait (bounded) until they are gone.
    for p in crate::proc::list() {
        if p.pid != caller_pid && p.pid != 1 && p.state != "zombie" {
            let _ = crate::proc::kill(p.pid);
        }
    }
    let deadline = crate::time::ticks() + 3 * crate::time::TICK_HZ;
    while crate::time::ticks() < deadline
        && crate::proc::list().iter().any(|p| p.pid != caller_pid && p.pid != 1 && p.state != "zombie")
    {
        crate::sched::sleep_ms(10);
    }

    // 2. Everything cached goes to disk.
    match crate::vfs::sync_all() {
        Ok(()) => println!("filesystems synced"),
        Err(e) => println!("warning: sync failed: {e:?}"),
    }
    // A running network card would keep writing into memory across a reboot.
    crate::net::shutdown();
    crate::wlan::shutdown();
    // A touchpad that this kernel switched over goes back to the firmware's PS/2 emulation.
    crate::i2chid::restore_ec();

    // 3. Only this CPU runs from here on.
    if !crate::smp::begin_panic() {
        crate::arch::halt_forever();
    }
    x86_64::instructions::interrupts::disable();

    // 4. Ask the hardware: ACPI first, then the legacy ports.
    if kind == power::REBOOT {
        acpi_reset();
    } else {
        acpi_poweroff();
    }
    // SAFETY: standard power/reset ports; each write is harmless on machines that ignore it.
    unsafe {
        if kind == power::REBOOT {
            outb(0x64, 0xFE); // i8042: pulse the CPU reset line
            outb(0xCF9, 0x06); // PCI reset control: system + CPU reset
            // Last resort: a triple fault (empty IDT, then take an exception).
            let idtr = [0u8; 10];
            core::arch::asm!("lidt [{}]", "int3", in(reg) idtr.as_ptr(), options(noreturn));
        }
        outw(0x604, 0x2000); // QEMU q35 / ICH9 ACPI PM1a_CNT: SLP_TYP=S5, SLP_EN
        outw(0xB004, 0x2000); // older QEMU / Bochs
        outw(0x4004, 0x3400); // VirtualBox
    }
    println!("power off not supported here; it is now safe to turn the machine off");
    crate::arch::halt_forever()
}

/// Enter S5 through the FADT's PM1 control blocks. Returns if the platform did not comply.
fn acpi_poweroff() {
    let Some(p) = crate::acpi::power() else { return };
    let Some((typa, typb)) = p.s5 else {
        println!("acpi: no \\_S5 object; trying legacy ports");
        return;
    };
    let f = &p.fadt;
    if f.pm1a_cnt == 0 || f.pm1a_cnt > 0xFFFF {
        return;
    }
    let (a, b) = (f.pm1a_cnt as u16, f.pm1b_cnt as u16);
    // SAFETY: PM1 control registers are I/O ports described by the FADT; interrupts are off and
    // only this CPU runs. Enabling ACPI mode via SMI_CMD is the documented handshake.
    unsafe {
        if crate::arch::inw(a) & 1 == 0 && f.smi_cmd != 0 && f.smi_cmd <= 0xFFFF && f.acpi_enable != 0 {
            outb(f.smi_cmd as u16, f.acpi_enable); // firmware switches to ACPI mode (sets SCI_EN)
            for _ in 0..3_000_000 {
                if crate::arch::inw(a) & 1 != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
        }
        // Write with SCI_EN preserved, SLP_TYP and SLP_EN set.
        outw(a, (crate::arch::inw(a) & 1) | acpitab::pm1_s5_value(typa));
        if b != 0 {
            outw(b, (crate::arch::inw(b) & 1) | acpitab::pm1_s5_value(typb));
        }
        // The transition is not instant on real hardware.
        for _ in 0..50_000_000u32 {
            core::hint::spin_loop();
        }
    }
}

/// Reset through the FADT's `RESET_REG`. Returns if it is absent or did not act.
fn acpi_reset() {
    let Some(p) = crate::acpi::power() else { return };
    let f = &p.fadt;
    if !f.reset_supported() {
        return;
    }
    let (addr, val) = (f.reset_reg.addr, f.reset_value);
    // SAFETY: the register location comes from the FADT; interrupts are off, other CPUs stopped.
    unsafe {
        match f.reset_reg.space {
            0 => {
                crate::vmm::ensure_mapped(addr, 1, crate::vmm::MMIO);
                core::ptr::write_volatile(crate::mem::phys_to_virt(addr) as *mut u8, val);
            }
            1 if addr <= 0xFFFF => outb(addr as u16, val),
            2 => {
                // PCI config space: device in bits 32-47, function in 16-31, register offset in 0-15.
                let (dev, func, off) = ((addr >> 32) & 0x1F, (addr >> 16) & 7, addr & 0xFC);
                crate::arch::outl(0xCF8, 0x8000_0000 | (dev as u32) << 11 | (func as u32) << 8 | off as u32);
                outb(0xCFC + (addr & 3) as u16, val);
            }
            _ => return,
        }
        for _ in 0..50_000_000u32 {
            core::hint::spin_loop();
        }
    }
}
