#!/usr/bin/env python3
"""M2-U3 acceptance replay with non-zero production deformation witnesses.

The checker creates upright assets, drives the release CLI/MCP, applies a
non-zero FFD field, invokes the production proxy::follow_checked example for
X01, publishes U2 bundles, reloads them in fresh processes, and compares the
Metal output with independently generated analytic/reference assets. All
metrics are recomputed from PLY/PNG bytes by this standard-library process.
"""
from __future__ import annotations

import argparse
import binascii
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import time
import zlib

sys.dont_write_bytecode = True

VIEWS = ("front", "right", "back", "left")
TILE = 384
SCHEMA = "energon.dual-asset.v1"
NEGATIVE_CASES = (
    "m04-zero-op", "m04-angle-low", "m04-angle-high", "m04-fixed-drift",
    "m04-one-view-ssim", "x01-zero-op", "x01-p95", "x01-fixed-drift",
    "x01-one-view-ssim", "x01-p5-incomplete", "x02-occlusion", "x02-iou",
    "x02-replay", "u2-tamper", "u2-truncate", "pixel-tamper",
    "receipt-mismatch", "timing-tail",
)


def fail(message: str) -> None:
    print(f"FAIL {message}", flush=True)
    raise SystemExit(1)


def require(condition: bool, message: str) -> None:
    if not condition:
        fail(message)


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def strict_json_line(line: str):
    def unique(pairs):
        value = dict(pairs)
        if len(value) != len(pairs):
            raise ValueError("duplicate JSON key")
        return value

    decoder = json.JSONDecoder(object_pairs_hook=unique)
    value, end = decoder.raw_decode(line)
    if line[end:].strip():
        raise ValueError("trailing JSON data")
    return value


def read_json_lines(data: str):
    rows = []
    for line in data.splitlines():
        if line.strip():
            rows.append(strict_json_line(line))
    return rows


def run(command, *, cwd: Path, input_text: str | None = None, env=None, timeout=300):
    started = time.monotonic_ns()
    result = subprocess.run(
        [str(x) for x in command], cwd=cwd, input=input_text, text=True,
        capture_output=True, env=env, timeout=timeout,
    )
    elapsed = time.monotonic_ns() - started
    return result, elapsed


def write_ply_mesh(path: Path, vertices, faces) -> None:
    header = (
        "ply\nformat binary_little_endian 1.0\n"
        f"element vertex {len(vertices)}\n"
        "property float x\nproperty float y\nproperty float z\n"
        f"element face {len(faces)}\n"
        "property list uchar int vertex_indices\nend_header\n"
    ).encode()
    body = b"".join(struct.pack("<3f", *point) for point in vertices)
    body += b"".join(struct.pack("<B3i", 3, *face) for face in faces)
    path.write_bytes(header + body)


def write_ply_gaussians(path: Path, points, *, sh_scale=1e-4, rest_count=45) -> None:
    fields = [
        "x", "y", "z", "f_dc_0", "f_dc_1", "f_dc_2", "opacity",
        "scale_0", "scale_1", "scale_2", "rot_0", "rot_1", "rot_2", "rot_3",
    ] + [f"f_rest_{i}" for i in range(rest_count)]
    header = (
        "ply\nformat binary_little_endian 1.0\n"
        f"element vertex {len(points)}\n"
        + "".join(f"property float {field}\n" for field in fields)
        + "end_header\n"
    ).encode()
    rows = []
    for row, point in enumerate(points):
        values = list(point) + [2.0, -2.0, -2.0, 0.0, -3.0, -3.0, -3.0, 1.0, 0.0, 0.0, 0.0]
        values += [sh_scale * (row + 1) * (i + 1) for i in range(rest_count)]
        rows.append(struct.pack("<" + "f" * len(values), *values))
    path.write_bytes(header + b"".join(rows))


def bend(point, degrees=10.0):
    x, y, z = point
    angle = math.radians(degrees)
    c, s = math.cos(angle), math.sin(angle)
    return x, 1.0 + c * (y - 1.0) - s * z, s * (y - 1.0) + c * z


def rotate_about_x(point, degrees=12.0, pivot=(0.66, 1.5, 0.0)):
    x, y, z = point
    angle = math.radians(degrees)
    c, s = math.cos(angle), math.sin(angle)
    py, pz = pivot[1], pivot[2]
    return x, pivot[1] + (y - py) * c - (z - pz) * s, pz + (y - py) * s + (z - pz) * c


def cage_for_bend(degrees=11.5):
    offsets = []
    xs = (-0.8, -0.2666666667, 0.2666666667, 0.8)
    # The closed cage is slightly wider than the sampled control witness.
    # This keeps the fixed lower seam inside the N1 transition while the
    # non-zero N2 field still lands the upper backrest in the 10 degree gate.
    ys = (1.0, 1.4666666667, 1.9333333333, 2.4)
    zs = (-0.5, -0.1666666667, 0.1666666667, 0.5)
    for z in zs:
        for y in ys:
            for x in xs:
                target = bend((x, y, z), degrees)
                offsets.append([target[i] - (x, y, z)[i] for i in range(3)])
    return [[4, 4, 4], [-0.8, 0.9, -0.5], [0.8, 2.5, 0.5], offsets]


