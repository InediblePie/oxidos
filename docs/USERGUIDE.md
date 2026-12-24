# Using rust_os

A guide to the system as a user sees it: logging in, the shell, the commands, users and
administration, and installing. (On the machine itself: `less /usr/share/doc/rustos/USERGUIDE.md`.)
Design notes are in `docs/adr/0014-userland-polish.md`.

## Logging in

An installed system boots to a login prompt:

```text
rust_os on myhost

myhost login: bob
Password:
bob@myhost:~$
```

`install` created `root` and your user; your user is in the group `wheel` and may use `sudo`.
After five wrong passwords `login` waits a few seconds before it asks again. `exit` (or Ctrl-D)
logs out; a new login prompt appears.

The installer stick and the development images (`cargo xtask run`) log `root` in on their own:
that is what `/etc/autologin` (one user name) does. Delete it to get a login prompt; never put
it on a machine other people can touch.

## The shell

`/bin/sh`. A login shell reads `/etc/profile` and `~/.profile`; every interactive shell reads
`/etc/shrc` and `~/.shrc` (aliases, functions, `PS1`). `help` lists the builtins.

### Keys

| Key | Does |
|---|---|
| Left/Right, Home/End, Ctrl-A/E | move in the line; Alt-B/F or Ctrl-Left/Right by word |
| Up/Down, Ctrl-P/N | history (kept in `~/.sh_history`) |
| Ctrl-R | search the history backwards; Ctrl-R again for older matches; Enter runs, Ctrl-C leaves |
| Tab | complete a command name (first word) or a file name; Tab Tab lists the choices |
| Backspace/Delete | delete; Ctrl-W the word before the cursor, Alt-D the word after |
| Ctrl-K / Ctrl-U | cut to the end / start of the line; Ctrl-Y pastes it back |
| Ctrl-C | abandon the line, or interrupt the running program |
| Ctrl-L | clear the screen |
| Ctrl-D | log out (on an empty line) |
| Ctrl-T | the kernel's status report: every task and what it is waiting for |

A command that is not finished (open quote, `if` without `fi`, a trailing `|`) continues on the
next line after a `> ` prompt.

### Language

```sh
cmd arg 'single $quoted' "double $VAR" \$escaped    # quoting
a | b | c        a; b        a && b || c       cmd &      ! cmd
cmd < in > out   cmd >> log  cmd 2> err   cmd 2>&1   cmd &> both   cmd 2>&-
NAME=value       NAME=value cmd      export NAME      unset NAME
$VAR ${VAR} ${VAR:-default} ${VAR:=default} ${VAR:+alt} ${#VAR}
${FILE%.txt} ${FILE%%.*} ${PATH#*:} ${PATH##*/}      # strip suffix / prefix patterns
$(command)  `command`  $((1 + 2 * X))  ~  ~user  *.rs  file?.txt  [a-z]*
$? $! $$ $# $0 $1.. "$@" "$*"
if test -f x; then ...; elif [ "$a" = b ]; then ...; else ...; fi
while cond; do ...; done      until cond; do ...; done
for f in *.txt; do echo "$f"; done      break [N]   continue [N]
case "$x" in *.rs) echo rust;; a|b) echo ab;; *) echo other;; esac
greet() { echo "hello $1"; return 0; }      greet world
( cd /tmp; ls )      { a; b; } > both.txt
alias ll='ls -l'     . file    eval "$cmd"    exec prog    read NAME    shift    set -- a b
```

Scripts: `sh script.sh args`, or make it executable (`chmod +x`) with a first line
`#!/bin/sh` and run it by name. Commands are looked up in `$PATH` (`/bin:/usr/bin`).

The prompt is `PS1` with `\u` (user), `\h` (host), `\w` (directory, `~` for home), `\W` (its
last part), `\$` (`#` for root), `\e` (Escape, for colours: `\e[1;32m` ... `\e[0m`).

Not there yet: job control (`fg`/`bg`/Ctrl-Z; `&`, `jobs` and `wait` work), here-documents
(`<<`), `trap`, `set -e`, arrays, `local`.

## Commands

`ls /bin` lists everything. Each command is its own program in `/bin` (a few have a second
name: `more` is `less`, `nano` is `edit`, `sudo` and `passwd` are `su`).

