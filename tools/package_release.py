#!/usr/bin/env python3
"""Build and package the Energon v1.0.1 Release bundle.

All build and package output is written below the external ``--out`` directory.
The source checkout is used only as read-only input, except for Git's own
metadata reads and Cargo's normal cache access.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from typing import Iterable


ROOT = Path(__file__).resolve().parents[1]
PACKAGE_VERSION = "1.0.1"
VERSION = f"v{PACKAGE_VERSION}"
SCOPES = ("energon-cli", "energon-mcp", "energon-gpu", "workspace")
CORE_BINARIES = ("energon", "energon-mcp")
FULL_BINARIES = CORE_BINARIES + ("energon-gpu",)
CORE_LIMIT_BYTES = 15 * 1024 * 1024


class PackageError(RuntimeError):
    """A packaging precondition or validation failure."""


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def is_within(path: Path, parent: Path) -> bool:
    try:
        path.relative_to(parent)
    except ValueError:
        return False
    return True


def external_path(value: Path, label: str) -> Path:
    resolved = value.expanduser().resolve()
    if is_within(resolved, ROOT.resolve()):
        raise PackageError(f"{label} must be outside the repository: {resolved}")
    return resolved


def run_checked(command: list[str], *, cwd: Path = ROOT, env: dict[str, str] | None = None) -> str:
    process = subprocess.run(command, cwd=cwd, env=env, text=True,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if process.returncode:
        detail = process.stderr.strip() or process.stdout.strip()
        raise PackageError(f"command failed ({process.returncode}): {' '.join(command)}\n{detail}")
    return process.stdout


def git_value(*args: str) -> str:
    return run_checked(["git", *args]).strip()


def verify_workspace_version() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    section = re.search(r"(?ms)^\[workspace\.package\]\s*(.*?)(?:^\[|\Z)", text)
    if section is None:
        raise PackageError("missing [workspace.package] section in Cargo.toml")
    match = re.search(r'^\s*version\s*=\s*"([^"]+)"', section.group(1), re.M)
    if match is None:
        raise PackageError("missing workspace package version in Cargo.toml")
    actual = match.group(1)
    if actual != PACKAGE_VERSION:
        raise PackageError(
            f"Cargo.toml workspace version {actual!r} does not match expected {PACKAGE_VERSION!r}"
        )
    return actual


def rust_metadata() -> dict[str, str]:
    output = run_checked(["rustc", "-Vv"])
    values: dict[str, str] = {}
    for line in output.splitlines():
        key, separator, value = line.partition(":")
        if separator:
            values[key.strip()] = value.strip()
    channel = ""
    toolchain = ROOT / "rust-toolchain.toml"
    if toolchain.is_file():
        match = re.search(r"^\s*channel\s*=\s*['\"]([^'\"]+)['\"]", toolchain.read_text())
        if match:
            channel = match.group(1)
    return {
        "channel": channel,
        "rustc_version": values.get("rustc", ""),
        "host": values.get("host", ""),
        "commit_hash": values.get("commit-hash", ""),
        "verbose": output.strip(),
    }


def find_license_file(selected: Path | None) -> Path:
    candidates = [selected] if selected else [ROOT / "LICENSE", ROOT / "benchmarks/m0/LICENSE"]
    for candidate in candidates:
        if candidate is not None and candidate.is_file() and not candidate.is_symlink():
            data = candidate.read_bytes()
            if data:
                return candidate
    names = ", ".join(str(path) for path in candidates if path is not None)
    raise PackageError(f"missing or empty license file, checked {names}")


def audit_reports(audit_dir: Path | None) -> dict[str, dict]:
    if audit_dir is not None:
        directory = audit_dir.expanduser().resolve()
        if not directory.is_dir():
            raise PackageError(f"license audit directory does not exist: {directory}")
    else:
        directory = Path(tempfile.mkdtemp(prefix="energon-license-audit-"))

    reports: dict[str, dict] = {}
    try:
        for scope in SCOPES:
            path = directory / f"{scope}.json"
            if audit_dir is None:
                output = run_checked([sys.executable, "-B", "tools/license_audit.py", scope])
                path.write_text(output, encoding="utf-8")
            if not path.is_file():
                raise PackageError(f"missing license audit report: {path}")
            try:
                report = json.loads(path.read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError) as exc:
                raise PackageError(f"invalid license audit report {path}: {exc}") from exc
            if report.get("target") != scope or report.get("passed") is not True:
                raise PackageError(f"license audit did not pass for {scope}")
            failures = [item for item in report.get("packages", []) + report.get("shaders", [])
                        if "error" in item]
            if failures:
                raise PackageError(f"license audit has failures for {scope}")
            reports[scope] = report
    finally:
        if audit_dir is None:
            shutil.rmtree(directory, ignore_errors=True)
    return reports


def third_party_notices(reports: dict[str, dict]) -> str:
    lines = [
        f"Energon {VERSION} third-party attribution",
        "",
        "This inventory is generated from tools/license_audit.py. The selected",
        "license expression for every dependency is recorded in the JSON reports",
        "in this directory. Internal Energon workspace members are identified as",
        "private source and are covered by the bundled project LICENSE.",
        "",
    ]
    seen: set[tuple[str, str, str, str]] = set()
    for scope in SCOPES:
        lines.append(f"[{scope}]")
        for package in reports[scope].get("packages", []):
            selected = package.get("selected") or "private Energon source"
            item = (package.get("name", ""), package.get("version", ""),
                    package.get("source", ""), selected)
            if item in seen:
                continue
            seen.add(item)
            lines.append(f"- {item[0]} {item[1]} | {selected} | {item[2]}")
        for shader in reports[scope].get("shaders", []):
            selected = shader.get("selected") or "unknown"
            lines.append(f"- shader {shader.get('path', '')} | {selected} | "
                         f"{shader.get('source', '')}")
        lines.append("")
    return "\n".join(lines)


def package_readme(bundle: str) -> str:
    gpu_note = " The full bundle also installs `energon-gpu`." if bundle == "full" else ""
    return f"""# Energon {VERSION} ({bundle} bundle)