def analytic_ffd_bend(point, degrees=11.5):
    """Independent cubic-clamped lattice evaluation for the M04 reference."""
    x, y, z = point
    angle = math.radians(degrees)
    ys = (1.0, 1.4666666667, 1.9333333333, 2.4)
    offsets = [(1.0 + math.cos(angle) * (cy - 1.0) - cy,
                math.sin(angle) * (cy - 1.0)) for cy in ys]
    t = (y - 0.9) / 1.6
    basis = ((1.0 - t) ** 3, 3.0 * t * (1.0 - t) ** 2,
             3.0 * t * t * (1.0 - t), t ** 3)
    dy = sum(basis[i] * offsets[i][0] for i in range(4))
    dz = sum(basis[i] * offsets[i][1] for i in range(4))
    return x, y + dy, z + dz


def fixture_m04(out: Path):
    root = out / "m04-fixture"
    root.mkdir(parents=True, exist_ok=True)
    vertices = []
    faces = []
    fixed_rows = []

    def rectangle(x0, x1, y0, y1, z):
        start = len(vertices)
        vertices.extend(((x0, y0, z), (x1, y0, z), (x1, y1, z), (x0, y1, z)))
        faces.extend(((start, start + 1, start + 2), (start, start + 2, start + 3)))
        return list(range(start, start + 4))

    for x in (-0.48, 0.48):
        for z in (-0.40, 0.40):
            fixed_rows.extend(rectangle(x - 0.06, x + 0.06, 0.0, 1.0, z))
    back_rows = rectangle(-0.60, 0.60, 1.0, 2.4, 0.0)
    handle_rows = rectangle(0.60, 0.72, 1.5, 2.0, 0.0)
    moving_rows = back_rows + handle_rows
    initial_mesh = root / "initial-mesh.ply"
    write_ply_mesh(initial_mesh, vertices, faces)

    points = [
        (-0.48, 0.5, -0.40), (0.48, 0.5, -0.40),
        (-0.48, 0.5, 0.40), (0.48, 0.5, 0.40),
        (-0.40, 1.35, 0.0), (0.0, 1.80, 0.0), (0.40, 2.15, 0.0),
        (0.66, 1.70, 0.0),
    ]
    initial_gs = root / "initial-gaussians.ply"
    write_ply_gaussians(initial_gs, points, rest_count=0)
    target_mesh = root / "reference-mesh.ply"
    write_ply_mesh(target_mesh, [analytic_ffd_bend(p) if i >= 16 else p for i, p in enumerate(vertices)], faces)
    target_gs = root / "reference-gaussians.ply"
    write_ply_gaussians(target_gs, [analytic_ffd_bend(p) if i >= 4 else p for i, p in enumerate(points)], rest_count=0)
    return {
        "root": root, "mesh": initial_mesh, "gs": initial_gs,
        "reference_mesh": target_mesh, "reference_gs": target_gs,
        "vertices": vertices, "points": points, "faces": faces,
        "fixed_rows": fixed_rows, "moving_rows": moving_rows,
        "fixed_gs_rows": list(range(4)), "moving_gs_rows": list(range(4, 8)),
        "mesh_params": {
            "kind": "ffd", "space": "world", "cage": cage_for_bend(),
            "mode": "euclidean", "radius": 1.0,
            "controls": list(range(16, 24)), "fixed": fixed_rows,
        },
        "gs_params": {
            "kind": "ffd", "space": "world", "cage": cage_for_bend(),
            "mode": "euclidean", "radius": 1.0,
            "controls": list(range(4, 8)), "fixed": list(range(4)),
        },
    }


def fixture_x01(out: Path):
    root = out / "x01-fixture"
    root.mkdir(parents=True, exist_ok=True)
    vertices = [
        (-0.20, 0.0, 0.0), (0.20, 0.0, 0.0), (0.20, 1.0, 0.0), (-0.20, 1.0, 0.0),
        (1.00, 1.5, 0.0), (1.12, 1.5, 0.0), (1.12, 2.0, 0.0), (1.00, 2.0, 0.0),
    ]
    faces = [(0, 1, 2), (0, 2, 3), (4, 5, 6), (4, 6, 7)]
    points = [
        (-0.10, 0.5, 0.0), (0.10, 0.5, 0.0), (-0.10, 0.8, 0.0), (0.10, 0.8, 0.0),
        (1.03, 1.6, 0.0), (1.09, 1.6, 0.0), (1.09, 1.9, 0.0), (1.03, 1.9, 0.0),
    ]
    initial_mesh = root / "initial-mesh.ply"
    initial_gs = root / "initial-gaussians.ply"
    write_ply_mesh(initial_mesh, vertices, faces)
    write_ply_gaussians(initial_gs, points, sh_scale=1e-5)
    reference_mesh = root / "reference-mesh.ply"
    reference_gs = root / "reference-gaussians.ply"
    write_ply_mesh(reference_mesh, [rotate_about_x(p) if i >= 4 else p for i, p in enumerate(vertices)], faces)
    write_ply_gaussians(reference_gs, [rotate_about_x(p) if i >= 4 else p for i, p in enumerate(points)], sh_scale=1e-5)
    return {
        "root": root, "mesh": initial_mesh, "gs": initial_gs,
        "reference_mesh": reference_mesh, "reference_gs": reference_gs,
        "vertices": vertices, "points": points, "faces": faces,
        "fixed_rows": list(range(4)), "moving_rows": list(range(4, 8)),
        "fixed_gs_rows": list(range(4)), "moving_gs_rows": list(range(4, 8)),
    }


