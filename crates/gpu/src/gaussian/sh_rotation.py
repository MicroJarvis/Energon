"""Decode the production RGBA8, filter-0 PNGs independently of the renderer."""
import math
from pathlib import Path
import struct
import sys
import zlib

if not __debug__:
    raise RuntimeError("Assertions required")

SIDE = 768
N = SIDE * SIDE


def decode(path):
    data = path.read_bytes()
    assert data[:8] == bytes.fromhex("89504e470d0a1a0a")
    offset = 8
    stream = bytearray()
    while offset < len(data):
        size, tag = struct.unpack_from(">I4s", data, offset)
        end = offset + 8 + size
        payload = data[offset + 8:end]
        assert zlib.crc32(tag + payload) == struct.unpack_from(">I", data, end)[0]
        if tag == b"IHDR":
            assert struct.unpack(">IIBBBBB", payload) == (SIDE, SIDE, 8, 6, 0, 0, 0)
        if tag == b"IDAT":
            stream.extend(payload)
        offset = end + 4
    assert tag == b"IEND" and offset == len(data)
    raw = zlib.decompress(stream)
    stride = SIDE * 4 + 1
    assert len(raw) == SIDE * stride and not any(raw[::stride])
    pixels = b"".join(raw[i+1:i+stride] for i in range(0, len(raw), stride))
    return [pixels[c::4] for c in range(3)]


def psnr(error, count):
    return 10 * math.log10(255**2 * count / error) if error else math.inf


root = Path(sys.argv[1])


def compare(seed, tag, base="base"):
    left, right = [root / f"{seed}-{v}" for v in (base, tag)]
    a, b = [p.with_suffix(".mask").read_bytes() for p in (left, right)]
    assert len(a) == len(b) == N and max(a) == max(b) == 1
    union = a if a == b else bytes(x | y for x, y in zip(a, b))
    covered = sum(union)
    errors, peaks = [], []
    for x, y in zip(decode(left.with_suffix(".png")), decode(right.with_suffix(".png"))):
        assert max(x) - min(x) > 60
        diff = bytes(abs(u-v) for u, v in zip(x, y))
        # Outside the union both images must show the same background.
        assert all(union[i] for i, d in enumerate(diff) if d)
        errors.append(sum(d*d for d in diff))
        peaks.append(max(diff))
    channels = [psnr(e, N) for e in errors]
    print("png", seed, base, tag, "SSE", errors, "peak", peaks, "dB", channels,
          "RGB", psnr(sum(errors), 3*N), "active", psnr(sum(errors), 3*covered),
          "coverage", covered, flush=True)
    return channels


for case in range(10):
    for mode in ("precise", "stored"):
        positive = compare(case, mode + "-positive")
        negative = compare(case, mode + "-negative")
        assert max(negative) < (40 if case == 6 else 35)
        if mode == "precise" or case < 6:
            assert min(positive) > 55
            assert min(positive) - max(negative) > 15
        elif case in (6, 9):
            # Known loss of coplanarity on writeback. Keep the raw failure visible.
            assert max(positive) < 55
    if case < 3:
        for degree in range(1, 4):
            assert max(compare(case, f"omit{degree}")) < 45

assert max(compare(6, "distinct", "tie")) < 48
assert min(compare(6, "distinct-rot", "tie-rot")) == math.inf
assert min(compare(6, "near0")) == math.inf
assert max(compare(6, "near1")) < 48
