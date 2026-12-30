#!/usr/bin/env python3
"""Measure M3-V2 package sizes and fresh-process startup on the local host.

Every sample starts a new process. The script reports nearest-rank P50/P95 and
the maximum in milliseconds, plus the byte breakdown for the core and complete
install sets. It intentionally writes no report or benchmark artifact.
"""

from __future__ import annotations

import argparse
import json
import math
import platform
import subprocess
import sys
import time
from pathlib import Path


FIRST_PACKET = b'{"session":"m3-v2","tool":"inspect","args":{"topic":"core"}}\n'


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, default=50, help="samples per cold benchmark")
    parser.add_argument("--hot-runs", type=int, default=200, help="samples for the warmed benchmark")
    parser.add_argument("--warmup", type=int, default=10, help="fresh processes before hot samples")
    parser.add_argument("--skip-build", action="store_true", help="use existing release binaries")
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


def elapsed_ms(function) -> float:
    started = time.perf_counter_ns()
    function()
    return (time.perf_counter_ns() - started) / 1_000_000


def run_self_check(binary: Path) -> None:
    result = subprocess.run(
        [str(binary), "--self-check"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(f"{binary.name} --self-check failed: {result.stderr.decode(errors='replace')}")


def run_first_packet(binary: Path) -> None:
    process = subprocess.Popen(
        [str(binary)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        assert process.stdin is not None
        assert process.stdout is not None
        process.stdin.write(FIRST_PACKET)
        process.stdin.flush()
        line = process.stdout.readline()
        if not line:
            stderr = process.stderr.read().decode(errors="replace") if process.stderr else ""
            raise RuntimeError(f"{binary.name} produced no first packet: {stderr}")
        if not line.startswith(b"{"):
            raise RuntimeError(f"{binary.name} first packet is not JSON")
    finally:
        if process.poll() is None:
            process.terminate()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=2)


def samples(function, count: int) -> list[float]:
    return [elapsed_ms(function) for _ in range(count)]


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


def main() -> int:
    args = parse_args()
    if args.runs < 1 or args.hot_runs < 1 or args.warmup < 0:
        raise SystemExit("--runs, --hot-runs must be positive and --warmup must be non-negative")

    root = Path(__file__).resolve().parents[2]
    release = root / "target" / "release"
    binaries = {
        "cli": release / "energon",
        "mcp": release / "energon-mcp",
        "gpu": release / "energon-gpu",
    }
    if not args.skip_build:
        subprocess.run(
            [
                "cargo",
                "build",
                "--release",
                "--locked",
                "--offline",
                "-p",
                "energon-cli",
                "-p",
                "energon-mcp",
                "-p",
                "energon-gpu",
            ],
            cwd=root,
            check=True,
        )
    missing = [str(path) for path in binaries.values() if not path.is_file()]
    if missing:
        raise SystemExit(f"missing release binaries: {', '.join(missing)}")

    for binary in binaries.values():
        run_self_check(binary)

    cold_cli = samples(lambda: run_self_check(binaries["cli"]), args.runs)
    cold_gpu = samples(lambda: run_self_check(binaries["gpu"]), args.runs)
    cold_first_packet = samples(lambda: run_first_packet(binaries["cli"]), args.runs)
    for _ in range(args.warmup):
        run_first_packet(binaries["cli"])
    hot_first_packet = samples(lambda: run_first_packet(binaries["cli"]), args.hot_runs)

    sizes = {name: binary_size(path) for name, path in binaries.items()}
    core = sizes["cli"] + sizes["mcp"]
    complete = core + sizes["gpu"]
    report = {
        "format": "energon-m3-v2-bench-1",
        "host": {
            "system": platform.system(),
            "release": platform.release(),
            "machine": platform.machine(),
            "model": host_model(),
            "python": platform.python_version(),
        },
        "build": {
            "profile": "release",
            "locked": True,
            "offline": True,
            "target": str(release.relative_to(root)),
        },
        "sizes_bytes": {
            **sizes,
            "core_install": core,
            "complete_install": complete,
        },
        "benchmarks_ms": {
            "cold_cli_self_check": summary(cold_cli),
            "cold_gpu_self_check": summary(cold_gpu),
            "cold_cli_first_packet": summary(cold_first_packet),
            "warmed_cli_first_packet": summary(hot_first_packet),
        },
    }
    print(json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"bench_m3_v2.py: {error}", file=sys.stderr)
        raise SystemExit(1)
