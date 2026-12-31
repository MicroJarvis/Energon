#!/usr/bin/env python3
"""Black-box negative controls for the M3-V4 report gate."""
from __future__ import annotations

import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("bench_m3_v4.py")
TASKS = ("M01", "M02", "M03", "M04", "G01", "G02", "G03", "G04", "X01", "X02")
MODES = ("per-tool", "json", "pipe")
ROUTES = ("cli", "mcp")
ENCODINGS = ("o200k_base", "cl100k_base")


def valid_report() -> dict:
    report = {"schema_version": "energon.m3.v4/1", "frozen_samples_per_task": 5,
              "frozen_repeats_per_sample": 2, "modes": list(MODES), "routes": list(ROUTES),
              "tasks": {}, "metrics": {}, "summary": {"records": 0, "total_samples": 0,
              "retries": 0, "failed_records": 0, "tasks": 10}, "toolchain": {}}
    records_total = 0
    for task in TASKS:
        rows = []
        for sample in range(1, 6):
            for repeat in range(2):
                for mode in MODES:
                    for route in ROUTES:
                        if route == "mcp":
                            request_wire = '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inspect","arguments":{}}}'
                            response_wire = '{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"ok"}],"structuredContent":{"ok":true}}}'
                        else:
                            request_wire = '{"session":"m3-v4","tool":"inspect","args":{}}'
                            response_wire = '{"ok":true}'
                        rows.append({"task": task, "sample": sample, "repeat": repeat, "asset": f"{task}-{sample}.ply",
                                     "mode": mode, "route": route, "attempts": [{
                                         "attempt": 1, "ok": True, "elapsed_ms": 1.0,
                                         "requests": [request_wire], "responses": [response_wire], "receipts": [{"ok": True}],
                                         "tokens": {"o200k_base": 100, "cl100k_base": 110},
                                         "tokens_with_initialization": {"o200k_base": 130, "cl100k_base": 140},
                                         "line_tokens": {"o200k_base": [50, 50], "cl100k_base": [55, 55]},
                                         "failure_reason": None}], "retry_count": 0, "first_success": True,
                                     "success": True, "elapsed_ms": 1.0,
                                     "tokens": {"o200k_base": 100, "cl100k_base": 110},
                                     "tokens_with_initialization": {"o200k_base": 130, "cl100k_base": 140}})
        report["tasks"][task] = {"samples": 5, "records": rows}
        records_total += len(rows)
    report["summary"]["records"] = records_total
    report["summary"]["total_samples"] = records_total
    for encoding in ENCODINGS:
        report["metrics"][encoding] = {task: {"first_success_rate": 1.0, "observations": 60} for task in TASKS}
        base = 100 if encoding == "o200k_base" else 110
        initialized = 130 if encoding == "o200k_base" else 140
        report["metrics"][encoding].update({"equal_weighted_first_success_rate": 1.0,
                                             "ordinary_p95_tokens": base,
                                             "ordinary_p95_tokens_with_initialization": initialized,
                                             "ordinary_mode_p95_tokens": {mode: base for mode in MODES},
                                             "ordinary_mode_p95_tokens_with_initialization": {mode: initialized for mode in MODES},
                                             "ordinary_mode_savings_vs_per_tool": {mode: 0.0 for mode in MODES},
                                             "diagnostic_p95_tokens": base,
                                             "diagnostic_p95_tokens_with_initialization": initialized,
                                             "diagnostic_mode_p95_tokens": {mode: base for mode in MODES},
                                             "diagnostic_mode_p95_tokens_with_initialization": {mode: initialized for mode in MODES},
                                             "diagnostic_mode_savings_vs_per_tool": {mode: 0.0 for mode in MODES}})
    return report


def check(report: dict) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "report.json"
        path.write_text(json.dumps(report), encoding="utf-8")
        return subprocess.run([sys.executable, str(SCRIPT), "--validate-report", str(path)],
                              text=True, capture_output=True, check=False)


class BenchM3V4NegativeControls(unittest.TestCase):
    def assert_rejected(self, report: dict) -> None:
        result = check(report)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("PASS", result.stdout + result.stderr)

    def test_equal_weighted_rate_below_threshold(self) -> None:
        report = valid_report()
        for encoding in ENCODINGS:
            report["metrics"][encoding]["equal_weighted_first_success_rate"] = 0.94
        self.assert_rejected(report)

    def test_single_task_rate_below_threshold(self) -> None:
        report = valid_report()
        for encoding in ENCODINGS:
            report["metrics"][encoding]["M04"]["first_success_rate"] = 0.89
        self.assert_rejected(report)

    def test_ordinary_p95_over_threshold(self) -> None:
        report = valid_report()
        for encoding in ENCODINGS:
            report["metrics"][encoding]["ordinary_p95_tokens"] = 3501
        self.assert_rejected(report)

    def test_initialized_ordinary_p95_over_threshold(self) -> None:
        report = valid_report()
        for encoding in ENCODINGS:
            report["metrics"][encoding]["ordinary_p95_tokens_with_initialization"] = 3501
        self.assert_rejected(report)

    def test_missing_mode_is_rejected(self) -> None:
        report = valid_report()
        report["tasks"]["M01"]["records"] = [row for row in report["tasks"]["M01"]["records"] if row["mode"] != "pipe"]
        self.assert_rejected(report)

    def test_missing_task_is_rejected(self) -> None:
        report = valid_report()
        del report["tasks"]["X01"]
        self.assert_rejected(report)

    def test_insufficient_samples_is_rejected(self) -> None:
        report = valid_report()
        report["tasks"]["G04"]["samples"] = 4
        self.assert_rejected(report)

    def test_retry_and_failure_tampering_is_rejected(self) -> None:
        report = valid_report()
        row = report["tasks"]["M03"]["records"][0]
        row["retry_count"] = 1
        self.assert_rejected(report)

    def test_attempt_token_tampering_is_rejected(self) -> None:
        report = valid_report()
        row = report["tasks"]["M03"]["records"][0]
        row["attempts"][0]["tokens"]["o200k_base"] = 999
        self.assert_rejected(report)

    def test_diagnostic_p95_over_threshold(self) -> None:
        report = valid_report()
        for encoding in ENCODINGS:
            report["metrics"][encoding]["diagnostic_p95_tokens_with_initialization"] = 6001
        self.assert_rejected(report)

    def test_mcp_wire_format_is_rejected(self) -> None:
        report = valid_report()
        row = next(row for row in report["tasks"]["X02"]["records"] if row["route"] == "mcp")
        row["attempts"][0]["responses"] = ['{"ok":true}']
        self.assert_rejected(report)

    def test_repository_output_directory_is_rejected(self) -> None:
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--corpus", ".", "--output", str(SCRIPT.parent / "v4-output")],
            text=True, capture_output=True, check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("PASS", result.stdout + result.stderr)

    def test_successful_report_is_accepted(self) -> None:
        result = check(valid_report())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS", result.stdout)


if __name__ == "__main__":
    unittest.main()