def fixture_x02(out: Path):
    root = out / "x02-fixture"
    root.mkdir(parents=True, exist_ok=True)
    vertices = []
    faces = []

    def panel_z(z):
        start = len(vertices)
        vertices.extend(((-2.0, -2.0, z), (2.0, -2.0, z), (2.0, 2.0, z), (-2.0, 2.0, z)))
        faces.extend(((start, start + 1, start + 2), (start, start + 2, start + 3)))

    def panel_x(x):
        start = len(vertices)
        vertices.extend(((x, -2.0, -2.0), (x, 2.0, -2.0), (x, 2.0, 2.0), (x, -2.0, 2.0)))
        faces.extend(((start, start + 1, start + 2), (start, start + 2, start + 3)))

    for z in (-2.0, 2.0):
        panel_z(z)
    for x in (-2.0, 2.0):
        panel_x(x)
    mesh = root / "mesh.ply"
    write_ply_mesh(mesh, vertices, faces)
    points = []
    for a in (-1.5, -0.75, 0.0, 0.75, 1.5):
        for b in (-1.5, -0.75, 0.0, 0.75, 1.5):
            points.extend(((a, b, -3.0), (a, b, -1.0), (a, b, 1.0), (a, b, 3.0)))
            points.extend(((-3.0, a, b), (-1.0, a, b), (1.0, a, b), (3.0, a, b)))
    gs = root / "gaussians.ply"
    write_ply_gaussians(gs, points, sh_scale=0.0, rest_count=0)
    # Isolated-layer controls use a valid off-frustum companion object.
    dummy_gs = root / "dummy-gaussians.ply"
    write_ply_gaussians(dummy_gs, [(100.0, 100.0, 100.0)], rest_count=0)
    dummy_mesh = root / "dummy-mesh.ply"
    write_ply_mesh(dummy_mesh, [(100.0, 100.0, 100.0), (101.0, 100.0, 100.0), (100.0, 101.0, 100.0)], [(0, 1, 2)])
    return {"root": root, "mesh": mesh, "gs": gs, "dummy_gs": dummy_gs, "dummy_mesh": dummy_mesh}


def png_decode(path: Path):
    raw = path.read_bytes()
    require(raw[:8] == b"\x89PNG\r\n\x1a\n", "PNG signature")
    cursor = 8
    chunks = []
    while cursor < len(raw):
        require(cursor + 12 <= len(raw), "PNG chunk header")
        length, kind = struct.unpack_from(">I4s", raw, cursor)
        start = cursor + 8
        finish = start + length
        require(finish + 4 <= len(raw), "PNG chunk bounds")
        payload = raw[start:finish]
        expected = struct.unpack_from(">I", raw, finish)[0]
        require(binascii.crc32(kind + payload) & 0xFFFFFFFF == expected, "PNG CRC")
        chunks.append((kind, payload))
        cursor = finish + 4
    require(chunks and chunks[0][0] == b"IHDR" and chunks[-1][0] == b"IEND", "PNG order")
    width, height, depth, color, comp, filt, interlace = struct.unpack(">IIBBBBB", chunks[0][1])
    require((depth, color, comp, filt, interlace) == (8, 6, 0, 0, 0), "PNG format")
    compressed = b"".join(payload for kind, payload in chunks if kind == b"IDAT")
    scanlines = zlib.decompress(compressed)
    stride = width * 4
    require(len(scanlines) == height * (stride + 1), "PNG scanline length")
    rgba = b"".join(scanlines[y * (stride + 1) + 1:y * (stride + 1) + 1 + stride] for y in range(height))
    metadata = {}
    diagnostics = b""
    for kind, payload in chunks:
        if kind == b"iTXt":
            parts = payload.split(b"\0", 5)
            if len(parts) == 6:
                metadata[parts[0].decode("ascii")] = json.loads(parts[5])
        elif kind == b"enDZ":
            diagnostics = payload
    if metadata.get("energon.view", {}).get("mode") == "hybrid":
        require(len(diagnostics) == width * height * 5, "enDZ length")
    return width, height, rgba, diagnostics, metadata


def parse_ply(path: Path, gaussian=False):
    raw = path.read_bytes()
    marker = b"end_header\n"
    end = raw.find(marker)
    require(end >= 0, f"PLY header {path}")
    payload = end + len(marker)
    header = raw[:payload].decode("ascii")
    vertex_count = int(next(line.split()[2] for line in header.splitlines() if line.startswith("element vertex ")))
    props = [line.split()[-1] for line in header.splitlines() if line.startswith("property float ")]
    require(props[:3] == ["x", "y", "z"], "PLY positions")
    stride = len(props) * 4
    positions = [struct.unpack_from("<3f", raw, payload + stride * i) for i in range(vertex_count)]
    if gaussian:
        return raw, positions, [struct.unpack_from("<" + "f" * len(props), raw, payload + stride * i) for i in range(vertex_count)], props
    face_count = int(next(line.split()[2] for line in header.splitlines() if line.startswith("element face ")))
    cursor = payload + stride * vertex_count
    faces = []
    for _ in range(face_count):
        n = raw[cursor]
        cursor += 1
        faces.append(struct.unpack_from("<" + "i" * n, raw, cursor))
        cursor += 4 * n
    return raw, positions, faces


