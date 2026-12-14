#!/usr/bin/env python3
"""The web server of `cargo xtask webkit-browser-test`: the pages of this directory on
127.0.0.1 (the machine under test reaches it as its gateway). Prints `ready`, and ends when
its standard input does."""

import http.server
import os
import sys
import threading

HERE = os.path.dirname(os.path.abspath(__file__))


class Handler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=HERE, **kwargs)

    def do_GET(self):
        if self.path == "/moved":
            self.send_response(302)
            self.send_header("Location", "/network-test.html")
            self.end_headers()
        elif self.path == "/data.json":
            # The cookie the page set comes back with the request.
            body = b'{"answer": 42, "cookie": %s}' % (b"true" if "seen=yes" in self.headers.get("Cookie", "") else b"false")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif self.path.startswith("/typed?"):
            # What was typed into the page's field, for the test of the window.
            print("typed " + self.path.split("?", 1)[1], flush=True)
            self.send_response(204)
            self.end_headers()
        else:
            super().do_GET()

    def log_message(self, format, *args):
        sys.stderr.write("server: " + format % args + "\n")


def main():
    server = http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    print("ready", flush=True)
    sys.stdin.read()


if __name__ == "__main__":
    main()
