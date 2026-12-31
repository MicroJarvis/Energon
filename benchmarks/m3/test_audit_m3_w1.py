#!/usr/bin/env python3
"""Negative controls for the independent M3-W1 manifest validator."""
from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("audit_m3_w1_target", HERE / "audit_m3_w1.py")
assert SPEC is not None and SPEC.loader is not None
AUDIT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(AUDIT)


def valid_manifest() -> dict:
    sample = [{"path": "sample.bin", "sha256": "a" * 64, "bytes": 3}]
    binding = AUDIT.make_binding("a" * 40, "b" * 40, "c" * 40,
                                 {"rustc": "rustc 1.99.0", "cargo": "cargo 1.99.0"},
                                 {"system": "Darwin", "machine": "arm64"},
                                 AUDIT.sample_manifest_digest(sample))
    matrices = AUDIT.default_items(binding)
    for rows in matrices.values():
        for row in rows:
            row["status"] = "PASS"
            row["blocking_count"] = 0
            row["command"] = ["true"]
            row["evidence"] = [{"path": "evidence.json", "sha256": "d" * 64}]
    return {"schema": AUDIT.SCHEMA, **binding, "sample_manifest": sample,
            "rounds": 5, "matrices": matrices, "blocking_count": 0, "status": "PASS"}


class AuditM3W1Tests(unittest.TestCase):
    def assert_rejected(self, manifest: dict) -> None:
        with self.assertRaises(AUDIT.AuditError):
            AUDIT.validate_manifest(manifest)

    def test_complete_manifest_is_accepted(self) -> None:
        AUDIT.validate_manifest(valid_manifest())

    def test_missing_matrix_item_is_rejected(self) -> None:
        manifest = valid_manifest()
        manifest["matrices"]["protocol"].pop()
        self.assert_rejected(manifest)

    def test_unknown_matrix_item_is_rejected(self) -> None:
        manifest = valid_manifest()
        manifest["matrices"]["quality"][0]["id"] = "invented"
        self.assert_rejected(manifest)

    def test_binding_drift_is_rejected(self) -> None:
        manifest = valid_manifest()
        manifest["matrices"]["benchmarks"][0]["tree_sha"] = "d" * 40
        self.assert_rejected(manifest)

    def test_toolchain_drift_is_rejected(self) -> None:
        manifest = valid_manifest()
        manifest["matrices"]["recovery"][0]["toolchain"]["rustc"] = "different"
        self.assert_rejected(manifest)

    def test_sample_hash_drift_is_rejected(self) -> None:
        manifest = valid_manifest()
        manifest["sample_manifest"][0]["sha256"] = "e" * 64
        self.assert_rejected(manifest)

    def test_top_level_blocking_count_cannot_hide_failure(self) -> None:
        manifest = valid_manifest()
        manifest["matrices"]["protocol"][0]["status"] = "FAIL"
        manifest["matrices"]["protocol"][0]["blocking_count"] = 1
        self.assert_rejected(manifest)

    def test_non_pass_without_blocker_is_rejected(self) -> None:
        manifest = valid_manifest()
        manifest["matrices"]["protocol"][0]["status"] = "BLOCKED"
        self.assert_rejected(manifest)

    def test_pass_with_blocker_is_rejected(self) -> None:
        manifest = valid_manifest()
        manifest["matrices"]["protocol"][0]["blocking_count"] = 1
        manifest["blocking_count"] = 1
        self.assert_rejected(manifest)

    def test_absolute_sample_path_is_rejected(self) -> None:
        manifest = valid_manifest()
        manifest["sample_manifest"][0]["path"] = "/outside/sample.bin"
        self.assert_rejected(manifest)

    def test_only_exactly_five_rounds_are_accepted_by_runner(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaises(AUDIT.AuditError):
                AUDIT.build_manifest(out=Path(directory) / "out", rounds=4)

    def test_runner_executes_five_rounds_and_validates(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            corpus = root / "corpus"
            corpus.mkdir()
            (corpus / "sample.bin").write_bytes(b"abc")
            out = root / "out"
            commands = {item_id: ["true"] for checks in AUDIT.CHECKS.values()
                        for item_id, _ in checks}
            manifest = AUDIT.build_manifest(commands=commands, corpus=corpus, out=out)
            AUDIT.validate_manifest(manifest, evidence_root=out)
            logs = sorted(out.glob("*-round-*.json"))
            self.assertEqual(len(logs), 5 * sum(len(items) for items in AUDIT.CHECKS.values()))
            self.assertEqual(manifest["status"], "PASS")

    def test_runner_with_missing_commands_fails_without_pass(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            result = subprocess.run([sys.executable, str(HERE / "audit_m3_w1.py"),
                                     "--out", str(Path(directory) / "out")],
                                    text=True, capture_output=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("PASS", result.stdout + result.stderr)

    def test_manifest_cli_accepts_valid_manifest_with_evidence(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = valid_manifest()
            evidence = root / "evidence.json"
            evidence.write_text("evidence\n", encoding="utf-8")
            evidence_row = [{"path": evidence.name, "sha256": AUDIT.sha256_file(evidence)}]
            for rows in manifest["matrices"].values():
                for row in rows:
                    row["evidence"] = evidence_row
            path = root / "manifest.json"
            path.write_text(json.dumps(manifest), encoding="utf-8")
            result = subprocess.run([sys.executable, str(HERE / "audit_m3_w1.py"),
                                     "--manifest", str(path)],
                                    text=True, capture_output=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("PASS", result.stdout)

    def test_manifest_cli_rejects_tampered_evidence(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = valid_manifest()
            evidence = root / "evidence.json"
            evidence.write_text("original\n", encoding="utf-8")
            evidence_row = [{"path": evidence.name, "sha256": AUDIT.sha256_file(evidence)}]
            for rows in manifest["matrices"].values():
                for row in rows:
                    row["evidence"] = evidence_row
            evidence.write_text("tampered\n", encoding="utf-8")
            path = root / "manifest.json"
            path.write_text(json.dumps(manifest), encoding="utf-8")
            result = subprocess.run([sys.executable, str(HERE / "audit_m3_w1.py"),
                                     "--manifest", str(path)],
                                    text=True, capture_output=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("PASS", result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
