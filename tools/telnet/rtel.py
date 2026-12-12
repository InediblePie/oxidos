#!/usr/bin/env python3
"""Run commands on a rust_os machine over Telnet, and copy files to it (docs/REMOTE.md).

    tools/telnet/rtel.py [options] HOST run COMMAND [COMMAND ...]
    tools/telnet/rtel.py [options] HOST push FILE DEST
    tools/telnet/rtel.py --ssh [options] HOST run|push ...

The password is read from the file named by --password-file, else from $RUSTOS_PASSWORD, else
asked for. Telnet sends it, and everything else, as plain text: use only a network you trust.

With --ssh the same two actions go over SSH (encrypted) through the machine's own `ssh` command:
`run` is one connection that runs the commands in order, `push` streams the file into
`cat > DEST.push` and checks the SHA-256 sum before renaming it, so neither needs the telnet
service or `nc`. Log in with a key (`-i FILE`, an agent, or whatever ~/.ssh/config says) or give
the password as for Telnet; `-o OPTION` is passed to ssh (e.g. StrictHostKeyChecking=accept-new).

`run` prints each command's output and exits with the status of the last one. A command runs in
the same shell as the one before it. `push` writes DEST through a temporary file: it starts
`nc -l` on the machine, connects to it, sends the file, compares SHA-256 sums and renames the
temporary file over DEST, which keeps its mode if it existed. The machine never has to connect
back.
"""

import argparse
import getpass
import hashlib
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import time

IAC, DONT, DO, WONT, WILL, SB, SE = 255, 254, 253, 252, 251, 250, 240
ECHO, SGA, NAWS = 1, 3, 31
# The shell sets the terminal title just before each prompt.
PROMPT = b"\x1b]0;"


class Error(Exception):
    pass


def quote(text):
    return "'" + text.replace("'", "'\\''") + "'"


class Session:
    def __init__(self, host, port, timeout):
        self.timeout = timeout
        try:
            self.sock = socket.create_connection((host, port), timeout=10)
        except OSError as e:
            raise Error(f"cannot connect to {host} port {port}: {e} (is the telnet service running?)")
        self.sock.settimeout(None)
        self.data = bytearray()  # received text not yet used
        self.raw = bytearray()  # an unfinished IAC sequence
        self.agreed = set()
        self.marks = 0

    def close(self):
        self.sock.close()

    def _send_option(self, verb, option):
        if (verb, option) not in self.agreed:
            self.agreed.add((verb, option))
            self.sock.sendall(bytes([IAC, verb, option]))

    def _feed(self, chunk):
        self.raw += chunk
        i = 0
        raw = self.raw
        while i < len(raw):
            if raw[i] != IAC:
                # CR NUL stands for a bare carriage return.
                if raw[i] != 0:
                    self.data.append(raw[i])
                i += 1
                continue
            if i + 1 >= len(raw):
                break
            verb = raw[i + 1]
            if verb == IAC:
                self.data.append(IAC)
                i += 2
            elif verb in (WILL, WONT, DO, DONT):
                if i + 2 >= len(raw):
                    break
                option = raw[i + 2]
                if verb == WILL:
                    self._send_option(DO if option in (ECHO, SGA) else DONT, option)
                elif verb == DO:
                    self._send_option(WILL if option in (SGA, NAWS) else WONT, option)
                    if option == NAWS:
                        # Wide, so that the shell's line editor does not wrap what we type.
                        self.sock.sendall(bytes([IAC, SB, NAWS, 0, 250, 0, 50, IAC, SE]))
                i += 3
            elif verb == SB:
                end = raw.find(bytes([IAC, SE]), i + 2)
                if end < 0:
                    break
                i = end + 2
            else:
                i += 2
        del raw[:i]

    def until(self, *needles, timeout=None):
        """Read until one of `needles` appears. Returns (its index, what came before it)."""
        end = time.monotonic() + (timeout or self.timeout)
        while True:
            found = [(self.data.find(n), i) for i, n in enumerate(needles)]
            found = [(at, i) for at, i in found if at >= 0]
            if found:
                at, i = min(found)
                before = bytes(self.data[:at])
                del self.data[: at + len(needles[i])]
                return i, before
            left = end - time.monotonic()
            if left <= 0 or not select.select([self.sock], [], [], left)[0]:
                raise Error(f"timed out waiting for {needles[0]!r}; last received: {bytes(self.data[-300:])!r}")
            try:
                chunk = self.sock.recv(65536)
            except ConnectionError:
                chunk = b""
            if not chunk:
                raise Error(f"the machine closed the connection; last received: {bytes(self.data[-300:])!r}")
            self._feed(chunk)

    def send_line(self, text):
        self.sock.sendall(text.encode().replace(b"\xff", b"\xff\xff") + b"\r\0")

    def login(self, user, password):
        self.until(b"login: ")
        self.send_line(user)
        self.until(b"Password: ")
        self.send_line(password)
        which, _ = self.until(PROMPT, b"Login incorrect")
        if which:
            raise Error(f"login as {user} refused (wrong password, or the account has none)")

    def start(self, command):
        """Send `command` between two markers; returns the pattern of the closing one.

        The markers are split by a pair of quotes so that the shell's echo of the line typed
        does not look like them."""
        self.marks += 1
        begin, end = f"B{self.marks}@rtel", f"E{self.marks}@rtel"
        self.send_line(f"echo '<<''{begin}>>'; eval {quote(command)}; echo \"<<\"\"{end}:$?>>\"")
        self.until(f"<<{begin}>>\r\n".encode())
        return f"<<{end}:".encode()

    def finish(self, marker, timeout=None):
        """The output and exit status of a command begun with `start`."""
        _, output = self.until(marker, timeout=timeout)
        _, status = self.until(b">>", timeout=timeout)
        self.until(PROMPT)
        return output.replace(b"\r\n", b"\n"), int(status)

    def run(self, command, timeout=None):
        return self.finish(self.start(command), timeout)

    def interrupt(self):
        self.sock.sendall(b"\x03")
        self.until(PROMPT)


