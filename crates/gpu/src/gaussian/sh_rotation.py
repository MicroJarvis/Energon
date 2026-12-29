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


for seed in range(3):
    root = Path(sys.argv[1])
    reference = decode(root / f"{seed}-base.png")
    assert all(max(c) - min(c) > 60 for c in reference)
    for variant in ("positive", "negative", "omit1", "omit2", "omit3"):
        sample = decode(root / f"{seed}-{variant}.png")
        errors, peaks = [], []
        for a, b in zip(reference, sample):
            diff = bytes(abs(x-y) for x, y in zip(a, b))
            errors.append(sum(d*d for d in diff))
            peaks.append(max(diff))
        channels = [psnr(e, N) for e in errors]
        print(seed, variant, "SSE", errors, "peak", peaks, "dB", channels,
              "RGB", psnr(sum(errors), 3*N), flush=True)
        if variant == "positive":
            assert min(channels) > 55
        elif variant == "negative":
            assert max(channels) < 35
        else:
            assert max(channels) < 45
