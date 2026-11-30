# ADR 0014: A usable userland: shell, terminal, accounts, installer

Status: DECIDED (2026-11-17). The multi-call binary `box` ("Utilities" below) was replaced by one
package per command: ADR 0016.

## Context

The system could build its own compiler, but working on it was hard: the shell had no
line editing, no `$PATH` search, no control flow; terminals had no raw mode, so no program
could read single keys; the console printed escape sequences as garbage; the core utilities
took one or two flags each; everything ran as root with no way to log in; and an installed
machine came up with the installer's greeting and the installer's files, with the compilers
only reachable as `/usr/bin/rustc`.

## Decisions

### Terminal layer (kernel)
- **termios in the line discipline** (`vfs/ldisc.rs`). The modes live in the terminal (console
  or pty), Linux flag values, ABI v10 calls 84-87. Implemented: `ICANON` (line editing, now
  with Ctrl-W and multi-byte erase), `ECHO`, `ISIG`, `ICRNL`, `OPOST|ONLCR`, `VMIN`. Canonical
  mode swallows escape sequences instead of leaving `^[[A` on the line. Rejected: a separate
  "raw device" or per-handle modes; programs (and C code via rlibc later) expect termios.
- **Window sizes** (`tcgetwinsize`/`tcsetwinsize`, `SIGWINCH`). The console reports its
  framebuffer grid; a serial terminal's real size cannot be known, so `stty rows R cols C`
  records it. Programs re-query the size per redraw instead of handling `SIGWINCH`.
- **ANSI escapes on the framebuffer console** (`console.rs`): cursor movement, erase,
  insert/delete, scrolling regions of whole screens, 16 colours, bold/reverse, a block cursor.
  The same bytes go to the serial port, so a serial terminal and the screen show the same
  thing. Cells are now `u16` (character + colour); scrolling still redraws only changed cells.
- **Keyboards send VT100 sequences**: PS/2 and USB HID produce the same bytes as a serial
  terminal (arrows, Home/End, PgUp/PgDn, Insert/Delete, Ctrl and Alt combinations, Caps Lock
  and the keypad on PS/2), so every program needs only one key decoder (`crates/lineedit`).

### The shell
- **Rewritten as three pieces**: `crates/shlang` (lexer, parser, word expansion, globbing,
  arithmetic: pure logic, 21 host tests), `crates/lineedit` (key decoding, a one-line editor
  with history, Ctrl-R search and a kill ring: 14 host tests) and `user/sh` (execution,
  builtins, completion, the terminal). The old shell was one 478-line file with a tokenizer
  that could not grow `if` or `$(...)`.
- **Language**: a practical POSIX subset (see `docs/USERGUIDE.md`). Scripts are parsed and run
  one complete command at a time, so `alias` and `cd` affect later lines as in other shells.
- **Execution**: external programs are started with `spawn` (no copy of the shell);
  builtins, functions and compound commands inside pipelines, subshells and `$(...)` run in
  a `fork`ed copy. `$PATH` is searched; scripts without a valid ELF image run under their
  `#!` interpreter or `sh`.
- **The editor draws on one row and scrolls sideways** instead of wrapping: it needs only
  CR, erase-to-end-of-line and cursor-right, and stays right when the terminal is wider or
  narrower than we were told (serial lines). It reads the terminal one byte at a time, so
  type-ahead stays for the next program, and keeps CR->NL mapping on so typed-ahead Enter
  looks right to a cooked-mode reader.
- **Prompt marker**: before each prompt the shell sets the terminal title (`ESC ] 0 ; user@host:
  dir BEL`). Serial terminals show it; the console skips it; xtask harnesses count it
  (`PROMPT_MARK`) instead of guessing at prompt text, which now varies (`root@rustos:~# `).

### Utilities
- **One multi-call binary, `box`**: each `userstd/utils/src/cmd/NAME.rs` is a command and
  `/bin/NAME` a link to `/bin/box` (`build.rs` makes the dispatch table; xtask makes the
  links from the same directory). 60 commands in 880 KiB instead of one 200 KiB copy of std
  per command (the old 30 utilities took 6 MiB, and the kernel-test initramfs has to fit the
  kernel heap). The tar writer, the initramfs reader and the RAM root learned symlinks for it.
- New: `grep sort uniq cut tr tee seq yes basename dirname env which find du xargs printf
  less/more edit/nano clear reset stty whoami groups hostname uname free login useradd
  userdel usermod groupadd groupdel rmdir`; the old ones got the usual flags (`ls -la -h -R`
  with colours and columns, `cp -r`, `rm -rf`, `mkdir -p`, `head/tail -n`, `tail -f`,
  symbolic `chmod`, `kill -SIG`, `wc -l`, ...).
- `runas` is gone; `sudo -u USER` replaces it.