This is a Release-only package bound to the commit and tree recorded in
`VERSION.json`. The core bundle installs the CPU CLI and MCP entry points.{gpu_note}

## Install

Run `./install.sh /path/to/prefix`, then put `/path/to/prefix/bin` on `PATH`.
The installer verifies `SHA256SUMS` before it writes any files. Run
`./uninstall.sh /path/to/prefix` to remove the installed release.

## Usage summary

`energon` reads JSONL requests and supports `inspect`, `eval`, `tx`, and
`output`. `energon-mcp` serves the same tools over JSON-RPC 2.0 stdio. The
usual flow loads a mesh, performs a transaction, checks history with undo and
redo, runs diagnostics, and exports a verified result. See `docs/usage.md` for
the full empty-directory walkthrough and `docs/migration.md` for discovery,
receipt fields, retries, and error recovery.

## Release checks

`energon --version`, `energon-mcp --version`, `energon --self-check`,
`energon-mcp --self-check`, and the GPU self-check do not require a project
checkout. `VERSION.json` contains the exact commit, tree, toolchain, platform,
binary hashes, and reproducibility command template.
"""


def reproduction_metadata(bundle: str, binaries: dict[str, dict], toolchain: dict[str, str]) -> dict:
    commit = git_value("rev-parse", "HEAD")
    tree = git_value("rev-parse", "HEAD^{tree}")
    parents = git_value("show", "-s", "--format=%P", "HEAD").split()
    commit_epoch = git_value("show", "-s", "--format=%ct", "HEAD")
    return {
        "schema": 1,
        "version": VERSION,
        "package_version": PACKAGE_VERSION,
        "bundle": bundle,
        "profile": "release",
        "commit_sha": commit,
        "tree_sha": tree,
        "parent_shas": parents,
        "commit_epoch": int(commit_epoch),
        "toolchain": toolchain,
        "target_platform": {
            "os": platform.system(),
            "release": platform.release(),
            "machine": platform.machine(),
            "python": platform.python_version(),
        },
        "binaries": binaries,
        "core_binary_size_bytes": sum(item["size_bytes"] for name, item in binaries.items()
                                       if name in CORE_BINARIES),
        "reproduction": {
            "command_template": "python3 -B tools/package_release.py --out <external-out> "
                                "--target-dir <external-cargo-target>",
            "build_command": "cargo build --locked --offline --release "
                             "-p energon-cli -p energon-mcp -p energon-gpu",
            "license_command_template": "for scope in energon-cli energon-mcp energon-gpu workspace; "
                                        "do python3 -B tools/license_audit.py $scope; done",
            "sha256_command": "shasum -a 256 -c SHA256SUMS",
        },
    }


def write_install_scripts(directory: Path, bundle: str, binary_names: tuple[str, ...]) -> None:
    quoted_names = " ".join(binary_names)
    data_rel = f"share/energon/{VERSION}/{bundle}"
    install = f"""#!/bin/sh
