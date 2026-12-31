# SPDX-License-Identifier: MIT
"""Exercise both protocols and independently decode the one diagnostic PNG."""
from hashlib import sha256
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zlib


def digest(data):
    return sha256(data).hexdigest()


def mcp_content_summary(receipt):
    if receipt.get("ok") is False:
        keys = (
            "ok", "topic", "scene", "code", "first_error_step", "step", "changed",
            "file", "staged_readback", "readback", "reason", "detail", "recovery",
        )
    else:
        scene = receipt.get("scene")
        return f"ok:{scene}" if isinstance(scene, str) else "ok"
    return {"summary": True, **{key: receipt[key] for key in keys if key in receipt}}


def decode(data):
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    chunks = {}
    i = 8
    while i < len(data):
        length, kind = struct.unpack_from(">I4s", data, i)
        end = i + 8 + length
        assert zlib.crc32(data[i + 4:end]) == struct.unpack_from(">I", data, end)[0]
        assert kind not in chunks
        chunks[kind] = data[i + 8:end]
        i = end + 4
    assert i == len(data) and kind == b"IEND"
    w, h, bits, fmt, compression, filt, interlace = struct.unpack(">IIBBBBB", chunks[b"IHDR"])
    assert (bits, fmt, compression, filt, interlace) == (8, 6, 0, 0, 0)
    stride = 4 * w + 1
    raw = zlib.decompress(chunks[b"IDAT"])
    assert len(raw) == stride * h and not any(raw[::stride])
    rgba = b"".join(raw[j+1:j+stride] for j in range(0, len(raw), stride))
    meta = json.loads(chunks[b"iTXt"].split(b"\0", 5)[5])
    assert meta["size"] == [w, h]
    extra = chunks.get(b"enDZ", b"")
    if meta["mode"] == "hybrid":
        assert meta["diagnostics"] == "enDZ-v1"
        assert len(extra) == 5 * w * h
        assert set(extra[::5]) <= {0, 1, 2}
    else:
        assert not extra
    return meta, rgba, extra


def dialogue(binary, pipe, directory, base, requests):
    ops = [[base + "-mesh.ply", "mesh"], [base + ".ply", "gs", "world"]]
    if pipe:
        p = "|".join("load(" + json.dumps(args)[1:-1] + ")" for args in ops)
    else:
        p = [dict(op="load", args=args) for args in ops]
    calls = [("eval", dict(key="load", p=p)), ("inspect", {})]
    calls.extend(("output", dict(kind="render", key=f"r{i}", **q))
                 for i, q in enumerate(requests))
    calls.append(("inspect", {}))
    wire = []
    mcp = binary.name == "energon-mcp"
    for i, (tool, args) in enumerate(calls):
        if mcp:
            obj = dict(jsonrpc="2.0", id=i+1, method="tools/call",
                       params=dict(name=tool, session="live", arguments=args))
        else:
            obj = dict(session="live", tool=tool, args=args)
        wire.append(json.dumps(obj))
    with tempfile.TemporaryDirectory() as tmp:
        result = subprocess.run([binary], input="\n".join(wire) + "\n", capture_output=True,
                                text=True, cwd=directory, env=dict(os.environ, TMPDIR=tmp),
                                timeout=150, check=True)
        replies = list(map(json.loads, result.stdout.splitlines()))
        assert len(replies) == len(calls), result
        if mcp:
            for i, rpc in enumerate(replies):
                assert rpc["id"] == i+1
                r = rpc["result"]
                content = r["content"][0]["text"]
                receipt = r["structuredContent"]
                summary = json.loads(content) if receipt.get("ok") is False else content
                assert content != receipt
                assert summary == mcp_content_summary(r["structuredContent"])
                if receipt.get("ok") is False:
                    assert r.get("isError") is True
                else:
                    assert "isError" not in r
                replies[i] = receipt
        assert replies[0]["ok"] and replies[1] == replies[-1], replies
        assert replies[1]["rev"] == 0 and replies[1]["tx"] is None
        images = []
        for q, reply in zip(requests, replies[2:-1]):
            if not reply["ok"]:
                assert "path" not in reply and reply["changed"] == 0, reply
                images.append(reply["code"])
                continue
            assert reply["render"] == "ready" and reply["scene"] == "unchanged"
            assert reply["at"] == q["at"] and reply["scene_rev"] == 0
            assert reply["mode"] == q["q"]["mode"] and reply["views"] == q["q"]["views"]
            assert reply["backend"] == ("Metal" if sys.platform == "darwin" else "Vulkan")
            assert reply["readback"] == reply["staged_readback"] == "passed"
            path = Path(reply["path"])
            assert path.parent.parent == Path(tmp) and list(path.parent.iterdir()) == [path]
            data = path.read_bytes()
            assert len(data) == reply["png_bytes"]
            images.append(data)
        assert len(list(Path(tmp).glob("energon-render-*"))) == sum(isinstance(v, bytes) for v in images)
        return images