def connect_for_data(host, port, deadline):
    """Connect to the machine's `nc -l`, which may take a moment to listen."""
    while True:
        try:
            return socket.create_connection((host, port), timeout=10)
        except OSError as e:
            if time.monotonic() > deadline:
                raise Error(f"cannot connect to {host} port {port} to send the file: {e}")
            time.sleep(0.2)


def push(session, args):
    with open(args.file, "rb") as f:
        content = f.read()
    want = hashlib.sha256(content).hexdigest()
    mode = args.mode
    if not mode:
        # A file that is replaced keeps its mode, set-user-id bit and all.
        output, status = session.run(f"stat {quote(args.dest)}")
        found = re.search(rb"mode: ([0-7]+)", output) if status == 0 else None
        mode = found[1].decode() if found else "755" if os.stat(args.file).st_mode & 0o111 else "644"
    temp = args.dest + ".push"
    connect_port = args.connect_port or args.push_port
    problem = "?"
    for _ in range(3):
        marker = session.start(f"nc -l -w 60 {args.push_port} > {quote(temp)} < /dev/null")
        try:
            time.sleep(0.3)
            data = connect_for_data(args.host, connect_port, time.monotonic() + 10)
        except Error:
            session.interrupt()
            raise
        try:
            data.settimeout(args.timeout)
            data.sendall(content)
            data.shutdown(socket.SHUT_WR)
            output, status = session.finish(marker)
        except OSError as e:
            output, status = session.finish(marker)
            output += str(e).encode()
        finally:
            data.close()
        sum_output, sum_status = session.run(f"sha256sum {quote(temp)}")
        if status == 0 and sum_status == 0 and sum_output.split()[:1] == [want.encode()]:
            break
        problem = (output + sum_output).decode(errors="replace").strip()
    else:
        session.run(f"rm -f {quote(temp)}")
        raise Error(f"the file did not arrive intact: {problem}")
    output, status = session.run(f"chmod {mode} {quote(temp)} && mv {quote(temp)} {quote(args.dest)}")
    if status != 0:
        raise Error(output.decode(errors="replace").strip() or f"cannot install {args.dest}")
    print(f"{args.dest}: {len(content)} bytes, sha256 {want}")


def ssh_command(args, command, askpass):
    """The ssh command line (and environment) for running `command` on the machine."""
    cmd = ["ssh", "-p", str(args.port), "-o", "LogLevel=ERROR", "-o", "NumberOfPasswordPrompts=1"]
    if args.identity:
        cmd += ["-i", args.identity]
    for option in args.ssh_option or []:
        cmd += ["-o", option]
    cmd += [f"{args.user}@{args.host}", command]
    env = dict(os.environ)
    if askpass:
        env.update(SSH_ASKPASS=askpass[0], SSH_ASKPASS_REQUIRE="force", RTEL_PASSWORD=askpass[1])
    return cmd, env


