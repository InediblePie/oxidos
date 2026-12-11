# ADR 0022: Cryptography, TLS and SSH

Date: 2026-12-11. Status: accepted; steps 1-4 are implemented (the SSH *server* side: the `ssh` client, public keys and cargo are still to do; see "Staging" and ROADMAP M19b).

## Context
Everything that crosses the network is plain text: HTTP with `curl`, and logins with `telnetd`
(ADR 0021), whose password anyone on the LAN can read. `cargo` on the machine cannot fetch crates
(ROADMAP M19, `tools/rustc/netstubs.c` stands in for libcurl). The system has SHA-256, HMAC and
PBKDF2 (`crates/accounts`) for password hashes and nothing else: no ciphers, no key exchange, no
signatures, no certificates, no CA list.

Two facts about the machine matter more than the algorithms:

- **The random source is not secure.** `devfs::random_u64` is a xorshift generator seeded with a
  constant and the TSC. That is enough for ASLR and for hash-map seeds. Anything built on it
  (TLS key shares, SSH host keys, nonces) is predictable. Nothing else in this ADR is worth doing
  before that is fixed.
- **The clock may be wrong.** A certificate check needs the date. The RTC is read once at boot,
  and on the test laptop one RTC-related check failed unexplained. There is no network time.

## Decisions

### 1. A kernel CSPRNG (`kernel/src/entropy.rs`)
- A ChaCha20 generator with fast key erasure (the key is replaced from the generator's own output
  after every request), behind one lock. `/dev/random` and `/dev/urandom` are the same device and
  never block: the generator is seeded during boot, before any user program runs.
- Seeding mixes whatever the machine has: `RDSEED`, `RDRAND`, the TSC at interrupts and at the
  completion of disk and network operations, the RTC, and a seed file from the previous boot.
  The pool is hashed with SHA-256 into the key. A machine with no `RDSEED`/`RDRAND` (old CPUs, or
  QEMU without `-cpu max`) still gets a unique, unpredictable-to-a-remote-observer seed from timing
  jitter and the saved seed, but cannot claim the strength of a hardware source. The boot log says
  which sources were used and `/sys/random` shows the counters.
- **No new syscall.** `/dev/urandom` is enough: std already reads `/dev/random`, and rlibc's
  `getrandom`/`arc4random` can read the device. Writing to `/dev/random` (root only) mixes the
  bytes into the pool; `init` feeds it the saved seed at boot and `rngseed` writes a fresh one
  (`/var/lib/random-seed`, mode 0600) at boot and shutdown, so the next boot never starts from
  nothing, on machines with and without a hardware source.
- ASLR (`proc.rs`), the TCP port choice and smoltcp's seed also use the generator (`entropy::u64()`): a request is a few ChaCha20 blocks, so there is nothing to drain, and a predictable base address or port is a weakness of its own. Events (timer ticks, key presses, received packets) go into a lock-free pool that is folded into the key at the next request, never from interrupt context into the locked generator.

### 2. Time from the network (no ABI change)
- The wall clock is set through a root-only character device, `/dev/clock`, not a syscall: a new
  syscall would bump the ABI and invalidate the std stamps of the rustc and cargo builds (ADR
  0011), and a device is also what `sntp` needs to be a plain file operation. Reading gives the
  Unix time in nanoseconds (or `unset`); writing `set NS` moves the wall clock (`rtc.rs` keeps an
  offset from the boot-time RTC reading; the monotonic clock is untouched) and `set NS rtc` also
  writes the hardware clock. `sntp` does that only with `-w`: a machine that dual-boots may keep
  local time in the RTC. `/sys/clock` shows the source (`wall_source`: `rtc` or `set`) and the
  number of sets.
