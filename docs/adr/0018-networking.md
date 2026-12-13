# ADR 0018: Networking, first stage (Ethernet, smoltcp, DHCP)

Date: 2026-12-10. Status: accepted. Sockets, and the move of DHCP to userland, are in ADR 0019.

## Context
M19 asks for a TCP/IP stack and real NICs. The real test machine is a Dell Latitude 7490, whose
wired port is an Intel I219. QEMU's `e1000e` (an Intel 82574L) shares its register and descriptor
layout, so one driver can be developed in QEMU and then used on the laptop.

## Decisions
- **Driver first for the real machine, no virtio-net.** `kernel/src/net/e1000e.rs` covers the
  82574L and the PCH I217/I218/I219. virtio-net would only have served QEMU.
- **`smoltcp` is the protocol stack** (DESIGN.md already named it as plumbing). Only the features
  in use are enabled: Ethernet, IPv4, ICMP (with echo replies) and the DHCP client.
- **In the kernel**, behind a small `Nic` trait: one interface, one `net` task, state behind a
  sleeping mutex, status in `/sys/net`.
- **Legacy descriptors.** At first polled every 10 ms, like the other drivers; interrupt driven
  since 2026-12-12 (below).
- **MAC and PHY are reset together on PCH parts** (unless the ME forbids it), and the link-up
  workarounds of Linux's driver (transmit PLL clock, I219 gigabit pointer gap, inter-packet gap)
  run each time the link appears. The first version reset only the MAC to keep the firmware's PHY
  setup; on the Latitude 7490's I219 it received but never transmitted. The driver also asks the
  ME to leave ultra-low-power mode and flushes rings the firmware left behind (I219).
- **No userland API in this stage**, so the ABI is unchanged.

## Real hardware (Latitude 7490, I219-LM)
Getting frames out took several tries. The image that first worked added two things to the previous
one: TCTL is modified in place, keeping "multiple requests" (MULR), and the packet buffer
allocation is written (26 KiB for receive). Which of the two mattered was not isolated. The earlier
additions (PHY reset, link-up workarounds) stay, as Linux does them, though none made it transmit
by itself.

## Gigabit on the I219 (added 2026-12-11; the laptop links at 1000 Mbit/s with it)
After the PHY reset the link came up at 100 Mbit/s. A reset leaves a PCH PHY set to "low-power
link up", which negotiates the lowest common speed, and Linux rewrites that and the gigabit-disable
bit afterwards (`e1000_oem_bits_config_ich8lan`). The driver now does the same, and applies the rest
of Linux's PCH link-up settings.

Only the laptop can test this, a failure there takes away the way of looking at it, and each new
image has to be flashed. So:
- **The setup is on trial** (`crates/linkguard`): it is kept once the gateway has answered five ARP
  requests. With no link after 20 s, no answer 30 s after something started sending, or a stuck
  transmit queue later on, the card is reset into the 100 Mbit/s setup, and `/sys/net` keeps the
  registers it had when it was given up. `nogigabit` skips the trial.
- **`/dev/netctl`** was a root-only device for trying setups and registers on a running machine
  while this problem was being solved. It was removed on 2026-12-12.

A cable plugged in later starts the trial again (`linkguard::Replug`, 2026-12-12): at that moment
the card is in the 100 Mbit/s setup, either because there was no cable to try gigabit on at boot
or because the last one failed it. A link that returns within 5 s is a renegotiation, and one that
returns within 20 s of our own reset is that reset; neither counts, so a setup that fails cannot
start itself again.

## Interrupts (added 2026-12-12)
On the laptop, receiving ran at 2-3 MB/s while sending did 38 MB/s: the peer filled the 32 KiB
TCP window, the ring ran empty and the `net` task slept until the next tick. QEMU had hidden it,
since its network answers within the register write that sends the ACK; with 1 ms of latency added
(`-object filter-buffer,...,queue=tx,interval=1000` on the NIC's netdev) QEMU showed 2.3 MB/s too,
and 21.9 MB/s with the changes below.

- **MSI**, one vector (`0x30`) to the boot CPU: `pci::Device::enable_msi`. The handler touches no
  device register (a message needs no acknowledging to stay quiet; the driver's busy-waits are
  timed by ticks and must not run with interrupts off): it sets a flag and wakes the `net` task.
  Before sleeping, the task masks, reads `ICR` to clear it, sets `IMS` again and looks at the
  ring once more, so no frame is missed. `ITR` limits the card to 8000 interrupts a second.
- **The tick stays** as the longest sleep. It runs the stack's timers, and if the interrupts of
  some card do not arrive, networking behaves as before instead of stopping. `nomsi` on the
  command line does that on purpose; `/sys/net` says `interrupts msi N` (a count) or `polled`.
- **Waking onto an idle CPU** now reschedules it: a task woken by a handler onto its own idle CPU
  used to wait for the next tick.
- **256 receive descriptors** (was 128) and larger TCP buffers (ADR 0019).

## Consequences and limits
- One interrupt vector, no MSI-X, no checksum or segmentation offload; frames are copied.
- A PHY left in SMBus mode (possible after another OS suspended the machine) is reported but not
  recovered; Linux does it by toggling `LANPHYPC` and resetting the PHY.
- IPv4 only, one interface, no static address configuration.
- `nonet` on the kernel command line disables networking.

## Next
ADR 0019 (sockets, `std::net`, DNS, `ping`, `nc`). The interrupt path is confirmed on the laptop's I219
(2026-12-12: 100 MB by plain TCP in 1.3 s, before 45 s).
