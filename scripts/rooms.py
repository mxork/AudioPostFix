#!/usr/bin/env python3
"""Makes crates/core/assets/booth.s16 from the Aachen Impulse Response database, v1.4.

usage: python3 -I scripts/rooms.py air_database_release_1_4.zip
Studio booth, loudspeaker at 1 m, two microphones without the dummy head.
Output: 48 kHz, left and right interleaved, 16 bit little endian, starting at the direct sound.
"""
import pathlib, struct, sys, zipfile, zlib
import numpy as np

SHA = "d2fd52767505c402e8aed9299dcd046493c8254cfab2f769fcf480dc7c616a5f"
TYPES = {1: "i1", 2: "u1", 3: "i2", 4: "u2", 5: "i4", 6: "u4", 7: "f4", 9: "f8"}


def elements(b):
    o = 0
    while o + 8 <= len(b):
        t, n = struct.unpack_from("<II", b, o)
        if t >> 16:
            yield t & 0xFFFF, b[o + 4 : o + 4 + (t >> 16)]
            o += 8
            continue
        yield t, b[o + 8 : o + 8 + n]
        o += 8 + n + (-n % 8 if t != 15 else 0)


def response(mat):
    for t, d in elements(mat[128:]):
        if t == 15:
            t, d = next(elements(zlib.decompress(d)))
        e = list(elements(d))
        if e[2][1] == b"h_air":
            return np.frombuffer(e[3][1], "<" + TYPES[e[3][0]]).astype(float)
    raise SystemExit("no impulse response in the file")


import hashlib
src = sys.argv[1]
if hashlib.sha256(open(src, "rb").read()).hexdigest() != SHA:
    raise SystemExit("not the expected archive")
z = zipfile.ZipFile(src)
# Channel 1 is left, 0 is right.
lr = [response(z.read(f"AIR_1_4/air_binaural_booth_{c}_0_2.mat")) for c in (1, 0)]
start = min(int(abs(h).argmax()) for h in lr)
n = int(0.35 * 48000)
x = np.stack([h[start : start + n] for h in lr], 1)
fade = int(0.05 * 48000)
x[-fade:] *= np.cos(np.linspace(0, np.pi / 2, fade))[:, None] ** 2
x *= 32000 / abs(x).max()
out = pathlib.Path(__file__).resolve().parent.parent / "crates/core/assets/booth.s16"
out.write_bytes(np.round(x).astype("<i2").tobytes())
print(out, out.stat().st_size, "bytes")