- `crates/sntp` (pure logic: the 48-byte packet, offset and delay from the four timestamps,
  sanity checks such as the stratum and the kiss-o'-death codes, host tests) and the `/bin/sntp`
  program: `sntp [-s] [-w] [-f] [-d] [SERVER...]` queries servers (default `pool.ntp.org`, UDP port 123)
  and with `-s` sets the clock when it is off by more than a second. The request's transmit
  timestamp is a nonce (local time with random low bits) and the reply must echo it, so an
  off-path attacker cannot answer. SNTP is not NTP: no
  filtering, no drift model, and it trusts the server and the path. A forged answer can move the
  clock, which is why `sntp` refuses steps beyond a configurable limit unless the clock is
  obviously unset (before 2024) or `-f` is given (limit: one hour). A service unit
  (`sntp.service`, enabled by default, `sntp -d`) runs it once the network is up, then hourly with
  retries that back off.

### 3. TLS: rustls with a pure-Rust provider
- **Library:** `rustls` 0.23 (TLS 1.2 and 1.3 client and server, `std` feature), the one
  mainstream, maintained, memory-safe TLS implementation.
- **Provider:** `rustls-rustcrypto` (RustCrypto: `aes-gcm`, `chacha20poly1305`, `x25519-dalek`,
  `p256`/`p384`, `ecdsa`, `ed25519-dalek`, `rsa`, `sha2`, `hmac`, `hkdf`). Reasons: it is pure
  Rust, so there is no C or assembly to cross-build for rust_os, and the supply chain stays
  `vendor/` plus `cargo` (ADR 0015). Rejected: `ring` (C and assembly built by `cc` for a target
  it does not know, last release March 2025), `aws-lc-rs` (a large C build needing cmake),
  `rustls-graviola` (needs AVX2 and the kernel to manage YMM state, which it does not).
- **Known weaknesses of that choice**, written down because they are real: the provider is a
  `0.1.0-pre` release; the RustCrypto crates it uses are partly pre-1.0 and were reviewed less than
  `ring` or `aws-lc`; they are not guaranteed constant-time everywhere (`rsa` in particular).
  The client verifies a server's signature with public data, which is not secret-dependent; the
  risk is mainly in key generation and in signing (SSH host keys, a TLS server). Swapping the
  provider later means changing one line in `programs/std/lib/tls`.
- **Packaging.** `programs/std/lib/tls` wraps `rustls::ClientConnection` / `ServerConnection`
  around any `Read + Write` (a `TcpStream`) with the project's defaults: the CA roots, the
  clock, the crypto provider. Programs call `tls::connect(host, tcp)`.
- **Trust roots.** The Mozilla list as the `webpki-roots` crate (compiled in, pinned by
  `Cargo.lock` and `vendor/`, so images stay reproducible) plus any PEM files in
  `/etc/ssl/certs/` (local CAs and the test CA). No revocation checking (OCSP/CRL): a stolen key
  stays usable until the certificate expires. Documented, not hidden.
- **Two crates are patched** (`third_party/`): `rustls-webpki` (a one-line manifest change that
  keeps `ring` and 80 MiB of Windows bindings out of the lock file) and `getrandom` (a backend
  that reads `/dev/urandom`; the same change as `patches/rustc/021` for on-target cargo).
- **Users:** `curl` learns `https://` (`-k` for no verification, `--cacert FILE`, `-v` shows the
  protocol and cipher). Later: any program via `tls`.

### 4. SSH instead of Telnet (`sshd`, `ssh`)
- `programs/std/lib/ssh`: the server side of the protocol as a sans-IO state machine
  (`Server::receive` / `take_output` / `next_event`), host-tested with a second implementation of
  the client side inside the tests, and run against OpenSSH by `cargo xtask ssh-test`. It is in
  the std workspace rather than `crates/` because it needs `std` types (errors, collections)
  and nothing in the kernel uses it. Algorithms, one of each: key exchange `curve25519-sha256`,
  host key `ssh-ed25519`, cipher `chacha20-poly1305@openssh.com` (an AEAD, so no MAC), no
  compression, `password` authentication through an `Auth` callback, one `session` channel with
  flow control, `pty-req`, `shell`, `exec`, `window-change`. The strict key exchange of OpenSSH
  9.6 (`kex-strict-*-v00@openssh.com`, the fix for the Terrapin attack) is used whenever the
  client offers it, and re-keying works. Only the primitives come from RustCrypto crates
  (`ed25519-dalek`, `x25519-dalek`, `poly1305`) plus our SHA-256 and ChaCha20 block; the protocol
  is ours because no existing Rust SSH library fits `std` on this OS without a large dependency
  tree.
- `sshd` (service `ssh`, port 22, not enabled by default) mirrors `telnetd`: the listener starts
  `sshd --session` per connection with the socket as standard input and output (a session must
  never print to stdout). After the library has authenticated the user against `/etc/shadow` (the
  same hashes and the same locked-account rule as `login -r`; a wrong password costs two
  seconds), the session runs `login -f USER` on a pty, or `login -f USER -c COMMAND` for an exec
  request, on pipes when no terminal was asked for. The host key is generated on first start from
  `/dev/urandom` and kept in `/etc/ssh/ssh_host_ed25519_key` (its 32 secret bytes, mode 0600);
  `sshd -k` and the service log print the public key.
- `ssh` client and `scp`-like file push replace `tools/telnet/rtel.py`'s transport later.
- Not in the first version: port forwarding, agent, sftp, other host key types, compression.

### 5. Cargo and the C libraries (later)
`cargo` links libcurl, which wants a TLS library through `openssl-sys`. Two routes, decided when
we get there: (a) cross-build libcurl with `rustls-ffi` as its TLS backend (curl supports it; its
maturity must be checked then) plus nghttp2 for the sparse registry's HTTP/2; (b) patch cargo's
`curl` usage to call a small Rust HTTP client built on `tls`. (b) is more work in cargo, (a) more
work in the build scripts; the TLS stack from this ADR is reused either way.

## Staging (status 2026-12-11)
1. Entropy: `entropy.rs`, `/dev/urandom`, `/sys/random`, seed file, kernel tests. **Done.**
2. Time: `/dev/clock`, `crates/sntp`, `sntp`, service; `cargo xtask sntp-test`. **Done.**
3. TLS: vendoring, `tls` library, `curl https`; `cargo xtask tls-test` (a test CA and a TLS server
   on the host, 14 cases). **Done**, except the check against a real site from the laptop.
4. SSH: library, `sshd`, `cargo xtask ssh-test` (host OpenSSH). **Server done.** Still to do: the
   `ssh` client, public-key authentication, a file push, and an SSH transport for `rtel.py`.
5. Cargo/libcurl. Not started.

## Consequences and limits
- Binary size: rustls with the RustCrypto provider adds roughly a megabyte to each program that
  links it. Only `curl` (and later `sshd`/`ssh`) do.
- Speed: no AES-NI, no AVX; AES-GCM is table-less software AES in `aes` (uses AES-NI when the CPU
  has it, detected at run time with CPUID, and needs only SSE state, which the kernel saves).
  ChaCha20-Poly1305 is the preferred suite for clients without hardware AES. TLS handshakes with
  RSA-2048 take on the order of a second in software; ECDSA and Ed25519 certificates are quick.
- A system whose clock is wrong rejects every certificate. `curl` says so (`certificate is not
  yet valid` / `has expired`, naming the system time) and suggests `sntp -s`.
- Entropy on a machine with neither `RDSEED`/`RDRAND` nor a seed file (first boot of an old CPU)
  is the weak spot; the boot log warns.
- `ring`-free means no FIPS provider and no hardware-backed keys. Not a goal here.
