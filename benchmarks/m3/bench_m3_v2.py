#!/usr/bin/env python3
"""Measure M3-V2 package sizes and fresh-process startup on the local host.

Every timing sample starts an independent process. The benchmark exercises the
real CLI and MCP protocols, checks that CPU-only paths do not invoke the GPU
sibling or load Metal, and fails before printing PASS when a hard limit is
missed.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import platform
import re
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Callable


FIRST_PACKET = {"session": "m3-v2", "tool": "inspect", "args": {"topic": "core"}}
CORE_LIMIT_BYTES = 15 * 1024 * 1024
FIRST_PACKET_LIMIT_MS = 30.0
BUSINESS_LIMIT_MS = 75.0
METAL_RE = re.compile(r"(?:metal|iogpu|agx|mtl|libgpu)", re.IGNORECASE)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, default=50, help="cold samples per route")
    parser.add_argument("--hot-runs", type=int, default=200, help="warmed first-packet samples")
    parser.add_argument("--warmup", type=int, default=10, help="fresh processes before hot samples")
    parser.add_argument("--skip-build", action="store_true", help="use existing release binaries")
    parser.add_argument("--bin-dir", type=Path, help="directory containing the three release binaries")
    return parser.parse_args()


def percentile(samples: list[float], fraction: float) -> float:
    ordered = sorted(samples)
    return ordered[max(0, math.ceil(fraction * len(ordered)) - 1)]


def summary(samples: list[float]) -> dict[str, float | int]:
    return {
        "runs": len(samples),
        "p50_ms": round(percentile(samples, 0.50), 3),
        "p95_ms": round(percentile(samples, 0.95), 3),
        "max_ms": round(max(samples), 3),
    }


def elapsed_ms(function: Callable[[], object]) -> float:
    started = time.perf_counter_ns()
    function()
    return (time.perf_counter_ns() - started) / 1_000_000


def binary_size(path: Path) -> int:
    return path.stat().st_size


def host_model() -> str | None:
    if sys.platform != "darwin":
        return None
    result = subprocess.run(
        ["sysctl", "-n", "hw.model"],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        check=False,
        text=True,
    )
    return result.stdout.strip() or None


def target_dir(root: Path, args: argparse.Namespace) -> Path:
    if args.bin_dir is not None:
        return args.bin_dir.expanduser().resolve()
    configured = os.environ.get("CARGO_TARGET_DIR")
    if configured:
        path = Path(configured).expanduser()
        return (root / path if not path.is_absolute() else path).resolve() / "release"
    return root / "target" / "release"


def check_no_gpu_or_metal(
    stderr: bytes, marker: Path, label: str, *, allow_rendering_libraries: bool = False
) -> None:
    if marker.exists():
        raise RuntimeError(f"{label} launched energon-gpu, probe marker={marker}")
    if allow_rendering_libraries:
        return
    text = stderr.decode(errors="replace")
    match = METAL_RE.search(text)
    if match:
        raise RuntimeError(f"{label} loaded a GPU or Metal library: {match.group(0)!r}")


def probe_environment(directory: Path) -> tuple[dict[str, str], Path]:
    probe = directory / "energon-gpu"
    marker = directory / "gpu-probe-marker"
    probe.write_text(
        "#!/usr/bin/env python3\n"
        "import pathlib\n"
        f"pathlib.Path({str(marker)!r}).write_text('spawned')\n",
        encoding="utf-8",
    )
    probe.chmod(0o755)
    environment = os.environ.copy()
    environment["PATH"] = f"{directory}{os.pathsep}{environment.get('PATH', '')}"
    if sys.platform == "darwin":
        environment["DYLD_PRINT_LIBRARIES"] = "1"
    return environment, marker


def reset_marker(marker: Path) -> None:
    marker.unlink(missing_ok=True)


def run_self_check(binary: Path, *, environment: dict[str, str] | None = None) -> bytes:
    result = subprocess.run(
        [str(binary), "--self-check"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
        env=environment,
        timeout=10,
    )
    if result.returncode != 0:
        detail = result.stderr.decode(errors="replace")
        raise RuntimeError(f"{binary.name} --self-check failed: {detail}")
    return result.stderr


def run_first_packet(binary: Path, environment: dict[str, str], marker: Path) -> None:
    reset_marker(marker)
    process = subprocess.Popen(
        [str(binary)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=environment,
    )
    stderr = b""
    try:
        if process.stdin is None or process.stdout is None:
            raise RuntimeError(f"{binary.name} pipes unavailable")
        process.stdin.write((json.dumps(FIRST_PACKET, separators=(",", ":")) + "\n").encode())
        process.stdin.flush()
        line = process.stdout.readline()
        if not line:
            stderr = process.stderr.read() if process.stderr else b""
            raise RuntimeError(f"{binary.name} produced no first packet: {stderr.decode(errors='replace')}")
        try:
            response = json.loads(line)
        except json.JSONDecodeError as error:
            raise RuntimeError(f"{binary.name} first packet is not JSON: {line!r}") from error
        if response.get("topic") != "core" and response.get("ok") is not True:
            raise RuntimeError(f"{binary.name} first packet is not a core receipt")
    finally:
        if process.poll() is None:
            process.terminate()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=2)
        if not stderr and process.stderr:
            stderr = process.stderr.read()
    check_no_gpu_or_metal(stderr, marker, "CLI first packet")


def mesh_ply() -> bytes:
    payload = bytearray(
        b"ply\nformat binary_little_endian 1.0\n"
        b"element vertex 3\nproperty float x\nproperty float y\nproperty float z\n"
        b"element face 1\nproperty list uchar int vertex_indices\nend_header\n"
    )
    for value in (0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0):
        payload.extend(struct.pack("<f", value))
    payload.append(3)
    for value in (0, 1, 2):
        payload.extend(struct.pack("<i", value))
    return bytes(payload)


def run_cli_business(binary: Path, asset: Path, environment: dict[str, str], marker: Path) -> None:
    reset_marker(marker)
    requests = [
        {"session": "m3-v2", "tool": "inspect", "args": {"topic": "core"}},
        {
            "session": "m3-v2",
            "tool": "eval",
            "args": {
                "key": "load",
                "p": [{"op": "load", "args": [str(asset), "mesh"]}],
            },
        },
        {
            "session": "m3-v2",
            "tool": "eval",
            "args": {
                "key": "select",
                "p": [
                    {"op": "on", "args": ["m1", 1]},
                    {"op": "select", "args": ["vertex", "x>=0m"]},
                ],
            },
        },
    ]
    wire = "".join(json.dumps(request, separators=(",", ":")) + "\n" for request in requests).encode()
    result = subprocess.run(
        [str(binary)],
        input=wire,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
        env=environment,
        timeout=10,
    )
    if result.returncode != 0:
        raise RuntimeError(f"CLI business failed: {result.stderr.decode(errors='replace')}")
    lines = result.stdout.splitlines()
    if len(lines) != 3:
        raise RuntimeError(f"CLI business expected 3 receipts, got {len(lines)}")
    receipts = [json.loads(line) for line in lines]
    if receipts[0].get("topic") != "core" or any(receipt.get("ok") is not True for receipt in receipts[1:]):
        raise RuntimeError(f"CLI business receipt validation failed: {receipts!r}")
    check_no_gpu_or_metal(result.stderr, marker, "CLI business")


def run_mcp_roundtrip(binary: Path, environment: dict[str, str], marker: Path) -> None:
    reset_marker(marker)
    requests = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
        {"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
        {
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"session": "m3-v2", "name": "inspect", "arguments": {"topic": "core"}},
        },
    ]
    wire = "".join(json.dumps(request, separators=(",", ":")) + "\n" for request in requests).encode()
    result = subprocess.run(
        [str(binary)],
        input=wire,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
        env=environment,
        timeout=10,
    )
    if result.returncode != 0:
        raise RuntimeError(f"MCP roundtrip failed: {result.stderr.decode(errors='replace')}")
    lines = result.stdout.splitlines()
    if len(lines) != 3:
        raise RuntimeError(f"MCP roundtrip expected 3 responses, got {len(lines)}")
    replies = [json.loads(line) for line in lines]
    if replies[0].get("id") != 1 or replies[1].get("id") != 2 or replies[2].get("id") != 3:
        raise RuntimeError(f"MCP response IDs are invalid: {replies!r}")
    if replies[0].get("result", {}).get("protocolVersion") is None:
        raise RuntimeError("MCP initialize response is invalid")
    if replies[1].get("result", {}).get("tools") is None:
        raise RuntimeError("MCP tools/list response is invalid")
    if replies[2].get("result", {}).get("isError") is not False:
        raise RuntimeError(f"MCP inspect response is invalid: {replies[2]!r}")
    check_no_gpu_or_metal(result.stderr, marker, "MCP roundtrip")


def samples(function: Callable[[], object], count: int) -> list[float]:
    return [elapsed_ms(function) for _ in range(count)]


def require_limit(name: str, samples_ms: list[float], limit: float) -> None:
    p95 = percentile(samples_ms, 0.95)
    if p95 > limit:
        raise RuntimeError(f"{name} P95 {p95:.3f} ms exceeds {limit:.3f} ms")


def main() -> int:
    args = parse_args()
    if args.runs < 1 or args.hot_runs < 1 or args.warmup < 0:
        raise SystemExit("--runs and --hot-runs must be positive, --warmup must be non-negative")

    root = Path(__file__).resolve().parents[2]
    release = target_dir(root, args)
    binaries = {"cli": release / "energon", "mcp": release / "energon-mcp", "gpu": release / "energon-gpu"}
    if not args.skip_build:
        subprocess.run(
            [
                "cargo", "build", "--release", "--locked", "--offline",
                "-p", "energon-cli", "-p", "energon-mcp", "-p", "energon-gpu",
            ],
            cwd=root,
            check=True,
        )
    missing = [name for name, path in binaries.items() if not path.is_file()]
    if missing:
        raise SystemExit(f"missing release binaries: {', '.join(missing)}")

    with tempfile.TemporaryDirectory(prefix="energon-m3-probe-") as probe_name:
        probe_dir = Path(probe_name)
        environment, marker = probe_environment(probe_dir)
        cli_self_check_stderr = run_self_check(binaries["cli"], environment=environment)
        check_no_gpu_or_metal(cli_self_check_stderr, marker, "CLI self-check")
        mcp_self_check_stderr = run_self_check(binaries["mcp"], environment=environment)
        check_no_gpu_or_metal(mcp_self_check_stderr, marker, "MCP self-check")
        gpu_self_check_stderr = run_self_check(binaries["gpu"], environment=environment)
        check_no_gpu_or_metal(
            gpu_self_check_stderr,
            marker,
            "GPU self-check",
            allow_rendering_libraries=True,
        )

        with tempfile.TemporaryDirectory(prefix="energon-m3-asset-") as asset_name:
            asset = Path(asset_name) / "triangle.ply"
            asset.write_bytes(mesh_ply())
            cold_cli_business = samples(
                lambda: run_cli_business(binaries["cli"], asset, environment, marker), args.runs
            )
            cold_mcp_roundtrip = samples(
                lambda: run_mcp_roundtrip(binaries["mcp"], environment, marker), args.runs
            )
            cold_first_packet = samples(
                lambda: run_first_packet(binaries["cli"], environment, marker), args.runs
            )
            cold_cli = samples(lambda: run_self_check(binaries["cli"], environment=environment), args.runs)
            cold_gpu = samples(lambda: run_self_check(binaries["gpu"], environment=environment), args.runs)
            for _ in range(args.warmup):
                run_first_packet(binaries["cli"], environment, marker)
            hot_first_packet = samples(
                lambda: run_first_packet(binaries["cli"], environment, marker), args.hot_runs
            )

    sizes = {name: binary_size(path) for name, path in binaries.items()}
    core = sizes["cli"] + sizes["mcp"]
    complete = core + sizes["gpu"]
    if core > CORE_LIMIT_BYTES:
        raise RuntimeError(f"core package {core} bytes exceeds {CORE_LIMIT_BYTES} bytes")
    first_summary = summary(cold_first_packet)
    business_summary = summary(cold_cli_business)
    mcp_summary = summary(cold_mcp_roundtrip)
    require_limit("CLI first packet", cold_first_packet, FIRST_PACKET_LIMIT_MS)
    require_limit("CLI business", cold_cli_business, BUSINESS_LIMIT_MS)
    require_limit("MCP roundtrip", cold_mcp_roundtrip, BUSINESS_LIMIT_MS)

    report = {
        "format": "energon-m3-v2-bench-2",
        "host": {
            "system": platform.system(),
            "release": platform.release(),
            "machine": platform.machine(),
            "model": host_model(),
            "python": platform.python_version(),
        },
        "build": {"profile": "release", "locked": True, "offline": True, "target": release.name},
        "limits": {
            "core_install_bytes": CORE_LIMIT_BYTES,
            "cli_first_packet_p95_ms": FIRST_PACKET_LIMIT_MS,
            "cli_business_p95_ms": BUSINESS_LIMIT_MS,
            "mcp_roundtrip_p95_ms": BUSINESS_LIMIT_MS,
            "non_render_gpu_or_metal": "zero",
        },
        "sizes_bytes": {**sizes, "core_install": core, "complete_install": complete},
        "benchmarks_ms": {
            "cold_cli_self_check": summary(cold_cli),
            "cold_gpu_self_check": summary(cold_gpu),
            "cold_cli_first_packet": first_summary,
            "warmed_cli_first_packet": summary(hot_first_packet),
            "cold_cli_business": business_summary,
            "cold_mcp_roundtrip": mcp_summary,
        },
        "non_render_evidence": {
            "gpu_probe": "absent",
            "metal_library_probe": "absent",
            "paths": ["CLI inspect + load/on/select", "MCP initialize + tools/list + inspect"],
        },
    }
    print(json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True))
    print("PASS")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
        print(f"bench_m3_v2.py: {error}", file=sys.stderr)
        raise SystemExit(1)
