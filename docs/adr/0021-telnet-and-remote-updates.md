# ADR 0021: Telnet logins and updating programs over the network

Date: 2026-12-11. Status: accepted.

## Context
The only real test machine is a laptop that is flashed from a stick. Each question about it went
through its owner, and each new program needed a reflash. The development machine runs WSL2,
behind a NAT, so the laptop cannot connect back to it. rust_os has no TLS or SSH.

## Decisions
- **`telnetd`** (`programs/std/bin/telnetd`), a service like any other (ADR 0020), **not enabled
  by default**: Telnet is plain text and there is no firewall.
- **It only moves bytes.** Each connection gets its own `telnetd --session` process, which opens
  a pseudo-terminal and runs `login -r` on it. Authentication stays in `login`. The protocol
  (echo, suppress go-ahead, window size) is in `crates/telnet`, host-tested.
- **`login -r` always asks for a password and refuses accounts without one**, root included. Three
  failures or one minute without a login end the connection. At most 8 sessions.
- **Sessions are their own process groups**, so `service stop|restart telnet` leaves open ones,
  and a new `telnetd` can be installed over the connection it serves.
- **A silent session is probed once a minute** (`IAC NOP`), so that TCP notices a vanished client
  and the session's programs get `SIGHUP`.
- **Programs are pushed, not pulled.** The development machine connects to the laptop:
  `tools/telnet/rtel.py` starts `nc -l` there, sends the file, compares SHA-256 sums
  (`/bin/sha256sum`) and renames it into place. No new protocol or server on the machine.

## Consequences and limits
- Anyone who can see the network sees the password and everything typed. Anyone who can reach
  port 23 can guess passwords, a few per second at most. Enable it on a trusted network only.
- While a file is pushed, port 9000 accepts whoever connects first. A wrong file is caught by
  the checksum and not installed.
- Only files on the running root filesystem can be replaced. The kernel and the boot files are
  on the EFI system partition, which the running system cannot write: those still need a stick.
- A pushed program must be built against the same ABI as the installed kernel.
- No terminal type negotiation (`TERM` is `vt100`), no file transfer in the protocol itself.
