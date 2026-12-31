#!/usr/bin/env python3
"""Run and validate the M3-V4 same-machine ten-task comparison.

The runner uses only the standard library plus the offline gpt-tokenizer package.
It never manufactures a successful task.  Every task, sample, route, attempt,
wire line, retry, and failure is retained in the external output directory.

A report can be checked without binaries with ``--validate-report``.  This is
used by the negative-control tests and by independent review.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import time
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
ENCODINGS = ("o200k_base", "cl100k_base")
MODES = ("per-tool", "json", "pipe")
ROUTES = ("cli", "mcp")
TASKS = ("M01", "M02", "M03", "M04", "G01", "G02", "G03", "G04", "X01", "X02")
ORDINARY_TASKS = ("M01", "M02", "M03", "G01", "G02", "G03")
FROZEN_SAMPLES = 5
FROZEN_REPEATS = 2
TOKEN_LIMIT = 3500
DIAGNOSTIC_LIMIT = 6000
M0_MODULE = None
M2_MODULE = None
M02_TARGETS: dict[Path, int] = {}


def compact(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def percentile(values: list[int], fraction: float = 0.95) -> int:
    if not values:
        return 0
    return sorted(values)[max(0, math.ceil(len(values) * fraction) - 1)]


def tokenizer_dir() -> Path:
    configured = os.environ.get("GPT_TOKENIZER_DIR")
    candidates = [Path(configured).expanduser() if configured else None,
                  Path("/opt/homebrew/lib/node_modules/@steipete/oracle/node_modules/gpt-tokenizer")]
    for candidate in candidates:
        if candidate and (candidate / "dist" / "o200k_base.js").is_file():
            return candidate.resolve()
    raise FileNotFoundError("offline gpt-tokenizer package not found")


def encode_lines(lines: list[str]) -> dict[str, list[int]]:
    package = tokenizer_dir()
    node = ("const e=process.argv.slice(1).map(require);"
            "require('readline').createInterface({input:process.stdin}).on('line',l=>"
            "console.log(JSON.stringify(e.map(x=>JSON.parse(l).map(s=>x.encode(s).length)))));")
    files = [str(package / "dist" / f"{name}.js") for name in ENCODINGS]
    result = subprocess.run(["node", "-e", node, *files], input=compact(lines) + "\n",
                            text=True, capture_output=True, check=True)
    values = json.loads(result.stdout)
    return {name: [int(v) for v in row] for name, row in zip(ENCODINGS, values, strict=True)}


def ensure_external_output(path: Path, *, empty: bool = True) -> Path:
    path = path.expanduser().resolve()
    if path == ROOT or ROOT in path.parents:
        raise ValueError("output directory must be outside the repository")
    if empty and path.exists() and any(path.iterdir()):
        raise ValueError("output directory must be empty")
    path.mkdir(parents=True, exist_ok=True)
    return path


def binary_dir(args: argparse.Namespace) -> Path:
    if args.bin_dir:
        return args.bin_dir.expanduser().resolve()
    configured = os.environ.get("CARGO_TARGET_DIR")
    target = Path(configured).expanduser() if configured else ROOT / "target"
    if not target.is_absolute():
        target = ROOT / target
    return (target / "release").resolve()


def corpus_dir(args: argparse.Namespace) -> Path:
    configured = args.corpus or os.environ.get("ENERGON_M0_CORPUS_DIR")
    if not configured:
        raise ValueError("--corpus or ENERGON_M0_CORPUS_DIR is required")
    return Path(configured).expanduser().resolve()


def load_module(path: Path):
    spec = importlib.util.spec_from_file_location(path.stem + "_m3_v4", path)
    if spec is None or spec.loader is None:
        raise ImportError(path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_simple_ply(path: Path, vertices: list[tuple[float, float, float]],
                     faces: list[tuple[int, int, int]]) -> None:
    header = ("ply\nformat binary_little_endian 1.0\n"
              f"element vertex {len(vertices)}\nproperty float x\nproperty float y\nproperty float z\n"
              f"element face {len(faces)}\nproperty list uchar int vertex_indices\nend_header\n").encode()
    payload = b"".join(struct.pack("<3f", *point) for point in vertices)
    payload += b"".join(struct.pack("<B3i", 3, *face) for face in faces)
    path.write_bytes(header + payload)


def write_compact_glb(path: Path, seed: int) -> int:
    """Write a small two-material UV-seam GLB for the M02 operation path."""
    width = 24
    vertices = [(x / width, y / width, 0.02 * math.sin((x + seed) * 0.2))
                for y in range(width + 1) for x in range(width + 1)]
    uvs = [(x / width, y / width) for y in range(width + 1) for x in range(width + 1)]
    normals = [(0.0, 0.0, 1.0)] * len(vertices)
    binary = bytearray()
    views = []
    accessors = []

    def add_view(raw: bytes) -> int:
        binary.extend(bytes(-len(binary) % 4))
        index = len(views)
        views.append({"buffer": 0, "byteOffset": len(binary), "byteLength": len(raw)})
        binary.extend(raw)
        return index

    def add_accessor(raw: bytes, count: int, kind: str, component_type: int = 5126) -> int:
        view = add_view(raw)
        accessors.append({"bufferView": view, "componentType": component_type, "count": count, "type": kind})
        return len(accessors) - 1

    position_accessor = add_accessor(b"".join(struct.pack("<3f", *value) for value in vertices), len(vertices), "VEC3")
    accessors[position_accessor]["min"] = [min(point[i] for point in vertices) for i in range(3)]
    accessors[position_accessor]["max"] = [max(point[i] for point in vertices) for i in range(3)]
    uv_accessor = add_accessor(b"".join(struct.pack("<2f", *value) for value in uvs), len(uvs), "VEC2")
    normal_accessor = add_accessor(b"".join(struct.pack("<3f", *value) for value in normals), len(normals), "VEC3")
    primitives = []
    total_faces = 0
    for material, start_x in ((0, 0), (1, width // 2)):
        indices = []
        for y in range(width):
            for x in range(start_x, start_x + width // 2):
                a = y * (width + 1) + x
                indices.extend((a, a + 1, a + width + 2, a, a + width + 2, a + width + 1))
        total_faces += len(indices) // 3
        index_accessor = add_accessor(struct.pack("<" + "I" * len(indices), *indices), len(indices), "SCALAR", 5125)
        primitives.append({"attributes": {"POSITION": position_accessor, "NORMAL": normal_accessor,
                                           "TEXCOORD_0": uv_accessor}, "indices": index_accessor,
                          "material": material})
    document = {"asset": {"version": "2.0"}, "buffers": [{"byteLength": len(binary)}],
                "bufferViews": views, "accessors": accessors,
                "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [1, 0.2, 0.2, 1]}},
                              {"pbrMetallicRoughness": {"baseColorFactor": [0.2, 0.2, 1, 1]}}],
                "meshes": [{"primitives": primitives}], "nodes": [{"mesh": 0}],
                "scene": 0, "scenes": [{"nodes": [0]}]}
    header = json.dumps(document, separators=(",", ":")).encode()
    header += b" " * (-len(header) % 4)
    binary.extend(bytes(-len(binary) % 4))
    blob = (struct.pack("<4sIII4s", b"glTF", 2, 28 + len(header) + len(binary), len(header), b"JSON") +
            header + struct.pack("<I4s", len(binary), b"BIN\0") + binary)
    path.write_bytes(blob)
    return total_faces


def prepare_m0(corpus: Path, out: Path) -> None:
    if not corpus.exists() or not any(corpus.iterdir()):
        corpus.mkdir(parents=True, exist_ok=True)
        subprocess.run([sys.executable, "-B", str(ROOT / "benchmarks/m0/generate.py"), str(corpus)],
                       cwd=ROOT, check=True)
    subprocess.run([sys.executable, "-B", str(ROOT / "benchmarks/m0/verify.py"), str(corpus)],
                   cwd=ROOT, check=True)


def make_synthetic_assets(out: Path) -> dict[str, list[Path]]:
    """Build the compact deterministic M1/M2 fixtures through their existing generators."""
    global M2_MODULE
    m2 = load_module(ROOT / "benchmarks/m2/replay_m2_u3.py")
    M2_MODULE = m2
    root = out / "synthetic-assets"
    root.mkdir(parents=True, exist_ok=True)
    assets: dict[str, list[Path]] = {task: [] for task in ("M01", "M02", "M04", "G04", "X01")}
    manifest: list[dict[str, Any]] = []
    for index in range(1, FROZEN_SAMPLES + 1):
        variant = root / f"seed-{index:02d}"
        variant.mkdir(parents=True, exist_ok=True)
        z = index * 0.0001
        panel_vertices = [(0.0, 0.0, z), (1.0, 0.0, z), (1.0, 1.0, z),
                          (0.0, 1.0, z), (2.0, 0.0, z), (2.0, 1.0, z)]
        panel_faces = [(0, 1, 2), (0, 2, 3), (0, 1, 2), (3, 4, 5), (3, 3, 5)]
        m01_path = variant / f"M01-{index}.ply"
        write_simple_ply(m01_path, panel_vertices, panel_faces)
        assets["M01"].append(m01_path)
        m02_path = variant / f"M02-{index}.glb"
        M02_TARGETS[m02_path.resolve()] = write_compact_glb(m02_path, index)
        assets["M02"].append(m02_path)

        m04 = m2.fixture_m04(variant / "m04")
        m04_mesh = variant / f"M04-{index}-mesh.ply"
        m04_gs = variant / f"M04-{index}-gaussians.ply"
        rotation = index % len(m04["faces"])
        write_simple_ply(m04_mesh, m04["vertices"], m04["faces"][rotation:] + m04["faces"][:rotation])
        m2.write_ply_gaussians(m04_gs, m04["points"], sh_scale=1e-4 * (1.0 + index * 0.01), rest_count=0)
        assets["M04"].append(m04_mesh)

        x01 = m2.fixture_x01(variant / "x01")
        x01_mesh = variant / f"X01-{index}-mesh.ply"
        x01_gs = variant / f"X01-{index}-gaussians.ply"
        rotation = index % len(x01["faces"])
        offset = index * 1e-4
        x01_vertices = [(x + offset, y, z) for x, y, z in x01["vertices"]]
        x01_points = [(x + offset, y, z) for x, y, z in x01["points"]]
        write_simple_ply(x01_mesh, x01_vertices, x01["faces"][rotation:] + x01["faces"][:rotation])
        m2.write_ply_gaussians(x01_gs, x01_points, sh_scale=1e-5, rest_count=0)
        assets["X01"].append(x01_mesh)

        points = [(float(i % 20) / 20.0, float(i // 20) / 20.0, float(index) / 100.0)
                  for i in range(2000)]
        faces = [(0, 1, 2)]
        g04_path = variant / f"G04-{index}.ply"
        fields = ["x", "y", "z", "f_dc_0", "f_dc_1", "f_dc_2", "opacity",
                  "scale_0", "scale_1", "scale_2", "rot_0", "rot_1", "rot_2", "rot_3"]
        fields += [f"f_rest_{i}" for i in range(45)]
        header = ("ply\nformat binary_little_endian 1.0\n" +
                  f"element vertex {len(points)}\n" +
                  "".join(f"property float {field}\n" for field in fields) + "end_header\n").encode()
        rows = []
        for row, point in enumerate(points):
            values = list(point) + [2.0, -2.0, -2.0, 0.0, -3.0, -3.0, -3.0, 1.0, 0.0, 0.0, 0.0]
            values += [1e-5 * (row + 1) * (column + 1) for column in range(45)]
            rows.append(struct.pack("<" + "f" * len(values), *values))
        g04_path.write_bytes(header + b"".join(rows))
        assets["G04"].append(g04_path)
        for task in ("M01", "M02", "M04", "G04", "X01"):
            asset = assets[task][-1]
            manifest.append({"task": task, "sample": index, "path": str(asset.relative_to(root)),
                             "sha256": sha256_file(asset), "synthetic": True,
                             "variant_seed": index,
                             "scale": "compact deterministic fixture derived from M1/M2 generators",
                             "faces": M02_TARGETS.get(asset.resolve())})
    (root / "manifest.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return assets


def discover_samples(corpus: Path) -> dict[str, list[Path]]:
    result: dict[str, list[Path]] = {}
    for task in TASKS:
        files = sorted(p for p in corpus.rglob("*") if p.is_file()
                       and p.name.startswith(task + "-")
                       and p.suffix.lower() in {".ply", ".obj", ".glb", ".spz"})
        if task == "X02":
            files = [p for p in files if re.fullmatch(r"X02-[1-5]\.ply", p.name)]
        result[task] = files
    return result


def require_frozen_assets(corpus: Path, synthetic: dict[str, list[Path]]) -> dict[str, list[Path]]:
    found = discover_samples(corpus)
    for task, files in synthetic.items():
        if task in found:
            found[task].extend(files)
            found[task].sort()
        else:
            found[task] = files
    missing = [task for task, files in found.items() if len(files) < FROZEN_SAMPLES]
    if missing:
        details = ", ".join(f"{task}={len(found[task])}/{FROZEN_SAMPLES}" for task in missing)
        raise ValueError("frozen ten-task corpus is incomplete: " + details)
    return {task: files[:FROZEN_SAMPLES] for task, files in found.items()}


def prepare_assets(corpus: Path, out: Path) -> dict[str, list[Path]]:
    global M0_MODULE
    prepare_m0(corpus, out)
    synthetic = make_synthetic_assets(out)
    assets = require_frozen_assets(corpus, synthetic)
    m0 = load_module(ROOT / "benchmarks/m0/replay_m0_h2.py")
    M0_MODULE = m0
    m0.MANIFEST = json.loads((ROOT / "benchmarks/m0/manifest.json").read_bytes())
    m0.RIG = json.loads((ROOT / "benchmarks/m0/cameras.json").read_bytes())
    prepared = out / "m0-prepared"
    prepared.mkdir(parents=True, exist_ok=True)
    for task in ("G01", "G02", "G03", "M03", "X02"):
        updated = []
        for index, asset in enumerate(assets[task], 1):
            if task == "G02":
                updated.append(m0.prepare_asset(f"{task}-{index}", corpus, prepared))
            else:
                updated.append(asset)
        assets[task] = updated
    return assets


def route_wire(route: str, index: int, tool: str, args: dict[str, Any]) -> dict[str, Any]:
    if route == "mcp":
        return {"jsonrpc": "2.0", "id": index, "method": "tools/call",
                "params": {"session": "m3-v4", "name": tool, "arguments": args}}
    return {"session": "m3-v4", "tool": tool, "args": args}


def operation_args(asset: Path, task: str, mode: str, route: str) -> list[tuple[str, dict[str, Any]]]:
    """Return the authoritative operation plan for one frozen task asset."""
    path = str(asset)
    if task in ("G01", "G02", "G03", "M03", "X02"):
        if M0_MODULE is None:
            raise RuntimeError("M0 operation module is not initialized")
        mode_name = {"G01": "cleanup", "G02": "hard", "G03": "tint",
                     "M03": "clip", "X02": "flat"}[task]
        if task == "G02" and mode == "pipe":
            mode_name = "hard"
        source_route = ("mcp-" if route == "mcp" else "cli-") + ("pipe" if mode == "pipe" else "json")
        calls = M0_MODULE.requests(f"{task}-{asset.stem.rsplit('-', 1)[-1]}", asset, mode_name, source_route)
        if calls and calls[0][0] == "inspect" and calls[0][1].get("topic") == "core":
            calls = calls[1:]
        return [(tool, args) for tool, args in calls]
    if task == "M01":
        return [("eval", {"key": "load", "p": [{"op": "load", "args": [path, "mesh"]}]}),
                ("inspect", {"topic": "mesh.health", "id": "m1"}),
                ("eval", {"key": "repair", "p": [{"op": "on", "args": ["m1", 1]},
                                                       {"op": "mesh.repair", "args": []},
                                                       {"op": "mesh.orient", "args": []},
                                                       {"op": "mesh.fill_holes", "args": ["list"]}]}),
                ("eval", {"key": "fill", "p": [{"op": "on", "args": ["m1", 2]},
                                                     {"op": "select", "args": ["vertex", "x<0.5m"]},
                                                     {"op": "mesh.fill_holes", "args": []}]}),
                ("inspect", {"topic": "mesh.health", "id": "m1"}),
                ("output", {"key": "publish", "kind": "export", "at": {"m1": 2}, "scene_rev": 1,
                             "q": {"path": "m01-output.ply", "verify": "mesh-v1"}})]
    if task == "M02":
        target_faces = M02_TARGETS.get(asset.resolve(), 250000)
        return [("eval", {"key": "load", "p": [{"op": "load", "args": [path, "mesh"]}]}),
                ("eval", {"key": "simplify", "p": [{"op": "on", "args": ["m1", 1]},
                                                          {"op": "mesh.simplify", "args": [max(2, target_faces // 2)]}]}),
                ("inspect", {"topic": "mesh.health", "id": "m1"}),
                ("output", {"key": "publish", "kind": "export", "at": {"m1": 2}, "scene_rev": 1,
                             "q": {"path": "m02-output.glb", "verify": "mesh-v1"}})]
    if task in ("M04", "X01"):
        mesh = asset
        gs = asset.with_name(asset.name.replace("-mesh.ply", "-gaussians.ply"))
        if not gs.is_file():
            raise ValueError(f"Gaussian companion missing for {asset.name}")
        if task == "M04":
            cage = M2_MODULE.cage_for_bend() if M2_MODULE else []
            mesh_controls, gs_controls = list(range(16, 24)), list(range(4, 8))
            mesh_fixed, gs_fixed = list(range(16)), list(range(4))
        else:
            cage = M2_MODULE.cage_for_bend(12.0) if M2_MODULE else []
            if cage:
                cage[1][0], cage[2][0] = 0.8, 1.3
            mesh_controls, gs_controls = list(range(4, 8)), list(range(4, 8))
            mesh_fixed, gs_fixed = list(range(4)), list(range(4))
        mesh_params = {"kind": "ffd", "space": "world", "cage": cage, "mode": "euclidean",
                       "radius": 1.0, "controls": mesh_controls, "fixed": mesh_fixed}
        gs_params = {"kind": "ffd", "space": "world", "cage": cage, "mode": "euclidean",
                     "radius": 1.0, "controls": gs_controls, "fixed": gs_fixed}
        return [("eval", {"key": "load", "p": [{"op": "load", "args": [str(mesh), "mesh"]},
                                                     {"op": "load", "args": [str(gs), "gs", "world"]}]}),
                ("eval", {"key": "deform", "p": [{"op": "on", "args": ["m1", 1]},
                                                       {"op": "deform", "args": ["whole", mesh_params]},
                                                       {"op": "on", "args": ["g1", 1]},
                                                       {"op": "deform", "args": ["whole", gs_params]}]}),
                ("output", {"key": "package", "kind": "export", "at": {"m1": 2, "g1": 2},
                             "scene_rev": 1, "q": {"path": "bundle", "verify": "dual-asset-v1",
                                                       "package_version": 1, "package_revision": 1,
                                                       "max_distance_m": 3.0}}),
                ("output", {"key": "render", "kind": "render", "at": {"m1": 2, "g1": 2},
                             "scene_rev": 1, "q": {"mode": "hybrid", "tile": 384,
                                                       "views": ["front", "right", "back", "left"]}})]
    if task == "G04":
        return [("eval", {"key": "load", "p": [{"op": "load", "args": [path, "gs", "world"]}]}),
                ("output", {"key": "publish", "kind": "export", "at": {"g1": 1}, "scene_rev": 0,
                             "q": {"path": "g04-output.spz", "verify": "gs-spz-v1"}})]
    raise ValueError(f"no frozen operation plan is available for {task}")


def make_calls(asset: Path, task: str, mode: str, route: str) -> list[tuple[str, dict[str, Any]]]:
    base = operation_args(asset, task, mode, route)
    if mode == "per-tool":
        return split_per_tool_calls(base)
    if mode == "json":
        return base
    if mode == "pipe":
        converted: list[tuple[str, dict[str, Any]]] = []
        for tool, args in base:
            if tool == "eval" and isinstance(args.get("p"), list):
                fragments = []
                for item in args["p"]:
                    fragments.append(item["op"] + "(" + ",".join(compact(v) for v in item.get("args", [])) + ")")
                converted.append((tool, {**args, "p": "|".join(fragments)}))
            else:
                converted.append((tool, args))
        return converted
    raise ValueError(f"unknown mode {mode}")


def split_per_tool_calls(calls: list[tuple[str, dict[str, Any]]]) -> list[tuple[str, dict[str, Any]]]:
    """Split eval batches into single-operation client requests.

    ``on`` binds a live object revision and therefore stays with the operation
    it guards. Selection setup stays with the consuming edit, and the G01
    assertion stays with its delete. This preserves the protocol's atomic
    guards while making each registry operation a separately observable client
    request. ``run_attempt`` refreshes object and scene revisions after every
    receipt before serializing the next request.
    """
    result: list[tuple[str, dict[str, Any]]] = []
    sequence = 0

    def object_for(op: str) -> str:
        return "g1" if op.startswith("gs.") or op in {"tint", "crop_world_box"} else "m1"

    def append_eval(tool: str, args: dict[str, Any], items: list[dict[str, Any]]) -> None:
        nonlocal sequence
        result.append((tool, {**args, "key": f"{args.get('key', 'step')}-{sequence}", "p": items}))
        sequence += 1

    for tool, args in calls:
        if tool != "eval" or not isinstance(args.get("p"), list):
            result.append((tool, args))
            continue
        items = args["p"]
        pending: list[dict[str, Any]] = []
        index = 0
        while index < len(items):
            item = items[index]
            op = item.get("op")
            if op == "load":
                append_eval(tool, args, [item])
                index += 1
                continue
            if op == "on":
                pending = [item]
                index += 1
                continue
            if op == "select":
                group = pending or [{"op": "on", "args": [object_for(op), 1]}]
                group = group + [item]
                index += 1
                if index < len(items):
                    group.append(items[index])
                    index += 1
                append_eval(tool, args, group)
                pending = []
                continue
            if op == "use":
                group = pending or [{"op": "on", "args": [object_for(op), 1]}]
                group.append(item)
                index += 1
                while index < len(items) and items[index].get("op") in {"assert", "delete"}:
                    group.append(items[index])
                    index += 1
                append_eval(tool, args, group)
                pending = []
                continue
            binding = pending or [{"op": "on", "args": [object_for(op), 1]}]
            group = binding + [item]
            pending = []
            append_eval(tool, args, group)
            index += 1
        if pending:
            append_eval(tool, args, pending)
    return result


def decode(route: str, line: str) -> dict[str, Any]:
    value = json.loads(line)
    if route == "cli":
        if not isinstance(value, dict) or "ok" not in value:
            raise ValueError("CLI response is not a structured receipt")
        return value
    result = value.get("result")
    if not isinstance(result, dict) or len(result.get("content", [])) != 1:
        raise ValueError("MCP response content wrapper is incomplete")
    block = result["content"][0]
    body = result.get("structuredContent")
    if block.get("type") != "text" or not isinstance(block.get("text"), str) or not isinstance(body, dict):
        raise ValueError("MCP response lacks structuredContent and content[0].text")
    if body.get("ok") is True:
        if "isError" in result:
            raise ValueError("successful MCP response must omit isError")
        expected = "ok:" + body["scene"] if "scene" in body else "ok"
        if block["text"] != expected:
            raise ValueError("successful MCP content summary is not exact")
    elif body.get("ok") is False:
        if result.get("isError") is not True:
            raise ValueError("failed MCP response must set isError=true")
        try:
            summary = json.loads(block["text"])
        except (TypeError, ValueError) as exc:
            raise ValueError("failed MCP content summary is not JSON") from exc
        if not isinstance(summary, dict) or summary.get("summary") is not True or summary.get("ok") is not False:
            raise ValueError("failed MCP content summary is not a valid summary object")
    else:
        raise ValueError("MCP structuredContent lacks boolean ok")
    return body


def refresh_call_args(tool: str, args: dict[str, Any], state: dict[str, Any]) -> dict[str, Any]:
    """Bind a split per-tool request to the latest receipt revisions."""
    value = json.loads(json.dumps(args))
    revisions = state["revisions"]
    if value.get("p") and isinstance(value["p"], list):
        for item in value["p"]:
            if item.get("op") == "on" and len(item.get("args", [])) >= 2:
                object_id = item["args"][0]
                if object_id in revisions:
                    item["args"][1] = revisions[object_id]
    if tool == "output":
        at = value.get("at")
        if isinstance(at, dict):
            value["at"] = {object_id: revisions.get(object_id, revision)
                            for object_id, revision in at.items()}
        if isinstance(value.get("scene_rev"), int) and state["scene_rev"] is not None:
            value["scene_rev"] = state["scene_rev"]
    return value


def update_receipt_state(receipt: dict[str, Any], state: dict[str, Any]) -> None:
    revisions = receipt.get("revisions")
    if isinstance(revisions, dict):
        for object_id, revision in revisions.items():
            if isinstance(revision, int):
                state["revisions"][object_id] = revision
    scene_revision = receipt.get("rev")
    if isinstance(scene_revision, int):
        state["scene_rev"] = scene_revision


def validate_task_artifacts(task: str, calls: list[tuple[str, dict[str, Any]]],
                            receipts: list[dict[str, Any]], work: Path) -> dict[str, Any]:
    """Verify edits, exports, renders, and files independently of receipt status."""
    errors: list[str] = []
    requirements = {
        "edit": task in {"M01", "M02", "M03", "M04", "G01", "G02", "G03", "X01"},
        "export": task in {"M01", "M02", "M03", "M04", "G01", "G02", "G03", "G04", "X01"},
        "render": task in {"M04", "X01", "X02"},
    }
    if requirements["edit"] and not any(isinstance(row.get("changed"), (int, float)) and row["changed"] > 0
                                         for row in receipts):
        errors.append("edited task has no non-zero changed receipt")
    output_checks: list[dict[str, Any]] = []
    render_checks: list[dict[str, Any]] = []
    for (tool, args), receipt in zip(calls, receipts, strict=True):
        if tool != "output" or not isinstance(args, dict):
            continue
        kind = args.get("kind")
        query = args.get("q") if isinstance(args.get("q"), dict) else {}
        if kind == "render":
            passed = receipt.get("render") == "ready"
            render_checks.append({"passed": passed, "render": receipt.get("render")})
            if not passed:
                errors.append("render receipt is not ready")
            continue
        if kind != "export":
            continue
        verify = query.get("verify")
        path_value = query.get("path")
        if not isinstance(path_value, str) or not path_value:
            errors.append("export path is missing")
            continue
        readback_ok = receipt.get("readback") == "passed"
        staged_ok = receipt.get("staged_readback") == "passed"
        path = (work / path_value).resolve()
        if verify == "dual-asset-v1":
            current = path / "current"
            manifest = path / "versions" / "v1-1" / "manifest.json"
            current_ok = ((current.is_file() and current.stat().st_size > 0)
                          or (current.is_dir() and any(current.iterdir())))
            files_ok = current_ok and manifest.is_file() and manifest.stat().st_size > 0
            if not readback_ok or not files_ok:
                errors.append("dual-asset export lacks readback or non-empty bundle")
            output_checks.append({"verify": verify, "readback": receipt.get("readback"),
                                  "staged_readback": receipt.get("staged_readback"),
                                  "bundle_current_nonempty": current_ok,
                                  "manifest_nonempty": manifest.is_file() and manifest.stat().st_size > 0,
                                  "passed": readback_ok and files_ok})
        else:
            files_ok = path.is_file() and path.stat().st_size > 0
            passed = readback_ok and staged_ok and files_ok
            if not passed:
                errors.append("single-file export lacks readback or non-empty output")
            output_checks.append({"verify": verify, "readback": receipt.get("readback"),
                                  "staged_readback": receipt.get("staged_readback"),
                                  "file_nonempty": files_ok, "passed": passed})
    if requirements["export"] and not output_checks:
        errors.append("exporting task has no export receipt")
    if requirements["render"] and not render_checks:
        errors.append("rendering task has no render receipt")
    return {"passed": not errors, "edit_required": requirements["edit"],
            "export_required": requirements["export"], "render_required": requirements["render"],
            "output_checks": output_checks, "render_checks": render_checks, "errors": errors}


def split_wire_tokens(values: list[int], request_count: int) -> tuple[list[int], int, int]:
    """Drop exactly the first request and first response initialization lines."""
    if request_count < 2 or len(values) != request_count * 2:
        raise ValueError("invalid request/response token layout")
    req_tokens = values[:request_count]
    resp_tokens = values[request_count:]
    return req_tokens[1:] + resp_tokens[1:], req_tokens[0], resp_tokens[0]


def run_attempt(binary: Path, route: str, task: str, calls: list[tuple[str, dict[str, Any]]], work: Path) -> dict[str, Any]:
    started = time.perf_counter_ns()
    if any(args.get("q", {}).get("verify") == "dual-asset-v1" for _, args in calls):
        (work / "bundle").mkdir(parents=True, exist_ok=True)
    requests: list[str] = []
    responses: list[str] = []
    receipts: list[dict[str, Any]] = []
    state: dict[str, Any] = {"revisions": {}, "scene_rev": None}
    process = subprocess.Popen([str(binary)], cwd=work, stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert process.stdin is not None and process.stdout is not None
    try:
        if route == "mcp":
            init_request = compact({"jsonrpc": "2.0", "id": 0, "method": "tools/list"})
            process.stdin.write(init_request + "\n")
            process.stdin.flush()
            init_response = process.stdout.readline().strip()
            if not init_response or not isinstance(json.loads(init_response).get("result"), dict):
                raise RuntimeError("MCP tools/list initialization failed")
        else:
            init_request = compact(route_wire(route, 0, "inspect", {"topic": "core"}))
            process.stdin.write(init_request + "\n")
            process.stdin.flush()
            init_response = process.stdout.readline().strip()
            if not init_response or not isinstance(json.loads(init_response), dict):
                raise RuntimeError("CLI inspect core initialization failed")
        requests.append(init_request)
        responses.append(init_response)
        for index, (tool, args) in enumerate(calls, 1):
            request = compact(route_wire(route, index, tool, refresh_call_args(tool, args, state)))
            process.stdin.write(request + "\n")
            process.stdin.flush()
            response = process.stdout.readline().strip()
            if not response:
                raise RuntimeError("empty response")
            requests.append(request)
            responses.append(response)
            receipt = decode(route, response)
            receipts.append(receipt)
            update_receipt_state(receipt, state)
        process.stdin.close()
        return_code = process.wait(timeout=180)
        stderr = process.stderr.read() if process.stderr else ""
        if return_code != 0:
            raise RuntimeError(f"process exited {return_code}: {stderr[-1000:]}")
    except Exception:
        process.kill()
        process.wait(timeout=10)
        stderr = process.stderr.read() if process.stderr else ""
        raise RuntimeError(stderr[-1000:] or "session failed")
    elapsed_ms = (time.perf_counter_ns() - started) / 1_000_000
    lines = requests + responses
    metrics = encode_lines(lines)
    no_init_metrics: dict[str, list[int]] = {}
    initialization_tokens: dict[str, dict[str, int]] = {}
    for encoding, values in metrics.items():
        without, init_request, init_response = split_wire_tokens(values, len(requests))
        no_init_metrics[encoding] = without
        initialization_tokens[encoding] = {"request": init_request, "response": init_response}
    artifact_checks = validate_task_artifacts(task, calls, receipts, work)
    wire_ok = bool(receipts) and all(row.get("ok") is True for row in receipts)
    ok = wire_ok and artifact_checks["passed"]
    failure = None if ok else "; ".join(str(row.get("code", "receipt_failed")) for row in receipts if row.get("ok") is not True)
    if not ok and not failure:
        failure = "; ".join(artifact_checks["errors"]) or "artifact validation failed"
    return {"ok": ok, "elapsed_ms": round(elapsed_ms, 3), "requests": requests,
            "responses": responses, "receipts": receipts, "stderr": stderr,
            "tokens": {encoding: sum(values) for encoding, values in no_init_metrics.items()},
            "tokens_with_initialization": {encoding: sum(values) for encoding, values in metrics.items()},
            "line_tokens": metrics, "line_tokens_without_initialization": no_init_metrics,
            "initialization_tokens": initialization_tokens, "artifact_checks": artifact_checks,
            "failure_reason": failure}


def run_real(args: argparse.Namespace) -> dict[str, Any]:
    out = ensure_external_output(args.output)
    corpus = corpus_dir(args)
    assets = prepare_assets(corpus, out)
    bins = binary_dir(args)
    required = {route: bins / ("energon-mcp" if route == "mcp" else "energon") for route in ROUTES}
    for binary in required.values():
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise FileNotFoundError(binary)
    records: list[dict[str, Any]] = []
    for task in TASKS:
        for sample_index, asset in enumerate(assets[task], 1):
            for mode in MODES:
                for route in ROUTES:
                    calls = make_calls(asset, task, mode, route)
                    attempts: list[dict[str, Any]] = []
                    for repeat in range(FROZEN_REPEATS):
                        sample_work = out / "work" / task / f"{sample_index:02d}" / mode / route / str(repeat)
                        sample_work.mkdir(parents=True, exist_ok=True)
                        attempt_rows: list[dict[str, Any]] = []
                        for attempt_number in range(1, args.max_retries + 2):
                            try:
                                row = run_attempt(required[route], route, task, calls, sample_work)
                            except Exception as exc:
                                row = {"ok": False, "elapsed_ms": None, "requests": [], "responses": [],
                                       "receipts": [], "tokens": {encoding: 0 for encoding in ENCODINGS},
                                       "tokens_with_initialization": {encoding: 0 for encoding in ENCODINGS},
                                       "line_tokens": {encoding: [] for encoding in ENCODINGS},
                                       "line_tokens_without_initialization": {encoding: [] for encoding in ENCODINGS},
                                       "initialization_tokens": {encoding: {"request": 0, "response": 0}
                                                                  for encoding in ENCODINGS},
                                       "artifact_checks": {"passed": False, "errors": [str(exc)]},
                                       "stderr": str(exc), "failure_reason": str(exc)}
                            row["attempt"] = attempt_number
                            attempt_rows.append(row)
                            if row["ok"]:
                                break
                        first = next((row for row in attempt_rows if row["ok"]), None)
                        first_success = bool(attempt_rows and attempt_rows[0]["ok"])
                        eventual_success = first is not None
                        records.append({"task": task, "sample": sample_index, "repeat": repeat, "asset": asset.name,
                                        "mode": mode, "route": route, "attempts": attempt_rows,
                                        "retry_count": max(0, len(attempt_rows) - 1),
                                        "first_success": first_success,
                                        "success": eventual_success,
                                        "elapsed_ms": sum(row["elapsed_ms"] or 0 for row in attempt_rows),
                                        "tokens": {encoding: sum(row["tokens"][encoding] for row in attempt_rows)
                                                   for encoding in ENCODINGS},
                                        "tokens_with_initialization": {encoding: sum(row["tokens_with_initialization"][encoding]
                                                                                       for row in attempt_rows)
                                                                       for encoding in ENCODINGS}})
    report = build_report(records, assets, bins, corpus)
    report_path = out / "m3-v4-report.json"
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    validate_report(report)
    print("PASS " + compact(report["summary"]))
    return report


def build_report(records: list[dict[str, Any]], assets: dict[str, list[Path]], bins: Path, corpus: Path) -> dict[str, Any]:
    by_task: dict[str, dict[str, Any]] = {}
    for task in TASKS:
        task_rows = [row for row in records if row["task"] == task]
        by_task[task] = {"samples": len({row["sample"] for row in task_rows}),
                         "records": task_rows}
    metrics: dict[str, Any] = {encoding: {} for encoding in ENCODINGS}
    for encoding in ENCODINGS:
        task_rates = []
        for task in TASKS:
            rows = by_task[task]["records"]
            grouped = {(row["sample"], row.get("repeat", 0), row["mode"], row["route"]): row for row in rows}
            successes = [int(row["first_success"]) for row in grouped.values()]
            rate = sum(successes) / len(successes) if successes else 0.0
            task_rates.append(rate)
            metrics[encoding][task] = {"first_success_rate": rate, "observations": len(successes)}
        metrics[encoding]["equal_weighted_first_success_rate"] = sum(task_rates) / len(task_rates)
        ordinary_without = []
        ordinary_with = []
        by_mode: dict[str, list[int]] = {mode: [] for mode in MODES}
        by_mode_with_initialization: dict[str, list[int]] = {mode: [] for mode in MODES}
        diagnostic_without = []
        diagnostic_with = []
        diagnostic_by_mode: dict[str, list[int]] = {mode: [] for mode in MODES}
        for row in records:
            if row["task"] in ORDINARY_TASKS:
                ordinary_without.append(int(row["tokens"][encoding]))
                ordinary_with.append(int(row["tokens_with_initialization"][encoding]))
                by_mode[row["mode"]].append(int(row["tokens"][encoding]))
                by_mode_with_initialization[row["mode"]].append(
                    int(row["tokens_with_initialization"][encoding])
                )
            elif row["task"] in ("M04", "G04", "X01", "X02"):
                diagnostic_without.append(int(row["tokens"][encoding]))
                diagnostic_with.append(int(row["tokens_with_initialization"][encoding]))
                diagnostic_by_mode[row["mode"]].append(int(row["tokens"][encoding]))
        metrics[encoding]["ordinary_p95_tokens"] = percentile(ordinary_without)
        metrics[encoding]["ordinary_p95_tokens_with_initialization"] = percentile(ordinary_with)
        metrics[encoding]["ordinary_mode_p95_tokens"] = {mode: percentile(values) for mode, values in by_mode.items()}
        metrics[encoding]["ordinary_mode_p95_tokens_with_initialization"] = {
            mode: percentile(values) for mode, values in by_mode_with_initialization.items()
        }
        ordinary_per_tool = metrics[encoding]["ordinary_mode_p95_tokens"]["per-tool"]
        metrics[encoding]["ordinary_mode_savings_vs_per_tool"] = {
            mode: (round((ordinary_per_tool - value) / ordinary_per_tool, 6)
                   if ordinary_per_tool else 0.0)
            for mode, value in metrics[encoding]["ordinary_mode_p95_tokens"].items()
        }
        metrics[encoding]["diagnostic_p95_tokens"] = percentile(diagnostic_without)
        metrics[encoding]["diagnostic_p95_tokens_with_initialization"] = percentile(diagnostic_with)
        metrics[encoding]["diagnostic_mode_p95_tokens"] = {
            mode: percentile(values) for mode, values in diagnostic_by_mode.items()
        }
        diagnostic_by_mode_with_initialization = {mode: [] for mode in MODES}
        for row in records:
            if row["task"] not in ORDINARY_TASKS:
                diagnostic_by_mode_with_initialization[row["mode"]].append(
                    int(row["tokens_with_initialization"][encoding])
                )
        metrics[encoding]["diagnostic_mode_p95_tokens_with_initialization"] = {
            mode: percentile(values) for mode, values in diagnostic_by_mode_with_initialization.items()
        }
        diagnostic_per_tool = metrics[encoding]["diagnostic_mode_p95_tokens"]["per-tool"]
        metrics[encoding]["diagnostic_mode_savings_vs_per_tool"] = {
            mode: (round((diagnostic_per_tool - value) / diagnostic_per_tool, 6)
                   if diagnostic_per_tool else 0.0)
            for mode, value in metrics[encoding]["diagnostic_mode_p95_tokens"].items()
        }
    retries = sum(int(row["retry_count"]) for row in records)
    failures = sum(1 for row in records if not row["first_success"])
    report = {"schema_version": "energon.m3.v4/1", "frozen_samples_per_task": FROZEN_SAMPLES,
              "frozen_repeats_per_sample": FROZEN_REPEATS, "modes": list(MODES), "routes": list(ROUTES),
              "tasks": by_task, "metrics": metrics,
              "summary": {"records": len(records), "total_samples": len(records), "retries": retries,
                          "failed_records": failures, "tasks": len(TASKS)},
              "toolchain": {"bin_dir": str(bins), "corpus": str(corpus)}}
    return report


def validate_report(report: dict[str, Any]) -> None:
    if report.get("schema_version") != "energon.m3.v4/1":
        raise ValueError("invalid report schema")
    if report.get("modes") != list(MODES) or report.get("routes") != list(ROUTES):
        raise ValueError("missing comparison mode or route")
    tasks = report.get("tasks")
    if not isinstance(tasks, dict) or set(tasks) != set(TASKS):
        raise ValueError("report must contain exactly ten frozen tasks")
    metrics = report.get("metrics")
    if not isinstance(metrics, dict):
        raise ValueError("missing dual tokenizer metrics")
    for encoding in ENCODINGS:
        if encoding not in metrics:
            raise ValueError(f"missing tokenizer metrics {encoding}")
    for task in TASKS:
        entry = tasks[task]
        if not isinstance(entry, dict) or int(entry.get("samples", 0)) < FROZEN_SAMPLES:
            raise ValueError(f"insufficient frozen samples for {task}")
        rows = entry.get("records")
        if not isinstance(rows, list) or not rows:
            raise ValueError(f"missing records for {task}")
        expected_keys = {(sample, repeat, mode, route)
                        for sample in range(1, FROZEN_SAMPLES + 1)
                        for repeat in range(FROZEN_REPEATS)
                        for mode in MODES for route in ROUTES}
        seen: set[tuple[int, int, str, str]] = set()
        for row in rows:
            key = (int(row.get("sample", -1)), int(row.get("repeat", -1)), str(row.get("mode")), str(row.get("route")))
            if key in seen:
                raise ValueError(f"duplicate sample record {task} {key}")
            seen.add(key)
            if key[2] not in MODES or key[3] not in ROUTES:
                raise ValueError(f"missing comparison mode in {task}")
            attempts = row.get("attempts")
            if not isinstance(attempts, list) or not attempts:
                raise ValueError(f"retry history missing for {task} {key}")
            if int(row.get("retry_count", -1)) != len(attempts) - 1:
                raise ValueError(f"retry count mismatch for {task} {key}")
            first = next((attempt for attempt in attempts if attempt.get("ok") is True), None)
            first_success = bool(attempts and attempts[0].get("ok") is True)
            if bool(row.get("first_success")) != first_success:
                raise ValueError(f"first-success mismatch for {task} {key}")
            if bool(row.get("success")) != (first is not None):
                raise ValueError(f"eventual-success mismatch for {task} {key}")
            for encoding in ENCODINGS:
                if any(encoding not in attempt.get("tokens", {}) for attempt in attempts):
                    raise ValueError(f"token distribution missing for {task} {key}")
                if any(encoding not in attempt.get("tokens_with_initialization", {}) for attempt in attempts):
                    raise ValueError(f"initialized token distribution missing for {task} {key}")
                expected_tokens = sum(int(attempt["tokens"][encoding]) for attempt in attempts)
                if int(row.get("tokens", {}).get(encoding, -1)) != expected_tokens:
                    raise ValueError(f"token total mismatch for {task} {key}")
                expected_with_initialization = sum(
                    int(attempt["tokens_with_initialization"][encoding]) for attempt in attempts
                )
                if int(row.get("tokens_with_initialization", {}).get(encoding, -1)) != expected_with_initialization:
                    raise ValueError(f"initialized token total mismatch for {task} {key}")
            for attempt in attempts:
                if not isinstance(attempt.get("failure_reason"), (str, type(None))):
                    raise ValueError(f"failure reason missing for {task} {key}")
                if not isinstance(attempt.get("requests"), list) or not isinstance(attempt.get("responses"), list):
                    raise ValueError(f"wire transcript missing for {task} {key}")
                artifact_checks = attempt.get("artifact_checks")
                if not isinstance(artifact_checks, dict) or not isinstance(artifact_checks.get("passed"), bool):
                    raise ValueError(f"artifact checks missing for {task} {key}")
                if attempt.get("ok") is True and artifact_checks.get("passed") is not True:
                    raise ValueError(f"successful attempt has failed artifact checks for {task} {key}")
                if attempt.get("ok") is True and len(attempt["requests"]) != len(attempt["responses"]):
                    raise ValueError(f"wire transcript is incomplete for {task} {key}")
                for encoding in ENCODINGS:
                    line_tokens = attempt.get("line_tokens", {}).get(encoding)
                    no_init_tokens = attempt.get("line_tokens_without_initialization", {}).get(encoding)
                    init_tokens = attempt.get("initialization_tokens", {}).get(encoding)
                    if not isinstance(line_tokens, list) or not isinstance(no_init_tokens, list):
                        raise ValueError(f"line token distribution missing for {task} {key}")
                    if not isinstance(init_tokens, dict):
                        raise ValueError(f"initialization token distribution missing for {task} {key}")
                    if len(attempt["requests"]) == len(attempt["responses"]) and len(attempt["requests"]) >= 2:
                        request_count = len(attempt["requests"])
                        if len(line_tokens) != request_count * 2:
                            raise ValueError(f"line token distribution is incomplete for {task} {key}")
                        req_tokens = line_tokens[:request_count]
                        resp_tokens = line_tokens[request_count:]
                        expected_no_init = req_tokens[1:] + resp_tokens[1:]
                        if no_init_tokens != expected_no_init:
                            raise ValueError(f"initialization slice mismatch for {task} {key}")
                        if int(init_tokens.get("request", -1)) != req_tokens[0] or int(init_tokens.get("response", -1)) != resp_tokens[0]:
                            raise ValueError(f"initialization token fields mismatch for {task} {key}")
                        if int(attempt.get("tokens_with_initialization", {}).get(encoding, -1)) != sum(line_tokens):
                            raise ValueError(f"initialized token sum mismatch for {task} {key}")
                        if int(attempt.get("tokens", {}).get(encoding, -1)) != sum(no_init_tokens):
                            raise ValueError(f"without-initialization token sum mismatch for {task} {key}")
                        if (int(attempt["tokens_with_initialization"][encoding]) - int(attempt["tokens"][encoding])
                                != req_tokens[0] + resp_tokens[0]):
                            raise ValueError(f"initialization token identity mismatch for {task} {key}")
                    elif attempt.get("ok") is True:
                        raise ValueError(f"line token distribution is incomplete for {task} {key}")
                if attempt.get("ok") is True:
                    for request_line, response_line in zip(attempt["requests"], attempt["responses"], strict=True):
                        request = json.loads(request_line)
                        response = json.loads(response_line)
                        if key[3] == "mcp":
                            if request.get("jsonrpc") != "2.0" or not isinstance(request.get("method"), str):
                                raise ValueError(f"invalid MCP request wire for {task} {key}")
                            result = response.get("result")
                            if response.get("jsonrpc") != "2.0" or not isinstance(result, dict):
                                raise ValueError(f"invalid MCP response wire for {task} {key}")
                            if request.get("method") == "tools/list":
                                if not isinstance(result.get("tools"), list):
                                    raise ValueError(f"invalid MCP tools/list wire for {task} {key}")
                                continue
                            content = result.get("content")
                            if not isinstance(content, list) or len(content) != 1:
                                raise ValueError(f"invalid MCP content wire for {task} {key}")
                            if content[0].get("type") != "text" or not isinstance(content[0].get("text"), str):
                                raise ValueError(f"invalid MCP content text for {task} {key}")
                            if not isinstance(result.get("structuredContent"), dict):
                                raise ValueError(f"missing MCP structuredContent for {task} {key}")
                        elif "ok" not in response:
                            raise ValueError(f"invalid CLI response wire for {task} {key}")
        if seen != expected_keys:
            raise ValueError(f"missing frozen sample/mode/route records for {task}")
    all_rows = [row for task in TASKS for row in tasks[task]["records"]]
    for encoding in ENCODINGS:
        values = metrics[encoding]
        task_rates = []
        for task in TASKS:
            rows = tasks[task]["records"]
            rate = sum(bool(row.get("first_success")) for row in rows) / len(rows)
            task_rates.append(rate)
            reported = float(values.get(task, {}).get("first_success_rate", -1))
            if abs(reported - rate) > 1e-12:
                raise ValueError(f"first-success metric does not match records for {task} {encoding}")
        equal = sum(task_rates) / len(task_rates)
        if abs(float(values.get("equal_weighted_first_success_rate", -1)) - equal) > 1e-12:
            raise ValueError(f"equal-weighted metric does not match records for {encoding}")
        ordinary = [int(row["tokens"][encoding]) for row in all_rows if row["task"] in ORDINARY_TASKS]
        ordinary_with = [int(row["tokens_with_initialization"][encoding]) for row in all_rows if row["task"] in ORDINARY_TASKS]
        mode_p95 = {mode: percentile([int(row["tokens"][encoding]) for row in all_rows
                                      if row["task"] in ORDINARY_TASKS and row["mode"] == mode])
                    for mode in MODES}
        mode_p95_with_initialization = {
            mode: percentile([int(row["tokens_with_initialization"][encoding]) for row in all_rows
                              if row["task"] in ORDINARY_TASKS and row["mode"] == mode])
            for mode in MODES
        }
        diagnostic = [int(row["tokens"][encoding]) for row in all_rows if row["task"] not in ORDINARY_TASKS]
        diagnostic_with = [int(row["tokens_with_initialization"][encoding]) for row in all_rows
                           if row["task"] not in ORDINARY_TASKS]
        diagnostic_mode_p95 = {mode: percentile([int(row["tokens"][encoding]) for row in all_rows
                                                 if row["task"] not in ORDINARY_TASKS and row["mode"] == mode])
                              for mode in MODES}
        diagnostic_mode_p95_with_initialization = {
            mode: percentile([int(row["tokens_with_initialization"][encoding]) for row in all_rows
                              if row["task"] not in ORDINARY_TASKS and row["mode"] == mode])
            for mode in MODES
        }
        if int(values.get("ordinary_p95_tokens", -1)) != percentile(ordinary):
            raise ValueError(f"ordinary P95 metric does not match records for {encoding}")
        if int(values.get("ordinary_p95_tokens_with_initialization", -1)) != percentile(ordinary_with):
            raise ValueError(f"initialized ordinary P95 metric does not match records for {encoding}")
        if values.get("ordinary_mode_p95_tokens") != mode_p95:
            raise ValueError(f"mode P95 metrics do not match records for {encoding}")
        if values.get("ordinary_mode_p95_tokens_with_initialization") != mode_p95_with_initialization:
            raise ValueError(f"initialized mode P95 metrics do not match records for {encoding}")
        expected_ordinary_savings = {
            mode: (round((mode_p95["per-tool"] - value) / mode_p95["per-tool"], 6)
                   if mode_p95["per-tool"] else 0.0)
            for mode, value in mode_p95.items()
        }
        if values.get("ordinary_mode_savings_vs_per_tool") != expected_ordinary_savings:
            raise ValueError(f"ordinary mode savings do not match records for {encoding}")
        if int(values.get("diagnostic_p95_tokens", -1)) != percentile(diagnostic):
            raise ValueError(f"diagnostic P95 metric does not match records for {encoding}")
        if int(values.get("diagnostic_p95_tokens_with_initialization", -1)) != percentile(diagnostic_with):
            raise ValueError(f"initialized diagnostic P95 metric does not match records for {encoding}")
        if values.get("diagnostic_mode_p95_tokens") != diagnostic_mode_p95:
            raise ValueError(f"diagnostic mode P95 metrics do not match records for {encoding}")
        if values.get("diagnostic_mode_p95_tokens_with_initialization") != diagnostic_mode_p95_with_initialization:
            raise ValueError(f"initialized diagnostic mode P95 metrics do not match records for {encoding}")
        expected_diagnostic_savings = {
            mode: (round((diagnostic_mode_p95["per-tool"] - value) / diagnostic_mode_p95["per-tool"], 6)
                   if diagnostic_mode_p95["per-tool"] else 0.0)
            for mode, value in diagnostic_mode_p95.items()
        }
        if values.get("diagnostic_mode_savings_vs_per_tool") != expected_diagnostic_savings:
            raise ValueError(f"diagnostic mode savings do not match records for {encoding}")
        equal = float(values.get("equal_weighted_first_success_rate", -1))
        if equal < 0.95:
            raise ValueError(f"equal-weighted first-success rate below 95 percent for {encoding}")
        for task in TASKS:
            if float(values.get(task, {}).get("first_success_rate", -1)) < 0.90:
                raise ValueError(f"single-task first-success rate below 90 percent for {task} {encoding}")
        if int(values.get("ordinary_p95_tokens", TOKEN_LIMIT + 1)) > TOKEN_LIMIT:
            raise ValueError(f"ordinary P95 exceeds token limit for {encoding}")
        if int(values.get("ordinary_p95_tokens_with_initialization", TOKEN_LIMIT + 1)) > TOKEN_LIMIT:
            raise ValueError(f"initialized ordinary P95 exceeds token limit for {encoding}")
        if any(int(value) > TOKEN_LIMIT for value in mode_p95_with_initialization.values()):
            raise ValueError(f"initialized ordinary mode P95 exceeds token limit for {encoding}")
        if int(values.get("diagnostic_p95_tokens_with_initialization", DIAGNOSTIC_LIMIT + 1)) > DIAGNOSTIC_LIMIT:
            raise ValueError(f"diagnostic P95 exceeds token limit for {encoding}")
        if any(int(value) > DIAGNOSTIC_LIMIT for value in diagnostic_mode_p95_with_initialization.values()):
            raise ValueError(f"initialized diagnostic mode P95 exceeds token limit for {encoding}")
    summary = report.get("summary", {})
    if int(summary.get("failed_records", -1)) != sum(
        1 for task in TASKS for row in tasks[task].get("records", []) if not row.get("first_success")
    ):
        raise ValueError("failure records were filtered or altered")
    expected_retries = sum(int(row.get("retry_count", -1)) for task in TASKS for row in tasks[task].get("records", []))
    if int(summary.get("retries", -1)) != expected_retries:
        raise ValueError("retry records were filtered or altered")


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path)
    parser.add_argument("--corpus", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--max-retries", type=int, default=2)
    parser.add_argument("--validate-report", type=Path)
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    try:
        if args.validate_report:
            validate_report(json.loads(args.validate_report.read_text(encoding="utf-8")))
            print("PASS report validation")
            return 0
        if args.output is None:
            raise ValueError("--output is required for a benchmark run")
        run_real(args)
        return 0
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
