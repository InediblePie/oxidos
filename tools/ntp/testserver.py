#!/usr/bin/env python3
"""A fake NTP server for `cargo xtask sntp-test` (ADR 0022).

usage: testserver.py PORT:MODE ...    (prints `ready`, runs until stdin closes)

Modes (the answer to every request):
  ahead         the host's time plus 1000 s
  far           the host's time plus 10 days
  right         the host's time
  forged        right time, but the originate field does not echo the request
  kiss          stratum 0, kiss code RATE
  unsynced      leap indicator 3 (clock not synchronised)
  stale         echoes the request but claims a 20 s round trip (T3 far in the future of T2)
"""
import socket
import struct
import sys
import threading
import time

NTP_UNIX = 2208988800


def ts(unix):
    secs = int(unix)
    return struct.pack("!II", (secs + NTP_UNIX) & 0xFFFFFFFF, int((unix - secs) * (1 << 32)) & 0xFFFFFFFF)


def serve(port, mode):
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", port))

    def loop():
        while True:
            data, peer = sock.recvfrom(512)
            if len(data) < 48:
                continue
            now = time.time()
            if mode == "ahead":
                now += 1000
            elif mode == "far":
                now += 10 * 86400
            li, stratum = 0, 2
            origin = data[40:48]
            if mode == "forged":
                origin = bytes(b ^ 0xFF for b in origin)
            if mode == "kiss":
                stratum = 0
            if mode == "unsynced":
                li = 3
            t3 = now + (20 if mode == "stale" else 0)
            pkt = bytearray(48)
            pkt[0] = (li << 6) | (4 << 3) | 4
            pkt[1] = stratum
            if mode == "kiss":
                pkt[12:16] = b"RATE"
            pkt[24:32] = origin
            pkt[32:40] = ts(now)
            pkt[40:48] = ts(t3)
            sock.sendto(bytes(pkt), peer)

    threading.Thread(target=loop, daemon=True).start()


for arg in sys.argv[1:]:
    port, mode = arg.split(":")
    serve(int(port), mode)
print("ready", flush=True)
sys.stdin.read()