| Area | Commands |
|---|---|
| Files | `ls [-lah1dR]` `cp [-rv]` `mv` `rm [-rfv]` `mkdir [-p] [-m MODE]` `rmdir` `ln [-s]` `touch` `stat` `readlink` `chmod [-R] MODE` (`755`, `u+x`, `go-w`) `chown [-R] USER[:GROUP]` `find PATH -name PAT -type f/d -size -newer -maxdepth -delete` `du [-sh]` `df [-h]` |
| Text | `cat [-n]` `less`/`more` `head [-n N]` `tail [-n N] [-f]` `grep [-ivncrlqFE]` `sort [-rnufk -t]` `uniq [-cdu]` `cut -f/-c [-d]` `tr [-d]` `wc [-lwc]` `sha256sum` `tee [-a]` `edit` (`nano`) `echo [-ne]` `printf` `seq` `yes` `xargs [-n]` |
| System | `ps` `kill [-SIGNAL] PID` (`kill -l`) `free [-h]` `uptime` `uname [-a]` `hostname [NAME]` `date [+%s]` `sleep` `env` `which` `sync` `poweroff` `reboot` `clear` `reset` `stty` |
| Users | `id` `whoami` `groups` `login` `su [-] [USER] [-c CMD]` `sudo [-u USER] CMD` (`-s`, `-i`, `-k`) `passwd [USER]` `useradd` `userdel [-r]` `usermod` `groupadd` `groupdel` |
| Sound | `play FILE.wav`, `play --tone 440 2`, `volume [0-100\|mute\|unmute]` |
| Graphics | `gputest` checks and times the GPU's scaled copies and video drawing |
| Network | `ping` `nc` `curl` |
| Services | `service` |
| Development | `rustc`, `cargo` (installed systems and installer sticks), `rld` (the linker) |
| Installer stick | `install` |

### Reading and editing files

`less FILE` (or `cmd | less`): Space/b page, j/k or arrows line, g/G top/bottom, `/text`
search, n/N next/previous match, q quits. Input that fits on the screen is just printed.

`edit FILE` is a small full-screen editor: type to insert, arrows/Home/End/PgUp/PgDn move,
**Ctrl-S** saves, **Ctrl-Q** quits (twice when there are unsaved changes), Ctrl-F finds,
Ctrl-G goes to a line, Ctrl-K cuts a line and Ctrl-U pastes it. New lines keep the
indentation of the one before. No undo yet: save often.

`rano [-l] [-p] [FILE]` is a nano-style editor with syntax highlighting (Rust, chosen by the
`.rs` extension) and undo. The key bar at the bottom lists the commands: **Ctrl-O** writes the
file, **Ctrl-X** exits (asks to save), Ctrl-W searches (Enter again: next match, ignores case),
Ctrl-K cuts lines (several in a row add up) and Ctrl-U pastes, Ctrl-G goes to `LINE[,COL]`,
Ctrl-Z / Alt-U undo, Alt-E redo, Ctrl-T toggles highlighting, Ctrl-L line numbers, Ctrl-C shows
the position. `-l` starts with line numbers, `-p` with highlighting off. In Rust files Tab
inserts spaces and Enter after `{` indents one level deeper.

## Users and administration

```sh
sudo useradd -c "Carol C." carol     # account, home /home/carol (from /etc/skel), locked
sudo passwd carol                    # set its password (unlocks it)
sudo usermod -aG wheel carol         # may use sudo
sudo usermod -L carol                # lock (-U unlocks)
sudo userdel -r carol                # remove, with the home directory
sudo groupadd devs; sudo usermod -aG devs carol
passwd                               # change your own password
su -                                 # become root (root's password); `su - carol`, `su -c CMD`
sudo -i                              # a root login shell (your password)
```

Files: `/etc/passwd` (`name:x:uid:gid:full name:home:shell`), `/etc/group`
(`name:x:gid:members`), `/etc/shadow` (root only: `name:$pbkdf2-sha256$...`; an empty field
means no password, `!` a locked account). User ids start at 1000, the default group is
`users` (100). `sudo` remembers your password for five minutes (`sudo -k` forgets it).

Permissions are the Unix ones: `rwx` for owner, group and others; root may read and write
anything. `/tmp` and `/var/tmp` are sticky (you can only delete your own files there). A
program file with the set-user-id bit (`chmod u+s`) runs as its owner; `su` is such a program.
Not yet: supplementary groups for file access (only your primary group counts; `wheel` only
matters to `sudo`), umask (new files are `rw-r--r--`).

## Network and services

With a cable in a supported Intel Ethernet port the address is set up at boot (DHCP). `cat
/sys/net` shows the link and the address.

```sh
ping -c 4 example.com          # -c count, -i seconds between, -W wait, -s bytes, -t TTL
nc example.com 80              # TCP: joins the terminal to the connection
nc -l 5000                     # wait for one connection on port 5000
nc -u -l 5000                  # the same with UDP; -w SECONDS stops after silence
curl -i http://example.com/    # fetch over HTTP; -i with the headers, -v to see everything
curl -L -o page.html URL       # follow redirects, save to a file
curl -d name=x -H 'X-Key: 1' URL    # POST; -d @FILE reads the data, -X picks the method
```

`curl` also speaks HTTPS (TLS 1.2 and 1.3; the certificate is checked against the Mozilla roots and
the PEM files in `/etc/ssl/certs`; `-k` skips the check, `--cacert FILE` adds a CA, `-v` shows the
protocol and cipher). A certificate that is "not yet valid" or "expired" usually means the clock
is wrong: `sudo sntp -s` sets it from the network (`sntp` also runs by itself, hourly, as a
service; its first answer after boot is taken however far off the clock was). `sudo sntp -s -w`
also writes the hardware clock, in UTC, so that it is right before the network is up. Revocation is
not checked.

