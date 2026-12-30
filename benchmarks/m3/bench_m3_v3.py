#!/usr/bin/env python3
"""Reproduce the M3-V3 large-scene and hot-history measurements.

The Rust stress fixture creates a real 10,000,000-face mesh, edits one page,
and executes hot undo/redo on the published roots. The --standard path runs the
1M SH3 plus 1M-face Metal fixture and samples the whole process tree RSS. Raw
logs belong outside the repository. Pass --release for the release path and
--out to choose an external evidence directory.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time


def run(command: list[str], cwd: Path, *, out: Path, env: dict[str, str]) -> tuple[int, str, float]:
    started = time.monotonic()
    proc = subprocess.run(command, cwd=cwd, env=env, text=True, capture_output=True)
    elapsed = time.monotonic() - started
    (out / "stdout.log").write_text(proc.stdout)
    (out / "stderr.log").write_text(proc.stderr)
    return proc.returncode, proc.stdout + proc.stderr, elapsed


def process_tree_rss_bytes(pid: int) -> int:
    """Return the sampled RSS of a process and its descendants on Darwin."""
    try:
        rows = subprocess.check_output(
            ["ps", "-axo", "pid=,ppid=,rss="], text=True
        ).splitlines()
    except (OSError, subprocess.SubprocessError):
        return 0
    children: dict[int, list[int]] = {}
    rss: dict[int, int] = {}
    for row in rows:
        fields = row.split()
        if len(fields) != 3:
            continue
        try:
            child, parent, resident_kib = map(int, fields)
        except ValueError:
            continue
        children.setdefault(parent, []).append(child)
        rss[child] = resident_kib * 1024
    seen: set[int] = set()
    pending = [pid]
    total = 0
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        seen.add(current)
        total += rss.get(current, 0)
        pending.extend(children.get(current, []))
    return total


def run_sampled(
    command: list[str], cwd: Path, *, out: Path, env: dict[str, str]
) -> tuple[int, str, float, int]:
    started = time.monotonic()
    proc = subprocess.Popen(command, cwd=cwd, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    peak_rss = 0
    while proc.poll() is None:
        peak_rss = max(peak_rss, process_tree_rss_bytes(proc.pid))
        time.sleep(0.02)
    stdout, stderr = proc.communicate()
    peak_rss = max(peak_rss, process_tree_rss_bytes(proc.pid))
    elapsed = time.monotonic() - started
    (out / "stdout.log").write_text(stdout)
    (out / "stderr.log").write_text(stderr)
    return proc.returncode, stdout + stderr, elapsed, peak_rss


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--out", type=Path, help="external evidence directory")
    parser.add_argument("--faces", type=int, default=10_000_000)
    parser.add_argument("--standard", action="store_true", help="run the Metal mixed-scene fixture")
    parser.add_argument("--standard-faces", type=int, default=1_000_000)
    parser.add_argument("--standard-gaussians", type=int, default=1_000_000)
    parser.add_argument("--r6-samples", type=int, default=0)
    parser.add_argument("--corpus", type=Path, help="frozen ENERGON_M0_CORPUS_DIR")
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[2]
    out = args.out or Path(tempfile.mkdtemp(prefix="energon-m3-v3-", dir="/private/tmp"))
    out.mkdir(parents=True, exist_ok=True)
    profile = ["--release"] if args.release else []
    env = os.environ.copy()
    if args.corpus:
        env["ENERGON_M0_CORPUS_DIR"] = str(args.corpus.resolve())
    env["ENERGON_D5_BIN_DIR"] = str(repo / ("target/release" if args.release else "target/debug"))
    env["M3_FACES"] = str(args.faces)
    if args.standard:
        env["M3_STANDARD_FACES"] = str(args.standard_faces)
        env["M3_STANDARD_GAUSSIANS"] = str(args.standard_gaussians)
        if args.r6_samples:
            env["M3_R6_SAMPLES"] = str(args.r6_samples)
        command = [
            "cargo", "test", "-p", "energon-gpu", *profile,
            "--test", "m3_v3_standard", "--offline", "--locked", "--",
            "--ignored", "--nocapture",
        ]
        code, output, elapsed, peak_rss = run_sampled(command, repo, out=out, env=env)
    else:
        command = [
            "cargo", "test", "-p", "energon-domain", *profile,
            "--test", "m3_v3_stress", "--offline", "--locked", "--",
            "--ignored", "--nocapture",
        ]
        code, output, elapsed = run(command, repo, out=out, env=env)
        peak_rss = 0
    match = re.search(r"faces=(\d+) undo_us_p50=([0-9.]+) undo_us_p95=([0-9.]+) "
                     r"undo_us_max=([0-9.]+) redo_us_p95=([0-9.]+) usage=\((\d+), (\d+)\)", output)
    summary = {
        "command": " ".join(command),
        "faces": args.faces,
        "profile": "release" if args.release else "debug",
        "elapsed_s": elapsed,
        "exit": code,
        "raw_output": str(out),
        "peak_rss_bytes": peak_rss,
    }
    if args.standard:
        match = re.search(
            r"standard_faces=(\d+) gaussian_rows=(\d+).*gpu_peak_upload=(\d+) "
            r"zero_stale_frames=(\d+) repeat_equal=true",
            output,
        )
        if match:
            summary.update(
                {
                    "standard_faces": int(match.group(1)),
                    "standard_gaussian_rows": int(match.group(2)),
                    "gpu_peak_upload_bytes": int(match.group(3)),
                    "zero_stale_frames": int(match.group(4)),
                }
            )
        r6 = re.findall(
            r"r6_projection=(\w+) tile=384 samples=(\d+) "
            r"cpu_preprocess_upper_bound_us_p50=([0-9.]+) "
            r"cpu_preprocess_upper_bound_us_p95=([0-9.]+) "
            r"cpu_preprocess_upper_bound_us_max=([0-9.]+)",
            output,
        )
        summary["r6"] = [
            {
                "projection": projection,
                "samples": int(samples),
                "p50_us": float(p50),
                "p95_us": float(p95),
                "max_us": float(maximum),
            }
            for projection, samples, p50, p95, maximum in r6
        ]
        if code == 0 and (not match or (args.r6_samples and len(r6) != 2)):
            summary["parse_error"] = "standard fixture did not print all measurements"
            return 1
        (out / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
        print(json.dumps(summary, sort_keys=True))
        return code
    if match:
        summary.update({
            "undo_us_p50": float(match.group(2)),
            "undo_us_p95": float(match.group(3)),
            "undo_us_max": float(match.group(4)),
            "redo_us_p95": float(match.group(5)),
            "resident_bytes": int(match.group(6)),
            "reserved_bytes": int(match.group(7)),
            "undo_p95_pass": float(match.group(3)) <= 5000.0,
        })
    else:
        summary["parse_error"] = "stress fixture did not print its measurement line"
    (out / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    print(json.dumps(summary, sort_keys=True))
    return code if code else (0 if match and summary["undo_p95_pass"] else 1)


if __name__ == "__main__":
    raise SystemExit(main())
