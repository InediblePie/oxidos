#!/usr/bin/env python3
"""TLS test servers for `cargo xtask tls-test` (ADR 0022).

usage: testserver.py DIR

DIR/servers.txt has one server per line: `PORT CERT KEY MODE`. Modes:
  default      TLS 1.2 and 1.3
  tls12        TLS 1.2 only
  tls13        TLS 1.3 only
  chacha12     TLS 1.2 only, ChaCha20-Poly1305 suites only
  plain        no TLS at all (answers HTTP in the clear)
Every server answers any request with one line, `HELLO tls=<version> cipher=<suite> sni=<name>`.
Prints `ready` when all are listening and runs until its standard input closes.
"""
import socket
import ssl
import sys
import threading
import os


def serve(port, cert, key, mode):
    listener = socket.socket()
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", port))
    listener.listen(16)
    ctx = None
    sni = {"name": None}
    if mode != "plain":
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(cert, key)
        if mode in ("tls12", "chacha12"):
            ctx.maximum_version = ssl.TLSVersion.TLSv1_2
        if mode == "tls13":
            ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        if mode == "chacha12":
            ctx.set_ciphers("ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305")

    def handle(conn):
        try:
            name = None
            if ctx is not None:
                names = []
                ctx.sni_callback = lambda s, n, c: names.append(n)
                conn = ctx.wrap_socket(conn, server_side=True)
                name = names[0] if names else None
                info = f"tls={conn.version()} cipher={conn.cipher()[0]} sni={name}"
            else:
                info = "tls=none"
            data = b""
            while b"\r\n\r\n" not in data:
                chunk = conn.recv(4096)
                if not chunk:
                    break
                data += chunk
                if ctx is None:
                    break  # a TLS client hello never ends in a blank line: answer at once
            body = f"HELLO {info}\n".encode()
            conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % len(body) + body)
            if ctx is not None:
                conn.unwrap()
        except (ssl.SSLError, OSError) as e:
            print(f"server {port}: {e}", file=sys.stderr)
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def loop():
        while True:
            c, _ = listener.accept()
            threading.Thread(target=handle, args=(c,), daemon=True).start()

    threading.Thread(target=loop, daemon=True).start()


def main():
    d = sys.argv[1]
    for line in open(os.path.join(d, "servers.txt")):
        if line.strip():
            port, cert, key, mode = line.split()
            serve(int(port), os.path.join(d, cert), os.path.join(d, key), mode)
    print("ready", flush=True)
    sys.stdin.read()


main()
