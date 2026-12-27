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
import subprocess
import sys
import tempfile
import time
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
CASES = {
    "G01": ("G01-1.ply", "gs"),
    "G02": ("G02-1.ply", "gs"),
    "G03": ("G03-1.ply", "gs"),
    "M03": ("M03-1.obj", "mesh"),
    "X02": ("X02-1-mesh.ply", "mesh"),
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
    if all((corpus / filename).is_file() for filename, _ in CASES.values()):
        return
    corpus.mkdir(parents=True, exist_ok=True)
    commands = [sys.executable, "-B", "benchmarks/m0/generate.py", str(corpus)]
    for name in CASES:
        commands += ["--case", f"{name}-1"]
    run(commands, cwd=ROOT, env=env)
    run([sys.executable, "-B", "benchmarks/m0/verify.py", str(corpus)], cwd=ROOT, env=env)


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
    if name == "G01":
        first_json = {"key": "preview", "p": [
            {"op": "load", "args": [path, kind, "world"]},
            {"op": "gs.floaters", "args": [0, 16, 0.05]},
        ]}
        second_json = {"key": "commit", "p": [
            {"op": "on", "args": ["g1", 1]}, {"op": "use", "args": ["s1"]},
            {"op": "delete", "args": []},
        ]}
        first_pipe = pipe(f"load({quoted(path)},{quoted(kind)},\"world\")",
                          "gs.floaters(0,16,0.05)")
        second_pipe = pipe('on("g1",1)', 'use("s1")', "delete()")
    elif name == "G02":
        first_json = {"key": "crop", "p": [
            {"op": "load", "args": [path, kind, "world"]},
            {"op": "gs.soft_clip", "args": [[-2, -2, -1], [2, 2, 1], 3, 0.000001]},
        ]}
        second_json = {"topic": "core"}
        first_pipe = pipe(f"load({quoted(path)},{quoted(kind)},\"world\")",
                          "gs.soft_clip([-2,-2,-1],[2,2,1],3,0.000001)")
        second_pipe = 'assert("splats",">",0)'
    elif name == "G03":
        first_json = {"key": "select", "p": [
            {"op": "load", "args": [path, kind, "world"]},
            {"op": "select", "args": ["splat", "opacity>0.5"]},
        ]}
        second_json = {"key": "tint", "p": [
            {"op": "on", "args": ["g1", 1]}, {"op": "use", "args": ["s1"]},
            {"op": "gs.opacity", "args": ["selection", 0.8]},
        ]}
        first_pipe = pipe(f"load({quoted(path)},{quoted(kind)},\"world\")",
                          'select("splat","opacity>0.5")')
        second_pipe = pipe('on("g1",1)', 'use("s1")', 'gs.opacity("selection",0.8)')
    elif name == "M03":
        first_json = {"key": "clip", "p": [
            {"op": "load", "args": [path, kind]},
            {"op": "mesh.clip_box", "args": [[-1, -1, -1], [1, 1, 1]]},
        ]}
        second_json = {"topic": "core"}
        first_pipe = pipe(f"load({quoted(path)},{quoted(kind)})",
                          "mesh.clip_box([-1,-1,-1],[1,1,1])")
        second_pipe = 'assert("faces",">",0)'
    elif name == "X02":
        first_json = {"key": "load", "p": [{"op": "load", "args": [path, kind]}]}
        second_json = {"key": "render", "kind": "render", "at": {"m1": 1},
                       "q": {"mode": "flat", "tile": 384,
                             "views": ["front", "right", "back", "left"]}}
        first_pipe = f"load({quoted(path)},{quoted(kind)})"
        second_pipe = None
    else:
        raise ValueError(name)
    if route == "cli-json":
        calls = [cli_wire("inspect", {"topic": "core"})]
        calls += [cli_wire("eval", first_json)]
        if name == "X02":
            calls += [cli_wire("output", second_json)]
        elif name in {"G02", "M03"}:
            calls += [cli_wire("inspect", second_json)]
        else:
            calls += [cli_wire("eval", second_json)]
        return calls
    if route == "cli-pipe":
        calls = [cli_wire("inspect", {"topic": "core"})]
        calls += [cli_wire("eval", {"key": "first", "p": first_pipe})]
        if name == "X02":
            calls += [cli_wire("output", second_json)]
        elif name in {"G02", "M03"}:
            calls += [cli_wire("inspect", second_json)]
        else:
            calls += [cli_wire("eval", {"key": "second", "p": second_pipe})]
        return calls
    calls = [mcp_wire(1, "inspect", {"topic": "core"})]
    calls += [mcp_wire(2, "eval", {"key": "first", "p": first_pipe})]
    if name == "X02":
        calls += [mcp_wire(3, "output", second_json)]
    elif name in {"G02", "M03"}:
        calls += [mcp_wire(3, "inspect", second_json)]
    else:
        calls += [mcp_wire(3, "eval", {"key": "second", "p": second_pipe})]
    return calls


def unwrap(route: str, line: str) -> dict[str, Any]:
    value = json.loads(line)
    if route.startswith("mcp"):
        text = value["result"]["content"][0]["text"]
        return json.loads(text)
    return value


def process_rss_kib(pid: int) -> int:
    try:
        text = subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)], text=True)
        return int(text.strip() or 0)
    except (OSError, subprocess.CalledProcessError, ValueError):
        return 0


def measure_session(binary: Path, route: str, requests: list[str], cwd: Path, env: dict[str, str]) -> dict[str, Any]:
    start = time.perf_counter_ns()
    child = subprocess.Popen([str(binary)], cwd=cwd, env=env, stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert child.stdin is not None and child.stdout is not None
    responses: list[str] = []
    receipts: list[dict[str, Any]] = []
    peak_rss_kib = process_rss_kib(child.pid)
    for request in requests:
        peak_rss_kib = max(peak_rss_kib, process_rss_kib(child.pid))
        child.stdin.write(request + "\n")
        child.stdin.flush()
        response = child.stdout.readline()
        if not response:
            raise RuntimeError(f"no response for {request}")
        responses.append(response.rstrip("\n"))
        receipts.append(unwrap(route, response))
        peak_rss_kib = max(peak_rss_kib, process_rss_kib(child.pid))
    child.stdin.close()
    stderr = child.stderr.read() if child.stderr else ""
    status = child.wait()
    elapsed_ns = time.perf_counter_ns() - start
    if status:
        raise RuntimeError(f"{route} exited {status}: {stderr}")
    return {"elapsed_ms": elapsed_ns / 1_000_000, "peak_rss_kib": peak_rss_kib,
            "requests": requests, "responses": responses, "receipts": receipts,
            "tool_calls": len(requests), "stderr": stderr}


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
        asset = corpus / filename
        results["baselines"][name] = {}
        for route, binary in [("cli-json", cli), ("cli-pipe", cli),
                              ("mcp-json", mcp), ("mcp-pipe", mcp)]:
            repeats = []
            for repeat in (1, 2):
                route_dir = out / "runs" / name / route / f"repeat-{repeat}"
                route_dir.mkdir(parents=True, exist_ok=True)
                requests = baseline_requests(name, asset, kind, route, route_dir)
                repeats.append(measure_session(binary, route, requests, route_dir, env))
            results["baselines"][name][route] = repeats
    report = out / "replay-results.json"
    report.write_text(json.dumps(results, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(report)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
