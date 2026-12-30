#!/usr/bin/env python3
"""Negative controls for the M3-V2 hard benchmark gates."""

from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("bench_m3_v2.py")


def load_module():
    spec = importlib.util.spec_from_file_location("bench_m3_v2", SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot import benchmark")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


FAKE_SOURCE = '''#!/usr/bin/env python3
import json
import os
import subprocess
import sys
import time

mode = __MODE__
binary_name = os.path.basename(sys.argv[0])

if len(sys.argv) > 1 and sys.argv[1] == "--self-check":
    if mode == "selfcheck-metal" and binary_name == "energon":
        sys.stderr.write("Metal.framework\\n")
    if mode == "gpu-marker" and binary_name == "energon":
        subprocess.run(["energon-gpu", "arbitrary-argument"], check=False)
    print("ok", flush=True)
    raise SystemExit(0)

for line in sys.stdin:
    request = json.loads(line)
    if mode == "cli-slow" and request.get("tool") == "eval":
        time.sleep(0.090)
    if mode == "mcp-slow" and request.get("method") == "tools/call":
        time.sleep(0.090)
    if request.get("method") == "notifications/initialized":
        continue
    if request.get("jsonrpc") == "2.0":
        method = request.get("method")
        if method == "initialize":
            response = {"jsonrpc": "2.0", "id": request["id"], "result": {"protocolVersion": "x"}}
        elif method == "tools/list":
            response = {"jsonrpc": "2.0", "id": request["id"], "result": {"tools": []}}
        else:
            response = {"jsonrpc": "2.0", "id": request["id"], "result": {"isError": False}}
    elif request.get("tool") == "inspect":
        response = {"ok": True, "topic": "core"}
    else:
        response = {"ok": True, "scene": "committed"}
    print(json.dumps(response), flush=True)
'''


def write_fake_binaries(directory: Path, mode: str) -> None:
    for name in ("energon", "energon-mcp", "energon-gpu"):
        path = directory / name
        path.write_text(FAKE_SOURCE.replace("__MODE__", repr(mode)), encoding="utf-8")
        if mode == "core-oversize" and name == "energon":
            with path.open("a", encoding="utf-8") as stream:
                stream.write("\n#" + ("x" * (15 * 1024 * 1024 + 1)) + "\n")
        path.chmod(0o755)


def run_fake(tmp_path: Path, mode: str) -> subprocess.CompletedProcess[str]:
    bin_dir = tmp_path / mode
    bin_dir.mkdir()
    write_fake_binaries(bin_dir, mode)
    environment = os.environ.copy()
    environment["PATH"] = f"{bin_dir}{os.pathsep}{environment.get('PATH', '')}"
    command = [
        sys.executable,
        "-B",
        str(SCRIPT),
        "--skip-build",
        "--bin-dir",
        str(bin_dir),
        "--runs",
        "2",
        "--hot-runs",
        "2",
        "--warmup",
        "0",
    ]
    return subprocess.run(command, capture_output=True, text=True, env=environment, check=False)


class BenchM3V2NegativeControls(unittest.TestCase):
    def run_mode(self, mode: str) -> subprocess.CompletedProcess[str]:
        before = {path.name for path in SCRIPT.parent.iterdir()}
        with tempfile.TemporaryDirectory(prefix="energon-m3-negative-") as name:
            result = run_fake(Path(name), mode)
        after = {path.name for path in SCRIPT.parent.iterdir()}
        self.assertEqual(after, before, "negative control left files in benchmarks/m3")
        return result

    def assert_failed_without_pass(self, result: subprocess.CompletedProcess[str]) -> None:
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("PASS", result.stdout)

    def test_self_check_metal_fails_without_pass(self) -> None:
        result = self.run_mode("selfcheck-metal")
        self.assert_failed_without_pass(result)
        self.assertIn("Metal", result.stderr)

    def test_self_check_gpu_marker_fails_without_metal(self) -> None:
        result = self.run_mode("gpu-marker")
        self.assert_failed_without_pass(result)
        self.assertIn("launched energon-gpu", result.stderr)
        self.assertNotIn("Metal", result.stderr)

    def test_core_package_over_limit_fails_without_pass(self) -> None:
        result = self.run_mode("core-oversize")
        self.assert_failed_without_pass(result)
        self.assertIn("core package", result.stderr)
        self.assertIn("exceeds", result.stderr)

    def test_cli_e2e_over_limit_fails_without_pass(self) -> None:
        result = self.run_mode("cli-slow")
        self.assert_failed_without_pass(result)
        self.assertIn("CLI business P95", result.stderr)
        self.assertIn("exceeds", result.stderr)

    def test_mcp_roundtrip_over_limit_fails_without_pass(self) -> None:
        result = self.run_mode("mcp-slow")
        self.assert_failed_without_pass(result)
        self.assertIn("MCP roundtrip P95", result.stderr)
        self.assertIn("exceeds", result.stderr)

    def test_probe_script_uses_fixed_marker_for_any_argument(self) -> None:
        module = load_module()
        with tempfile.TemporaryDirectory(prefix="energon-m3-probe-test-") as name:
            directory = Path(name)
            environment, marker = module.probe_environment(directory)
            subprocess.run(
                [str(directory / "energon-gpu"), "arbitrary", "arguments"],
                env=environment,
                check=True,
            )
            self.assertTrue(marker.exists())

    def test_percentile_is_nearest_rank(self) -> None:
        module = load_module()
        self.assertEqual(module.percentile([1.0, 2.0, 3.0, 4.0], 0.95), 4.0)


if __name__ == "__main__":
    unittest.main()