Names are looked up in `/etc/hosts`, then at the servers in `/etc/resolv.conf` (written when
the address arrives). IPv4 only. Only root may listen on ports below 1024, and there is no
firewall: what listens can be reached from the network.

Logging in from another machine is done with SSH, which is off until you turn it on:

```sh
sudo service enable ssh        # from every boot on
sudo service start ssh         # now; cat /sys/net shows the address to connect to
sudo sshd -k                   # the host key, to compare with what your ssh client shows
```

`ssh USER@ADDRESS` then gives a shell; `ssh USER@ADDRESS COMMAND` runs one command. Everything is
encrypted; passwords or public keys (`~/.ssh/authorized_keys`; accounts without a password are
refused). The machine also has a client: `ssh-keygen -t ed25519 -f ~/.ssh/id_ed25519 -N ''`, `ssh`
and `scp` (docs/REMOTE.md). Telnet (`telnet` service)
still exists for old clients, but it sends everything, your password included, as plain text:
use it only on a network you trust.

The random generator (`/dev/urandom`, the same as `/dev/random`) is seeded from the CPU's
hardware generator when there is one, from timing noise, and from `/var/lib/random-seed`, which
is renewed at every boot and shutdown. `cat /sys/random` shows what it used.

**Wi-Fi** works with the Intel 8265 (the Dell Latitude 7490) on WPA2-Personal networks:

```sh
sudo wlan setup                # asks for the network's name and passphrase
sudo service start wlan        # join now
sudo service enable wlan       # and at every boot
wlan                           # the card's state, the access point, what was seen
```

While a cable is connected the machine keeps using it; without one it uses Wi-Fi, with an address
of its own (`cat /sys/net`). The passphrase is kept as plain text in `/etc/wlan.conf`, which only
root can read. Stopping the service switches the radio off. What went wrong is in
`/var/log/wlan.log` and at the end of `cat /sys/wlan`.

Background programs such as the DHCP client are *services*:

```sh
service list                   # state, and whether each starts at boot
service status dhcp            # with the end of its log
sudo service restart dhcp      # also: start, stop
sudo service disable dhcp      # from the next boot; enable turns it on again
```

To add one, write `/etc/service.d/NAME.service` and `sudo service start NAME` (and `enable` it
to have it at boot):

```
description = My server
exec = /usr/local/bin/myserver --port 8080
restart = on-failure           # no (default), on-failure or always
```

The program must stay in the foreground. It runs as root; its output is in
`/var/log/NAME.log`, and the manager's own messages are in `/var/log/serviced.log`. A service
that keeps failing is retried a few times and then left alone.

## The terminal

The console understands the usual ANSI escape sequences (colours, cursor movement, clearing),
so `ls` colours file names and full-screen programs work, also over a serial line. The
keyboard sends what a VT100 does (arrows, Home/End, PgUp/PgDn, Delete, Ctrl and Alt keys); US
layout. `stty` shows the modes; `stty rows 50 cols 132` tells the system the size of a serial
terminal (it cannot find out by itself); `reset` repairs a terminal a program left in raw mode.

## The graphical session
`startgui` (`sudo startgui` if you are not root) opens a desktop: a panel with a Start menu, and
icons. There are programs for files, text editing, pictures, calculating, settings and a task
manager, and, if the image was built with it, a web browser: type an address or words to search for
at the top (Ctrl-L), Alt-Left goes back. Video sites such as YouTube play with sound; `volume` sets how
loud. A page's full-screen button works; Escape leaves. Ctrl+Alt+T opens a terminal, Ctrl+Alt+F the files, Ctrl+Alt+S saves a screenshot,
Alt+Q closes a window, Ctrl+Alt+Q returns to the console, and Ctrl+Alt+Esc forces the way back
if the screen stops reacting. On a laptop whose touchpad is supported, tap to click, tap and then
touch again to drag, and use two fingers to scroll (Settings > Mouse turns natural scrolling off).
Set your time zone in Settings. More in `docs/GUI.md` of the source tree.

## Installing on a disk

Boot the installer stick (UEFI, Secure Boot off). It logs root in and shows what to do:

```sh
install              # list the disks
install disk0        # ERASES disk0: type 'erase', then answer the questions
```

It asks for the machine's name, root's password (may be empty) and your user name and
password, then copies the system (`/bin /lib /etc /boot /usr`, with the toolchain unless
`--no-toolchain`) onto a fresh EFI system partition and root partition. Unattended:
`install --yes --hostname NAME --user NAME --password PW --root-password PW disk0` (the
passwords are visible to other programs while it runs). What makes the stick an installer
(`install` itself, the automatic root login, its greeting) is not copied.

## Building software on the machine

`rustc` and `cargo` are on the `PATH` on installed systems:

```sh
edit hello.rs          # fn main() { println!("hi"); }
rustc hello.rs && ./hello
cargo new demo && cd demo && cargo build    # dependencies come from crates.io (no git dependencies)
```

C: `/usr/lib/rustos/examples/c-hello/build.sh` shows how to compile and link against rust_os's
C library. Details: `docs/SELFHOST.md`.
