# ADR 0018: Networking, first stage (Ethernet, smoltcp, DHCP)

Date: 2026-12-10. Status: accepted; sockets still to be designed.

## Context
M19 asks for a TCP/IP stack and real NICs. The real test machine is a Dell Latitude 7490, whose
wired port is an Intel I219. QEMU's `e1000e` (an Intel 82574L) shares its register and descriptor
layout, so one driver can be developed in QEMU and then used on the laptop.

## Decisions
- **Driver first for the real machine, no virtio-net.** `kernel/src/net/e1000e.rs` covers the
  82574L and the PCH I217/I218/I219. virtio-net would only have served QEMU.
- **`smoltcp` is the protocol stack** (DESIGN.md already named it as plumbing). Only the features
  in use are enabled: Ethernet, IPv4, ICMP (with echo replies) and the DHCP client.
- **In the kernel**, behind a small `Nic` trait: one interface, one `net` task that polls every
  10 ms (at once while frames are queued), state behind a sleeping mutex, status in `/sys/net`.
- **Polled, legacy descriptors**, like the other drivers. No MSI infrastructure yet.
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

## Consequences and limits
- Latency is up to one tick (10 ms) when idle; throughput is bounded by the 128-descriptor receive
  ring per poll. MSI would remove both.
- A PHY left in SMBus mode (possible after another OS suspended the machine) is reported but not
  recovered; Linux does it by toggling `LANPHYPC` and resetting the PHY.
- IPv4 only, one interface, no static address configuration.
- `nonet` on the kernel command line disables networking.

## Next
Socket handles and their ABI (UDP and TCP, `poll` integration), `std::net` in the std port,
`ping` and an `nc`-like tool, DNS; then interrupts.