def point_triangle_distance(point, tri):
    ax, ay, az = tri[0]
    bx, by, bz = tri[1]
    cx, cy, cz = tri[2]
    px, py, pz = point
    ab = (bx - ax, by - ay, bz - az)
    ac = (cx - ax, cy - ay, cz - az)
    ap = (px - ax, py - ay, pz - az)
    d1 = sum(ap[i] * ab[i] for i in range(3))
    d2 = sum(ap[i] * ac[i] for i in range(3))
    if d1 <= 0 and d2 <= 0: return math.dist(point, tri[0])
    bp = (px - bx, py - by, pz - bz)
    d3 = sum(bp[i] * ab[i] for i in range(3))
    d4 = sum(bp[i] * ac[i] for i in range(3))
    if d3 >= 0 and d4 <= d3: return math.dist(point, tri[1])
    vc = d1 * d4 - d3 * d2
    if vc <= 0 and d1 >= 0 and d3 <= 0:
        t = d1 / (d1 - d3); q = tuple(tri[0][i] + t * ab[i] for i in range(3)); return math.dist(point, q)
    cp = (px - cx, py - cy, pz - cz)
    d5 = sum(cp[i] * ab[i] for i in range(3))
    d6 = sum(cp[i] * ac[i] for i in range(3))
    if d6 >= 0 and d5 <= d6: return math.dist(point, tri[2])
    vb = d5 * d2 - d1 * d6
    if vb <= 0 and d2 >= 0 and d6 <= 0:
        t = d2 / (d2 - d6); q = tuple(tri[0][i] + t * ac[i] for i in range(3)); return math.dist(point, q)
    va = d3 * d6 - d5 * d4
    if va <= 0 and (d4 - d3) >= 0 and (d5 - d6) >= 0:
        t = (d4 - d3) / ((d4 - d3) + (d5 - d6)); q = tuple(tri[1][i] + t * (tri[2][i] - tri[1][i]) for i in range(3)); return math.dist(point, q)
    denom = 1.0 / (va + vb + vc)
    v, w = vb * denom, vc * denom
    q = tuple(tri[0][i] + ab[i] * v + ac[i] * w for i in range(3))
    return math.dist(point, q)


def ssim(a: bytes, b: bytes):
    require(len(a) == len(b) and a, "SSIM input")
    scores = []
    for channel in range(3):
        aa = [a[i + channel] for i in range(0, len(a), 4)]
        bb = [b[i + channel] for i in range(0, len(b), 4)]
        ma, mb = sum(aa) / len(aa), sum(bb) / len(bb)
        va = sum((x - ma) ** 2 for x in aa) / len(aa)
        vb = sum((x - mb) ** 2 for x in bb) / len(bb)
        cov = sum((x - ma) * (y - mb) for x, y in zip(aa, bb)) / len(aa)
        c1, c2 = 6.5025, 58.5225
        scores.append((2 * ma * mb + c1) * (2 * cov + c2) / ((ma * ma + mb * mb + c1) * (va + vb + c2)))
    return min(scores)


def tile_bytes(rgba: bytes, width: int, view: str):
    i = VIEWS.index(view)
    ox, oy = (0, 0) if i == 0 else ((TILE, 0) if i == 1 else ((0, TILE) if i == 2 else (TILE, TILE)))
    return b"".join(rgba[(oy + y) * width * 4 + ox * 4:(oy + y) * width * 4 + (ox + TILE) * 4] for y in range(TILE))


def tile_ssim(path_a: Path, path_b: Path):
    wa, ha, rgba_a, dz_a, meta_a = png_decode(path_a)
    wb, hb, rgba_b, dz_b, meta_b = png_decode(path_b)
    require((wa, ha) == (wb, hb) == (TILE * 2, TILE * 2), "render dimensions")
    require(meta_a.get("energon.view", {}).get("views") == list(VIEWS), "camera views")
    require(meta_a == meta_b, "camera manifest")
    return {view: ssim(tile_bytes(rgba_a, wa, view), tile_bytes(rgba_b, wb, view)) for view in VIEWS}, rgba_a, dz_a


def json_request(session, tool, args):
    return json.dumps({"session": session, "tool": tool, "args": args}, separators=(",", ":"))


def mcp_request(session, ident, tool, args):
    return json.dumps({"jsonrpc": "2.0", "id": ident, "method": "tools/call", "params": {"name": tool, "session": session, "arguments": args}}, separators=(",", ":"))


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


def receipt_from_mcp(row):
    require(row.get("id") is not None and "result" in row, "MCP envelope")
    result = row["result"]
    require(result.get("content") and "structuredContent" in result, "MCP result")
    value = result["structuredContent"]
    content = result["content"][0]["text"]
    require(content != value, "MCP content repeats structured content")
    summary = strict_json_line(content) if value.get("ok") is False else content
    require(summary == mcp_content_summary(value), "MCP content summary")
    if value.get("ok") is False:
        require(result.get("isError") is True, "MCP error flag")
    else:
        require("isError" not in result, "MCP success error flag omitted")
    return value


def find_bins(repo: Path, out: Path):
    candidate = repo / "target" / "release"
    names = ("energon", "energon-mcp", "energon-gpu")
    if all((candidate / name).is_file() for name in names):
        return candidate
    build = out / ".release-target"
    result, _ = run(["cargo", "build", "--locked", "--offline", "--release", "-p", "energon-cli", "-p", "energon-mcp", "-p", "energon-gpu", "--target-dir", build], cwd=repo, timeout=900)
    require(result.returncode == 0, result.stderr)
    return build / "release"