### Users and security
- **Real and effective ids** in `Process` (`real`, `cred`); `getuid` reports the real id,
  `geteuid` (88) the effective one; set-user-id/set-group-id program files apply at `spawn`
  and `exec`. `setuid` from an effective root sets both ids, otherwise only "effective back to
  real". No saved ids (nothing needs them yet).
- **Signals need permission**: root, or same real/effective uid as the target's real uid.
  Before, any user could kill any process.
- **Sticky directories**: `/tmp` and `/var/tmp` are 1777; only the owner of an entry (or of the
  directory, or root) may remove or rename it.
- **Accounts**: `/etc/passwd`, `/etc/group`, and `/etc/shadow` (mode 0600) with
  `$pbkdf2-sha256$ITER$SALT$HASH` hashes (`crates/accounts`, SHA-256/HMAC/PBKDF2 written
  here and checked against the RFC test vectors). Empty field: no password; `!` or a missing
  entry: locked. Account files are replaced via write-new + rename, under a lock file.
- **`su`, `sudo`, `passwd` are one set-user-id-root program** (`src/bin/su.rs`), kept out of
  `box` so the set-user-id bit covers as little code as possible. `sudo` allows root and
  members of `wheel`, asks for the caller's password and remembers it for five minutes
  (`/var/lib/sudo/UID`, root-only). Membership in `wheel` is read from `/etc/group`; the kernel
  still has no supplementary groups, so group membership does not affect file access.
- **Login**: `init` runs `login` on the console in a loop (`login -f USER` when
  `/etc/autologin` names one), and `login` starts the user's shell as a login shell
  (`/etc/profile`, `~/.profile`, then `/etc/shrc`, `~/.shrc`). Live and development images
  (`rootimg::stage`) auto-login root; an installed system asks.

### Installer
- **Installer-only files stay on the stick**: `/bin/install`, `/etc/autologin` and
  `/etc/installer/` are not copied; the stick keeps the normal greeting in
  `/etc/installer/motd`, which becomes the new system's `/etc/motd`. `install --image` (the
  self-hosting boot image) copies the running system as it is.
- **The installer sets the machine up**: it asks for a host name, root's password and a first
  user (member of `wheel`, home from `/etc/skel`); `--hostname --user --password
  --root-password` answer for unattended installs. Users made on the stick are not copied.
- **Compilers on the PATH**: `PATH=/bin:/usr/bin` everywhere (`login`, `/etc/profile`, `su`,
  `sudo`, the shell's default) and `/usr/bin/{rustc,cargo}` link into the toolchain, so
  `rustc main.rs` and `cargo build` work as typed.

### Tooling
- xtask runs QEMU with KVM when `/dev/kvm` is usable (`RUSTOS_KVM=0` turns it off): `cargo
  xtask test` went from 2 min 19 s to 46 s, `installer-test` takes 3.5 min.
- `rfstool sync --keep PATH`: the development disk's refresh no longer overwrites the account
  files, host name and auto-login setting made on the machine.

## Problems in the existing system fixed on the way
- Any user could signal (kill) any other user's processes; `/tmp` let anyone delete anyone's
  files (both above).
- The demo accounts `alice` and `bob` shipped in every image, with no password at all once
  `login` exists; they are gone (the test suites use numeric ids).
- `/etc/selftest.sh` (kernel test data) shipped in production images.
- `init` printed "cannot start shell: try again" in a loop during power-off.
- The interactive shell kept the installer's `motd` on installed systems (above).
- `hwtest-installer-test` passed even when a test failed: it only looked for `" FAIL "` inside
  a line, and result lines start with `FAIL`. It now checks the summary line.
- `cfork`'s "the parent's thread kept running" check slept 10 ms, exactly one timer tick: with
  a tick-resolution clock (QEMU `-cpu host` hides the invariant TSC) parent and ticker thread
  waited for the same tick and it failed about half the time. It now waits 50 ms, and xtask's
  KVM CPU model exposes the invariant TSC (`host,migratable=no,+invtsc`) as real machines do.
- Kernel warnings: `unsafe` around the now-safe `__cpuid`, function-item-to-integer casts, an
  unused import.

Two things went wrong in the new code and were caught by the tests: the signal permission
check took the same spin lock twice when a process signalled itself (temporaries holding
guards, the pitfall ADR 0013 warns about; the C test suite hung), and host `fs::copy` in xtask
dropped the set-user-id bit (Linux clears it on write; `copy_tree` now restores the mode).

## Consequences
- ABI v10; userland and the rust_os rustc/cargo must be rebuilt (xtask does the first; the
  second needs `tools/rustc/build.sh` and `build-cargo.sh`).
- `/sys/procs` gained a `UID` column; `ps` shows user names.
- Pty output now has `\r\n` line ends (as on Unix); programs that compared raw pty output
  must expect them (stdtest did).
