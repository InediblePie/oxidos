#!/usr/bin/env python3
"""Run commands on a rust_os machine over Telnet, and copy files to it (docs/REMOTE.md).

    tools/telnet/rtel.py [options] HOST run COMMAND [COMMAND ...]
    tools/telnet/rtel.py [options] HOST push FILE DEST

The password is read from the file named by --password-file, else from $RUSTOS_PASSWORD, else
asked for. Telnet sends it, and everything else, as plain text: use only a network you trust.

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
import sys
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


def password(args):
    if args.password_file:
        with open(args.password_file) as f:
            return f.readline().rstrip("\r\n")
    if "RUSTOS_PASSWORD" in os.environ:
        return os.environ["RUSTOS_PASSWORD"]
    return getpass.getpass(f"password of {args.user} on {args.host}: ")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("-p", "--port", type=int, default=23)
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