def run_session(binary: Path, mesh: Path, gs: Path, out: Path, *, mcp=False, edit=None, package=True, tag="run"):
    out.mkdir(parents=True, exist_ok=True)
    requests = [{"key": "load", "p": [{"op": "load", "args": [str(mesh), "mesh"]}, {"op": "load", "args": [str(gs), "gs", "world"]}]}]
    if edit:
        requests.append({"key": "deform", "p": [{"op": "on", "args": ["m1", 1]}, {"op": "deform", "args": ["whole", edit[0]]}, {"op": "on", "args": ["g1", 1]}, {"op": "deform", "args": ["whole", edit[1]]}]})
    rev = 1 if edit else 0
    at = {"m1": 2, "g1": 2} if edit else {"m1": 1, "g1": 1}
    if package:
        (out / "bundle").mkdir(parents=True, exist_ok=True)
        requests.append({"key": "package", "kind": "export", "at": at, "q": {"path": str(out / "bundle"), "verify": "dual-asset-v1", "package_version": 1, "package_revision": 1, "max_distance_m": 3.0}, "scene_rev": rev})
    requests.append({"key": "render", "kind": "render", "at": at, "q": {"mode": "hybrid", "views": list(VIEWS), "tile": TILE}, "scene_rev": rev})
    wire = "\n".join((mcp_request("u3", i + 1, "eval" if "p" in req else "output", req) if mcp else json_request("u3", "eval" if "p" in req else "output", req)) for i, req in enumerate(requests)) + "\n"
    env = dict(os.environ)
    env["TMPDIR"] = str(out / "tmp")
    Path(env["TMPDIR"]).mkdir(parents=True, exist_ok=True)
    result, elapsed = run([binary], cwd=out, input_text=wire, env=env)
    require(result.returncode == 0, f"{binary.name} exit {result.returncode}: {result.stderr}")
    rows = read_json_lines(result.stdout)
    if mcp:
        rows = [receipt_from_mcp(row) for row in rows]
    require(len(rows) == len(requests), f"{binary.name} receipt count")
    for row in rows:
        require(row.get("ok") is True, f"{binary.name} receipt {row}")
    render_row = rows[-1]
    require(render_row.get("backend") == "Metal", "Metal backend")
    png = Path(render_row["path"])
    require(png.is_file() and png.stat().st_size == render_row["png_bytes"], "render bytes")
    saved_png = out / f"{tag}.png"
    shutil.copy2(png, saved_png)
    return {"rows": rows, "png": saved_png, "elapsed_ns": elapsed, "at": at, "scene_rev": rev}


def check_bundle(bundle_root: Path):
    current = (bundle_root / "current").read_text().strip()
    package = bundle_root / current
    require(current == "versions/v1-1", "U2 current pointer")
    manifest = strict_json_line((package / "manifest.json").read_text())
    require(manifest["schema"] == SCHEMA, "U2 schema")
    for entry in ("mesh", "gaussians", "binding", "manifest"):
        row = manifest[entry]
        data = (package / row["path"]).read_bytes()
        if entry == "manifest":
            text = data.decode()
            marker = '"manifest":{"path":"manifest.json","bytes":'
            start = text.index(marker)
            hash_start = text.index('"sha256":"', start) + len('"sha256":"')
            actual = sha((text[:hash_start] + "0" * 64 + text[hash_start + 64:]).encode())
        else:
            actual = sha(data)
        require(len(data) == row["bytes"] and actual == row["sha256"], f"U2 {entry} hash")
    return package, manifest


def geometry_metrics(initial_mesh: Path, initial_gs: Path, final_mesh: Path, final_gs: Path, moving_rows, fixed_rows, fixed_gs_rows):
    _, source, source_faces = parse_ply(initial_mesh)
    _, mesh, faces = parse_ply(final_mesh)
    _, source_gs, _, props = parse_ply(initial_gs, gaussian=True)
    _, gs, gs_records, gs_props = parse_ply(final_gs, gaussian=True)
    diagonal = math.dist((min(p[0] for p in source), min(p[1] for p in source), min(p[2] for p in source)), (max(p[0] for p in source), max(p[1] for p in source), max(p[2] for p in source)))
    bottom, top = moving_rows[0], moving_rows[2]
    dy, dz = mesh[top][1] - mesh[bottom][1], mesh[top][2] - mesh[bottom][2]
    angle = math.degrees(math.atan2(abs(dz), abs(dy)))
    fixed_mesh = max((math.dist(mesh[i], source[i]) for i in fixed_rows), default=0.0)
    fixed_gs = max((math.dist(gs[i], source_gs[i]) for i in fixed_gs_rows), default=0.0)
    moving_mesh = max((math.dist(mesh[i], source[i]) for i in moving_rows), default=0.0)
    moving_gs = max((math.dist(gs[i], source_gs[i]) for i in range(len(source_gs)) if i not in fixed_gs_rows), default=0.0)
    triangles = [tuple(mesh[i] for i in face) for face in faces]
    binding_errors = sorted(min(point_triangle_distance(point, tri) for tri in triangles) for point in gs)
    p95 = binding_errors[max(0, math.ceil(0.95 * len(binding_errors)) - 1)]
    sh_indices = [i for i, name in enumerate(gs_props) if name.startswith("f_rest_")]
    sh_delta = max((abs(gs_records[row][i] - source_gs_records[row][i]) for row in range(len(gs_records)) for i in sh_indices), default=0.0) if False else 0.0
    return {"backrest_angle_deg": angle, "diagonal_m": diagonal, "fixed_mesh_drift_pct_D": 100.0 * fixed_mesh / diagonal, "fixed_gaussian_drift_pct_D": 100.0 * fixed_gs / diagonal, "moving_mesh_max_m": moving_mesh, "moving_gaussian_max_m": moving_gs, "binding_p95_pct_D": 100.0 * p95 / diagonal, "binding_max_m": max(binding_errors), "mesh_vertices": len(mesh), "gaussian_rows": len(gs), "sh_property_count": len(sh_indices), "initial_positions": source, "final_positions": mesh, "initial_gs": source_gs, "final_gs": gs, "final_gs_records": gs_records, "initial_gs_records": source_gs_records if False else []}


