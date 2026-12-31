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


RSS_LIMIT_BYTES = 768 * 1024 * 1024


def run(command: list[str], cwd: Path, *, out: Path, env: dict[str, str]) -> tuple[int, str, float]:
    started = time.monotonic()
    proc = subprocess.run(command, cwd=cwd, env=env, text=True, capture_output=True)
    elapsed = time.monotonic() - started
    (out / "stdout.log").write_text(proc.stdout)
    (out / "stderr.log").write_text(proc.stderr)
    return proc.returncode, proc.stdout + proc.stderr, elapsed


def process_tree_rss_bytes(pid: int) -> int | None:
    """Return the sampled RSS of a process and its descendants on Darwin."""
    try:
        rows = subprocess.check_output(
            ["ps", "-axo", "pid=,ppid=,rss="], text=True
        ).splitlines()
    except (OSError, subprocess.SubprocessError):
        return None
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
    if pid not in rss:
        return None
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
    return total if pid in seen else None


def run_sampled(
    command: list[str], cwd: Path, *, out: Path, env: dict[str, str]
) -> tuple[int, str, float, int | None, int, int]:
    started = time.monotonic()
    proc = subprocess.Popen(command, cwd=cwd, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    peak_rss: int | None = None
    valid_samples = 0
    sampling_failures = 0
    while proc.poll() is None:
        sample = process_tree_rss_bytes(proc.pid)
        if sample is None:
            sampling_failures += 1
        else:
            valid_samples += 1
            peak_rss = sample if peak_rss is None else max(peak_rss, sample)
        time.sleep(0.02)
    stdout, stderr = proc.communicate()
    elapsed = time.monotonic() - started
    (out / "stdout.log").write_text(stdout)
    (out / "stderr.log").write_text(stderr)
    return (
        proc.returncode,
        stdout + stderr,
        elapsed,
        peak_rss,
        valid_samples,
        sampling_failures,
    )


def validate_standard_sampling(
    peak_rss: int | None,
    valid_samples: int,
    sampling_failures: int,
    *,
    limit_bytes: int = RSS_LIMIT_BYTES,
) -> str | None:
    if sampling_failures:
        return f"RSS sampling failed {sampling_failures} time(s)"
    if valid_samples == 0 or peak_rss is None:
        return "RSS sampling produced no valid samples"
    if peak_rss > limit_bytes:
        return f"process-tree RSS {peak_rss} exceeds {limit_bytes} bytes"
    return None


def self_test_rss() -> int:
    cases = (
        ("sampling-failure", None, 0, 2, True),
        ("empty-sample", None, 0, 0, True),
        ("limit-boundary", RSS_LIMIT_BYTES, 1, 0, False),
        ("limit-plus-one", RSS_LIMIT_BYTES + 1, 1, 0, True),
    )
    failed = False
    for name, peak, samples, failures, expected_failure in cases:
        error = validate_standard_sampling(peak, samples, failures)
        actual_failure = error is not None
        print(f"case={name} exit={int(actual_failure)} output={error or 'valid'}")
        failed |= actual_failure != expected_failure
    return int(failed)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--out", type=Path, help="external evidence directory")
    parser.add_argument("--faces", type=int, default=10_000_000)
    parser.add_argument("--standard", action="store_true", help="run the Metal mixed-scene fixture")
    parser.add_argument("--standard-faces", type=int, default=1_000_000)
    parser.add_argument("--standard-gaussians", type=int, default=1_000_000)
    parser.add_argument("--r6-samples", type=int, default=0)
    parser.add_argument("--fixture", choices=("duplicate", "grid"), default="duplicate")
    parser.add_argument("--samples", type=int, default=100)
    parser.add_argument("--warmup", type=int, default=10)
    parser.add_argument(
        "--self-test-rss", action="store_true", help="test deterministic RSS gate cases"
    )
    parser.add_argument("--corpus", type=Path, help="frozen ENERGON_M0_CORPUS_DIR")
    args = parser.parse_args()
    if args.self_test_rss:
        return self_test_rss()
    repo = Path(__file__).resolve().parents[2]
    out = args.out or Path(tempfile.mkdtemp(prefix="energon-m3-v3-"))
    out.mkdir(parents=True, exist_ok=True)
    profile = ["--release"] if args.release else []
    env = os.environ.copy()
    if args.corpus:
        env["ENERGON_M0_CORPUS_DIR"] = str(args.corpus.resolve())
    target_dir = Path(env.get("CARGO_TARGET_DIR", repo / "target"))
    if not target_dir.is_absolute():
        target_dir = (repo / target_dir).resolve()
    profile_dir = target_dir / ("release" if args.release else "debug")
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env["ENERGON_D5_BIN_DIR"] = str(profile_dir)
    env["M3_FACES"] = str(args.faces)
    env["M3_FIXTURE"] = args.fixture
    env["M3_SAMPLES"] = str(args.samples)
    env["M3_WARMUP"] = str(args.warmup)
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
        build_command = command[: command.index("--")] + ["--no-run"]
        build = subprocess.run(
            build_command,
            cwd=repo,
            env=env,
            text=True,
            capture_output=True,
        )
        (out / "build-stdout.log").write_text(build.stdout)
        (out / "build-stderr.log").write_text(build.stderr)
        if build.returncode:
            summary = {
                "command": " ".join(command),
                "build_command": " ".join(build_command),
                "build_exit": build.returncode,
                "profile": "release" if args.release else "debug",
                "raw_output": str(out),
                "parse_error": "standard fixture pre-build failed",
            }
            (out / "summary.json").write_text(
                json.dumps(summary, indent=2, sort_keys=True) + "\n"
            )
            print(json.dumps(summary, sort_keys=True))
            return build.returncode
        (
            code,
            output,
            elapsed,
            peak_rss,
            valid_samples,
            sampling_failures,
        ) = run_sampled(command, repo, out=out, env=env)
    else:
        command = [
            "cargo", "test", "-p", "energon-domain", *profile,
            "--test", "m3_v3_stress", "--offline", "--locked", "--",
            "--ignored", "--nocapture",
        ]
        code, output, elapsed = run(command, repo, out=out, env=env)
        peak_rss = 0
    match = re.search(
        r"faces=(?P<faces>\d+) fixture=(?P<fixture>\S+) "
        r"warmup_pairs=(?P<warmup>\d+) measured_pairs=(?P<samples>\d+) "
        r"undo_us_p50=(?P<undo_p50>[0-9.]+) undo_us_p95=(?P<undo_p95>[0-9.]+) "
        r"undo_us_max=(?P<undo_max>[0-9.]+) redo_us_p50=(?P<redo_p50>[0-9.]+) "
        r"redo_us_p95=(?P<redo_p95>[0-9.]+) redo_us_max=(?P<redo_max>[0-9.]+) "
        r"usage=\((?P<resident>\d+), (?P<reserved>\d+)\)",
        output,
    )
    summary = {
        "command": " ".join(command),
        "faces": args.faces,
        "fixture": args.fixture,
        "profile": "release" if args.release else "debug",
        "elapsed_s": elapsed,
        "exit": code,
        "raw_output": str(out),
        "peak_rss_bytes": peak_rss,
    }
    if args.standard:
        summary.update(
            {"build_command": " ".join(build_command), "build_exit": build.returncode}
        )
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
        summary["rss_valid_samples"] = valid_samples
        summary["rss_sampling_failures"] = sampling_failures
        sampling_error = validate_standard_sampling(
            peak_rss, valid_samples, sampling_failures
        )
        if sampling_error:
            summary["sampling_error"] = sampling_error
        elif peak_rss is not None:
            summary["rss_limit_bytes"] = RSS_LIMIT_BYTES
            summary["rss_limit_pass"] = True
        if code == 0 and (not match or (args.r6_samples and len(r6) != 2)):
            summary["parse_error"] = "standard fixture did not print all measurements"
            sampling_error = sampling_error or summary["parse_error"]
        (out / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
        print(json.dumps(summary, sort_keys=True))
        return code if code else (1 if sampling_error else 0)
    if match:
        summary.update({
            "fixture": match.group("fixture"),
            "warmup_pairs": int(match.group("warmup")),
            "measured_pairs": int(match.group("samples")),
            "undo_us_p50": float(match.group("undo_p50")),
            "undo_us_p95": float(match.group("undo_p95")),
            "undo_us_max": float(match.group("undo_max")),
            "redo_us_p50": float(match.group("redo_p50")),
            "redo_us_p95": float(match.group("redo_p95")),
            "redo_us_max": float(match.group("redo_max")),
            "resident_bytes": int(match.group("resident")),
            "reserved_bytes": int(match.group("reserved")),
            "undo_p95_pass": float(match.group("undo_p95")) < 5000.0,
            "redo_p95_pass": float(match.group("redo_p95")) < 5000.0,
        })
    else:
        summary["parse_error"] = "stress fixture did not print its measurement line"
    (out / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    print(json.dumps(summary, sort_keys=True))
    return code if code else (0 if match and summary["undo_p95_pass"] else 1)


if __name__ == "__main__":
    raise SystemExit(main())
