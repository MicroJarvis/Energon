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
import json
import math
import os
from pathlib import Path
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


def discover_samples(corpus: Path) -> dict[str, list[Path]]:
    result: dict[str, list[Path]] = {}
    for task in TASKS:
        files = sorted(p for p in corpus.rglob("*") if p.is_file()
                       and p.name.startswith(task + "-") and p.suffix.lower() in {".ply", ".obj", ".glb", ".spz"})
        result[task] = files
    return result


def require_frozen_assets(corpus: Path) -> dict[str, list[Path]]:
    found = discover_samples(corpus)
    missing = [task for task, files in found.items() if len(files) < FROZEN_SAMPLES]
    if missing:
        details = ", ".join(f"{task}={len(found[task])}/{FROZEN_SAMPLES}" for task in missing)
        raise ValueError("frozen ten-task corpus is incomplete: " + details)
    return {task: files[:FROZEN_SAMPLES] for task, files in found.items()}


def route_wire(route: str, index: int, tool: str, args: dict[str, Any]) -> dict[str, Any]:
    if route == "mcp":
        return {"jsonrpc": "2.0", "id": index, "method": "tools/call",
                "params": {"session": "m3-v4", "name": tool, "arguments": args}}
    return {"session": "m3-v4", "tool": tool, "args": args}


def operation_args(asset: Path, task: str) -> list[tuple[str, dict[str, Any]]]:
    """Return the frozen task plan when an asset family is available.

    The five M0 families have their exact operation names here.  The other
    families are intentionally rejected until their frozen assets and plans
    are supplied, so a missing plan can never be counted as a success.
    """
    path = str(asset)
    if task == "G01":
        return [("eval", {"key": "load", "p": [{"op": "load", "args": [path, "gs", "world"]}]}),
                ("eval", {"key": "preview", "p": [{"op": "gs.floaters", "args": ["protected", 0.05]}]}),
                ("eval", {"key": "edit", "p": [{"op": "on", "args": ["g1", 1]}, {"op": "use", "args": ["s1"]},
                                                       {"op": "assert", "args": ["fraction", "<=", 0.05]},
                                                       {"op": "delete", "args": []}]}),]
    if task == "G02":
        return [("eval", {"key": "load", "p": [{"op": "load", "args": [path, "gs"]}]}),
                ("eval", {"key": "crop", "p": [{"op": "crop_world_box", "args": [-2, -2, -2, 2, 2, 2]}]})]
    if task == "G03":
        return [("eval", {"key": "edit", "p": [{"op": "load", "args": [path, "gs", "world"]},
                                                    {"op": "tint", "args": ["-1m", "1m", 1.1, 0.8]}]})]
    if task == "M03":
        return [("eval", {"key": "edit", "p": [{"op": "load", "args": [path, "mesh"]},
                                                    {"op": "mesh.clip_box", "args": [-1, -1, -1, 1, 1, 1]}]})]
    if task == "X02":
        mesh = asset.with_name(asset.stem + "-mesh.ply")
        if not mesh.is_file():
            raise ValueError(f"X02 mesh companion missing for {asset.name}")
        return [("eval", {"key": "load", "p": [{"op": "load", "args": [str(mesh), "mesh"]},
                                                    {"op": "load", "args": [path, "gs", "world"]}]}),
                ("output", {"key": "render", "kind": "render", "at": {"m1": 1, "g1": 1},
                             "q": {"mode": "flat", "tile": 384,
                                   "views": ["front", "right", "back", "left"]}})]
    raise ValueError(f"no frozen operation plan is available for {task}")


def make_calls(asset: Path, task: str, mode: str) -> list[tuple[str, dict[str, Any]]]:
    base = operation_args(asset, task)
    if mode == "per-tool":
        calls: list[tuple[str, dict[str, Any]]] = []
        for tool, args in base:
            if tool != "eval" or not isinstance(args.get("p"), list):
                calls.append((tool, args))
                continue
            for position, operation in enumerate(args["p"]):
                calls.append(("eval", {"key": f"{args['key']}-{position}", "p": [operation]}))
        return calls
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
    return body


def run_attempt(binary: Path, route: str, calls: list[tuple[str, dict[str, Any]]], work: Path) -> dict[str, Any]:
    started = time.perf_counter_ns()
    requests: list[str] = []
    responses: list[str] = []
    receipts: list[dict[str, Any]] = []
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
            request = compact(route_wire(route, index, tool, args))
            process.stdin.write(request + "\n")
            process.stdin.flush()
            response = process.stdout.readline().strip()
            if not response:
                raise RuntimeError("empty response")
            requests.append(request)
            responses.append(response)
            receipts.append(decode(route, response))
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
    init_lines = 2
    no_init_metrics = {encoding: values[init_lines:] for encoding, values in metrics.items()}
    ok = bool(receipts) and all(row.get("ok") is True for row in receipts)
    failure = None if ok else "; ".join(str(row.get("code", "receipt_failed")) for row in receipts if row.get("ok") is not True)
    return {"ok": ok, "elapsed_ms": round(elapsed_ms, 3), "requests": requests,
            "responses": responses, "receipts": receipts, "stderr": stderr,
            "tokens": {encoding: sum(values) for encoding, values in no_init_metrics.items()},
            "tokens_with_initialization": {encoding: sum(values) for encoding, values in metrics.items()},
            "line_tokens": metrics, "line_tokens_without_initialization": no_init_metrics,
            "failure_reason": failure}