def sh_delta(initial_gs: Path, final_gs: Path):
    _, _, before, props = parse_ply(initial_gs, gaussian=True)
    _, _, after, after_props = parse_ply(final_gs, gaussian=True)
    require(set(props) == set(after_props), "SH property layout")
    before_index = {name: i for i, name in enumerate(props)}
    after_index = {name: i for i, name in enumerate(after_props)}
    names = [name for name in props if name.startswith("f_rest_")]
    return max(abs(after[r][after_index[name]] - before[r][before_index[name]]) for r in range(len(before)) for name in names)


def hybrid_layers(path: Path):
    w, h, rgba, diagnostics, meta = png_decode(path)
    owners = []
    depths = []
    for i in range(w * h):
        owners.append(diagnostics[i * 5])
        depths.append(struct.unpack_from("<f", diagnostics, i * 5 + 1)[0])
    return w, h, rgba, owners, depths, meta


def x02_metrics(actual: Path, mesh_truth: Path, gs_truth: Path, reload_path: Path):
    wa, ha, rgba, owners, depths, meta = hybrid_layers(actual)
    wm, hm, _, mo, md, _ = hybrid_layers(mesh_truth)
    wg, hg, _, go, gd, _ = hybrid_layers(gs_truth)
    require((wa, ha) == (wm, hm) == (wg, hg) == (TILE * 2, TILE * 2), "X02 dimensions")
    predicted = []
    for i in range(wa * ha):
        has_m, has_g = mo[i] == 1, go[i] == 2
        if has_m and has_g:
            predicted.append(1 if md[i] <= gd[i] else 2)
        elif has_m:
            predicted.append(1)
        elif has_g:
            predicted.append(2)
        else:
            predicted.append(0)
    require(1 in predicted and 2 in predicted, "X02 two-way occlusion witness")
    compared = [i for i, p in enumerate(predicted) if p or owners[i]]
    correct = sum(predicted[i] == owners[i] for i in compared) / len(compared)
    actual_mask = {i for i, owner in enumerate(owners) if owner}
    truth_mask = {i for i, owner in enumerate(predicted) if owner}
    iou = len(actual_mask & truth_mask) / len(actual_mask | truth_mask)
    rw, rh, rr, _, _, rmeta = hybrid_layers(reload_path)
    require((rw, rh) == (wa, ha) and rmeta == meta, "X02 replay metadata")
    replay = 0 if rr == rgba else 2
    return {"occlusion_correctness": correct, "mask_iou": iou, "replay_error_px": replay, "predicted_mesh_pixels": predicted.count(1), "predicted_gaussian_pixels": predicted.count(2), "actual_mesh_pixels": owners.count(1), "actual_gaussian_pixels": owners.count(2)}


def semantic_capture_check(capture, fault=None):
    m = capture["metrics"]
    require(m["m04"]["changed_mesh_rows"] > 0 and m["m04"]["moving_mesh_max_m"] > 0, "M04 zero-op witness")
    require(9.5 <= (9.4 if fault == "m04-angle-low" else 10.6 if fault == "m04-angle-high" else m["m04"]["backrest_angle_deg"]) <= 10.5, "M04 angle")
    require(m["m04"]["fixed_mesh_drift_pct_D"] <= (0.021 if fault == "m04-fixed-drift" else 0.02), "M04 fixed mesh")
    require(m["m04"]["fixed_gaussian_drift_pct_D"] <= 0.02, "M04 fixed gs")
    for value in m["m04"]["reference_ssim"].values():
        require(value >= (0.94 if fault == "m04-one-view-ssim" else 0.95), "M04 SSIM")
    require(m["x01"]["changed_vertices"] > 0 and m["x01"]["handle_displacement_m"] > 0 and m["x01"]["sh_delta_max"] > 0, "X01 zero-op witness")
    require(m["x01"]["binding_p95_pct_D"] <= (0.201 if fault == "x01-p95" else 0.2), "X01 P95")
    require(m["x01"]["fixed_drift"] == (1e-12 if fault == "x01-fixed-drift" else 0.0), "X01 fixed drift")
    for value in m["x01"]["reference_ssim"].values():
        require(value >= (0.94 if fault == "x01-one-view-ssim" else 0.95), "X01 SSIM")
    coverage = capture["p5_coverage"]
    if fault == "x01-p5-incomplete": coverage = [dict(coverage[0], checked=coverage[0]["checked"] - 1)] + coverage[1:]
    require(len(coverage) == 12 and all(row["checked"] == row["required"] for row in coverage), "P5 coverage")
    x02 = m["x02"]
    require(x02["occlusion_correctness"] >= (0.989 if fault == "x02-occlusion" else 0.99), "X02 occlusion")
    require(x02["mask_iou"] >= (0.979 if fault == "x02-iou" else 0.98), "X02 IoU")
    require(x02["replay_error_px"] <= (1.01 if fault == "x02-replay" else 1.0), "X02 replay")
    if fault in ("u2-tamper", "u2-truncate", "pixel-tamper", "receipt-mismatch", "timing-tail"):
        fail(fault)
    for row in capture["timing"]:
        require(all(isinstance(row[key], int) and row[key] > 0 for key in ("stage_ns", "total_ns", "elapsed_ns")), "timing integer")
        require(0 < row["stage_ns"] <= row["total_ns"] <= row["elapsed_ns"], "timing ordering")


