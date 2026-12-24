# Hardware support

What rust_os drives today, what has only been tested in QEMU, and a ranked list of stretch goals.
Target machines: AMD E2-9000e laptop (tested, boots), Framework 13 with Ryzen 5 7640U, and a Dell
Inspiron with a Core i7-8557U (8th-gen "Whiskey Lake"-class) CPU.

Legend: **HW** = confirmed on real hardware, **QEMU** = works in QEMU only, **-** = not implemented.

## Testing on a real machine

`cargo xtask hwtest-installer` builds `target/rustos-hwtest-installer.img` (dd it to a stick like the
normal installer). Booting it runs the on-hardware suite (`kernel/src/hwtest.rs`: CPU features, APIC,
ACPI power data, RTC, clock accuracy against the RTC, SMP, stack guards, PCI/disk inventory, a root-disk
write-read-verify, and the whole userland `stdtest` including SSE and deliberate crashes) and prints
one PASS/FAIL/SKIP/INFO line each. The report is saved to `/var/log/hwtest-report.txt` on the stick; read it
on the PC with `cargo xtask hwtest-report /dev/sdX`. Paste the report here under the machine's results.
The production `cargo xtask installer` image contains none of this.

## Supported today

| Area | Driver | Status | Notes |
|---|---|---|---|
| Boot | Limine 9.x, UEFI only | HW (E2-9000e) | Secure Boot off. No legacy BIOS. |
| CPU / SMP | LAPIC/IO-APIC, AP bring-up, 100 Hz timer | HW (single laptop) | xAPIC, and x2APIC when the firmware enables it (QEMU-tested). |
| Display | Limine framebuffer text console | HW | RAM character grid, never reads VRAM. |
| Graphics | `kernel/src/gpu` (ADR 0024) | HW (Intel UHD 620 `8086:5917`), QEMU (software) | Intel Gen9: blitter, render engine (scaled copies and video, ADR 0029), page flips, cursor, firmware mode only. Other ids of the generation are untested. Elsewhere the CPU draws. |
| Pointer (PS/2 port) | `kernel/src/mouse.rs` | HW (Latitude 7490 touchpad before the I2C driver), QEMU | Mouse protocol; a laptop touchpad answers as one. A Synaptics pad is switched to its absolute mode for gestures (never run on one). |
| Touchpad (I2C-HID) | `kernel/src/{i2c,i2chid,ec}.rs`, `crates/gfxabi/src/{hid,touchpad}.rs` | HW (Latitude 7490: ALPS `044E:121F` on Intel LPSS `8086:9d61`) | Precision Touchpad reports, GPIO interrupt, tap-and-drag, two-finger scrolling (ADR 0030). Addresses are a fixed list, the interrupt and embedded-controller steps are for that Dell's firmware. Not in QEMU. |
| Keyboard (PS/2) | i8042 via IO-APIC | HW | Laptop keyboards are almost always PS/2 behind the EC. Absence of an i8042 is tolerated. |
| Keyboard (USB) | xHCI + HID boot protocol (`kernel/src/usb`) | QEMU | Root-port devices present at boot only. |
| USB storage | xHCI + bulk-only SCSI (`usb/mod.rs`) | QEMU | Same limits. Mounted as the root only with a `rustos-root` partition. |
| SATA (AHCI) | `kernel/src/ahci.rs` | HW (E2-9000e) | Polled, one command at a time. BIOS must use AHCI mode, not IDE. |
| Installer | `cargo xtask installer`, `install` | HW (E2-9000e) | Wipes + installs onto any raw disk (see below). |
| NVMe | `kernel/src/nvme.rs` | QEMU | Polled, one queue pair, 4 KiB PRP, namespace 1. |
| virtio-blk | `virtio_blk.rs` | QEMU | |
| Ethernet (Intel e1000e) | `kernel/src/net/e1000e.rs` | HW (I219-LM `8086:15d7`), QEMU (82574L) | DHCP and ping only, no sockets yet (ADR 0018). I217/I218 and other I219 ids are untested. |
| Serial | 16550 COM1 | HW if present | |
| CPU clocks | `/sys/cpu`, `cpustate.rs` | HW (i7-8650U HWP; AMD fam 15h read only) | Intel hardware P-states are turned on (`nohwp` leaves them alone). Elsewhere read only. |
| Sound | `kernel/src/audio` (ADR 0028) | HW (ALC256 on `8086:9d71`; not yet heard by anyone), QEMU | Intel HD Audio playback: speaker and headphone socket. No recording, no AMD ACP, no HDMI. |
| Power | QEMU ports, i8042/0xCF9 reset | QEMU only | ACPI S5 (FADT PM1 + DSDT `_S5`) and RESET_REG implemented; not yet confirmed on hardware. |

## Installing onto the laptop's internal disk
1. `cargo xtask installer`, then `sudo dd if=target/rustos-installer.img of=/dev/sdX bs=4M conv=fsync status=progress`.
   The stick includes the development toolchain (rustc, cargo, about 450 MiB) unless you build it
   with `RUSTOS_TOOLCHAIN=0 cargo xtask installer`; building it with the toolchain needs rustc and
   cargo for rust_os (`tools/rustc/build.sh`, `tools/rustc/build-cargo.sh`, see docs/SELFHOST.md).
