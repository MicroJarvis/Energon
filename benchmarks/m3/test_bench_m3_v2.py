#!/usr/bin/env python3
"""Subprocess controls for the M3-V2 benchmark gates."""

from __future__ import annotations

import importlib.util
import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path


SCRIPT = Path(__file__).resolve().with_name("bench_m3_v2.py")


def load_module():
    spec = importlib.util.spec_from_file_location("bench_m3_v2", SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot import benchmark")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# Use shell builtins for the first packet. Interpreter startup should not
# consume the 30 ms budget before the intended negative control runs.
FAKE_SOURCE = r'''#!/bin/sh
set -eu
if [ "$#" -gt 0 ] && [ "$1" = --self-check ]; then
    case "$MODE:${0##*/}" in
        selfcheck-metal:energon|mcp-metal:energon-mcp|gpu-metal:energon-gpu)
            echo 'Metal.framework' >&2 ;;
        gpu-marker:energon) energon-gpu arbitrary-argument ;;
        sibling:energon|mcp-sibling:energon-mcp) "${0%/*}/energon-gpu" ;;
    esac
    echo 'ok device=uninitialized'
    exit 0
fi
while IFS= read -r line; do
    case "$line" in
        *'"method":"initialize"'*)
            echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}' ;;
        *'"method":"notifications/initialized"'*) continue ;;
        *'"method":"tools/list"'*)
            echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"inspect"}]}}' ;;
        *'"method":"tools/call"'*)
            if [ "$MODE" = mcp-slow ]; then sleep 0.100; fi
            printf '%s\n' "$INSPECT_REPLY" ;;
        *'"tool":"inspect"'*)
            if [ "$MODE" = first-slow ]; then sleep 0.040; fi
            echo '{"ok":true,"topic":"core"}' ;;
        *'"kind":"render"'*)
            "${0%/*}/energon-gpu" --render-mesh
            echo '{"ok":false,"code":"render_failed"}' ;;
        *'"tool":"eval"'*)
            if [ "$MODE" = cli-slow ]; then sleep 0.050; fi
            echo '{"ok":true,"scene":"committed"}' ;;
        *) exit 2 ;;
    esac
done
'''


def inspect_reply(mode: str) -> str:
    body = {"ok": True, "topic": "core", "session": "m3-v2", "rev": 0, "objects": []}
    block = {"type": "text", "text": "ok"}
    result = {"structuredContent": body, "content": [block]}
    reply = {"jsonrpc": "2.0", "id": 3, "result": result}
    if mode == "rpc-error":
        reply["error"] = {"code": -32603, "message": "failed"}
    elif mode in ("is-error", "explicit-false"):
        result["isError"] = mode == "is-error"
    elif mode == "missing-structured":
        del result["structuredContent"]
    elif mode == "empty-result":
        result.clear()
    elif mode == "bad-topic":
        body["topic"] = "history"
    elif mode == "bad-ok":
        body["ok"] = 1
    elif mode == "empty-content":
        result["content"] = []
    elif mode == "empty-text":
        block["text"] = ""
    elif mode == "bad-text":
        block["text"] = "failed"
    elif mode == "bad-text-prefix":
        block["text"] = "okay but failed"
    elif mode == "bad-text-long":
        block["text"] = "ok" + "x" * 10000
    elif mode == "scene-success":
        body["scene"] = "committed"
        block["text"] = "ok:committed"
    return json.dumps(reply)


def run_fake(tmp_path: Path, mode: str) -> subprocess.CompletedProcess[str]:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    for name in ("energon", "energon-mcp", "energon-gpu"):
        path = bin_dir / name
        path.write_text(FAKE_SOURCE, encoding="utf-8")
        if mode == "core-oversize" and name == "energon":
            with path.open("a") as stream:
                stream.write("\n#" + "x" * (15 * 1024 * 1024) + "\n")
        path.chmod(0o755)
    environment = dict(os.environ, MODE=mode, INSPECT_REPLY=inspect_reply(mode), TMPDIR=str(tmp_path))
    # Run the benchmark's real subprocess protocol checks while injecting only
    # deterministic test timing. This keeps the threshold tests independent of
    # host load without changing production timing or limits.
    command = [
        str(SCRIPT), "--skip-build", "--bin-dir", str(bin_dir),
        "--runs", "2", "--hot-runs", "2", "--warmup", "0",
    ]
    module = load_module()
    forced_ms = {
        "first-slow": 40.0,
        "cli-slow": 100.0,
        "mcp-slow": 100.0,
    }.get(mode, 1.0)
    stdout = io.StringIO()
    stderr = io.StringIO()

    def deterministic_elapsed(function):
        function()
        return forced_ms

    old_cwd = Path.cwd()
    os.chdir(tmp_path)
    try:
        with (
            mock.patch.object(module, "elapsed_ms", side_effect=deterministic_elapsed),
            mock.patch.object(sys, "argv", command),
            mock.patch.dict(os.environ, environment, clear=True),
            contextlib.redirect_stdout(stdout),
            contextlib.redirect_stderr(stderr),
        ):
            try:
                returncode = module.main()
            except (OSError, RuntimeError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
                print(f"bench_m3_v2.py: {error}", file=stderr)
                returncode = 1
    finally:
        os.chdir(old_cwd)
    return subprocess.CompletedProcess(command, returncode, stdout.getvalue(), stderr.getvalue())


class BenchM3V2NegativeControls(unittest.TestCase):
    def run_mode(self, mode: str) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory(prefix="energon-m3-negative-") as name:
            directory = Path(name)
            result = run_fake(directory, mode)
            self.assertEqual(list(directory.iterdir()), [directory / "bin"])
            return result

    def assert_rejected(self, mode: str, reason: str) -> None:
        result = self.run_mode(mode)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertNotIn("PASS", result.stdout + result.stderr)
        if mode.endswith("-slow"):
            limit = "30.000" if mode == "first-slow" else "75.000"
            self.assertRegex(result.stderr, rf"{reason} [0-9.]+ ms exceeds {limit} ms")
        else:
            self.assertIn(reason, result.stderr)
        if mode == "gpu-marker":
            self.assertNotIn("Metal", result.stderr)

    def test_compact_success_passes(self) -> None:
        result = self.run_mode("success")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines()[-1], "PASS")

    def test_self_check_metal_fails_without_pass(self) -> None:
        for mode, label in (("selfcheck-metal", "CLI"), ("mcp-metal", "MCP"), ("gpu-metal", "GPU")):
            with self.subTest(mode=mode):
                self.assert_rejected(mode, f"{label} self-check loaded a GPU or Metal library")

    def test_self_check_gpu_marker_fails_without_metal(self) -> None:
        self.assert_rejected("gpu-marker", "CLI self-check launched energon-gpu")

    def test_direct_sibling_launch_is_detected(self) -> None:
        self.assert_rejected("sibling", "CLI self-check launched energon-gpu")
        self.assert_rejected("mcp-sibling", "MCP self-check launched energon-gpu")

    def test_render_control_requires_sibling_hit(self) -> None:
        module = load_module()
        with tempfile.TemporaryDirectory() as name:
            source = Path(name) / "energon"
            source.write_text("#!/bin/sh\nexit 0\n")
            source.chmod(0o755)
            with self.assertRaisesRegex(RuntimeError, "render control missed sibling"):
                module.check_render_probe(source)

    def test_core_package_over_limit_fails_without_pass(self) -> None:
        self.assert_rejected("core-oversize", "bytes exceeds 15728640 bytes")

    def test_first_packet_over_limit_fails_without_pass(self) -> None:
        self.assert_rejected("first-slow", "CLI first packet P95")

    def test_cli_e2e_over_limit_fails_without_pass(self) -> None:
        self.assert_rejected("cli-slow", "CLI business P95")

    def test_mcp_roundtrip_over_limit_fails_without_pass(self) -> None:
        self.assert_rejected("mcp-slow", "MCP roundtrip P95")

    def test_mcp_is_error_fails_without_pass(self) -> None:
        self.assert_rejected("is-error", "MCP inspect success must omit isError")

    def test_mcp_missing_structured_content_fails_without_pass(self) -> None:
        self.assert_rejected("missing-structured", "MCP inspect structuredContent")

    def test_mcp_empty_result_fails_without_pass(self) -> None:
        self.assert_rejected("empty-result", "MCP inspect result is empty")

    def test_mcp_scene_content_matches_exactly(self) -> None:
        result = self.run_mode("scene-success")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines()[-1], "PASS")

    def test_mcp_fake_success_prefix_is_rejected(self) -> None:
        self.assert_rejected("bad-text-prefix", "must equal 'ok'")

    def test_mcp_fake_success_long_text_is_rejected(self) -> None:
        self.assert_rejected("bad-text-long", "must equal 'ok'")

    def test_mcp_malformed_receipts(self) -> None:
        for mode, reason in (
            ("rpc-error", "invalid JSON-RPC envelope"),
            ("explicit-false", "must omit isError"),
            ("bad-ok", "MCP inspect structuredContent"),
            ("bad-topic", "MCP inspect structuredContent"),
            ("empty-content", "must contain one text block"),
            ("empty-text", "must equal 'ok'"),
            ("bad-text", "must equal 'ok'"),
        ):
            with self.subTest(mode=mode):
                self.assert_rejected(mode, reason)

    def test_probe_script_uses_fixed_marker_for_any_argument(self) -> None:
        module = load_module()
        with tempfile.TemporaryDirectory(prefix="energon-m3-probe-test-") as name:
            directory = Path(name)
            environment, marker = module.probe_environment(directory)
            for args in ([], ["arbitrary", "arguments"]):
                subprocess.run(["energon-gpu", *args], cwd=directory, env=environment, check=True)
                self.assertTrue(marker.exists())
                marker.unlink()
                self.assertEqual(list(directory.iterdir()), [directory / "energon-gpu"])

    def test_staged_client_is_not_a_symlink(self) -> None:
        module = load_module()
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            source = directory / "energon"
            source.write_text(FAKE_SOURCE)
            source.chmod(0o755)
            sibling_dir = directory / "staged"
            sibling_dir.mkdir()
            staged = module.stage_client(source, sibling_dir)
            self.assertFalse(staged.is_symlink())
            self.assertEqual(staged.resolve().parent, sibling_dir.resolve())
            self.assertEqual(staged.read_bytes(), source.read_bytes())
            self.assertTrue(os.access(staged, os.X_OK))

    def test_percentile_is_nearest_rank(self) -> None:
        module = load_module()
        self.assertEqual(module.percentile([1.0, 2.0, 3.0, 4.0], 0.95), 4.0)


if __name__ == "__main__":
    unittest.main()
