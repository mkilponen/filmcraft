#!/usr/bin/env python3
"""FilmCraft ↔ TouchDesigner frame bridge.

FilmCraft's TouchDesigner effect sends one straight sRGB8 frame per cook and
waits for a same-size frame back. This process is the other end. It speaks a
small TCP protocol (magic ``FCTD``) and runs the single-frame TOPs FilmCraft
can cook from one clip. ``PROCESSES`` is the wire order, the same list as
``filmcraft_project::effect::PROCESSES``. Device inputs and 3D renders are not
in that list. Composite cooks the picture with itself unless a second image is
attached in FilmCraft. Integer division truncates toward zero
(``_div``), matching the built-in listener.

FilmCraft starts this protocol itself on 127.0.0.1:47321 the first time a
clip cooks the TouchDesigner effect. Clip ▸ TouchDesigner picks the process.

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
response), process, status (0 ok, 1 rejected), amount u16, parameter count u16,
width u32, height u32, then width*height*4 RGBA bytes, then that many
little-endian i32 parameters. A count of 0 cooks from ``amount`` alone.
Status other than 0 has no body. ``amount`` is 0..1000, the first parameter
of the selected module mapped onto that range.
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
PROCESSES = (
    "Distortion",
    "RGB Split",
    "Blur",
    "Luma Blur",
    "Bloom",
    "Level",
    "Luma Level",
    "HSV Adjust",
    "Monochrome",
    "Threshold",
    "Limit",
    "Edge",
    "Emboss",
    "Slope",
    "Convolve",
    "Displace",
    "Lens Distort",
    "Transform",
    "Flip",
    "Mirror",
    "Tile",
    "Crop",
    "Channel Mix",
    "Reorder",
    "Chroma Key",
    "RGB Key",
    "HSV to RGB",
    "RGB to HSV",
    "Normal Map",
    "Tone Map",
    "Noise",
    "Math",
    "Matte",
    "Lookup",
    "Anti Alias",
    "Remap",
    "Fit",
    "Resolution",
    "Composite",
)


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


def _div(n: int, d: int) -> int:
    if d < 0:
        n, d = -n, -d
    if d == 0:
        return 0
    if n < 0:
        return -((-n) // d)
    return n // d


def _u8(v: int) -> int:
    if v < 0:
        return 0
    if v > 255:
        return 255
    return v


def _at(src: bytes, w: int, h: int, x: int, y: int) -> list[int]:
    if w <= 0 or h <= 0:
        return [0, 0, 0, 0]
    if x < 0:
        x = 0
    elif x >= w:
        x = w - 1
    if y < 0:
        y = 0
    elif y >= h:
        y = h - 1
    i = (y * w + x) * 4
    return [src[i], src[i + 1], src[i + 2], src[i + 3]]


def _luma(px: list[int]) -> int:
    return _div(77 * px[0] + 150 * px[1] + 29 * px[2], 256)


def _mix(a: int, b: int, amount: int) -> int:
    return _u8(_div(a * (1000 - amount) + b * amount, 1000))


def _mix_px(a: list[int], b: list[int], amount: int) -> list[int]:
    return [_mix(a[0], b[0], amount), _mix(a[1], b[1], amount), _mix(a[2], b[2], amount), _mix(a[3], b[3], amount)]


def _map(src: bytes, w: int, h: int, fn) -> bytes:
    dst = bytearray(len(src))
    for y in range(h):
        for x in range(w):
            px = _at(src, w, h, x, y)
            out = fn(x, y, px)
            i = (y * w + x) * 4
            dst[i : i + 4] = bytes(out)
    return bytes(dst)


def _wrap(v: int, n: int, extend: int) -> int:
    if n <= 0:
        return 0
    if extend == 1:
        return v % n
    if extend == 2:
        if n <= 1:
            return 0
        span = n * 2
        m = v % span
        return m if m < n else span - 1 - m
    if v < 0:
        return 0
    if v >= n:
        return n - 1
    return v


def _sample_axis(src: bytes, w: int, h: int, stride: int, outer: int, along: int, c: int, horizontal: bool, extend: int = 0) -> int:
    if horizontal:
        if w <= 0:
            return 0
        x = _wrap(along, w, extend)
        y = outer
    else:
        if h <= 0:
            return 0
        y = _wrap(along, h, extend)
        x = outer
    i = (y * w + x) * stride + c
    if i < 0 or i >= len(src):
        return 0
    return src[i]


def _blur_axis(src: bytes, w: int, h: int, radius: int, stride: int, horizontal: bool, extend: int = 0) -> bytearray:
    dst = bytearray(len(src))
    r = radius
    span = r * 2 + 1
    if span <= 0:
        return bytearray(src)
    outer = h if horizontal else w
    inner = w if horizontal else h
    for o in range(outer):
        for c in range(stride):
            total = 0
            for k in range(-r, r + 1):
                total += _sample_axis(src, w, h, stride, o, k, c, horizontal, extend)
            for i in range(inner):
                x, y = (i, o) if horizontal else (o, i)
                di = (y * w + x) * stride + c
                if 0 <= di < len(dst):
                    dst[di] = _u8(_div(total, span))
                if i + 1 == inner:
                    break
                total -= _sample_axis(src, w, h, stride, o, i - r, c, horizontal, extend)
                total += _sample_axis(src, w, h, stride, o, i + 1 + r, c, horizontal, extend)
    return dst


def _box_blur(src: bytes, w: int, h: int, radius: int, stride: int, extend: int = 0) -> bytes:
    if radius == 0 or stride == 0:
        return bytes(src)
    horiz = _blur_axis(src, w, h, radius, stride, True, extend)
    return bytes(_blur_axis(horiz, w, h, radius, stride, False, extend))


def _luma_at(src: bytes, w: int, h: int, x: int, y: int) -> int:
    return _luma(_at(src, w, h, x, y))


def _sin_quarter(deg: int) -> int:
    d = deg
    if d < 0:
        d = 0
    elif d > 180:
        d = 180
    num = 4 * d * (180 - d)
    den = 40500 - d * (180 - d)
    if den == 0:
        return 0
    return _div(num * 65536, den)


def _sin_signed(deg: int) -> int:
    d = deg % 360
    if d <= 180:
        return _sin_quarter(d)
    return -_sin_quarter(d - 180)


def _sin_cos(deg: int) -> tuple[int, int]:
    return (_sin_signed(deg), _sin_signed(deg + 90))


def _channels_to_hsv(r: int, g: int, b: int) -> tuple[int, int, int]:
    mx = r if r >= g and r >= b else g if g >= b else b
    mn = r if r <= g and r <= b else g if g <= b else b
    d = mx - mn
    if mx == 0 or d == 0:
        return (0, 0, mx)
    s = _div(d * 255, mx)
    if mx == r:
        h = _div((g - b) * 255, d)
        if h < 0:
            h += 1530
    elif mx == g:
        h = 510 + _div((b - r) * 255, d)
    else:
        h = 1020 + _div((r - g) * 255, d)
    return (h % 1530, s, mx)


def _hsv_channels_to_rgb(h: int, s: int, v: int) -> list[int]:
    h = h % 1530
    region = _div(h, 255)
    f = h % 255
    p = _div(v * (255 - s), 255)
    q = _div(v * (255 - _div(s * f, 255)), 255)
    t = _div(v * (255 - _div(s * (255 - f), 255)), 255)
    if region == 0:
        r, g, b = v, t, p
    elif region == 1:
        r, g, b = q, v, p
    elif region == 2:
        r, g, b = p, v, t
    elif region == 3:
        r, g, b = p, q, v
    elif region == 4:
        r, g, b = t, p, v
    else:
        r, g, b = v, p, q
    return [_u8(r), _u8(g), _u8(b)]


def _avg3(src: bytes, w: int, h: int, x: int, y: int, c: int) -> int:
    total = 0
    n = 0
    for dy in (-1, 0, 1):
        for dx in (-1, 0, 1):
            xx = x + dx
            yy = y + dy
            if 0 <= xx < w and 0 <= yy < h:
                total += _at(src, w, h, xx, yy)[c]
                n += 1
    if n == 0:
        return 0
    return _div(total, n)


def _arg(params, index: int, default: int) -> int:
    if not params or index >= len(params):
        return default
    return int(params[index])


def _hash_u8(x: int, y: int, seed: int = 0) -> int:
    n = (x * 374761393 + y * 668265263) & 0xFFFFFFFF
    if seed:
        n = (n + (seed & 0xFFFFFFFF)) & 0xFFFFFFFF
    n = ((n ^ (n >> 13)) * 1274126177) & 0xFFFFFFFF
    return n >> 24


def _contrast(v: int, scale: int) -> int:
    return _u8(_div((v - 128) * scale, 256) + 128)


def _reinhard(v: int) -> int:
    s = v * 2
    if s < 0 or 255 + s == 0:
        return 0
    return _div(s * 255, 255 + s)


def _distort(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    amp = _div(amount * w, 8000)
    half = max(h // 8, 1)

    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        sign = 1 if (y // half) % 2 == 0 else -1
        return _at(src, w, h, x + sign * amp, y)

    return _map(src, w, h, pixel)


def _rgb_split(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    shift = _div(amount * w, 8000)

    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        left = _at(src, w, h, x - shift, y)
        right = _at(src, w, h, x + shift, y)
        return [left[0], px[1], right[2], px[3]]

    return _map(src, w, h, pixel)


def _blur(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    radius = max(_div(amount * min(w, h), 4000), 0)
    return _box_blur(src, w, h, radius, 4, _arg(params, 1, 0))


def _luma_blur(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    radius = max(_div(amount * min(w, h), 4000), 0)
    if radius == 0:
        return bytes(src)
    plane = bytearray(w * h)
    for y in range(h):
        for x in range(w):
            plane[y * w + x] = _u8(_luma(_at(src, w, h, x, y)))
    blurred = _box_blur(bytes(plane), w, h, radius, 1)

    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        i = y * w + x
        l0 = plane[i]
        lb = blurred[i]
        return [_u8(px[0] + lb - l0), _u8(px[1] + lb - l0), _u8(px[2] + lb - l0), px[3]]

    return _map(src, w, h, pixel)


def _bloom(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    thresh = 255 - _div(amount * 220, 1000) if not params or len(params) < 2 else max(0, min(255, _div(_arg(params, 1, 0), 10)))
    gain = 1000 if not params or len(params) < 3 else max(0, min(1000, _arg(params, 2, 1000)))
    if amount == 0 and gain == 1000 and (not params or len(params) < 2):
        return bytes(src)
    hi = bytearray(len(src))
    for y in range(h):
        for x in range(w):
            px = _at(src, w, h, x, y)
            l = _luma(px)
            if l <= thresh:
                continue
            span = max(255 - thresh, 1)
            k = _div((l - thresh) * 255, span)
            i = (y * w + x) * 4
            hi[i] = _u8(_div(px[0] * k, 255))
            hi[i + 1] = _u8(_div(px[1] * k, 255))
            hi[i + 2] = _u8(_div(px[2] * k, 255))
            hi[i + 3] = px[3]
    radius = max(1 + _div(amount * min(w, h), 8000), 1)
    blurred = _box_blur(bytes(hi), w, h, radius, 4)

    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        add = _at(blurred, w, h, x, y)
        return [_u8(px[0] + _div(add[0] * gain, 1000)), _u8(px[1] + _div(add[1] * gain, 1000)), _u8(px[2] + _div(add[2] * gain, 1000)), px[3]]

    return _map(src, w, h, pixel)


def _level(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    scale = 256 + amount
    bright = _arg(params, 1, 0)

    def lift(v: int) -> int:
        return _contrast(_u8(v + _div(bright * 255, 1000)), scale)

    return _map(src, w, h, lambda _x, _y, px: [lift(px[0]), lift(px[1]), lift(px[2]), px[3]])


def _luma_level(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    scale = 256 + amount
    bright = _arg(params, 1, 0)

    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        l = _luma(px)
        lifted = _u8(l + _div(bright * 255, 1000))
        nl = _contrast(lifted, scale)
        return [_u8(px[0] + nl - l), _u8(px[1] + nl - l), _u8(px[2] + nl - l), px[3]]

    return _map(src, w, h, pixel)


def _hsv_adjust(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    sat = _arg(params, 1, 0)
    val = _arg(params, 2, 0)
    if amount == 0 and sat == 0 and val == 0:
        return bytes(src)

    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        hue, s, v = _channels_to_hsv(px[0], px[1], px[2])
        hue = (hue + _div(amount * 1530, 1000)) % 1530
        s = max(0, min(255, s + _div(sat * 255, 1000)))
        v = max(0, min(255, v + _div(val * 255, 1000)))
        rgb = _hsv_channels_to_rgb(hue, s, v)
        return [rgb[0], rgb[1], rgb[2], px[3]]

    return _map(src, w, h, pixel)


def _monochrome(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        l = _luma(px)
        return [_mix(px[0], l, amount), _mix(px[1], l, amount), _mix(px[2], l, amount), px[3]]

    return _map(src, w, h, pixel)


def _threshold(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    if amount == 0:
        return bytes(src)
    thresh = _div(amount * 255, 1000)

    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        on = 255 if _luma(px) >= thresh else 0
        return [on, on, on, px[3]]

    return _map(src, w, h, pixel)


def _limit(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    lo = _div(amount * 128, 1000)
    hi = 255 - lo

    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        def clamp(v: int) -> int:
            if lo > hi:
                return _u8(v)
            if v < lo:
                return _u8(lo)
            if v > hi:
                return _u8(hi)
            return _u8(v)

        return [clamp(px[0]), clamp(px[1]), clamp(px[2]), px[3]]

    return _map(src, w, h, pixel)


def _edge(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    step = max(1, min(8, _div(_arg(params, 1, 10), 10)))

    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        gx = (
            -_luma_at(src, w, h, x - step, y - step)
            - 2 * _luma_at(src, w, h, x - step, y)
            - _luma_at(src, w, h, x - step, y + step)
            + _luma_at(src, w, h, x + step, y - step)
            + 2 * _luma_at(src, w, h, x + step, y)
            + _luma_at(src, w, h, x + step, y + step)
        )
        gy = (
            -_luma_at(src, w, h, x - step, y - step)
            - 2 * _luma_at(src, w, h, x, y - step)
            - _luma_at(src, w, h, x + step, y - step)
            + _luma_at(src, w, h, x - step, y + step)
            + 2 * _luma_at(src, w, h, x, y + step)
            + _luma_at(src, w, h, x + step, y + step)
        )
        mag = _u8(_div((abs(gx) + abs(gy)) * amount, 4000))
        return [mag, mag, mag, px[3]]

    return _map(src, w, h, pixel)


def _emboss(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        n = _luma_at(src, w, h, x - 1, y - 1) - _luma_at(src, w, h, x + 1, y + 1)
        mid = max(0, min(255, _div(_arg(params, 1, 1280), 10)))
        v = _u8(mid + _div(n * amount, 400))
        return [v, v, v, px[3]]

    return _map(src, w, h, pixel)


def _slope(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        d = _luma_at(src, w, h, x, y) - _luma_at(src, w, h, x - 1, y)
        v = _u8(128 + _div(d * amount, 200))
        return [v, v, v, px[3]]

    return _map(src, w, h, pixel)


def _convolve(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        out = list(px)
        for c in range(3):
            v = px[c]
            blurred = _avg3(src, w, h, x, y, c)
            out[c] = _u8(v + _div((v - blurred) * amount, 500))
        return out

    return _map(src, w, h, pixel)


def _displace(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    y_scale = amount if not params or len(params) < 2 else max(0, min(10000, _arg(params, 1, amount)))

    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        dx = _div((px[0] - 128) * amount * w, 256_000)
        dy = _div((px[2] - 128) * y_scale * h, 256_000)
        return _at(src, w, h, x + dx, y + dy)

    return _map(src, w, h, pixel)


def _lens(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    max_r = (w // 2) * (w // 2) + (h // 2) * (h // 2)
    max_r = max(max_r, 1)

    def pixel(x: int, y: int, _px: list[int]) -> list[int]:
        ox = x - w // 2
        oy = y - h // 2
        r2 = ox * ox + oy * oy
        scale = 65536 + _div(amount * 20 * r2, max_r)
        return _at(src, w, h, w // 2 + _div(ox * scale, 65536), h // 2 + _div(oy * scale, 65536))

    return _map(src, w, h, pixel)


def _transform(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    s, c = _sin_cos(_div(amount * 360, 1000))
    scale = max(1, min(4000, _arg(params, 1, 1000)))
    tx = _div(_arg(params, 2, 0) * w, 1000)
    ty = _div(_arg(params, 3, 0) * h, 1000)
    cx = w // 2
    cy = h // 2

    def pixel(x: int, y: int, _px: list[int]) -> list[int]:
        ox = x - cx - tx
        oy = y - cy - ty
        sx = cx + _div(_div(ox * c + oy * s, 65536) * 1000, scale)
        sy = cy + _div(_div(oy * c - ox * s, 65536) * 1000, scale)
        return _at(src, w, h, sx, sy)

    return _map(src, w, h, pixel)


def _flip(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    vertical = _arg(params, 1, 0) != 0

    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        flipped = _at(src, w, h, w - 1 - x, h - 1 - y if vertical else y)
        return _mix_px(px, flipped, amount)

    return _map(src, w, h, pixel)


def _mirror(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        mx = w - 1 - x if x >= w // 2 else x
        return _mix_px(px, _at(src, w, h, mx, y), amount)

    return _map(src, w, h, pixel)


def _tile(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    tiles = 1 + _div(amount * 7, 1000)
    return _map(src, w, h, lambda x, y, _px: _at(src, w, h, (x * tiles) % w, (y * tiles) % h))


def _crop(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    keep = max(1000 - _div(amount * 800, 1000), 1)
    inner_w = max(_div(w * keep, 1000), 1)
    inner_h = max(_div(h * keep, 1000), 1)
    x0 = _div(w - inner_w, 2)
    y0 = _div(h - inner_h, 2)
    return _map(src, w, h, lambda x, y, _px: _at(src, w, h, x0 + _div(x * inner_w, w), y0 + _div(y * inner_h, h)))


def _channel_mix(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    return _map(src, w, h, lambda _x, _y, px: [_mix(px[0], px[2], amount), px[1], _mix(px[2], px[0], amount), px[3]])


def _reorder(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    phase = min(_div(amount * 3, 1000), 2)
    explicit = bool(params) and len(params) >= 4 and (_arg(params, 1, 0) != 0 or _arg(params, 2, 1) != 1 or _arg(params, 3, 2) != 2)

    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        if explicit:
            def ch(i: int) -> int:
                i = 0 if i < 0 else 3 if i > 3 else i
                return px[i]

            return [ch(_arg(params, 1, 0)), ch(_arg(params, 2, 1)), ch(_arg(params, 3, 2)), px[3]]
        if phase == 1:
            return [px[1], px[2], px[0], px[3]]
        if phase == 2:
            return [px[2], px[0], px[1], px[3]]
        return px

    return _map(src, w, h, pixel)


def _near_key(px: list[int], key: int, amount: int) -> bool:
    dist = abs(px[0] - ((key >> 16) & 255)) + abs(px[1] - ((key >> 8) & 255)) + abs(px[2] - (key & 255))
    return dist * 1000 < amount * 765


def _chroma_key(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    if params and len(params) >= 2:
        key = _arg(params, 1, 0x00FF00)
        return _map(src, w, h, lambda _x, _y, px: [0, 0, 0, 0] if _near_key(px, key, amount) else px)
    if amount == 0:
        return bytes(src)
    cut = _div((1000 - amount) * 96, 1000)

    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        dom = px[1] - max(px[0], px[2])
        if px[1] > px[0] and px[1] > px[2] and dom > cut:
            return [0, 0, 0, 0]
        return px

    return _map(src, w, h, pixel)


def _rgb_key(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    if params and len(params) >= 2:
        key = _arg(params, 1, 0)
        return _map(src, w, h, lambda _x, _y, px: [0, 0, 0, 0] if _near_key(px, key, amount) else px)
    key = _at(src, w, h, 0, 0)

    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        dist = abs(px[0] - key[0]) + abs(px[1] - key[1]) + abs(px[2] - key[2])
        if dist * 1000 < amount * 765:
            return [0, 0, 0, 0]
        return px

    return _map(src, w, h, pixel)


def _hsv_to_rgb(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        hue = _div(px[0] * 1530, 255)
        rgb = _hsv_channels_to_rgb(hue, px[1], px[2])
        return _mix_px(px, [rgb[0], rgb[1], rgb[2], px[3]], amount)

    return _map(src, w, h, pixel)


def _rgb_to_hsv(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        hue, s, v = _channels_to_hsv(px[0], px[1], px[2])
        return _mix_px(px, [_u8(_div(hue * 255, 1530)), _u8(s), _u8(v), px[3]], amount)

    return _map(src, w, h, pixel)


def _normal_map(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        dx = _luma_at(src, w, h, x + 1, y) - _luma_at(src, w, h, x - 1, y)
        dy = _luma_at(src, w, h, x, y + 1) - _luma_at(src, w, h, x, y - 1)
        return [_u8(128 + _div(dx * amount, 2000)), _u8(128 + _div(dy * amount, 2000)), 255, px[3]]

    return _map(src, w, h, pixel)


def _tone_map(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        return [_mix(px[0], _reinhard(px[0]), amount), _mix(px[1], _reinhard(px[1]), amount), _mix(px[2], _reinhard(px[2]), amount), px[3]]

    return _map(src, w, h, pixel)


def _noise(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        n = _hash_u8(x, y, _div(_arg(params, 1, 0), 10)) - 128
        return [_u8(px[0] + _div(n * amount, 1000)), _u8(px[1] + _div(n * amount, 1000)), _u8(px[2] + _div(n * amount, 1000)), px[3]]

    return _map(src, w, h, pixel)


def _math(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    gain = 1000 + amount
    add = _div(_arg(params, 1, 0) * 255, 1000)
    return _map(src, w, h, lambda _x, _y, px: [_u8(_div(px[0] * gain, 1000) + add), _u8(_div(px[1] * gain, 1000) + add), _u8(_div(px[2] * gain, 1000) + add), px[3]])


def _matte(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    return _map(src, w, h, lambda _x, _y, px: [px[0], px[1], px[2], _mix(px[3], _luma(px), amount)])


def _lookup(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    if amount == 0:
        return bytes(src)
    steps = 2 + _div((amount - 1) * 14, 999)
    if steps < 2:
        steps = 2
    elif steps > 16:
        steps = 16

    def poster(v: int) -> int:
        q = _div(v * steps, 256)
        return _u8(_div(q * 255, max(steps - 1, 1)))

    return _map(src, w, h, lambda _x, _y, px: [poster(px[0]), poster(px[1]), poster(px[2]), px[3]])


def _anti_alias(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(x: int, y: int, px: list[int]) -> list[int]:
        return [
            _mix(px[0], _avg3(src, w, h, x, y, 0), amount),
            _mix(px[1], _avg3(src, w, h, x, y, 1), amount),
            _mix(px[2], _avg3(src, w, h, x, y, 2), amount),
            px[3],
        ]

    return _map(src, w, h, pixel)


def _remap(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    def pixel(x: int, y: int, _px: list[int]) -> list[int]:
        s, _c = _sin_cos(_div(y * 360, max(h, 1)))
        dx = _div(s * amount * w, 65536 * 2000)
        return _at(src, w, h, x + dx, y)

    return _map(src, w, h, pixel)


def _fit(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    keep = max(1000 - _div(amount * 800, 1000), 1)
    inner_w = max(_div(w * keep, 1000), 1)
    inner_h = max(_div(h * keep, 1000), 1)
    x0 = _div(w - inner_w, 2)
    y0 = _div(h - inner_h, 2)

    def pixel(x: int, y: int, _px: list[int]) -> list[int]:
        if x < x0 or y < y0 or x >= x0 + inner_w or y >= y0 + inner_h:
            return [0, 0, 0, 0]
        return _at(src, w, h, _div((x - x0) * w, inner_w), _div((y - y0) * h, inner_h))

    return _map(src, w, h, pixel)


def _resolution(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    block = 1 + _div(amount * max(min(w, h) // 2, 1), 1000)
    block = max(block, 1)
    return _map(src, w, h, lambda x, y, _px: _at(src, w, h, _div(x, block) * block, _div(y, block) * block))


def _composite_px(a: list[int], b: list[int], op: int) -> list[int]:
    a0, a1, a2, aa = a
    b0, b1, b2, ba = b

    def ch(v: int) -> int:
        return _u8(_div(v, 255))

    if op == 1:
        return [_u8(a0 + b0), _u8(a1 + b1), _u8(a2 + b2), _u8(aa + ba)]
    if op == 2:
        return [_u8(_div(a0 + b0, 2)), _u8(_div(a1 + b1, 2)), _u8(_div(a2 + b2, 2)), _u8(_div(aa + ba, 2))]
    if op == 3:
        return [_u8(abs(a0 - b0)), _u8(abs(a1 - b1)), _u8(abs(a2 - b2)), 255]
    if op == 4:
        return [ch(a0 * ba), ch(a1 * ba), ch(a2 * ba), ch(aa * ba)]
    if op == 5:
        return [max(a0, b0), max(a1, b1), max(a2, b2), max(aa, ba)]
    if op == 6:
        return [min(a0, b0), min(a1, b1), min(a2, b2), min(aa, ba)]
    if op == 7:
        return [ch(a0 * (255 - ba)), ch(a1 * (255 - ba)), ch(a2 * (255 - ba)), ch(aa * (255 - ba))]
    if op == 8:
        return [
            _u8(255 - _div((255 - a0) * (255 - b0), 255)),
            _u8(255 - _div((255 - a1) * (255 - b1), 255)),
            _u8(255 - _div((255 - a2) * (255 - b2), 255)),
            _u8(255 - _div((255 - aa) * (255 - ba), 255)),
        ]
    if op == 9:
        return [_u8(a0 - b0), _u8(a1 - b1), _u8(a2 - b2), _u8(aa - ba)]
    if op == 10:
        return [ch(a0 * (255 - ba) + b0 * 255), ch(a1 * (255 - ba) + b1 * 255), ch(a2 * (255 - ba) + b2 * 255), ch(aa * (255 - ba) + ba * 255)]
    if op == 11:
        return [ch(a0 * ba + b0 * (255 - aa)), ch(a1 * ba + b1 * (255 - aa)), ch(a2 * ba + b2 * (255 - aa)), ch(aa * ba + ba * (255 - aa))]
    if op == 12:
        return [
            ch(a0 * (255 - ba) + b0 * (255 - aa)),
            ch(a1 * (255 - ba) + b1 * (255 - aa)),
            ch(a2 * (255 - ba) + b2 * (255 - aa)),
            ch(aa * (255 - ba) + ba * (255 - aa)),
        ]
    return [ch(b0 * (255 - aa) + a0 * 255), ch(b1 * (255 - aa) + a1 * 255), ch(b2 * (255 - aa) + a2 * 255), ch(ba * (255 - aa) + aa * 255)]


def _composite(amount: int, w: int, h: int, src: bytes, params=None) -> bytes:
    op = _arg(params, 1, 0)
    swap = _arg(params, 2, 0) != 0

    def pixel(_x: int, _y: int, px: list[int]) -> list[int]:
        first, second = (px, px)
        if swap:
            first, second = second, first
        return _mix_px(px, _composite_px(first, second, op), amount)

    return _map(src, w, h, pixel)


_KERNELS = (
    _distort,
    _rgb_split,
    _blur,
    _luma_blur,
    _bloom,
    _level,
    _luma_level,
    _hsv_adjust,
    _monochrome,
    _threshold,
    _limit,
    _edge,
    _emboss,
    _slope,
    _convolve,
    _displace,
    _lens,
    _transform,
    _flip,
    _mirror,
    _tile,
    _crop,
    _channel_mix,
    _reorder,
    _chroma_key,
    _rgb_key,
    _hsv_to_rgb,
    _rgb_to_hsv,
    _normal_map,
    _tone_map,
    _noise,
    _math,
    _matte,
    _lookup,
    _anti_alias,
    _remap,
    _fit,
    _resolution,
    _composite,
)


def _process(process: int, amount: int, w: int, h: int, src: bytes, params=None) -> bytes | None:
    if w <= 0 or h <= 0 or w * h > MAX_PIXELS or len(src) != w * h * 4:
        return None
    if process < 0 or process >= len(_KERNELS):
        return None
    if params:
        amount = max(0, min(10000, int(params[0])))
    else:
        amount = max(0, min(1000, amount))
    return _KERNELS[process](amount, w, h, src, params)


def _handle(conn: socket.socket) -> None:
    try:
        hdr = _read_exact(conn, HEADER)
        magic, version, kind, process, _status, amount, nparams, w, h = struct.unpack("<4sBBBBHHII", hdr)
        if magic != MAGIC or version != VERSION or kind != KIND_REQUEST:
            return
        if w <= 0 or h <= 0 or w * h > MAX_PIXELS or nparams > 8:
            conn.sendall(_header(KIND_RESPONSE, process, STATUS_REJECTED, amount, 0, 0))
            return
        src = _read_exact(conn, w * h * 4)
        params = None
        if 1 <= nparams <= 8:
            raw = _read_exact(conn, nparams * 4)
            params = list(struct.unpack("<" + ("i" * nparams), raw))
        out = _process(process, amount, w, h, src, params)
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