def ssh_run(args, command, askpass, data=None, capture=False):
    """Run `command` over ssh; returns (output, status)."""
    cmd, env = ssh_command(args, command, askpass)
    try:
        done = subprocess.run(cmd, env=env, input=data, stdout=subprocess.PIPE if capture else None, timeout=None)
    except FileNotFoundError:
        raise Error("the ssh command is not installed here")
    return done.stdout or b"", done.returncode


def ssh_push(args, askpass):
    with open(args.file, "rb") as f:
        content = f.read()
    want = hashlib.sha256(content).hexdigest()
    mode = args.mode
    if not mode:
        output, status = ssh_run(args, f"stat {quote(args.dest)}", askpass, capture=True)
        found = re.search(rb"mode: ([0-7]+)", output) if status == 0 else None
        mode = found[1].decode() if found else "755" if os.stat(args.file).st_mode & 0o111 else "644"
    temp = args.dest + ".push"
    for attempt in range(3):
        _, status = ssh_run(args, f"cat > {quote(temp)}", askpass, data=content)
        output, sum_status = ssh_run(args, f"sha256sum {quote(temp)}", askpass, capture=True)
        if status == 0 and sum_status == 0 and output.split()[:1] == [want.encode()]:
            break
    else:
        ssh_run(args, f"rm -f {quote(temp)}", askpass)
        raise Error("the file did not arrive intact")
    _, status = ssh_run(args, f"chmod {mode} {quote(temp)} && mv {quote(temp)} {quote(args.dest)}", askpass)
    if status != 0:
        raise Error(f"cannot install {args.dest}")
    print(f"{args.dest}: {len(content)} bytes, sha256 {want}")


def password(args):
    if args.password_file:
        with open(args.password_file) as f:
            return f.readline().rstrip("\r\n")
    if "RUSTOS_PASSWORD" in os.environ:
        return os.environ["RUSTOS_PASSWORD"]
    return getpass.getpass(f"password of {args.user} on {args.host}: ")


def main_ssh(args):
    askpass = None
    secret = args.password_file or "RUSTOS_PASSWORD" in os.environ
    try:
        if secret:
            # ssh asks a program for the password: a one-line script that prints it.
            tmp = tempfile.NamedTemporaryFile("w", suffix=".sh", delete=False)
            tmp.write("#!/bin/sh\nprintf '%s\\n' \"$RTEL_PASSWORD\"\n")
            tmp.close()
            os.chmod(tmp.name, 0o700)
            askpass = (tmp.name, password(args))
        try:
            if args.action == "run":
                _, status = ssh_run(args, "\n".join(args.command), askpass)
                return status
            ssh_push(args, askpass)
            return 0
        finally:
            if askpass:
                os.unlink(askpass[0])
    except Error as e:
        print(f"rtel: {e}", file=sys.stderr)
        return 255
    except KeyboardInterrupt:
        return 130


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("-p", "--port", type=int, help="port (default 23, or 22 with --ssh)")
    p.add_argument("--ssh", action="store_true", help="use SSH (through the ssh command) instead of Telnet")
    p.add_argument("-i", "--identity", help="with --ssh: the private key file to use")
    p.add_argument("-o", "--ssh-option", action="append", help="with --ssh: an option for ssh (-o), repeatable")
    p.add_argument("-u", "--user", default="root")
    p.add_argument("--password-file", help="file whose first line is the password")
    p.add_argument("-t", "--timeout", type=float, default=60, help="seconds to wait for the machine (default 60)")
    p.add_argument("host")
    sub = p.add_subparsers(dest="action", required=True)
    r = sub.add_parser("run")
    r.add_argument("command", nargs="+")
    q = sub.add_parser("push")
    q.add_argument("file")
    q.add_argument("dest")
    q.add_argument("--mode", help="octal mode of DEST (default: its present mode, else 755 for an executable, else 644)")
    q.add_argument("--push-port", type=int, default=9000, help="port the machine's nc listens on")
    q.add_argument("--connect-port", type=int, help="port to connect to, if it differs (QEMU port forwarding)")
    args = p.parse_args()
    args.port = args.port or (22 if args.ssh else 23)

    if args.ssh:
        return main_ssh(args)
    try:
        session = Session(args.host, args.port, args.timeout)
        session.login(args.user, password(args))
        status = 0
        if args.action == "run":
            for command in args.command:
                output, status = session.run(command)
                sys.stdout.buffer.write(output)
                sys.stdout.flush()
        else:
            push(session, args)
        session.close()
        return status
    except Error as e:
        print(f"rtel: {e}", file=sys.stderr)
        return 255
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    sys.exit(main())