2. Boot the laptop from the stick (UEFI, Secure Boot off). The stick is a complete rust_os system
   (its own root partition); the welcome message says how to install.
3. `install` lists the disks (same as `cat /sys/disks`); the stick shows as `in-use(root)` and can never be a target.
4. `install disk0` (the internal SATA disk): type `erase` to confirm. It wipes the old partition tables, writes a 64 MiB EFI partition (Limine, kernel, initramfs, made from the stick's `/boot`) and a `rustos-root` partition with a copy of the system (`/bin /lib /etc /boot /usr`, the toolchain unless `--no-toolchain`), verifies the EFI partition and writes the GPT last. It measures the system first and refuses before writing anything if the disk is too small.
5. `reboot`, pull the stick. If the firmware does not find the disk, choose it in the boot menu; the installer relies on the UEFI fallback path (`EFI/BOOT/BOOTX64.EFI`), it does not create a boot entry.
A disk installed before ADR 0012 (with a `rustos-data` partition) is not used by the new kernel; reinstall it.
Firmware setup on the E2: SATA mode = AHCI (if `/sys/disks` is empty and the boot log says "IDE/legacy mode", that is why), UEFI boot, Secure Boot off.

Kernel command line switches (put `cmdline: noxhci nonvme noahci` in `limine.conf` on the ESP):
`noxhci` skips USB entirely, `nonvme` skips NVMe, `noahci` skips SATA. Use them first if a new machine hangs at boot.

Disk safety rule: only `virtio-blk` may be used as a whole disk. Any other disk (NVMe, USB) is
touched only if its GPT has a partition of type `gpt::TYPE_RUSTOS_ROOT` (or it is offered raw as `/dev/diskN`, root only, for `install`). The kernel never writes
anywhere else, so the machine's own OS drive is safe *as long as* it has no such partition. Still,
**boot the USB stick and do not point the OS at a disk you care about until it has proven itself.**

## Per-machine notes

### Dell Latitude 7490 (Intel 8th gen)
Installing to the NVMe drive works. Ethernet (Intel I219-LM, `8086:15d7`) works as of 2026-12-11:
DHCP lease from a home router, and it answers pings from another computer. It linked at **100 Mbit/s**; the first image, which did not reset the
PHY, linked at 1000 on this laptop. The driver now reapplies the PHY's low-power-link-up and gigabit
bits after the reset and falls back to 100 if that does not work (ADR 0018); **the link is at
1000 Mbit/s again with that image (2026-12-11, reported by the user).** `/sys/net` ends with a log of
what was tried.

`/sys/stuck` lists any processor that stopped taking timer ticks (interrupts off for more than 4 s)
and where it was; `none` is the healthy answer. The other processors keep running, so it can be
read over SSH.

`cat /sys/net` shows the state. With no lease: `wire_sent` 0 means the chip does not transmit;
`wire_sent` counting up with `dhcp_replies` 0 means nothing answers; `dhcp_replies` above 0 means the
stack rejects the answers. The hardware-test image then also tries other bring-up setups and shows
them under `diagnosis:`. `nophyreset` or `nonet` on the kernel command line if it misbehaves.

### AMD E2-9000e (tested)
Boots, PS/2 keyboard works, 1700 MHz P-state3 reported. Storage is SATA (AHCI), which works now (installs to the internal disk have been done).
2026-11-15: the hardware-test installer panicked at boot ("memory allocation of 24679424 bytes
failed": its initramfs carried a second system inside the 32 MiB kernel heap); fixed by ADR 0012
(the stick boots from its root partition, tmpfs no longer uses the heap). Needs a re-test.

### Framework 13, Ryzen 5 7640U (Phoenix)
- Keyboard: PS/2 through the Framework EC, so the existing driver should work. Touchpad is
  I2C-HID (PIXA/Framework) on a DesignWare I2C controller: **not supported** (see stretch goals).
- Storage: NVMe M.2 (driver added; the internal drive has its own OS: leave it alone). USB4/USB-C ports
  hang off xHCI controllers: the stick should work in a port. If it does not enumerate, try a
  different port: the two xHCI controllers on Phoenix behave differently, and USB4 ports route
  through a router that may need time or firmware setup.
- Likely trouble: AMD-Vi (IOMMU) is enabled by the firmware; DMA works unless the BIOS enables
  "DMA protection"/pre-boot DMA remapping, in which case xHCI/NVMe DMA faults. Turn it off in the
  BIOS if USB or NVMe reads fail. Unusual ACPI/MADT layouts (many cores/threads) are untested.
- Wi-Fi (MediaTek MT7922), GPU (RDNA3 iGPU), audio, battery, fingerprint: no drivers.

### Dell Inspiron, Core i7-8557U (Whiskey Lake)
- Keyboard: PS/2 through the EC. Touchpad: I2C-HID via Intel LPSS (Intel Serial IO) DesignWare
  controllers: not supported.
- Storage: usually NVMe, **but** many Dells ship with SATA mode set to "RAID On", which makes the
  NVMe drive invisible to every OS without Intel RST/VMD drivers. Change it to "AHCI/NVMe" in the
  BIOS (this can break an installed Windows boot, so check before changing anything).
- USB: xHCI in the PCH. USB-C/Thunderbolt 3 ports may sit behind a Titan Ridge controller; use a
  plain USB-A port.
- Hybrid graphics (Intel UHD 620, maybe AMD Radeon 5xx): only the GOP framebuffer is used.

## Stretch goals (rough priority order)

1. **I2C-HID on other machines, and keyboards.** The Latitude 7490's touchpad works (ADR 0030)
   without reading ACPI properly; other laptops need that. DesignWare I2C controller (AMD:
   `AMDI0010`/`AMDI0019`; Intel
   LPSS: PCI `8086:9dxx` function class 0x0C80). Needs: ACPI namespace parsing to find the device
   (`PNP0C50` HID-over-I2C, its address, `_CRS` I2C resource and GPIO/IRQ resource, `_DSM` for the
   HID descriptor address). Without an AML interpreter, as a shortcut the DSDT can be scanned for
   the `_CID PNP0C50` device; or use the `acpi` crate with an `aml` interpreter. Then I2C
   master-mode transfers (poll), HID report descriptor parsing (touchpad: Windows Precision
   Touchpad collection), then a pointer-device abstraction (a `/dev/mouse` node). Interrupts are
   GPIO-routed (AMD GPIO controller `AMDI0030`, Intel pinctrl): polling at 100 Hz is acceptable
   first. Cannot be tested in QEMU (no DesignWare model); needs real hardware iteration, so do it
   with serial logging and a USB-stick feedback loop.
2. **ACPI power: real shutdown/reboot.** Implemented (FADT `PM1a/b_CNT`, DSDT `_S5`, `RESET_REG`);
   needs confirming on each laptop.
3. **USB hubs, hotplug, interrupts.** xHCI port-status-change events, hub class driver (external hubs,
   most laptop docks), MSI/MSI-X instead of polling, a real device model so unplugging a stick does
   not hang the volume.
4. **AHCI follow-ups.** Driver exists (polled, 4 KiB per command). Missing: NCQ/multi-slot queueing, interrupts, 4Kn-sector GPT, hot-plug, ATAPI, port multipliers, IDE-mode controllers.
5. **NVMe improvements.** Multiple namespaces, queue depth > 1, MSI-X, PRP lists for multi-page
   transfers, `Flush` only when a volatile cache is present, `Identify` controller strings in logs.
   Intel VMD/RST: out of scope, document only.
6. **IOMMU (AMD-Vi / VT-d).** Parse IVRS/DMAR, map DMA buffers explicitly; required to run with
   firmware DMA protection on and as hardening against rogue USB4/Thunderbolt devices.
7. **Timekeeping.** TSC-deadline or HPET calibration (some machines have no usable PIT), x2APIC support (needed above 255 CPUs and on some firmware).
8. **Power management.** Idle states (`mwait`/C-states), P-state *control* (AMD fam 17h+/19h use
   CPPC MSRs, not the fam-15h layout), thermal zones, fan, battery and lid via the EC/ACPI.
9. **Graphics.** Native modesetting (AMD amdgpu is huge; Intel Gen9 is more tractable) and fast
   framebuffer via PAT write-combining. GOP resolution selection for hi-DPI panels.
10. **Networking, more devices.** Intel PCI Ethernet is done (above). Next candidates: USB Ethernet
    (CDC-ECM/ASIX/Realtek, for machines without a port) and Realtek r8169. Wi-Fi needs firmware
    blobs: the Latitude 7490's Intel 8265 works with WPA2-Personal (ADR 0023: it joins, gets an
    address and serves SSH); MT7922 and Intel 9560 are not planned.
11. **Audio** (Intel HDA is done; AMD ACP/Ryzen audio, HDMI, recording), **Bluetooth** (USB btusb), **webcam** (UVC),
    **SD card reader** (Realtek USB/PCI), **fingerprint reader**: low priority.
12. **Security / robustness.** SMEP/SMAP, guard pages on kernel stacks, Secure Boot signing
    (shim + MOK), bounds checks on device-supplied sizes in drivers.

## Debugging on real hardware
- Everything logs to the framebuffer and COM1. Laptops usually have no serial port: take photos of
  the screen, or watch `dmesg`-style lines: `xhci ...`, `nvme ...`, `vfs: ...`.
- If the screen freezes during boot, reboot with `cmdline: noxhci nonvme` to bisect.
- `cargo xtask usb` rebuilds the stick image; `RUSTOS_BUS=usb|nvme cargo xtask usb-test` repeats the
  QEMU persistence test through the xHCI or NVMe path. A keyboard check without PS/2:
  `RUSTOS_QEMU_EXTRA="-machine q35,i8042=off" cargo xtask start`, then `cargo xtask monitor "sendkey h"`.
