# ADR 0020: A service manager

Date: 2026-12-11. Status: accepted.

## Context
`init` ran logins and reaped orphans. DHCP has to run in the background from boot, and the
owner wants services to be managed as on Linux: `sudo service start|stop|restart|enable|disable`.

## Decisions
- **A separate supervisor, `serviced`, started by `init`** (and restarted by it, five times at
  most). PID 1 stays a small `no_std` program; the supervisor is an ordinary `std` program.
- **A service is a text file**, `/etc/service.d/NAME.service`: `description`, `exec` (an
  absolute path and arguments) and `restart = no | on-failure | always`. The program stays in
  the foreground. Services to start at boot are the lines of `/etc/service.d/enabled`.
  Parsing and policy are in `crates/svc`.
- **`service` is the only interface.** `start`, `stop` and `restart` ask `serviced`; `enable`
  and `disable` edit the enabled list and take effect at the next boot, as `systemctl` does
  without `--now`. `list` and `status` are open to everyone, changes need root.
- **Requests are files** in `/run/service/req`, which only root can write; the reply appears in
  `/run/service/rep`. This needs no new kernel interface and the directory's mode is the
  permission check. `/run` is a new tmpfs.
- **Each service is its own process group.** Stopping sends the group `SIGTERM`, then
  `SIGKILL` after five seconds. Output goes to `/var/log/NAME.log`, started over when it is
  larger than 64 KiB at a start.
- **A failing service is retried** after 1, 2, 4, 8 and 16 s and then left failed. A run of a
  minute or more resets the count.
- **A new `serviced` first stops what an earlier one left running**, using the process ids in
  the status files, so a killed manager never leads to two copies of a service. Process ids are
  not reused.

## Consequences and limits
- No dependencies or ordering between services, no per-service user (everything runs as root),
  no run levels, timers or socket activation.
- Services are started in the order of the enabled list, without waiting for each to be ready:
  a program that needs the network must cope with it not being there yet.
- Requests are polled every 50 ms, so `serviced` is never quite idle.
- `serviced` handles one request at a time; a service that takes five seconds to stop delays
  the others for that long.
