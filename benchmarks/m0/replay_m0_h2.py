#!/usr/bin/env python3
"""Replay Energon M0-H2 from a clean directory using only the standard library.

The script keeps Cargo build and temporary files outside the repository. It can
consume a previously generated corpus with --corpus, or generate one external
corpus containing one frozen case for each M0 baseline.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import resource
import signal
import struct
import zlib
import subprocess
import sys
import tempfile
import time
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = json.loads((ROOT / "benchmarks/m0/manifest.json").read_text(encoding="utf-8"))
CASES = {
    **{f"G01-{i}": (f"G01-{i}.ply", "gs") for i in range(1, 6)},
    **{f"G02-{i}": (f"G02-{i}.ply", "gs") for i in range(1, 6)},
    **{f"G03-{i}": (f"G03-{i}.ply", "gs") for i in range(1, 6)},
    **{f"M03-{i}": (f"M03-{i}.obj", "mesh") for i in range(1, 6)},
    **{f"X02-{i}": (f"X02-{i}-mesh.ply", "mesh") for i in range(1, 6)},
}


def run(command: list[str], *, cwd: Path, env: dict[str, str]) -> str:
    completed = subprocess.run(command, cwd=cwd, env=env, check=True,
                               text=True, capture_output=True)
    return completed.stdout


def make_env(out: Path) -> dict[str, str]:
    target = out / "cargo-target"
    tmp = out / "tmp"
    target.mkdir(parents=True, exist_ok=True)
    tmp.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env.update({"CARGO_TARGET_DIR": str(target), "TMPDIR": str(tmp), "LC_ALL": "C"})
    return env


def ensure_corpus(corpus: Path, env: dict[str, str]) -> None:
    required = [filename for filename, _ in CASES.values()]
    required += [f"X02-{i}.ply" for i in range(1, 6)]
    required += ["negative/ambiguous.ply"]
    missing = [name for name in required if not (corpus / name).is_file()]
    corpus.mkdir(parents=True, exist_ok=True)
    if missing:
        for name in [*CASES, "negative"]:
            run([sys.executable, "-B", "benchmarks/m0/generate.py", str(corpus), "--case", name], cwd=ROOT, env=env)
    run([sys.executable, "-B", "benchmarks/m0/verify.py", str(corpus)], cwd=ROOT, env=env)


def prepare_asset(name: str, corpus: Path, out: Path) -> Path:
    source = corpus / CASES[name][0]
    if not name.startswith("G02-"):
        return source
    prepared = out / "prepared" / source.name
    prepared.parent.mkdir(parents=True, exist_ok=True)
    frame = MANIFEST["frames"]["room"]
    header, payload = source.read_bytes().split(b"end_header\n", 1)
    comments = [
        "comment energon.frame.v1",
        f"comment energon.unit {frame['unit']}",
        f"comment energon.up {frame['up']}",
    ]
    for key in ("source_to_canonical", "canonical_to_source"):
        values = " ".join(str(v) for row in frame[key] for v in row)
        comments.append(f"comment energon.{key} {values}")
    comments.append("comment energon.origin_shift 0 0 0")
    prepared.write_bytes(header + ("\n".join(comments) + "\nend_header\n").encode() + payload)
    return prepared


def build(env: dict[str, str]) -> None:
    run(["cargo", "build", "--locked", "--offline", "--release", "--workspace", "--bins"],
        cwd=ROOT, env=env)


def cli_wire(tool: str, args: dict[str, Any]) -> str:
    return json.dumps({"session": "m0-h2", "tool": tool, "args": args}, separators=(",", ":"))


def mcp_wire(index: int, tool: str, args: dict[str, Any]) -> str:
    return json.dumps({"jsonrpc": "2.0", "id": index, "method": "tools/call",
                       "params": {"session": "m0-h2", "name": tool,
                                   "arguments": args}}, separators=(",", ":"))


def pipe(*steps: str) -> str:
    return "|".join(steps)


def quoted(value: str) -> str:
    return json.dumps(value, separators=(",", ":"))


def baseline_requests(name: str, asset: Path, kind: str, route: str, output_dir: Path) -> list[str]:
    path = str(asset)
    family = name.split("-", 1)[0]
    case = MANIFEST["cases"][name]
    if family == "G01":
        lo, hi = case["labels"]["protected"]
        first_json = {"key": "preview", "p": [{"op": "load", "args": [path, kind, "world"]}, {"op": "gs.floaters", "args": [lo, hi, 0.05]}]}
        second_json = {"key": "commit", "p": [{"op": "on", "args": ["g1", 1]}, {"op": "use", "args": ["s1"]}, {"op": "delete", "args": []}]}
        first_pipe = pipe(f"load({quoted(path)},{quoted(kind)},\"world\")", f"gs.floaters({lo},{hi},0.05)")
        second_pipe = 'on("g1",1)|use("s1")|delete()'
    elif family == "G02":
        lo, hi = case["labels"]["box_m"]
        # The frozen G02 corpus carries the room-frame comments.  Omitting the
        # explicit world override makes the loader consume those comments,
        # preserving the cm -> canonical-metre transform from manifest.json.
        first_json = {"key": "crop", "p": [{"op": "load", "args": [path, kind]}, {"op": "crop_world_box", "args": [lo, hi]}]}
        second_json = {"topic": "core"}
        first_pipe = pipe(f"load({quoted(path)},{quoted(kind)})", f"crop_world_box({lo},{hi})")
        second_pipe = 'assert("splats",">",0)'
    elif family == "G03":
        first_json = {"key": "tint", "p": [{"op": "load", "args": [path, kind, "world"]}, {"op": "tint", "args": ["-1m", "1m", 1.1, 0.8]}]}
        second_json = {"topic": "core"}
        first_pipe = pipe(f"load({quoted(path)},{quoted(kind)},\"world\")", 'tint("-1m","1m",1.1,0.8)')
        second_pipe = 'assert("changed",">",0)'
    elif family == "M03":
        lo, hi = case["labels"]["box_m"]
        first_json = {"key": "clip", "p": [{"op": "load", "args": [path, kind]}, {"op": "mesh.clip_box", "args": [lo, hi]}]}
        second_json = {"topic": "core"}
        first_pipe = pipe(f"load({quoted(path)},{quoted(kind)})", f"mesh.clip_box({lo},{hi})")
        second_pipe = 'assert("faces",">",0)'
    elif family == "X02":
        gaussian = str(asset.with_name(name + ".ply"))
        first_json = {"key": "load", "p": [{"op": "load", "args": [path, "mesh"]}, {"op": "load", "args": [gaussian, "gs", "world"]}]}
        second_json = {"key": "render", "kind": "render", "at": {"m1": 1, "g1": 1}, "q": {"mode": "flat", "tile": 384, "views": ["front", "right", "back", "left"]}}
        first_pipe = pipe(f"load({quoted(path)},\"mesh\")", f"load({quoted(gaussian)},\"gs\",\"world\")")
        second_pipe = None
    else:
        raise ValueError(name)
    if route == "cli-json":
        calls = [cli_wire("inspect", {"topic": "core"}), cli_wire("eval", first_json)]
    elif route == "cli-pipe":
        calls = [cli_wire("inspect", {"topic": "core"}), cli_wire("eval", {"key": "first", "p": first_pipe})]
    elif route == "mcp-json":
        calls = [mcp_wire(1, "inspect", {"topic": "core"}), mcp_wire(2, "eval", first_json)]
    else:
        calls = [mcp_wire(1, "inspect", {"topic": "core"}), mcp_wire(2, "eval", {"key": "first", "p": first_pipe})]
    if family == "X02":
        calls.append(mcp_wire(3, "output", second_json) if route.startswith("mcp") else cli_wire("output", second_json))
    elif family in {"G01", "G02", "G03", "M03"}:
        if family == "G01":
            commit = second_json if route in {"cli-json", "mcp-json"} else {"key": "commit", "p": second_pipe}
            calls.append(mcp_wire(3, "eval", commit) if route.startswith("mcp") else cli_wire("eval", commit))
        output_path = str(output_dir / ("export.obj" if family == "M03" else "export.ply"))
        verify = "mesh-v1" if family == "M03" else "gs-v1"
        object_name = "m1" if family == "M03" else "g1"
        export_json = {"key": "export", "kind": "export", "at": {object_name: 2},
                       "q": {"path": output_path, "verify": verify}}
        output_index = 4 if family == "G01" else 3
        calls.append(mcp_wire(output_index, "output", export_json) if route.startswith("mcp") else cli_wire("output", export_json))
        if family == "M03":
            health = {"topic": "mesh.health", "id": "m1"}
            inspect_index = 4
            calls.append(mcp_wire(inspect_index, "inspect", health) if route.startswith("mcp") else cli_wire("inspect", health))
    else:
        payload = second_json if route == "cli-json" else {"key": "second", "p": second_pipe}
        calls.append(mcp_wire(3, "eval", payload) if route.startswith("mcp") else cli_wire("eval", payload))
    return calls

def unwrap(route: str, line: str) -> dict[str, Any]:
    value = json.loads(line)
    if route.startswith("mcp"):
        text = value["result"]["content"][0]["text"]
        return json.loads(text)
    return value


def process_tree_rss_kib(pid: int) -> int:
    try:
        rows = subprocess.check_output(["ps", "-axo", "pid=,ppid=,rss="], text=True).splitlines()
        children: dict[int, list[int]] = {}
        rss: dict[int, int] = {}
        for row in rows:
            values = row.split()
            if len(values) != 3:
                continue
            child, parent, value = map(int, values)
            children.setdefault(parent, []).append(child)
            rss[child] = value
        stack = [pid]
        total = 0
        while stack:
            current = stack.pop()
            total += rss.get(current, 0)
            stack.extend(children.get(current, []))
        return total
    except (OSError, subprocess.CalledProcessError, ValueError):
        return 0


def offline_tokens_batch(texts: list[str], encoding: str) -> list[int] | None:
    tokenizer = f"/opt/homebrew/lib/node_modules/@steipete/oracle/node_modules/gpt-tokenizer/dist/{encoding}.js"
    script = "const t=require(process.argv[1]); const x=JSON.parse(process.argv[2]); console.log(JSON.stringify(x.map(s=>t.encode(s).length)));"
    try:
        result = subprocess.run(["node", "-e", script, tokenizer, json.dumps(texts), encoding],
                                check=True, capture_output=True, text=True)
        values = json.loads(result.stdout)
        return [int(value) for value in values]
    except (OSError, subprocess.CalledProcessError, ValueError, TypeError):
        return None


def add_payload_metrics(result: dict[str, Any]) -> None:
    payloads = result["requests"] + result["responses"]
    result["utf8_bytes"] = sum(len(line.encode("utf-8")) for line in payloads)
    result["utf8_chars"] = sum(len(line) for line in payloads)
    result["tokenizer"] = {
        "package": "gpt-tokenizer",
        "version": "3.4.0",
        "path": "/opt/homebrew/lib/node_modules/@steipete/oracle/node_modules/gpt-tokenizer",
        "encodings": ["o200k_base", "cl100k_base"],
    }
    for encoding, key in (("o200k_base", "tokens_o200k_base"),
                          ("cl100k_base", "tokens_cl100k_base")):
        values = offline_tokens_batch(payloads, encoding)
        if values is None:
            raise RuntimeError(f"offline gpt-tokenizer failed for {encoding}")
        result[key] = sum(values)


def request_source_path(result: dict[str, Any], filename: str) -> Path:
    def walk(value: Any) -> str | None:
        if isinstance(value, str):
            if value.endswith(filename):
                return value
            marker = value.find(filename)
            if marker >= 0:
                start = value.rfind('"', 0, marker)
                end = value.find('"', marker)
                if start >= 0 and end > start:
                    return value[start + 1:end]
        if isinstance(value, dict):
            for child in value.values():
                found = walk(child)
                if found:
                    return found
        if isinstance(value, list):
            for child in value:
                found = walk(child)
                if found:
                    return found
        return None
    for line in result["requests"]:
        found = walk(json.loads(line))
        if found:
            return Path(found)
    raise RuntimeError(f"source path missing for {filename}")


def ply_header_and_payload(path: Path) -> tuple[int, int, bytes]:
    data = path.read_bytes()
    marker = b"end_header\n"
    offset = data.find(marker)
    if offset < 0:
        raise RuntimeError(f"{path}: missing PLY header")
    header_end = offset + len(marker)
    header = data[:header_end].decode("ascii")
    count = next((int(line.split()[2]) for line in header.splitlines() if line.startswith("element vertex ")), None)
    if count is None:
        raise RuntimeError(f"{path}: missing vertex count")
    return count, header_end, data[header_end:]


def independent_readback(name: str, result: dict[str, Any], output_receipt: dict[str, Any]) -> None:
    family = name.split("-", 1)[0]
    output = Path(output_receipt["path"])
    if family == "X02":
        data = output.read_bytes()
        if data[:8] != b"\x89PNG\r\n\x1a\n":
            raise RuntimeError(f"{name}: invalid PNG signature")
        pos = 8
        chunks = []
        while pos + 12 <= len(data):
            length = int.from_bytes(data[pos:pos + 4], "big")
            typ = data[pos + 4:pos + 8]
            body = data[pos + 8:pos + 8 + length]
            crc = int.from_bytes(data[pos + 8 + length:pos + 12 + length], "big")
            if zlib.crc32(typ + body) & 0xffffffff != crc:
                raise RuntimeError(f"{name}: PNG CRC failure")
            chunks.append(typ)
            if typ == b"IHDR" and (int.from_bytes(body[:4], "big"), int.from_bytes(body[4:8], "big")) != (768, 768):
                raise RuntimeError(f"{name}: PNG dimensions mismatch")
            pos += 12 + length
            if typ == b"IEND": break
        if chunks[:1] != [b"IHDR"] or b"IDAT" not in chunks or chunks[-1:] != [b"IEND"]:
            raise RuntimeError(f"{name}: incomplete PNG chunk stream")
        cameras = output_receipt.get("cameras", [])
        if [camera.get("id") for camera in cameras] != ["front", "right", "back", "left"]:
            raise RuntimeError(f"{name}: camera list mismatch")
        return
    count, header_end, payload = ply_header_and_payload(output) if family != "M03" else (0, 0, b"")
    if family == "M03":
        text = output.read_text(encoding="utf-8")
        vertices = sum(line.startswith("v ") for line in text.splitlines())
        faces = sum(line.startswith("f ") for line in text.splitlines())
        if vertices < 100_000 or faces < 200_000:
            raise RuntimeError(f"{name}: OBJ readback counts too small")
        return
    expected_count = 1_000_000 - (MANIFEST["cases"][name]["labels"]["noise"][1] - MANIFEST["cases"][name]["labels"]["noise"][0]) if family == "G01" else (MANIFEST["cases"][name]["labels"].get("kept", 500_000) if family == "G02" else 500_000)
    if count != expected_count:
        raise RuntimeError(f"{name}: PLY vertex count {count}, expected {expected_count}")
    if len(payload) != count * 14 * 4 and family == "G02":
        raise RuntimeError(f"{name}: G02 payload length mismatch")
    if family == "G02":
        source = request_source_path(result, name + ".ply")
        source_count, source_end, source_payload = ply_header_and_payload(source)
        rows = []
        lo, hi = MANIFEST["cases"][name]["labels"]["box_m"]
        for row in range(source_count):
            vals = struct.unpack_from("<14f", source_payload, row * 56)
            world = (1.0 + vals[0] / 100.0, vals[2] / 100.0, -vals[1] / 100.0)
            if all(a <= b <= c for a, b, c in zip(lo, world, hi)):
                rows.append(source_payload[row * 56:(row + 1) * 56])
        expected = b"".join(rows)
        if len(expected) != len(payload):
            raise RuntimeError(f"{name}: G02 retained ID count changed during export")
        for offset in range(0, len(expected), 56):
            before = struct.unpack_from("<14f", expected, offset)
            after = struct.unpack_from("<14f", payload, offset)
            if any(abs(a - b) > 2e-6 for a, b in zip(before, after)):
                raise RuntimeError(f"{name}: G02 attribute changed beyond f32 re-encoding tolerance")


def assert_semantics(name: str, route: str, result: dict[str, Any]) -> None:
    receipts = result["receipts"]
    family = name.split("-", 1)[0]
    expected_receipts = 4 if family in {"G01", "M03"} else 3
    if len(receipts) != expected_receipts or not receipts[0].get("ok") or receipts[0].get("topic") != "core":
        raise RuntimeError(f"{name} {route}: core/tool discovery failed")
    if len(receipts[0].get("tools", [])) != 4:
        raise RuntimeError(f"{name} {route}: fixed four-tool definition missing")
    baseline_receipt = receipts[2] if family == "G01" else receipts[1]
    output_receipt = receipts[-2] if family == "M03" else receipts[-1]
    if not baseline_receipt.get("ok"):
        raise RuntimeError(f"{name} {route}: baseline failed {baseline_receipt}")
    if not output_receipt.get("ok") or output_receipt.get("readback") != "passed":
        raise RuntimeError(f"{name} {route}: independent export readback failed {output_receipt}")
    export_path = Path(output_receipt.get("path", ""))
    if not export_path.is_file() or export_path.stat().st_size <= 0:
        raise RuntimeError(f"{name} {route}: export file missing")
    independent_readback(name, result, output_receipt)
    if family == "X02":
        if output_receipt.get("upload_bytes", 0) != (output_receipt.get("mesh_upload_bytes", 0) + output_receipt.get("gaussian_upload_bytes", 0)):
            raise RuntimeError(f"{name} {route}: upload byte accounting mismatch")
        if output_receipt.get("upload_bytes", 0) <= 0:
            raise RuntimeError(f"{name} {route}: mixed render/upload evidence missing")
        if any(layer.get("mesh_iou") != 1.0 or layer.get("gaussian_iou") != 1.0 or layer.get("marker_error_px") != 0
               for layer in output_receipt.get("layers", [])):
            raise RuntimeError(f"{name} {route}: mixed layer metrics failed")
    elif family == "G01":
        expected = MANIFEST["cases"][name]["labels"]["noise"]
        if baseline_receipt.get("changed", 0) != expected[1] - expected[0]:
            raise RuntimeError(f"{name} {route}: floater count mismatch")
    elif family == "G03" and baseline_receipt.get("changed", 0) != MANIFEST["cases"][name]["labels"]["glass"][1]:
        raise RuntimeError(f"{name} {route}: tint count mismatch")
    elif family == "G02" and baseline_receipt.get("changed", 0) != 1_000_000 - MANIFEST["cases"][name]["labels"]["kept"]:
        raise RuntimeError(f"{name} {route}: crop count mismatch")
    elif family == "M03" and baseline_receipt.get("changed", 0) <= 0:
        raise RuntimeError(f"{name} {route}: mesh clip made no change")
    if family == "M03":
        health = receipts[-1]
        loops = health.get("boundary_loops", {})
        expected_area = MANIFEST["cases"][name]["labels"]["area_m2"]
        if (not health.get("ok") or loops.get("value") != 2 or health.get("boundary_edges") != 4000
                or health.get("non_manifold_edges") != 0 or abs(health.get("area_m2", 0) - expected_area) > expected_area * 0.002):
            raise RuntimeError(f"{name} {route}: clipped mesh health mismatch {health}")
    add_payload_metrics(result)


def measure_session(binary: Path, route: str, requests: list[str], cwd: Path, env: dict[str, str]) -> dict[str, Any]:
    start = time.perf_counter_ns()
    child = subprocess.Popen([str(binary)], cwd=cwd, env=env, stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert child.stdin is not None and child.stdout is not None
    responses: list[str] = []
    receipts: list[dict[str, Any]] = []
    peak_rss_kib = process_tree_rss_kib(child.pid)
    for request in requests:
        peak_rss_kib = max(peak_rss_kib, process_tree_rss_kib(child.pid))
        child.stdin.write(request + "\n")
        child.stdin.flush()
        response = child.stdout.readline()
        if not response:
            raise RuntimeError(f"no response for {request}")
        responses.append(response.rstrip("\n"))
        receipts.append(unwrap(route, response))
        peak_rss_kib = max(peak_rss_kib, process_tree_rss_kib(child.pid))
    child.stdin.close()
    stderr = child.stderr.read() if child.stderr else ""
    _, status, usage = os.wait4(child.pid, 0)
    child.returncode = os.waitstatus_to_exitcode(status)
    wait_rss_kib = int(usage.ru_maxrss / 1024) if sys.platform == "darwin" else int(usage.ru_maxrss)
    peak_rss_kib = max(peak_rss_kib, wait_rss_kib)
    elapsed_ns = time.perf_counter_ns() - start
    if child.returncode:
        raise RuntimeError(f"{route} exited {child.returncode}: {stderr}")
    result = {"elapsed_ms": elapsed_ns / 1_000_000, "peak_rss_kib": peak_rss_kib,
              "requests": requests, "responses": responses, "receipts": receipts,
              "tool_calls": len(requests), "stderr": stderr}
    return result

def successful_delivery(binary: Path, out: Path, env: dict[str, str]) -> dict[str, Any]:
    work = out / "success"
    work.mkdir(parents=True, exist_ok=True)
    source = work / "input.ply"
    target = work / "published.ply"
    payload = (b"ply\nformat binary_little_endian 1.0\n"
               b"element vertex 3\nproperty float x\nproperty float y\nproperty float z\n"
               b"element face 1\nproperty list uchar int vertex_indices\nend_header\n" +
               b"\0" * (3 * 12) + b"\3\0\0\0\0\1\0\0\0\2\0\0\0")
    source.write_bytes(payload)
    requests = [cli_wire("eval", {"key": "load", "p": [{"op": "load", "args": [str(source), "mesh"]}]}),
                cli_wire("output", {"key": "publish", "kind": "export", "at": {"m1": 1},
                                      "q": {"path": str(target), "verify": "mesh-v1"}})]
    result = measure_session(binary, "cli-json", requests, work, env)
    result["target_bytes"] = target.stat().st_size
    result["stage_residue"] = sorted(p.name for p in work.iterdir() if p.name.startswith(".energon-"))
    return result


def rollback_failure(binary: Path, out: Path, env: dict[str, str]) -> dict[str, Any]:
    work = out / "failure"
    work.mkdir(parents=True, exist_ok=True)
    source = work / "input.ply"
    source.write_bytes(b"ply\nformat binary_little_endian 1.0\nelement vertex 3\n"
                       b"property float x\nproperty float y\nproperty float z\n"
                       b"element face 1\nproperty list uchar int vertex_indices\nend_header\n"
                       + b"\0" * 36 + b"\3\0\0\0\0\1\0\0\0\2\0\0\0")
    batch = [{"op": "load", "args": [str(source), "mesh"]},
             {"op": "move_x", "args": ["1mm"]},
             {"op": "assert", "args": ["vertices", "==", 4]}]
    requests = [cli_wire("eval", {"key": "rollback", "p": batch}),
                cli_wire("inspect", {"topic": "core"})]
    result = measure_session(binary, "cli-json", requests, work, env)
    result["zero_objects"] = result["receipts"][1].get("objects") == []
    result["stage_residue"] = sorted(p.name for p in work.iterdir() if p.name.startswith(".energon-"))
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", type=Path,
                        help="repository checkout containing Cargo.toml and benchmarks/m0")
    parser.add_argument("--out", type=Path, default=Path(tempfile.mkdtemp(prefix="energon-m0-h2-replay-")))
    parser.add_argument("--corpus", type=Path)
    args = parser.parse_args()
    global ROOT
    if args.repo:
        ROOT = args.repo.resolve()
    global MANIFEST
    MANIFEST = json.loads((ROOT / "benchmarks/m0/manifest.json").read_text(encoding="utf-8"))
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    env = make_env(out)
    corpus = (args.corpus or (out / "corpus")).resolve()
    ensure_corpus(corpus, env)
    build(env)
    cli = out / "cargo-target" / "release" / "energon"
    mcp = out / "cargo-target" / "release" / "energon-mcp"
    results: dict[str, Any] = {
        "toolchain": run(["rustc", "--version"], cwd=ROOT, env=env).strip(),
        "successful_delivery": successful_delivery(cli, out, env),
        "failure_rollback": rollback_failure(cli, out, env),
        "baselines": {},
    }
    for name, (filename, kind) in CASES.items():
        asset = prepare_asset(name, corpus, out)
        results["baselines"][name] = {}
        for route, binary in [("cli-json", cli), ("cli-pipe", cli),
                              ("mcp-json", mcp), ("mcp-pipe", mcp)]:
            repeats = []
            for repeat in (1, 2):
                route_dir = out / "runs" / name / route / f"repeat-{repeat}"
                route_dir.mkdir(parents=True, exist_ok=True)
                requests = baseline_requests(name, asset, kind, route, route_dir)
                measured = measure_session(binary, route, requests, route_dir, env)
                assert_semantics(name, route, measured)
                repeats.append(measured)
            results["baselines"][name][route] = repeats
    report = out / "replay-results.json"
    report.write_text(json.dumps(results, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(report)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
