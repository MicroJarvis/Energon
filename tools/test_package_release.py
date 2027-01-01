#!/usr/bin/env python3
"""Release-only integration and negative controls for package_release.py."""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools/package_release.py"
VERSION = "v1.0.0-rc1"


def clean_environment() -> dict[str, str]:
    return {key: value for key, value in os.environ.items()
            if not key.startswith("ENERGON_")}


def run(command: list[str], *, cwd: Path = ROOT, env: dict[str, str] | None = None,
        input_text: str | None = None, check: bool = True) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(command, cwd=cwd, env=env or clean_environment(), text=True,
                            input=input_text, capture_output=True)
    if check and result.returncode:
        raise AssertionError(f"command failed ({result.returncode}): {' '.join(command)}\n"
                             f"stdout={result.stdout}\nstderr={result.stderr}")
    return result


def files_under(path: Path) -> list[Path]:
    return [item for item in path.rglob("*") if item.is_file()]


def package_install(package: Path, prefix: Path) -> subprocess.CompletedProcess[str]:
    return run([str(package / "install.sh"), str(prefix)])


def package_uninstall(package: Path, prefix: Path) -> subprocess.CompletedProcess[str]:
    return run([str(package / "uninstall.sh"), str(prefix)])


class PackageReleaseTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.temp = tempfile.TemporaryDirectory(prefix="energon-package-test-")
        cls.root = Path(cls.temp.name)
        cls.out = cls.root / "out"
        cls.out.mkdir()
        command = [sys.executable, "-B", str(SCRIPT), "--out", str(cls.out)]
        supplied_bin_dir = os.environ.get("PACKAGE_RELEASE_BIN_DIR")
        if supplied_bin_dir:
            command.extend(["--bin-dir", supplied_bin_dir])
        else:
            command.extend(["--target-dir", str(cls.root / "cargo-target")])
        result = run(command)
        cls.core = cls.out / f"energon-{VERSION}-core"
        cls.full = cls.out / f"energon-{VERSION}-full"
        cls.asserted_paths = (cls.core, cls.full, cls.out / f"energon-{VERSION}-core.tar.gz",
                              cls.out / f"energon-{VERSION}-full.tar.gz", cls.out / "SHA256SUMS")
        for path in cls.asserted_paths:
            if not path.exists():
                raise AssertionError(f"packager did not create {path}\n{result.stdout}\n{result.stderr}")

    @classmethod
    def tearDownClass(cls) -> None:
        cls.temp.cleanup()

    def assert_checksum_file_passes(self, package: Path) -> None:
        result = run(["shasum", "-a", "256", "-c", "SHA256SUMS"], cwd=package)
        self.assertTrue(result.stdout.strip())

    def assert_prefix_has_binaries(self, prefix: Path, names: tuple[str, ...]) -> None:
        for name in names:
            path = prefix / "bin" / name
            self.assertTrue(path.is_file(), path)
            self.assertTrue(os.access(path, os.X_OK), path)

    def assert_prefix_empty_of_files(self, prefix: Path) -> None:
        self.assertEqual([], files_under(prefix), f"residual files under {prefix}")

    def test_core_and_full_checksum_files_and_top_level_archive_checksums(self) -> None:
        self.assert_checksum_file_passes(self.core)
        self.assert_checksum_file_passes(self.full)
        run(["shasum", "-a", "256", "-c", "SHA256SUMS"], cwd=self.out)
        for package, bundle in ((self.core, "core"), (self.full, "full")):
            metadata = package / "VERSION.json"
            self.assertEqual(VERSION, __import__("json").loads(metadata.read_text())["version"])
            self.assertEqual(bundle, __import__("json").loads(metadata.read_text())["bundle"])
            self.assertTrue((package / "LICENSE").stat().st_size > 0)
            self.assertTrue((package / "THIRD_PARTY_NOTICES.txt").stat().st_size > 0)
            self.assertEqual({"energon-cli", "energon-mcp", "energon-gpu", "workspace"},
                             {item.stem for item in (package / "licenses").glob("*.json")})

    def test_core_install_self_check_and_uninstall(self) -> None:
        prefix = self.root / "core-prefix"
        package_install(self.core, prefix)
        self.assert_prefix_has_binaries(prefix, ("energon", "energon-mcp"))
        self.assertEqual(0, run([str(prefix / "bin/energon"), "--self-check"]).returncode)
        self.assertEqual(0, run([str(prefix / "bin/energon-mcp"), "--self-check"]).returncode)
        package_uninstall(self.core, prefix)
        self.assert_prefix_empty_of_files(prefix)

    def test_full_install_self_gpu_check_end_to_end_and_uninstall(self) -> None:
        prefix = self.root / "full-prefix"
        package_install(self.full, prefix)
        self.assert_prefix_has_binaries(prefix, ("energon", "energon-mcp", "energon-gpu"))
        for name in ("energon", "energon-mcp", "energon-gpu"):
            self.assertEqual(0, run([str(prefix / "bin" / name), "--self-check"]).returncode)
        self.assertEqual(0, run([str(prefix / "bin/energon-gpu"), "--gpu-check"],
                                check=True).returncode)
        verify = run([sys.executable, "-B", "benchmarks/m3/verify_m3_w2_docs.py",
                      "--bin-dir", str(prefix / "bin")])
        self.assertIn("receipts", verify.stdout)
        package_uninstall(self.full, prefix)
        self.assert_prefix_empty_of_files(prefix)

    def test_uninstall_residual_files_are_detected(self) -> None:
        prefix = self.root / "residual-prefix"
        package_install(self.core, prefix)
        package_uninstall(self.core, prefix)
        self.assert_prefix_empty_of_files(prefix)
        residual = prefix / "unexpected-residual.txt"
        residual.write_text("negative control", encoding="utf-8")
        with self.assertRaises(AssertionError):
            self.assert_prefix_empty_of_files(prefix)
        residual.unlink()
        self.assert_prefix_empty_of_files(prefix)

    def test_checksum_tamper_refuses_install_without_writing_prefix(self) -> None:
        tampered = self.root / "tampered-core"
        shutil.copytree(self.core, tampered)
        with (tampered / "bin/energon").open("ab") as stream:
            stream.write(b"tamper")
        prefix = self.root / "tamper-prefix"
        result = run([str(tampered / "install.sh"), str(prefix)], check=False)
        self.assertNotEqual(0, result.returncode)
        self.assertEqual([], files_under(prefix) if prefix.exists() else [])

    def run_packaging_failure(self, extra: list[str]) -> subprocess.CompletedProcess[str]:
        return run([sys.executable, "-B", str(SCRIPT), "--out", str(self.root / "negative-out"),
                    "--bin-dir", str(self.core / "bin"), "--audit-dir", str(self.core / "licenses"),
                    "--bundle", "core", *extra], check=False)

    def test_missing_license_refuses_packaging(self) -> None:
        missing = self.root / "does-not-exist-LICENSE"
        result = self.run_packaging_failure(["--license-file", str(missing)])
        self.assertNotEqual(0, result.returncode)
        self.assertIn("license", result.stderr.lower())

    def test_core_binary_size_over_limit_refuses_packaging(self) -> None:
        bin_dir = self.root / "oversize-bin"
        bin_dir.mkdir()
        for name, size in (("energon", 15 * 1024 * 1024 + 1), ("energon-mcp", 1)):
            path = bin_dir / name
            with path.open("wb") as stream:
                stream.write(b"x" * size)
            path.chmod(0o755)
        result = run([sys.executable, "-B", str(SCRIPT), "--out", str(self.root / "size-out"),
                      "--bin-dir", str(bin_dir), "--audit-dir", str(self.core / "licenses"),
                      "--license-file", str(self.core / "LICENSE"), "--bundle", "core"], check=False)
        self.assertNotEqual(0, result.returncode)
        self.assertIn("15 MiB", result.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