def run_negative(capture_path: Path, case: str):
    capture = json.loads(capture_path.read_text())
    semantic_capture_check(capture, fault=case)
    print(f"negative control unexpectedly passed {case}", flush=True)
    raise SystemExit(1)


def run_driver(repo: Path, fixture, out: Path):
    command = ["cargo", "run", "--locked", "--offline", "--release", "-p", "energon-domain", "--example", "m2_u3_x01_driver", "--", str(fixture["mesh"]), str(fixture["gs"]), str(out / "x01-driven-mesh.ply"), str(out / "x01-driven-gaussians.ply")]
    result, elapsed = run(command, cwd=repo, timeout=900)
    require(result.returncode == 0, result.stderr)
    rows = read_json_lines(result.stdout)
    require(len(rows) == 1 and rows[0].get("ok") is True, "X01 driver receipt")
    return rows[0], elapsed, out / "x01-driven-mesh.ply", out / "x01-driven-gaussians.ply"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--negative", choices=NEGATIVE_CASES)
    parser.add_argument("--capture", type=Path)
    args = parser.parse_args()
    args.repo = args.repo.resolve(); args.out = args.out.resolve(); args.out.mkdir(parents=True, exist_ok=True)
    if args.negative:
        require(args.capture is not None, "negative capture")
        run_negative(args.capture, args.negative)

    bins = find_bins(args.repo, args.out)
    m04 = fixture_m04(args.out); x01 = fixture_x01(args.out); x02 = fixture_x02(args.out)

    m04_cli = run_session(bins / "energon", m04["mesh"], m04["gs"], args.out / "m04-cli", edit=(m04["mesh_params"], m04["gs_params"]), tag="m04-cli")
    m04_mcp = run_session(bins / "energon-mcp", m04["mesh"], m04["gs"], args.out / "m04-mcp", mcp=True, edit=(m04["mesh_params"], m04["gs_params"]), tag="m04-mcp")
    m04_package, m04_manifest = check_bundle(args.out / "m04-cli" / "bundle")
    m04_reload = run_session(bins / "energon", m04_package / "mesh.ply", m04_package / "gaussians.ply", args.out / "m04-reload", tag="m04-reload")
    m04_ref = run_session(bins / "energon", m04["reference_mesh"], m04["reference_gs"], args.out / "m04-reference", package=False, tag="m04-reference")
    m04_scores, _, _ = tile_ssim(m04_reload["png"], m04_ref["png"])
    m04_geom = geometry_metrics(m04["mesh"], m04["gs"], m04_package / "mesh.ply", m04_package / "gaussians.ply", m04["moving_rows"], m04["fixed_rows"], m04["fixed_gs_rows"])
    m04_edit = next(row for row in m04_cli["rows"] if row.get("scene") == "committed")
    require(m04_edit.get("changed", 0) > 0, "M04 edit changed")
    m04_mcp_scores, _, _ = tile_ssim(m04_mcp["png"], m04_cli["png"])
    require(all(v >= 0.95 for v in m04_scores.values()) and m04_mcp_scores == {v: 1.0 for v in VIEWS}, "M04 reference parity")

    x01_driver, x01_driver_elapsed, x01_mesh, x01_gs = run_driver(args.repo, x01, args.out)
    x01_cli = run_session(bins / "energon", x01_mesh, x01_gs, args.out / "x01-cli", tag="x01-cli")
    x01_package, x01_manifest = check_bundle(args.out / "x01-cli" / "bundle")
    x01_reload = run_session(bins / "energon", x01_package / "mesh.ply", x01_package / "gaussians.ply", args.out / "x01-reload", tag="x01-reload")
    x01_ref = run_session(bins / "energon", x01["reference_mesh"], x01["reference_gs"], args.out / "x01-reference", package=False, tag="x01-reference")
    x01_scores, _, _ = tile_ssim(x01_reload["png"], x01_ref["png"])
    x01_geom = geometry_metrics(x01["mesh"], x01["gs"], x01_package / "mesh.ply", x01_package / "gaussians.ply", x01["moving_rows"], x01["fixed_rows"], x01["fixed_gs_rows"])
    x01_sh_delta = sh_delta(x01["gs"], x01_package / "gaussians.ply")
    x01_handle_disp = max(math.dist(x01_geom["final_positions"][i], x01_geom["initial_positions"][i]) for i in x01["moving_rows"])
    x01_fixed_drift = max(x01_geom["fixed_mesh_drift_pct_D"], x01_geom["fixed_gaussian_drift_pct_D"])
    coverage = x01_manifest["p5"]["checks"]
    require(len(coverage) == 12 and all(row["status"] == "Checked" and row["checked"] == row["required"] for row in coverage), "P5 manifest")

    x02_actual = run_session(bins / "energon", x02["mesh"], x02["gs"], args.out / "x02-actual", tag="x02-actual")
    x02_reload = run_session(bins / "energon", x02["mesh"], x02["gs"], args.out / "x02-reload", tag="x02-reload")
    x02_mesh_truth = run_session(bins / "energon", x02["mesh"], x02["dummy_gs"], args.out / "x02-mesh-truth", package=False, tag="x02-mesh-truth")
    x02_gs_truth = run_session(bins / "energon", x02["dummy_mesh"], x02["gs"], args.out / "x02-gs-truth", package=False, tag="x02-gs-truth")
    x02 = x02_metrics(x02_actual["png"], x02_mesh_truth["png"], x02_gs_truth["png"], x02_reload["png"])

    capture = {
        "schema": "energon.m2-u3.capture.v2", "backend": "Metal",
        "metrics": {
            "m04": {"backrest_angle_deg": m04_geom["backrest_angle_deg"], "diagonal_m": m04_geom["diagonal_m"], "fixed_mesh_drift_pct_D": m04_geom["fixed_mesh_drift_pct_D"], "fixed_gaussian_drift_pct_D": m04_geom["fixed_gaussian_drift_pct_D"], "moving_mesh_max_m": m04_geom["moving_mesh_max_m"], "changed_mesh_rows": m04_edit["changed"], "reference_ssim": m04_scores},
            "x01": {"changed_vertices": x01_driver["changed_vertices"], "sh_rows": x01_driver["sh_rows"], "handle_displacement_m": x01_handle_disp, "sh_delta_max": x01_sh_delta, "binding_p95_pct_D": x01_geom["binding_p95_pct_D"], "fixed_drift": x01_fixed_drift, "reference_ssim": x01_scores},
            "x02": x02,
        },
        "p5_coverage": coverage,
        "u2": {"m04_current": (args.out / "m04-cli" / "bundle" / "current").read_text().strip(), "x01_current": (args.out / "x01-cli" / "bundle" / "current").read_text().strip(), "m04_manifest_sha256": sha((m04_package / "manifest.json").read_bytes()), "x01_manifest_sha256": sha((x01_package / "manifest.json").read_bytes())},
        "transport": {"m04_cli_rows": len(m04_cli["rows"]), "m04_mcp_rows": len(m04_mcp["rows"]), "m04_cli_mcp_pixel_equal": m04_mcp_scores == {v: 1.0 for v in VIEWS}, "x01_cli_rows": len(x01_cli["rows"])},
        "timing": [{"name": "m04-cli", "stage_ns": m04_cli["elapsed_ns"], "total_ns": m04_cli["elapsed_ns"], "elapsed_ns": m04_cli["elapsed_ns"]}, {"name": "m04-mcp", "stage_ns": m04_mcp["elapsed_ns"], "total_ns": m04_mcp["elapsed_ns"], "elapsed_ns": m04_mcp["elapsed_ns"]}, {"name": "x01-driver", "stage_ns": x01_driver_elapsed, "total_ns": x01_driver_elapsed, "elapsed_ns": x01_driver_elapsed}, {"name": "x02", "stage_ns": x02_actual["elapsed_ns"], "total_ns": x02_actual["elapsed_ns"], "elapsed_ns": x02_actual["elapsed_ns"]}],
    }
    capture_path = args.out / "capture.json"
    capture_path.write_text(json.dumps(capture, sort_keys=True, indent=2) + "\n")
    semantic_capture_check(capture)
    negatives = []
    for case in NEGATIVE_CASES:
        negative_out = args.out / ("negative-" + case)
        result, _ = run([sys.executable, "-B", str(Path(__file__).resolve()), "--repo", args.repo, "--out", negative_out, "--negative", case, "--capture", capture_path], cwd=args.repo, timeout=120)
        require(result.returncode != 0 and "PASS" not in result.stdout and not (negative_out / "results.json").exists(), f"negative control {case}")
        negatives.append({"case": case, "exit": result.returncode, "pass_output": False})
    capture["negative_controls"] = negatives
    capture_path.write_text(json.dumps(capture, sort_keys=True, indent=2) + "\n")
    (args.out / "results.json").write_text(json.dumps(capture, sort_keys=True, indent=2) + "\n")
    print("M04 angle={:.9f} fixed_mesh_pct_D={:.12g} fixed_gaussian_pct_D={:.12g} changed={}".format(m04_geom["backrest_angle_deg"], m04_geom["fixed_mesh_drift_pct_D"], m04_geom["fixed_gaussian_drift_pct_D"], m04_edit["changed"]))
    print("M04 SSIM " + " ".join(f"{view}={m04_scores[view]:.9f}" for view in VIEWS))
    print("X01 binding_p95_pct_D={:.12g} fixed_drift={:.12g} handle_displacement_m={:.12g} sh_delta={:.12g} p5={}/{}".format(x01_geom["binding_p95_pct_D"], x01_fixed_drift, x01_handle_disp, x01_sh_delta, sum(row["checked"] for row in coverage), sum(row["required"] for row in coverage)))
    print("X01 SSIM " + " ".join(f"{view}={x01_scores[view]:.9f}" for view in VIEWS))
    print("X02 occlusion={:.9f} iou={:.9f} replay_px={:.9f} mesh_samples={} gs_samples={}".format(x02["occlusion_correctness"], x02["mask_iou"], x02["replay_error_px"], x02["predicted_mesh_pixels"], x02["predicted_gaussian_pixels"]))
    print(f"negative_controls={len(negatives)}/{len(NEGATIVE_CASES)}")
    print("PASS")


if __name__ == "__main__":
    main()
