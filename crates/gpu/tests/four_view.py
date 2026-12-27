# SPDX-License-Identifier: MIT
"""Independent A3 inputs, PNG decoder, and per-layer X02 comparisons."""
from hashlib import sha256
from itertools import product
import json
from math import dist
from pathlib import Path
import struct
import subprocess
import sys
import zlib

root = Path(__file__).resolve().parents[3] / "benchmarks/m0"
action, directory, name = sys.argv[1:]
directory = Path(directory)
manifest = json.loads((root / "manifest.json").read_bytes())
if action != "synthetic":
    case = manifest["cases"][name]
    labels = case["labels"]
blob = (root / "cameras.json").read_bytes()
assert sha256(blob).hexdigest() == manifest["cameras_sha256"]
rig = json.loads(blob)


def generate():
    subprocess.run([sys.executable, "-I", "-B", root / "generate.py", directory,
                    "--case", name], check=True)
    for item in case["files"]:
        data = (directory / item["path"]).read_bytes()
        assert len(data) == item["bytes"] and sha256(data).hexdigest() == item["sha256"]
        if item["kind"] == "MeshPLY":
            # Bounds from actual XYZ columns, independent of the rasterizer.
            start = data.index(b"end_header\n") + len(b"end_header\n")
            xyz = zip(*(struct.unpack_from("<3f", data, start + 27*i)
                        for i in range(item["vertices"])))
            bounds = [(min(axis), max(axis)) for axis in xyz]
            (directory / "bounds").write_text(json.dumps(bounds))
    print(*labels["selected"], labels["landmark_id"])


def decode():
    data = (directory / "out.png").read_bytes()
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    offset, chunks = 8, {}
    while offset < len(data):
        n, tag = struct.unpack_from(">I4s", data, offset)
        payload = data[offset+8:offset+8+n]
        crc, = struct.unpack_from(">I", data, offset+8+n)
        assert crc == zlib.crc32(tag + payload) and tag not in chunks
        chunks[tag] = payload
        offset += 12+n
    assert offset == len(data) and list(chunks) == [b"IHDR", b"sRGB", b"iTXt", b"IDAT", b"IEND"]
    assert chunks[b"IEND"] == b"" and chunks[b"sRGB"] == b"\0"
    w, h, *mode = struct.unpack(">IIBBBBB", chunks[b"IHDR"])
    assert [w, h] == rig["render"]["png"] == [768, 768] and mode == [8, 6, 0, 0, 0]
    decoder = zlib.decompressobj()
    raw = decoder.decompress(chunks[b"IDAT"]) + decoder.flush()
    assert decoder.eof and not decoder.unused_data and not decoder.unconsumed_tail
    stride = w * 4 + 1
    assert len(raw) == stride*h and not any(raw[::stride])
    pixels = b"".join(raw[i+1:i+stride] for i in range(0, len(raw), stride))
    assert pixels == (directory / "original.rgba").read_bytes()
    assert pixels[3::4] == b"\xff"*(w*h)
    prefix = b"energon.view\0\0\0\0\0"
    assert chunks[b"iTXt"].startswith(prefix)
    text = chunks[b"iTXt"][len(prefix):]
    meta = json.loads(text)
    if action == "synthetic":
        assert meta == {"synthetic": True}
        return
    assert (meta["scene_rev"], meta["mesh"], meta["mesh_rev"], meta["gaussian"],
            meta["gaussian_rev"], meta["sh_degree"]) == (9, "m1", 4, "g1", 7, 3)
    assert meta["selected_ranges"] == [labels["selected"]]
    for key in ("modes", "png", "background_linear", "selected_linear",
                "unselected_linear", "exposure_ev", "aa", "seed", "output"):
        assert meta[key] == rig["render"][key]
    for pair in zip(meta["views"], rig["views"], strict=True):
        actual, expected = pair
        assert actual["slot"] == expected["id"]
        for key in ("eye", "view_rev", "world_to_view", "viewport"):
            assert actual[key] == expected[key]
        for key in ("target", "up", "projection", "height_m", "near_m", "far_m", "view_to_clip"):
            assert actual[key] == rig[key]
    (directory / "decoded.json").write_bytes(text)
    (directory / "decoded.rgba").write_bytes(pixels)
    print(f"{name} {meta['backend']} PNG={w}x{h} bytes={len(data)} decoded={w*h} pixels")


def rectangle(mask):
    xs, ys = zip(*((i % 384, i // 384) for i in mask))
    return min(xs), min(ys), max(xs)+1, max(ys)+1


def compare(mask, rect):
    l, t, r, b = rect
    gold = {y*384+x for y in range(t, b) for x in range(l, r)}
    inter, union = len(mask & gold), len(mask | gold)
    assert inter / union >= rig["render"]["mask_iou"]
    return inter, union


def project(point, view):
    def mul(matrix, p):
        return [sum(a*b for a, b in zip(row, p)) for row in zip(*matrix)]
    x, y, _, w = mul(rig["view_to_clip"], mul(view["world_to_view"], (*point, 1)))
    return 192*(1+x/w), 192*(1-y/w)


def verify():
    bounds = json.loads((directory / "bounds").read_text())
    rgba = (directory / "decoded.rgba").read_bytes()
    totals = [0]*4
    worst = [0., 0.]
    for i, view in enumerate(rig["views"]):
        label = labels["views"][view["id"]]

        def mask(layer):
            values = (directory / f"{i}.{layer}").read_bytes()
            assert len(values) == 384**2 and set(values) == {0, 1}
            return {k for k, bit in enumerate(values) if bit}

        mesh, selection, marker = map(mask, ("mesh", "selection", "marker"))
        counts = (*compare(mesh, label["mesh_mask"]), *compare(selection, label["selection_mask"]))
        totals = [a+b for a, b in zip(totals, counts)]
        # Mesh has no landmark label. Compare projected box corners with
        # the edges of the GPU coverage measured on the replay.
        xs, ys = zip(*(project(p, view) for p in product(*bounds)))
        l, t, r, b = rectangle(mesh)
        mesh_px = max(dist([l, t], [min(xs), min(ys)]), dist([r, b], [max(xs), max(ys)]))
        center = [sum(k % 384 + .5 for k in marker)/len(marker),
                  sum(k // 384 + .5 for k in marker)/len(marker)]
        marker_px = dist(center, label["marker_px"])
        assert max(mesh_px, marker_px) <= rig["render"]["replay_px"]
        worst = [max(a, b) for a, b in zip(worst, [mesh_px, marker_px])]
        # Frozen foreground labels refer to the selected cloud vs the box.
        # Selected red dominates in front. No box normal has R-G > 100.
        left, top, right, bottom = label["overlap"]
        x0, y0, _, _ = view["viewport"]
        for y in range(top, bottom):
            for x in range(left, right):
                p = ((y+y0)*768 + x+x0)*4
                assert (rgba[p]-rgba[p+1] > 100) == (label["front"] == "selection"), (name, i, x, y, rgba[p:p+4])
        print(f"{name} {view['id']} mesh_px={mesh_px:.6g} marker_px={marker_px:.6g} "
              f"mesh={counts[0]}/{counts[1]} selection={counts[2]}/{counts[3]} "
              f"front={label['front']} overlap={(right-left)*(bottom-top)}")
    m, n, a, b = totals
    print(f"{name} max_mesh_px={worst[0]:.6g} max_marker_px={worst[1]:.6g} "
          f"mesh={m}/{n} IoU={m/n:.8f} selection={a}/{b} IoU={a/b:.8f}")


{"generate": generate, "decode": decode, "verify": verify, "synthetic": decode}[action]()