set -eu
package_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
prefix=${{1:-${{PREFIX:-$HOME/.local}}}}
if command -v shasum >/dev/null 2>&1; then
    (cd "$package_dir" && shasum -a 256 -c SHA256SUMS)
elif command -v sha256sum >/dev/null 2>&1; then
    (cd "$package_dir" && sha256sum -c SHA256SUMS)
else
    echo 'Energon install requires shasum or sha256sum' >&2
    exit 1
fi
mkdir -p "$prefix/bin" "$prefix/{data_rel}"
for binary in {quoted_names}; do
    install -m 755 "$package_dir/bin/$binary" "$prefix/bin/$binary"
done
cp -R "$package_dir"/. "$prefix/{data_rel}/"
printf '%s\\n' "Installed Energon {VERSION} ({bundle}) into $prefix"
"""
    uninstall = f"""#!/bin/sh
set -eu
prefix=${{1:-${{PREFIX:-$HOME/.local}}}}
for binary in {quoted_names}; do
    rm -f "$prefix/bin/$binary"
done
rm -rf "$prefix/{data_rel}"
rmdir "$prefix/share/energon/{VERSION}" 2>/dev/null || :
rmdir "$prefix/share/energon" 2>/dev/null || :
rmdir "$prefix/share" 2>/dev/null || :
rmdir "$prefix/bin" 2>/dev/null || :
printf '%s\\n' "Uninstalled Energon {VERSION} ({bundle}) from $prefix"
"""
    for name, content in (("install.sh", install), ("uninstall.sh", uninstall)):
        path = directory / name
        path.write_text(content, encoding="utf-8")
        path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def all_files(directory: Path) -> Iterable[Path]:
    return sorted((path for path in directory.rglob("*") if path.is_file()),
                  key=lambda path: path.relative_to(directory).as_posix())


def write_sha_sums(directory: Path) -> None:
    checksum = directory / "SHA256SUMS"
    rows = [f"{sha256(path)}  {path.relative_to(directory).as_posix()}"
            for path in all_files(directory) if path.name != "SHA256SUMS"
            and path.name not in {"install.sh", "uninstall.sh"}]
    checksum.write_text("\n".join(rows) + "\n", encoding="utf-8")


def deterministic_tar(source: Path, destination: Path, epoch: int) -> None:
    with destination.open("wb") as output:
        with gzip.GzipFile(fileobj=output, mode="wb", filename="", mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as archive:
                members = [source] + sorted(source.rglob("*"), key=lambda path: path.as_posix())
                for path in members:
                    relative = path.relative_to(source.parent)
                    info = archive.gettarinfo(str(path), arcname=str(relative))
                    info.uid = 0
                    info.gid = 0
                    info.uname = ""
                    info.gname = ""
                    info.mtime = epoch
                    if path.is_file():
                        with path.open("rb") as stream:
                            archive.addfile(info, stream)
                    else:
                        archive.addfile(info)


def binary_inventory(bin_dir: Path, names: tuple[str, ...]) -> dict[str, dict]:
    inventory: dict[str, dict] = {}
    for name in names:
        path = bin_dir / name
        if not path.is_file() or path.is_symlink():
            raise PackageError(f"missing regular Release binary: {path}")
        mode = path.stat().st_mode
        if not mode & stat.S_IXUSR:
            raise PackageError(f"binary is not executable: {path}")
        inventory[name] = {"sha256": sha256(path), "size_bytes": path.stat().st_size}
    core_size = sum(inventory[name]["size_bytes"] for name in CORE_BINARIES)
    if core_size > CORE_LIMIT_BYTES:
        raise PackageError(f"core binaries exceed 15 MiB: {core_size} bytes")
    for name in names:
        path = bin_dir / name
        expected = f"{name} {PACKAGE_VERSION}"
        actual = run_checked([str(path), "--version"]).strip()
        if actual != expected:
            raise PackageError(
                f"{name} --version mismatch: expected {expected!r}, got {actual!r}"
            )
    return inventory


def assemble_bundle(out: Path, bin_dir: Path, bundle: str, reports: dict[str, dict],
                    license_file: Path, toolchain: dict[str, str]) -> tuple[Path, Path]:
    names = CORE_BINARIES if bundle == "core" else FULL_BINARIES
    inventory = binary_inventory(bin_dir, names)
    package_name = f"energon-{VERSION}-{bundle}"
    package = out / package_name
    archive = out / f"{package_name}.tar.gz"
    shutil.rmtree(package, ignore_errors=True)
    archive.unlink(missing_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{package_name}-", dir=out))
    try:
        (staging / "bin").mkdir()
        (staging / "licenses").mkdir()
        (staging / "docs").mkdir()
        for name in names:
            target = staging / "bin" / name
            shutil.copy2(bin_dir / name, target)
            target.chmod(target.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        shutil.copyfile(license_file, staging / "LICENSE")
        (staging / "THIRD_PARTY_NOTICES.txt").write_text(
            third_party_notices(reports), encoding="utf-8")
        for scope in SCOPES:
            (staging / "licenses" / f"{scope}.json").write_text(
                json.dumps(reports[scope], ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                encoding="utf-8")
        shutil.copyfile(ROOT / "docs/07-usage.md", staging / "docs/usage.md")
        shutil.copyfile(ROOT / "docs/09-migration.md", staging / "docs/migration.md")
        (staging / "README.md").write_text(package_readme(bundle), encoding="utf-8")
        metadata = reproduction_metadata(bundle, inventory, toolchain)
        (staging / "VERSION.json").write_text(
            json.dumps(metadata, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
            encoding="utf-8")
        write_install_scripts(staging, bundle, names)
        write_sha_sums(staging)
        staging.rename(package)
        epoch = json.loads((package / "VERSION.json").read_text())["commit_epoch"]
        deterministic_tar(package, archive, epoch)
    finally:
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)
    return package, archive


def write_top_level_sums(out: Path, archives: list[Path]) -> Path:
    path = out / "SHA256SUMS"
    rows = [f"{sha256(archive)}  {archive.name}" for archive in sorted(archives)]
    path.write_text("\n".join(rows) + "\n", encoding="utf-8")
    return path


def build_or_select_bins(args: argparse.Namespace, out: Path, names: tuple[str, ...]) -> Path:
    if args.bin_dir:
        bin_dir = external_path(Path(args.bin_dir), "--bin-dir")
        if not bin_dir.is_dir():
            raise PackageError(f"--bin-dir does not exist: {bin_dir}")
        return bin_dir
    if args.target_dir:
        target_dir = external_path(Path(args.target_dir), "--target-dir")
    elif os.environ.get("CARGO_TARGET_DIR"):
        target_dir = external_path(Path(os.environ["CARGO_TARGET_DIR"]), "CARGO_TARGET_DIR")
    else:
        target_dir = Path(tempfile.mkdtemp(prefix="energon-release-target-"))
    target_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    packages = ["energon-cli", "energon-mcp"]
    if "energon-gpu" in names:
        packages.append("energon-gpu")
    run_checked(["cargo", "build", "--locked", "--offline", "--release",
                 *sum((["-p", package] for package in packages), [])], env=env)
    return target_dir / "release"


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path,
                        help="external output directory for package directories and archives")
    parser.add_argument("--target-dir", type=Path,
                        help="external Cargo target directory for the Release build")
    parser.add_argument("--bin-dir", type=Path,
                        help="external directory containing already-built Release binaries")
    parser.add_argument("--bundle", choices=("core", "full", "both"), default="both")
    parser.add_argument("--audit-dir", type=Path,
                        help="external directory containing four precomputed audit JSON reports")
    parser.add_argument("--license-file", type=Path,
                        help="license source, defaulting to LICENSE or benchmarks/m0/LICENSE")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])
    verify_workspace_version()
    out = external_path(args.out, "--out")
    out.mkdir(parents=True, exist_ok=True)
    if args.bin_dir and args.target_dir:
        raise PackageError("use either --bin-dir or --target-dir, not both")
    license_file = find_license_file(args.license_file)
    bundles = ("core", "full") if args.bundle == "both" else (args.bundle,)
    names = FULL_BINARIES if "full" in bundles else CORE_BINARIES
    reports = audit_reports(args.audit_dir)
    toolchain = rust_metadata()
    bin_dir = build_or_select_bins(args, out, names)
    packages: list[Path] = []
    archives: list[Path] = []
    for bundle in bundles:
        package, archive = assemble_bundle(out, bin_dir, bundle, reports, license_file, toolchain)
        packages.append(package)
        archives.append(archive)
        print(f"created {package}")
        print(f"created {archive} ({archive.stat().st_size} bytes, sha256 {sha256(archive)})")
    sums = write_top_level_sums(out, archives)
    print(f"created {sums}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (PackageError, OSError, subprocess.SubprocessError) as exc:
        print(f"package_release: {exc}", file=sys.stderr)
        raise SystemExit(2)