def run_real(args: argparse.Namespace) -> dict[str, Any]:
    out = ensure_external_output(args.output)
    corpus = corpus_dir(args)
    assets = require_frozen_assets(corpus)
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
                    calls = make_calls(asset, task, mode)
                    attempts: list[dict[str, Any]] = []
                    for repeat in range(FROZEN_REPEATS):
                        sample_work = out / "work" / task / f"{sample_index:02d}" / mode / route / str(repeat)
                        sample_work.mkdir(parents=True, exist_ok=True)
                        attempt_rows: list[dict[str, Any]] = []
                        for attempt_number in range(1, args.max_retries + 2):
                            try:
                                row = run_attempt(required[route], route, calls, sample_work)
                            except Exception as exc:
                                row = {"ok": False, "elapsed_ms": None, "requests": [], "responses": [],
                                       "receipts": [], "tokens": {encoding: 0 for encoding in ENCODINGS},
                                       "tokens_with_initialization": {encoding: 0 for encoding in ENCODINGS},
                                       "line_tokens": {encoding: [] for encoding in ENCODINGS},
                                       "line_tokens_without_initialization": {encoding: [] for encoding in ENCODINGS},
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
        for row in records:
            if row["task"] not in ORDINARY_TASKS:
                continue
            ordinary_without.append(int(row["tokens"][encoding]))
            ordinary_with.append(int(row["tokens_with_initialization"][encoding]))
            by_mode[row["mode"]].append(int(row["tokens"][encoding]))
        metrics[encoding]["ordinary_p95_tokens"] = percentile(ordinary_without)
        metrics[encoding]["ordinary_p95_tokens_with_initialization"] = percentile(ordinary_with)
        metrics[encoding]["ordinary_mode_p95_tokens"] = {mode: percentile(values) for mode, values in by_mode.items()}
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
            if first is not None:
                if any(encoding not in first.get("tokens", {}) for encoding in ENCODINGS):
                    raise ValueError(f"token distribution missing for {task} {key}")
                for encoding in ENCODINGS:
                    expected_tokens = sum(int(attempt.get("tokens", {}).get(encoding, 0)) for attempt in attempts)
                    if int(row.get("tokens", {}).get(encoding, -1)) != expected_tokens:
                        raise ValueError(f"token total mismatch for {task} {key}")
                    expected_with_initialization = sum(
                        int(attempt.get("tokens_with_initialization", {}).get(encoding, 0))
                        for attempt in attempts
                    )
                    if int(row.get("tokens_with_initialization", {}).get(encoding, -1)) != expected_with_initialization:
                        raise ValueError(f"initialized token total mismatch for {task} {key}")
            for attempt in attempts:
                if not isinstance(attempt.get("failure_reason"), (str, type(None))):
                    raise ValueError(f"failure reason missing for {task} {key}")
                if not isinstance(attempt.get("requests"), list) or not isinstance(attempt.get("responses"), list):
                    raise ValueError(f"wire transcript missing for {task} {key}")
                if attempt.get("ok") is True and len(attempt["requests"]) != len(attempt["responses"]):
                    raise ValueError(f"wire transcript is incomplete for {task} {key}")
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
        if int(values.get("ordinary_p95_tokens", -1)) != percentile(ordinary):
            raise ValueError(f"ordinary P95 metric does not match records for {encoding}")
        if int(values.get("ordinary_p95_tokens_with_initialization", -1)) != percentile(ordinary_with):
            raise ValueError(f"initialized ordinary P95 metric does not match records for {encoding}")
        if values.get("ordinary_mode_p95_tokens") != mode_p95:
            raise ValueError(f"mode P95 metrics do not match records for {encoding}")
        equal = float(values.get("equal_weighted_first_success_rate", -1))
        if equal < 0.95:
            raise ValueError(f"equal-weighted first-success rate below 95 percent for {encoding}")
        for task in TASKS:
            if float(values.get(task, {}).get("first_success_rate", -1)) < 0.90:
                raise ValueError(f"single-task first-success rate below 90 percent for {task} {encoding}")
        if int(values.get("ordinary_p95_tokens", TOKEN_LIMIT + 1)) > TOKEN_LIMIT:
            raise ValueError(f"ordinary P95 exceeds token limit for {encoding}")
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