BOTH = {"m1": 1, "g1": 1}
VIEWS = ["front", "right", "back", "left"]


def render(mode="hybrid", views=VIEWS, at=BOTH, tile=384):
    return dict(at=at, q=dict(mode=mode, views=views, tile=tile))


def fixture(directory):
    fields = "x y z f_dc_0 f_dc_1 f_dc_2 opacity scale_0 scale_1 scale_2 rot_0 rot_1 rot_2 rot_3"
    def header(properties):
        return "".join(f"property float {field}\n" for field in properties.split())
    start = "ply\nformat binary_little_endian 1.0\nelement vertex "
    gs = (start + "3\n" + header(fields) + "end_header\n").encode()
    for z, dc in [(1, [2, -2, -2]), (0, [-2, 2, -2]), (-1, [-2, -2, 2])]:
        gs += struct.pack("<14f", 1/128, -1/128, z, *dc, 0, -3, -3, -3, 1, 0, 0, 0)
    mesh = (start + "4\n" + header("x y z") +
            "element face 2\nproperty list uchar int vertex_indices\nend_header\n").encode()
    mesh += struct.pack("<12f", -1, -1, 0, 1, -1, 0, 1, 1, 0, -1, 1, 0)
    mesh += struct.pack("<B3iB3i", 3, 0, 1, 2, 3, 0, 2, 3)
    (directory / "tiny.ply").write_bytes(gs)
    (directory / "tiny-mesh.ply").write_bytes(mesh)
    print("input mesh", digest(mesh), "gaussian", digest(gs))


def routes(bins):
    tests = [render(at={}), render(at={"g1": 1}), render(views=[]), render(views=VIEWS*2),
             render(tile=0), render(tile=385), render(tile=1e300), render(views=["bad"]),
             render(at={"m1": 2, "g1": 1}), render(at={"m1": 1, "g1": 2}),
             dict(render(), scene_rev=1), render(mode="color"), render(tile="NaN")]
    codes = ["bad_args"] * 5 + ["unsupported"] + ["bad_args"] * 2
    codes += ["stale_rev"] * 3 + ["bad_args"] * 2
    tests += [render(views=["front"]), render("flat", ["front"], {"m1": 1}),
              render("color", ["front"], {"g1": 1}), render(views=VIEWS[:3])]
    expected = None
    with tempfile.TemporaryDirectory() as d:
        fixture(Path(d))
        for name in ("energon", "energon-mcp"):
            for pipe in (False, True):
                result = dialogue(bins/name, pipe, d, "tiny", tests)
                assert result[:-4] == codes, result[:-4]
                assert all(isinstance(v, bytes) for v in result[-4:]), list(map(type, result))
                hybrid, flat, color, three = map(decode, result[-4:])
                i = 192 * 384 + 192
                assert hybrid[0]["size"] == color[0]["size"] == [384, 384]
                assert struct.unpack_from("<Bf", hybrid[2], 5*i) == (2, 7.)
                assert hybrid[1][4*i:4*i+4] == bytes([225, 137, 188, 255])
                j = 192 * 768 + 192
                assert flat[1][4*j:4*j+4] == bytes([188, 188, 255, 255])
                assert color[1][4*i:4*i+4] != hybrid[1][4*i:4*i+4]
                assert three[1][4*j:4*j+4] == hybrid[1][4*i:4*i+4]
                assert three[1][-4:] == bytes(4)
                hashes = [digest(v) for v in result[-4:]]
                print(name, "pipe" if pipe else "json", codes, hashes)
                if expected is not None:
                    assert hashes == expected
                expected = hashes


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("checks require Python assertions")
    routes(Path(sys.argv[1]))
