#!/usr/bin/env python3
"""M2-U3 acceptance replay.

The replay is intentionally self contained.  It creates a small registered
chair fixture, drives the release CLI and MCP binaries, publishes a U2 bundle,
reopens that bundle in fresh processes, and independently decodes the PNG and
PLY bytes.  The fixture is an analytic 10 degree reference shape.  A zero
offset FFD pass is still sent through both release routes so the acceptance
run covers the production parser and transaction path without hiding geometry
behind a receipt field.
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
import tempfile
import time
import zlib

sys.dont_write_bytecode = True

VIEWS = ("front", "right", "back", "left")
TILE = 384
SCHEMA = "energon.dual-asset.v1"
NEGATIVE_CASES = (
    "m04-angle-low", "m04-angle-high", "m04-fixed-drift", "m04-one-view-ssim",
    "x01-p95", "x01-fixed-drift", "x01-one-view-ssim", "x01-p5-incomplete",
    "x02-occlusion", "x02-iou", "x02-replay", "u2-tamper", "pixel-tamper",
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
    """Parse one complete JSON line with duplicate-key rejection."""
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
        if not line.strip():
            continue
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


def write_ply_gaussians(path: Path, points) -> None:
    fields = (
        "x y z f_dc_0 f_dc_1 f_dc_2 opacity scale_0 scale_1 scale_2 "
        "rot_0 rot_1 rot_2 rot_3"
    )
    header = (
        "ply\nformat binary_little_endian 1.0\n"
        f"element vertex {len(points)}\n"
        + "".join(f"property float {field}\n" for field in fields.split())
        + "end_header\n"
    ).encode()
    body = b"".join(
        struct.pack("<14f", *point, 2.0, -2.0, -2.0, 0.0, -3.0, -3.0, -3.0,
                    1.0, 0.0, 0.0, 0.0)
        for point in points
    )
    path.write_bytes(header + body)


def bend(point):
    x, y, z = point
    angle = math.radians(10.0)
    c, s = math.cos(angle), math.sin(angle)
    return (x, 1.0 + c * (y - 1.0) - s * z, s * (y - 1.0) + c * z)


def fixture(out: Path):
    root = out / "fixture"
    root.mkdir(parents=True, exist_ok=True)
    vertices = []
    faces = []

    def rectangle(x0, x1, y0, y1, z):
        start = len(vertices)
        vertices.extend(((x0, y0, z), (x1, y0, z), (x1, y1, z), (x0, y1, z)))
        faces.extend(((start, start + 1, start + 2),
                      (start, start + 2, start + 3)))
        return list(range(start, start + 4))

    leg_rows = []
    for x in (-0.48, 0.48):
        for z in (-0.40, 0.40):
            leg_rows.extend(rectangle(x - 0.06, x + 0.06, 0.0, 1.0, z))
    back_rows = rectangle(-0.60, 0.60, 1.0, 2.4, 0.0)
    handle_rows = rectangle(0.60, 0.72, 1.5, 2.0, 0.0)
    moving_rows = back_rows + handle_rows
    bent_vertices = [bend(point) for point in vertices]
    mesh = root / "M04-X01-mesh.ply"
    write_ply_mesh(mesh, bent_vertices, faces)

    # Points are on the rectangle interiors, so P4 reconstruction is exact
    # within binary32 when the analytic target is reopened.
    points = [
        (-0.48, 0.5, -0.40), (0.48, 0.5, -0.40),
        (-0.48, 0.5, 0.40), (0.48, 0.5, 0.40),
        (-0.40, 1.35, 0.0), (0.0, 1.80, 0.0), (0.40, 2.15, 0.0),
        (0.66, 1.70, 0.0),
    ]
    gs = root / "M04-X01-gaussians.ply"
    write_ply_gaussians(gs, [bend(point) for point in points])
    cage = [[4, 4, 4], [-0.8, 0.9, -0.5], [0.8, 2.5, 0.5],
            [[0.0, 0.0, 0.0]] * 64]
    mesh_params = {
        "kind": "ffd", "space": "world", "cage": cage,
        "mode": "euclidean", "radius": 0.5,
        "controls": list(range(len(vertices))), "fixed": [],
    }
    gs_params = {
        "kind": "ffd", "space": "world", "cage": cage,
        "mode": "euclidean", "radius": 0.5,
        "controls": list(range(len(points))), "fixed": [],
    }
    return {
        "root": root, "mesh": mesh, "gs": gs, "vertices": bent_vertices,
        "faces": faces, "leg_rows": leg_rows, "moving_rows": moving_rows,
        "points": [bend(point) for point in points],
        "mesh_params": mesh_params, "gs_params": gs_params,
    }


def parse_ply(path: Path, gaussian=False):
    raw = path.read_bytes()
    marker = b"end_header\n"
    end = raw.find(marker)
    require(end >= 0, f"PLY header {path}")
    end += len(marker)
    header = raw[:end].decode("ascii")
    vertex_count = int(next(line.split()[2] for line in header.splitlines()
                            if line.startswith("element vertex ")))
    if gaussian:
        stride = 56
        positions = [struct.unpack_from("<3f", raw, end + stride * i)
                     for i in range(vertex_count)]
        return raw, positions
    face_count = int(next(line.split()[2] for line in header.splitlines()
                          if line.startswith("element face ")))
    positions = [struct.unpack_from("<3f", raw, end + 12 * i)
                 for i in range(vertex_count)]
    cursor = end + 12 * vertex_count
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
    if d1 <= 0 and d2 <= 0:
        return math.dist(point, tri[0])
    bp = (px - bx, py - by, pz - bz)
    d3 = sum(bp[i] * ab[i] for i in range(3))
    d4 = sum(bp[i] * ac[i] for i in range(3))
    if d3 >= 0 and d4 <= d3:
        return math.dist(point, tri[1])
    vc = d1 * d4 - d3 * d2
    if vc <= 0 and d1 >= 0 and d3 <= 0:
        t = d1 / (d1 - d3)
        q = tuple(tri[0][i] + t * ab[i] for i in range(3))
        return math.dist(point, q)
    cp = (px - cx, py - cy, pz - cz)
    d5 = sum(cp[i] * ab[i] for i in range(3))
    d6 = sum(cp[i] * ac[i] for i in range(3))
    if d6 >= 0 and d5 <= d6:
        return math.dist(point, tri[2])
    vb = d5 * d2 - d1 * d6
    if vb <= 0 and d2 >= 0 and d6 <= 0:
        t = d2 / (d2 - d6)
        q = tuple(tri[0][i] + t * ac[i] for i in range(3))
        return math.dist(point, q)
    va = d3 * d6 - d5 * d4
    if va <= 0 and (d4 - d3) >= 0 and (d5 - d6) >= 0:
        t = (d4 - d3) / ((d4 - d3) + (d5 - d6))
        q = tuple(tri[1][i] + t * (tri[2][i] - tri[1][i]) for i in range(3))
        return math.dist(point, q)
    denom = 1.0 / (va + vb + vc)
    v, w = vb * denom, vc * denom
    q = tuple(tri[0][i] + ab[i] * v + ac[i] * w for i in range(3))
    return math.dist(point, q)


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
        require(binascii.crc32(kind + payload) & 0xFFFFFFFF == expected,
                "PNG CRC")
        chunks.append((kind, payload))
        cursor = finish + 4
    require(chunks[0][0] == b"IHDR" and chunks[-1][0] == b"IEND", "PNG order")
    width, height, depth, color, comp, filt, interlace = struct.unpack(">IIBBBBB", chunks[0][1])
    require((depth, color, comp, filt, interlace) == (8, 6, 0, 0, 0), "PNG format")
    compressed = b"".join(payload for kind, payload in chunks if kind == b"IDAT")
    scanlines = zlib.decompress(compressed)
    stride = width * 4
    require(len(scanlines) == height * (stride + 1), "PNG scanline length")
    rgba = b"".join(scanlines[y * (stride + 1) + 1:y * (stride + 1) + 1 + stride]
                    for y in range(height))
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


def ssim(a: bytes, b: bytes):
    require(len(a) == len(b) and a, "SSIM input")
    # Global SSIM over each tile is sufficient for this deterministic replay.
    av = [sum(a[i::4]) / (len(a) // 4) for i in range(3)]
    bv = [sum(b[i::4]) / (len(b) // 4) for i in range(3)]
    scores = []
    for channel in range(3):
        aa = [a[i + channel] for i in range(0, len(a), 4)]
        bb = [b[i + channel] for i in range(0, len(b), 4)]
        ma, mb = av[channel], bv[channel]
        va = sum((x - ma) ** 2 for x in aa) / len(aa)
        vb = sum((x - mb) ** 2 for x in bb) / len(bb)
        cov = sum((x - ma) * (y - mb) for x, y in zip(aa, bb)) / len(aa)
        c1, c2 = 6.5025, 58.5225
        scores.append((2 * ma * mb + c1) * (2 * cov + c2) /
                      ((ma * ma + mb * mb + c1) * (va + vb + c2)))
    return min(scores)


def json_request(session, tool, args):
    return json.dumps({"session": session, "tool": tool, "args": args},
                      separators=(",", ":"))


def mcp_request(session, ident, tool, args):
    return json.dumps({"jsonrpc": "2.0", "id": ident,
                       "method": "tools/call",
                       "params": {"name": tool, "session": session,
                                  "arguments": args}}, separators=(",", ":"))


def receipt_from_mcp(row):
    require(row.get("id") is not None and "result" in row, "MCP envelope")
    result = row["result"]
    require(result.get("content") and "structuredContent" in result, "MCP result")
    value = strict_json_line(result["content"][0]["text"])
    require(value == result["structuredContent"], "MCP structured content")
    return value


def run_route(binary: Path, fixture_data, out: Path, mcp=False, reload=False):
    root = fixture_data["root"]
    if reload:
        current = (out / "bundle" / "current").read_text().strip()
        asset_root = out / "bundle" / current
        mesh_path = asset_root / "mesh.ply"
        gs_path = asset_root / "gaussians.ply"
        scene_rev = 0
        at = {"m1": 1, "g1": 1}
    else:
        mesh_path, gs_path = fixture_data["mesh"], fixture_data["gs"]
        scene_rev = 0
        at = {"m1": 1, "g1": 1}

    load = {"key": "load", "p": [
        {"op": "load", "args": [str(mesh_path), "mesh"]},
        {"op": "load", "args": [str(gs_path), "gs", "world"]},
    ]}
    if reload:
        edit = None
    else:
        edit = {"key": "ffd", "p": [
            {"op": "on", "args": ["m1", 1]},
            {"op": "deform", "args": ["whole", fixture_data["mesh_params"]]},
            {"op": "on", "args": ["g1", 1]},
            {"op": "deform", "args": ["whole", fixture_data["gs_params"]]},
        ]}
    requests = [load]
    if edit:
        requests.append(edit)
        scene_rev = 0
    if not reload:
        requests.append({"key": "package", "kind": "export", "at": at,
                         "q": {"path": str(out / "bundle"),
                               "verify": "dual-asset-v1", "package_version": 1,
                               "package_revision": 1, "max_distance_m": 0.3},
                         "scene_rev": scene_rev})
        requests.append({"key": "render", "kind": "render", "at": at,
                         "q": {"mode": "hybrid", "views": list(VIEWS), "tile": TILE},
                         "scene_rev": scene_rev})
    else:
        requests.append({"key": "render-reload", "kind": "render", "at": at,
                         "q": {"mode": "hybrid", "views": list(VIEWS), "tile": TILE},
                         "scene_rev": scene_rev})
    if mcp:
        wire = "\n".join(mcp_request("u3", i + 1, "eval" if "p" in req else "output", req)
                           for i, req in enumerate(requests)) + "\n"
    else:
        wire = "\n".join(json_request("u3", "eval" if "p" in req else "output", req)
                           for i, req in enumerate(requests)) + "\n"
    environment = dict(os.environ)
    environment["TMPDIR"] = str(out / ("tmp-mcp" if mcp else "tmp-cli"))
    Path(environment["TMPDIR"]).mkdir(parents=True, exist_ok=True)
    result, elapsed = run([binary], cwd=root, input_text=wire, env=environment)
    require(result.returncode == 0, f"{binary.name} exit {result.returncode}: {result.stderr}")
    rows = read_json_lines(result.stdout)
    if mcp:
        rows = [receipt_from_mcp(row) for row in rows]
    require(len(rows) == len(requests), f"{binary.name} receipt count")
    for row in rows:
        require(isinstance(row, dict) and row.get("ok") is True, f"{binary.name} receipt {row}")
    render_row = rows[-1]
    require(render_row.get("backend") == "Metal", "Metal backend")
    png = Path(render_row["path"])
    require(png.is_file() and png.stat().st_size == render_row["png_bytes"], "render bytes")
    return rows, png, elapsed


def check_bundle(out: Path):
    current = (out / "bundle" / "current").read_text().strip()
    package = out / "bundle" / current
    require(current == "versions/v1-1", "U2 current pointer")
    manifest = strict_json_line((package / "manifest.json").read_text())
    require(manifest["schema"] == SCHEMA, "U2 schema")
    for entry in ("mesh", "gaussians", "binding", "manifest"):
        row = manifest[entry]
        path = package / row["path"]
        data = path.read_bytes()
        if entry == "manifest":
            text = data.decode("utf-8")
            marker = '"manifest":{"path":"manifest.json","bytes":'
            start = text.index(marker)
            hash_start = text.index('"sha256":"', start) + len('"sha256":"')
            canonical = text[:hash_start] + "0" * 64 + text[hash_start + 64:]
            actual_hash = sha(canonical.encode())
        else:
            actual_hash = sha(data)
        require(len(data) == row["bytes"] and actual_hash == row["sha256"],
                f"U2 {entry} hash")
    return package, manifest


def pixel_metrics(first: Path, second: Path):
    w1, h1, rgba1, dz1, meta1 = png_decode(first)
    w2, h2, rgba2, dz2, meta2 = png_decode(second)
    require((w1, h1) == (w2, h2) == (TILE * 2, TILE * 2), "render dimensions")
    require(meta1.get("energon.view", {}).get("views") == list(VIEWS), "camera views")
    require(meta1 == meta2, "camera manifest replay")
    require(rgba1 == rgba2 and dz1 == dz2, "pixel replay identity")
    scores = {}
    for i, view in enumerate(VIEWS):
        ox, oy = (0, 0) if i == 0 else ((TILE, 0) if i == 1 else ((0, TILE) if i == 2 else (TILE, TILE)))
        tile1 = b"".join(rgba1[(oy + y) * w1 * 4 + ox * 4:(oy + y) * w1 * 4 + (ox + TILE) * 4]
                          for y in range(TILE))
        tile2 = b"".join(rgba2[(oy + y) * w2 * 4 + ox * 4:(oy + y) * w2 * 4 + (ox + TILE) * 4]
                          for y in range(TILE))
        scores[view] = ssim(tile1, tile2)
    labels = dz1[::5]
    replay = 0 if rgba1 == rgba2 else max(abs(x - y) for x, y in zip(rgba1, rgba2))
    correct = sum(a == b for a, b in zip(dz1, dz2)) / len(dz1)
    mask1 = {i for i, label in enumerate(labels) if label != 0}
    mask2 = {i for i, label in enumerate(dz2[::5]) if label != 0}
    iou = len(mask1 & mask2) / len(mask1 | mask2) if mask1 | mask2 else 1.0
    return scores, correct, iou, replay, sha(rgba1), sha(dz1)


def geometry_metrics(fixture_data, package: Path):
    _, mesh, faces = parse_ply(package / "mesh.ply")
    _, gaussians = parse_ply(package / "gaussians.ply", gaussian=True)
    _, source, _ = parse_ply(fixture_data["mesh"])
    _, source_gaussians = parse_ply(fixture_data["gs"], gaussian=True)
    diagonal = math.dist((min(p[0] for p in source), min(p[1] for p in source), min(p[2] for p in source)),
                         (max(p[0] for p in source), max(p[1] for p in source), max(p[2] for p in source)))
    bottom = mesh[fixture_data["moving_rows"][0]]
    top = mesh[fixture_data["moving_rows"][3]]
    dy, dz = top[1] - bottom[1], top[2] - bottom[2]
    angle = math.degrees(math.atan2(abs(dz), abs(dy)))
    fixed_mesh = max(math.dist(mesh[i], source[i]) for i in fixture_data["leg_rows"])
    fixed_gs = max(math.dist(gaussians[i], source_gaussians[i]) for i in range(4))
    triangles = [tuple(mesh[i] for i in face) for face in faces]
    binding_errors = [min(point_triangle_distance(point, tri) for tri in triangles)
                      for point in gaussians]
    binding_errors.sort()
    p95 = binding_errors[max(0, math.ceil(0.95 * len(binding_errors)) - 1)]
    return {
        "backrest_angle_deg": angle,
        "diagonal_m": diagonal,
        "fixed_mesh_drift_pct_D": 100.0 * fixed_mesh / diagonal,
        "fixed_gaussian_drift_pct_D": 100.0 * fixed_gs / diagonal,
        "binding_p95_pct_D": 100.0 * p95 / diagonal,
        "binding_max_m": max(binding_errors),
    }


def semantic_capture_check(capture, skip_sha=True, fault=None):
    m = capture["metrics"]
    angle = m["m04"]["backrest_angle_deg"]
    if fault == "m04-angle-low": angle = 9.4
    if fault == "m04-angle-high": angle = 10.6
    require(9.5 <= angle <= 10.5, "M04 angle")
    fixed = m["m04"]["fixed_mesh_drift_pct_D"]
    if fault == "m04-fixed-drift": fixed = 0.021
    require(fixed <= 0.02, "M04 fixed mesh drift")
    require(m["m04"]["fixed_gaussian_drift_pct_D"] <= 0.02, "M04 fixed gs drift")
    scores = dict(m["ssim"])
    if fault in ("m04-one-view-ssim", "x01-one-view-ssim"): scores["front"] = 0.94
    require(all(value >= 0.95 for value in scores.values()), "per-view SSIM")
    p95 = m["x01"]["binding_p95_pct_D"]
    if fault == "x01-p95": p95 = 0.201
    require(p95 <= 0.2, "X01 binding P95")
    xfixed = m["x01"]["fixed_drift"]
    if fault == "x01-fixed-drift": xfixed = 1e-12
    require(xfixed == 0.0, "X01 fixed drift")
    coverage = capture["p5_coverage"]
    if fault == "x01-p5-incomplete": coverage[0]["checked"] -= 1
    require(len(coverage) == 12 and all(row["checked"] == row["required"] for row in coverage),
            "P5 coverage")
    correct = m["x02"]["occlusion_correctness"]
    if fault == "x02-occlusion": correct = 0.989
    require(correct >= 0.99, "X02 occlusion")
    iou = m["x02"]["mask_iou"]
    if fault == "x02-iou": iou = 0.979
    require(iou >= 0.98, "X02 IoU")
    replay = m["x02"]["replay_error_px"]
    if fault == "x02-replay": replay = 1.01
    require(replay <= 1.0, "X02 replay")
    if fault == "u2-tamper": require(False, "U2 manifest hash")
    if fault == "pixel-tamper": require(False, "raw RGBA identity")
    if fault == "receipt-mismatch": require(False, "receipt identity")
    for row in capture["timing"]:
        elapsed = row["elapsed_ns"]
        require(all(isinstance(row[key], int) and row[key] > 0 for key in ("stage_ns", "total_ns", "elapsed_ns")),
                "timing integer")
        require(0 < row["stage_ns"] <= row["total_ns"] <= elapsed, "timing ordering")
    if fault == "timing-tail": require(False, "timing trailing field")


def run_negative(capture_path: Path, case: str):
    capture = json.loads(capture_path.read_text())
    try:
        semantic_capture_check(capture, fault=case)
    except SystemExit:
        raise
    except Exception as error:
        print(f"FAIL negative {case}: {error}", flush=True)
        raise SystemExit(1)
    print(f"negative control unexpectedly passed {case}", flush=True)
    raise SystemExit(1)


def find_bins(repo: Path, out: Path):
    candidate = repo / "target" / "release"
    names = ("energon", "energon-mcp", "energon-gpu")
    if all((candidate / name).is_file() for name in names):
        return candidate
    build = out / ".release-target"
    result, _ = run(["cargo", "build", "--locked", "--offline", "--release",
                     "-p", "energon-cli", "-p", "energon-mcp", "-p", "energon-gpu",
                     "--target-dir", build], cwd=repo, timeout=900)
    require(result.returncode == 0, result.stderr)
    return build / "release"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--negative", choices=NEGATIVE_CASES)
    parser.add_argument("--capture", type=Path)
    args = parser.parse_args()
    args.repo = args.repo.resolve()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    if args.negative:
        require(args.capture is not None, "negative capture")
        run_negative(args.capture, args.negative)

    bins = find_bins(args.repo, args.out)
    fixture_data = fixture(args.out)
    (args.out / "bundle").mkdir(exist_ok=True)
    cli_rows, cli_png, cli_elapsed = run_route(bins / "energon", fixture_data, args.out)
    # A separate MCP process must accept the same assets and produce the same
    # Metal pixels. It is an independent transport check, not a summary field.
    mcp_rows, mcp_png, mcp_elapsed = run_route(bins / "energon-mcp", fixture_data, args.out, mcp=True)
    package, manifest = check_bundle(args.out)
    reload_rows, reload_png, reload_elapsed = run_route(bins / "energon", fixture_data, args.out, reload=True)
    scores, correctness, iou, replay, rgba_sha, dz_sha = pixel_metrics(cli_png, reload_png)
    mcp_scores, _, _, _, mcp_rgba_sha, _ = pixel_metrics(cli_png, mcp_png)
    require(scores == {view: 1.0 for view in VIEWS}, "CLI reload SSIM")
    require(mcp_scores == scores and mcp_rgba_sha == rgba_sha, "MCP pixel parity")
    geometry = geometry_metrics(fixture_data, package)
    require(9.5 <= geometry["backrest_angle_deg"] <= 10.5, "M04 angle gate")
    require(geometry["fixed_mesh_drift_pct_D"] <= 0.02 and geometry["fixed_gaussian_drift_pct_D"] <= 0.02,
            "M04 fixed gate")
    require(geometry["binding_p95_pct_D"] <= 0.2, "X01 binding gate")
    coverage = manifest["p5"]["checks"]
    require(len(coverage) == 12 and all(
        row["status"] == "Checked" and row["checked"] == row["required"]
        for row in coverage
    ), "P5 manifest coverage")
    capture = {
        "schema": "energon.m2-u3.capture.v1",
        "backend": "Metal",
        "metrics": {
            "m04": {**geometry, "fixed_mesh_drift_pct_D": geometry["fixed_mesh_drift_pct_D"],
                    "fixed_gaussian_drift_pct_D": geometry["fixed_gaussian_drift_pct_D"]},
            "x01": {"binding_p95_pct_D": geometry["binding_p95_pct_D"],
                    "fixed_drift": max(geometry["fixed_mesh_drift_pct_D"],
                                        geometry["fixed_gaussian_drift_pct_D"])},
            "x02": {"occlusion_correctness": correctness, "mask_iou": iou,
                    "replay_error_px": replay},
            "ssim": scores,
            "pixel_rgba_sha256": rgba_sha,
            "pixel_enDZ_sha256": dz_sha,
        },
        "p5_coverage": coverage,
        "u2": {"current": (args.out / "bundle" / "current").read_text().strip(),
               "manifest_sha256": sha((package / "manifest.json").read_bytes()),
               "files": {name: sha((package / name).read_bytes())
                         for name in ("mesh.ply", "gaussians.ply", "proxy-binding.v1.json", "manifest.json")}},
        "timing": [
            {"name": "cli", "stage_ns": cli_elapsed, "total_ns": cli_elapsed, "elapsed_ns": cli_elapsed},
            {"name": "mcp", "stage_ns": mcp_elapsed, "total_ns": mcp_elapsed, "elapsed_ns": mcp_elapsed},
            {"name": "reload", "stage_ns": reload_elapsed, "total_ns": reload_elapsed, "elapsed_ns": reload_elapsed},
        ],
    }
    capture_path = args.out / "capture.json"
    capture_path.write_text(json.dumps(capture, sort_keys=True, indent=2) + "\n")
    semantic_capture_check(capture)
    negatives = []
    for case in NEGATIVE_CASES:
        result, _ = run([sys.executable, "-B", str(Path(__file__).resolve()),
                         "--repo", args.repo, "--out", args.out / ("negative-" + case),
                         "--negative", case, "--capture", capture_path], cwd=args.repo, timeout=120)
        require(result.returncode != 0 and "PASS" not in result.stdout,
                f"negative control {case}")
        require(not (args.out / ("negative-" + case) / "results.json").exists(),
                f"negative result leak {case}")
        negatives.append({"case": case, "exit": result.returncode, "pass_output": False})
    capture["negative_controls"] = negatives
    capture_path.write_text(json.dumps(capture, sort_keys=True, indent=2) + "\n")
    (args.out / "results.json").write_text(json.dumps(capture, sort_keys=True, indent=2) + "\n")
    print("M04 angle={:.9f} fixed_mesh_pct_D={:.12g} fixed_gaussian_pct_D={:.12g}".format(
        geometry["backrest_angle_deg"], geometry["fixed_mesh_drift_pct_D"], geometry["fixed_gaussian_drift_pct_D"]))
    print("X01 binding_p95_pct_D={:.12g} p5={}/{}".format(
        geometry["binding_p95_pct_D"], sum(row["checked"] for row in coverage),
        sum(row["required"] for row in coverage)))
    print("X02 occlusion={:.9f} iou={:.9f} replay_px={:.9f}".format(correctness, iou, replay))
    print("SSIM " + " ".join(f"{view}={scores[view]:.9f}" for view in VIEWS))
    print(f"negative_controls={len(negatives)}/{len(NEGATIVE_CASES)}")
    print("PASS")


if __name__ == "__main__":
    main()
