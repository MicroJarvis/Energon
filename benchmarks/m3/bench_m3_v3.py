#!/usr/bin/env python3
"""Reproduce the M3-V3 large-scene and hot-history measurements.

The Rust stress fixture creates a real 10,000,000-face mesh, edits one page,
and executes hot undo/redo on the published roots. Raw logs belong outside the
repository. Pass --release for the release path and --out to choose an external
evidence directory.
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


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--out", type=Path, help="external evidence directory")
    parser.add_argument("--faces", type=int, default=10_000_000)
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[2]
    out = args.out or Path(tempfile.mkdtemp(prefix="energon-m3-v3-", dir="/private/tmp"))
    out.mkdir(parents=True, exist_ok=True)
    profile = ["--release"] if args.release else []
    env = os.environ.copy()
    env["M3_FACES"] = str(args.faces)
    command = [
        "cargo", "test", "-p", "energon-domain", *profile,
        "--test", "m3_v3_stress", "--offline", "--locked", "--",
        "--ignored", "--nocapture",
    ]
    code, output, elapsed = run(command, repo, out=out, env=env)
    match = re.search(r"faces=(\d+) undo_us_p50=([0-9.]+) undo_us_p95=([0-9.]+) "
                     r"undo_us_max=([0-9.]+) redo_us_p95=([0-9.]+) usage=\((\d+), (\d+)\)", output)
    summary = {
        "command": " ".join(command),
        "faces": args.faces,
        "profile": "release" if args.release else "debug",
        "elapsed_s": elapsed,
        "exit": code,
        "raw_output": str(out),
    }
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
