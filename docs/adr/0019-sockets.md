# ADR 0019: Sockets, loopback, DNS and a userland DHCP client

Date: 2026-12-11. Status: accepted. Follows ADR 0018.

## Context
Networking stopped inside the kernel: `smoltcp` did DHCP and ping, and programs could not use
any of it. M19 asks for sockets, `std::net`, `ping` and `nc`.

## Decisions
- **A socket is an open file** (`kernel/src/net/socket.rs`). `read`, `write`, `close`, `dup`,
  `poll` and `O_NONBLOCK` work on it as on a pipe; the rest is thirteen calls from number 90
  (ABI v11, `docs/ABI.md`). IPv4 only. Types: TCP, UDP and ICMP echo.
- **An ICMP echo socket type instead of raw sockets.** `ping` needs nothing more, so it runs
  without privileges and nobody can forge packets.
- **All protocol state is behind the stack's sleeping mutex.** The open file holds an id, a
  wait queue and an atomic of readiness bits, because `poll` runs with interrupts off. Closing
  may happen under a spin lock, so it only records the id; the stack collects it on its next
  step.
- **Socket calls drive the stack** as well as the `net` task, so loopback traffic does not wait
  for a timer tick.
- **`listen` is several listening `smoltcp` sockets** (`smoltcp` has no backlog), refilled as
  connections are established. At most 8 queued per listener and 128 protocol sockets in all,
  TCP buffers of 32 KiB each way, more while a shared 4 MiB of extra kernel heap lasts (since
  2026-12-12; the receive buffer is the window, which bounds throughput per round trip):
  256 KiB receive and 64 KiB send for connections made with `connect`, 64 KiB receive for those a
  listener takes. About 12 MiB at worst.
- **`smoltcp`'s TCP timeout is set only while it can mean "the peer is gone"** (connecting,
  half-open, data unacknowledged). Left on, it would abort idle connections.
- **Loopback lives in the device layer** (`kernel/src/net/phy.rs`): `smoltcp` has none, so the
  one interface also owns `127.0.0.1` and frames the stack addresses to itself come back as
  input. A frame from the wire that claims a 127/8 address is dropped, or it could reach
  services that listen only locally. `nonet` leaves the controller alone; loopback still works.
- **DHCP moved to userland** (`/bin/dhcpcd`, state machine in `crates/dhcp`). The kernel only
  applies an address (`netif_config`, root). DHCP can then be a service (ADR 0020) that is
  stopped, restarted or replaced like any other.
- **DNS is in userland**, in `std`'s `ToSocketAddrs`: `/etc/hosts`, then `localhost`, then the
  servers of `/etc/resolv.conf`, which `dhcpcd` writes. The wire format is in `crates/dns`,
  copied into `std` like `crates/abi`.
- **`std::net` is the API.** What it has no names for (ping sockets, the interface's address) is
  in `std::os::rustos::net`.
- **Ports below 1024 need root** to bind. Anyone may connect, listen above that and ping.

## Consequences and limits
- The machine has no network until `dhcpcd` runs; disabling the service leaves only loopback.
- No IPv6, no static address tool, one wired interface, no multicast.
- No IP fragmentation: a datagram carries at most 1472 bytes.
- ICMP errors are not reported: an unreachable host shows as a timeout, and `ping -t` does not
  say where the packet died.
- `std` returns "unsupported" for linger, keepalive and multicast.
- The C library's sockets (added 2026-12-11) are a translation layer in `rlibc/src/net.rs`.
  Headers use Linux's values for constants and structure layouts, so C code needs no changes;
  the library converts `sockaddr_in` and option numbers to the kernel's. Only IPv4 TCP and UDP
  exist: `socketpair`, `sendmsg`/`recvmsg`, `select`, `gethostbyname`, `getnameinfo`, `MSG_OOB`,
  keepalive, linger and ping sockets do not. Unknown options fail with `ENOPROTOOPT`, except
  buffer sizes and address reuse, which are accepted and do nothing.
- `getaddrinfo` repeats `std`'s lookup order and uses the same `crates/dns`.
- A server listening on `0.0.0.0` is reachable from the network; there is no firewall.
