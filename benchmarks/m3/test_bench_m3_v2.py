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


def write_fake_binaries(directory: Path, mode: str) -> None:
    source = f'''#!/usr/bin/env python3
import json, subprocess, sys, time
mode = {mode!r}
if len(sys.argv) > 1 and sys.argv[1] == "--self-check":
    if mode == "metal":
        sys.stderr.write("Metal.framework\\n")
    print("ok")
    raise SystemExit(0)
if mode == "slow":
    time.sleep(0.040)
if mode == "metal":
    subprocess.run(["energon-gpu", "probe-marker"], check=False)
    sys.stderr.write("Metal.framework\\n")
for line in sys.stdin:
    request = json.loads(line)
    if request.get("method") == "notifications/initialized":
        continue
    if request.get("jsonrpc") == "2.0":
        method = request.get("method")
        if method == "initialize":
            response = {{"jsonrpc":"2.0", "id":request["id"], "result":{{"protocolVersion":"x"}}}}
        elif method == "tools/list":
            response = {{"jsonrpc":"2.0", "id":request["id"], "result":{{"tools":[]}}}}
        else:
            response = {{"jsonrpc":"2.0", "id":request["id"], "result":{{"isError":False}}}}
    elif request.get("tool") == "inspect":
        response = {{"ok":True, "topic":"core"}}
    else:
        response = {{"ok":True, "scene":"committed"}}
    print(json.dumps(response), flush=True)
'''
    for name in ("energon", "energon-mcp", "energon-gpu"):
        path = directory / name
        path.write_text(source, encoding="utf-8")
        path.chmod(0o755)


def run_fake(tmp_path: Path, mode: str) -> subprocess.CompletedProcess[str]:
    bin_dir = tmp_path / mode
    bin_dir.mkdir()
    write_fake_binaries(bin_dir, mode)
    environment = os.environ.copy()
    environment["PATH"] = f"{bin_dir}{os.pathsep}{environment.get('PATH', '')}"
    command = [
        sys.executable,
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
        with tempfile.TemporaryDirectory(prefix="energon-m3-negative-") as name:
            return run_fake(Path(name), mode)

    def test_over_limit_delay_fails_without_pass(self) -> None:
        result = self.run_mode("slow")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("PASS", result.stdout)
        self.assertIn("exceeds", result.stderr)

    def test_gpu_or_metal_probe_fails_without_pass(self) -> None:
        result = self.run_mode("metal")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("PASS", result.stdout)
        self.assertTrue("GPU" in result.stderr or "Metal" in result.stderr)

    def test_percentile_is_nearest_rank(self) -> None:
        module = load_module()
        self.assertEqual(module.percentile([1.0, 2.0, 3.0, 4.0], 0.95), 4.0)


if __name__ == "__main__":
    unittest.main()
