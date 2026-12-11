# Working on a rust_os machine from the development machine

## SSH (encrypted; preferred)

`sshd` (ADR 0022) takes password logins from any OpenSSH client:

```sh
service enable ssh             # on the rust_os machine, as root: from every boot on
service start ssh              # now
cat /sys/net                   # the address
sshd -k                        # the host key, in known_hosts form (a new one is made on first start)
```

```sh
ssh alice@192.168.1.50                 # a shell on a terminal
ssh alice@192.168.1.50 'ls /bin'       # one command; its exit status is ssh's
ssh root@192.168.1.50 'cat > /root/x' < file     # data goes both ways
```

Compare the fingerprint ssh shows the first time with `ssh-keygen -lf <(sshd -k output)`. The key
is `/etc/ssh/ssh_host_ed25519_key` (root only); delete it to make a new one. Accounts without a
password are refused, a wrong password costs two seconds, and four failures end the connection.
Not there yet: public keys, port forwarding, `sftp`/`scp`, and an SSH client on rust_os. A
program that must see end of input from a terminal session still needs Ctrl-D; commands run
without a terminal see it when the client closes its input. `cargo xtask ssh-test` is the
end-to-end test.

## Telnet and `rtel.py` (plain text)

Telnet logins and copying programs over, without reflashing (ADR 0021). Telnet is plain text and
rust_os has no firewall: do this on a network you trust.

## On the rust_os machine, once

The system needs to be recent enough to have `/bin/telnetd` (reflash and reinstall once).
At the console, as root (or with `sudo`):

```sh
service enable telnet          # from every boot on
service start telnet           # now
cat /sys/net                   # the address, in the ipv4 line
```

The account used needs a password; accounts without one are refused. `passwd` sets it.
`service disable telnet` and `service stop telnet` turn it off again (sessions that are open
stay until they log out).

## From the development machine

`tools/telnet/rtel.py` needs only Python 3.

```sh
tools/telnet/rtel.py 192.168.1.50 run 'cat /sys/net' 'service list'
tools/telnet/rtel.py -u alice 192.168.1.50 run id
```

The password is asked for. For scripts, put it in a file outside the repository (`chmod 600`)
and pass `--password-file FILE`, or set `RUSTOS_PASSWORD`. `run` prints each command's output
and exits with the status of the last; the commands run in one shell, and one that waits for
input only ends by timing out (`-t SECONDS`, default 60).

An ordinary `telnet` client works too, where one is installed.

## Putting a newly built program on the machine

```sh
cargo xtask std-build          # the std programs, in target/programs/
tools/telnet/rtel.py HOST push target/programs/x86_64-unknown-rustos/release/ping /bin/ping
tools/telnet/rtel.py HOST run 'ping -c 3 10.0.0.1'
```

`push` logs in as root (it writes where only root may), starts `nc -l 9000` on the machine,
connects to it, checks the SHA-256 sum and renames the file into place; an existing file keeps
its mode. After replacing a service's program, `service restart NAME`; this works for `telnet`
too, from a telnet session.

What this cannot change: **the kernel**, the initramfs and the boot loader (the running system
cannot write its boot partition), and anything that needs a newer kernel interface than the
installed one has. Those need a new stick.

The change lives on the machine's disk until `install` writes it again.

## In QEMU

`cargo xtask telnet-test` does all of the above against a virtual machine. By hand:

```sh
RUSTOS_HOSTFWD="2323:23 9000:9000" cargo xtask run --headless
# in the guest: passwd, service start telnet
tools/telnet/rtel.py -p 2323 127.0.0.1 run uptime
```
