#!/usr/bin/env python3
"""A one-crate sparse cargo registry over HTTPS, for `cargo xtask cargo-fetch-test` (ADR 0022).

usage: registry.py DIR PORT CERT KEY

Serves `config.json`, the index entry of the crate `tiny` (0.1.0, no dependencies) and its
`.crate` file, like index.crates.io does, with ETag / If-None-Match. Prints `ready` when listening
and runs until its standard input closes. Requests are listed on standard error.
"""
import hashlib
import http.server
import io
import json
import ssl
import sys
import tarfile
import threading

LIB = b"pub fn answer() -> u32 {\n    42\n}\n"
TOML = b'[package]\nname = "tiny"\nversion = "0.1.0"\nedition = "2021"\n'


def make_crate():
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as t:
        for name, data in (("tiny-0.1.0/Cargo.toml", TOML), ("tiny-0.1.0/src/lib.rs", LIB)):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mtime = 0
            info.mode = 0o644
            t.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def main():
    _dir, port, cert, key = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]
    crate = make_crate()
    entry = json.dumps({
        "name": "tiny", "vers": "0.1.0", "deps": [], "features": {},
        "cksum": hashlib.sha256(crate).hexdigest(), "yanked": False,
    }).encode() + b"\n"
    base = f"https://10.0.2.2:{port}"
    routes = {
        "/config.json": (json.dumps({"dl": base + "/dl/{crate}/{version}.crate", "api": base}).encode(), "application/json"),
        "/ti/ny/tiny": (entry, "text/plain"),
        "/dl/tiny/0.1.0.crate": (crate, "application/octet-stream"),
    }

    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):
            sys.stderr.write("registry: %s %s\n" % (self.command, self.path))

        def do_GET(self):
            r = routes.get(self.path)
            if r is None:
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            body, kind = r
            etag = '"%s"' % hashlib.sha256(body).hexdigest()[:16]
            if self.headers.get("If-None-Match") == etag:
                self.send_response(304)
                self.send_header("ETag", etag)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("ETag", etag)
            self.end_headers()
            self.wfile.write(body)

    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", port), H)
    srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    print("ready", flush=True)
    sys.stdin.read()


main()
