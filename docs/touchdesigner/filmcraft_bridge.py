#!/usr/bin/env python3
"""FilmCraft ↔ TouchDesigner frame bridge.

FilmCraft's TouchDesigner effect sends one straight sRGB8 frame per cook and
waits for a same-size frame back. This process is the other end. It speaks a
small TCP protocol (magic ``FCTD``) and runs two processes:

* 0 Distortion — shift each row by ± ``amount * width // 8000`` pixels, flipping
  direction every ``max(height // 8, 1)`` rows.
* 1 RGB Split — red from ``x - shift``, blue from ``x + shift``, green and alpha
  stay on ``x``. ``shift`` is the same ``amount * width // 8000``. ``amount`` on
  the wire is 0..1000 (the effect's Amount slider times 10).

FilmCraft starts this protocol itself on 127.0.0.1:47321 the first time a
clip cooks the TouchDesigner effect. Clip ▸ TouchDesigner ▸ Distortion, or the
same submenu on a clip, is the whole setup.

Run this script first when the cook should happen inside TouchDesigner. It
binds 127.0.0.1:47321, and FilmCraft keeps using whatever already owns that
port instead of starting its own listener.

    python3 docs/touchdesigner/filmcraft_bridge.py
    python3 docs/touchdesigner/filmcraft_bridge.py 47321

In TouchDesigner, paste this file into a Text DAT and choose Run Script before
opening the project. A DAT run starts the listener and returns; a terminal run
stays up until Ctrl-C. Stop a DAT listener by restarting TouchDesigner (the
thread is a daemon). The effect host must be an IP address.

Wire header, 20 bytes, little-endian: magic, version 1, kind (1 request, 2
response), process, status (0 ok, 1 rejected), amount u16, two zero bytes,
width u32, height u32, then width*height*4 RGBA bytes. Status other than 0 has
no body.
"""

from __future__ import annotations

import socket
import struct
import sys
import threading

MAGIC = b"FCTD"
VERSION = 1
HEADER = 20
KIND_REQUEST = 1
KIND_RESPONSE = 2
STATUS_OK = 0
STATUS_REJECTED = 1
DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 47321
MAX_PIXELS = 1920 * 1080
PROCESS_DISTORTION = 0
PROCESS_RGB_SPLIT = 1


def _read_exact(conn: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("closed")
        buf += chunk
    return bytes(buf)


def _header(kind: int, process: int, status: int, amount: int, w: int, h: int) -> bytes:
    # magic, version, kind, process, status, amount, reserved, width, height
    return struct.pack("<4sBBBBHHII", MAGIC, VERSION, kind, process, status, amount, 0, w, h)


def _process(process: int, amount: int, w: int, h: int, src: bytes) -> bytes | None:
    if w <= 0 or h <= 0 or w * h > MAX_PIXELS or len(src) != w * h * 4:
        return None
    amount = max(0, min(1000, amount))
    amp = amount * w // 8000
    dst = bytearray(len(src))
    if process == PROCESS_DISTORTION:
        half = max(h // 8, 1)
        for y in range(h):
            sign = 1 if (y // half) % 2 == 0 else -1
            dx = sign * amp
            for x in range(w):
                sx = min(max(x + dx, 0), w - 1)
                di = (y * w + x) * 4
                si = (y * w + sx) * 4
                dst[di : di + 4] = src[si : si + 4]
        return bytes(dst)
    if process == PROCESS_RGB_SPLIT:
        shift = max(amp, 0)
        for y in range(h):
            row = y * w
            for x in range(w):
                xr = min(max(x - shift, 0), w - 1)
                xb = min(max(x + shift, 0), w - 1)
                di = (row + x) * 4
                dst[di] = src[(row + xr) * 4]
                dst[di + 1] = src[di + 1]
                dst[di + 2] = src[(row + xb) * 4 + 2]
                dst[di + 3] = src[di + 3]
        return bytes(dst)
    return None


def _handle(conn: socket.socket) -> None:
    try:
        hdr = _read_exact(conn, HEADER)
        magic, version, kind, process, _status, amount, _reserved, w, h = struct.unpack("<4sBBBBHHII", hdr)
        if magic != MAGIC or version != VERSION or kind != KIND_REQUEST:
            return
        if w <= 0 or h <= 0 or w * h > MAX_PIXELS:
            conn.sendall(_header(KIND_RESPONSE, process, STATUS_REJECTED, amount, 0, 0))
            return
        src = _read_exact(conn, w * h * 4)
        out = _process(process, amount, w, h, src)
        if out is None:
            conn.sendall(_header(KIND_RESPONSE, process, STATUS_REJECTED, amount, w, h))
            return
        conn.sendall(_header(KIND_RESPONSE, process, STATUS_OK, amount, w, h) + out)
    except (ConnectionError, OSError, struct.error):
        return
    finally:
        try:
            conn.close()
        except OSError:
            pass


def serve(port: int) -> None:
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((DEFAULT_HOST, port))
    server.listen(4)
    server.settimeout(0.5)
    print(f"FilmCraft TouchDesigner bridge on {DEFAULT_HOST}:{port}", flush=True)
    while True:
        try:
            conn, _addr = server.accept()
        except socket.timeout:
            continue
        except OSError:
            return
        conn.settimeout(2.0)
        threading.Thread(target=_handle, args=(conn,), daemon=True).start()


def _inside_touchdesigner() -> bool:
    return "td" in sys.modules or any(name in globals() for name in ("me", "op", "parent"))


def main() -> None:
    port = DEFAULT_PORT
    inside = _inside_touchdesigner()
    if not inside and __name__ == "__main__" and len(sys.argv) == 2:
        try:
            port = int(sys.argv[1])
        except ValueError:
            print("port must be an integer", file=sys.stderr)
            raise SystemExit(2) from None
        if not 1 <= port <= 65535:
            print("port must be 1..65535", file=sys.stderr)
            raise SystemExit(2)
    thread = threading.Thread(target=serve, args=(port,), name="filmcraft-bridge", daemon=True)
    thread.start()
    if inside:
        return
    try:
        while thread.is_alive():
            thread.join(0.5)
    except KeyboardInterrupt:
        return


main()
