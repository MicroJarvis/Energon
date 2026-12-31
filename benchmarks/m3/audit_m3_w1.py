#!/usr/bin/env python3
"""Independent, read-only M3-W1 evidence audit.

The audit consumes or produces a small JSON manifest.  It deliberately keeps
all generated files outside the checkout and validates the manifest before it
prints PASS.  The validator is useful to an independent reviewer because it
does not launch a benchmark and does not trust a summary field when detailed
records disagree with it.
"""
from __future__ import annotations

import argparse
import copy
import hashlib
import json
import os
from pathlib import Path
import platform
import shlex
import subprocess
import sys
import time
from typing import Any, Iterable, Mapping, Sequence

ROOT = Path(__file__).resolve().parents[2]
SCHEMA = "energon.m3.w1.audit/1"
HEX40 = set("0123456789abcdef")
HEX64 = set("0123456789abcdef")
MATRICES = ("protocol", "benchmarks", "recovery", "quality")

CHECKS: dict[str, tuple[tuple[str, str], ...]] = {
    "protocol": (
        ("protocol-judge", "protocol judge 57/57"),
        ("test-judge", "test_judge 14/14"),
        ("post-commit-debug", "post_commit debug 91/91"),
        ("post-commit-release", "post_commit release 91/91"),
    ),
    "benchmarks": (
        ("m3-v1", "M3-V1 replay"),
        ("m3-v1-five-of-five", "M3-V1 5/5"),
        ("m3-w2-docs", "M3-W2 docs PASS/8/8"),
        ("m0-corpus", "M0 corpus 42/42"),
        ("m2-u3", "M2-U3 PASS/18/18"),
        ("m3-v2", "M3-V2 19/19"),
        ("m3-v3", "M3-V3"),
        ("m3-v4", "M3-V4 16/16"),
    ),
    "recovery": (
        ("cold-history", "cold history 16/16"),
        ("cold-eof", "cold_eof"),
        ("version-bundle-directory-sync", "version_bundle/DirectorySync"),
        ("sigkill-recovery", "SIGKILL recovery"),
        ("bad-file-rejection", "bad file rejection and restore"),
    ),
    "quality": (
        ("fmt", "cargo fmt --check"),
        ("clippy", "cargo clippy"),
        ("cargo-tests-debug", "Debug include-ignored 974/974"),
        ("cargo-tests-release", "Release include-ignored 974/974"),
        ("license", "license audit 9/9"),
        ("self-check", "CLI/MCP/GPU self-check"),
        ("gpu-check", "GPU gpu-check"),
        ("mach-o", "Mach-O otool"),
    ),
}


class AuditError(ValueError):
    """A manifest or execution result cannot be accepted."""


def canonical(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True,
                      separators=(",", ":"), allow_nan=False)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _outside_root(path: Path, label: str) -> Path:
    value = path.expanduser().resolve()
    if value == ROOT or ROOT in value.parents:
        raise AuditError(f"{label} must be outside the repository")
    return value


def external_output(path: Path) -> Path:
    value = _outside_root(path, "output directory")
    if value.exists() and not value.is_dir():
        raise AuditError("output path is not a directory")
    if value.exists() and any(value.iterdir()):
        raise AuditError("output directory must be empty")
    value.mkdir(parents=True, exist_ok=True)
    return value


def external_input(path: Path, label: str) -> Path:
    value = _outside_root(path, label)
    if not value.exists() or not value.is_dir():
        raise AuditError(f"{label} is not a directory")
    return value


def file_manifest(root: Path) -> list[dict[str, str | int]]:
    """Return a deterministic, read-only manifest of regular corpus files."""
    rows: list[dict[str, str | int]] = []
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise AuditError(f"sample corpus contains symlink {path.name}")
        if not path.is_file():
            continue
        relative = path.relative_to(root).as_posix()
        rows.append({"path": relative, "sha256": sha256_file(path), "bytes": path.stat().st_size})
    return rows


def sample_manifest_digest(rows: Sequence[Mapping[str, Any]]) -> str:
    clean = [{"path": str(row["path"]), "sha256": str(row["sha256"]),
              "bytes": int(row["bytes"])} for row in rows]
    return sha256_bytes((canonical(clean) + "\n").encode("utf-8"))


def git_value(*args: str) -> str:
    result = subprocess.run(["git", *args], cwd=ROOT, text=True,
                            capture_output=True, check=True)
    return result.stdout.strip()


def host_metadata() -> tuple[dict[str, Any], dict[str, Any]]:
    rustc = subprocess.run(["rustc", "--version"], text=True, capture_output=True)
    cargo = subprocess.run(["cargo", "--version"], text=True, capture_output=True)
    toolchain = {
        "python": platform.python_version(),
        "rustc": rustc.stdout.strip() if rustc.returncode == 0 else "unavailable",
        "cargo": cargo.stdout.strip() if cargo.returncode == 0 else "unavailable",
    }
    device = {"system": platform.system(), "release": platform.release(),
              "machine": platform.machine(), "processor": platform.processor()}
    return toolchain, device


def make_binding(commit_sha: str, tree_sha: str, parent_sha: str,
                 toolchain: Mapping[str, Any], device: Mapping[str, Any],
                 sample_sha: str) -> dict[str, Any]:
    return {"commit_sha": commit_sha, "tree_sha": tree_sha, "parent_sha": parent_sha,
            "toolchain": copy.deepcopy(dict(toolchain)), "device": copy.deepcopy(dict(device)),
            "sample_manifest_sha256": sample_sha}


def default_items(binding: Mapping[str, Any]) -> dict[str, list[dict[str, Any]]]:
    return {
        matrix: [{"id": item_id, "label": label, "status": "BLOCKED",
                  "blocking_count": 1, "command": None, "evidence": [],
                  **copy.deepcopy(dict(binding))} for item_id, label in checks]
        for matrix, checks in CHECKS.items()
    }


def _valid_hex(value: Any, length: int) -> bool:
    return isinstance(value, str) and len(value) == length and set(value.lower()) <= HEX40 and value == value.lower()


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise AuditError(message)


def _binding_from(item: Mapping[str, Any]) -> dict[str, Any]:
    return {key: copy.deepcopy(item.get(key)) for key in
            ("commit_sha", "tree_sha", "parent_sha", "toolchain", "device", "sample_manifest_sha256")}


def _validate_evidence(row: Mapping[str, Any], base: Path | None = None) -> None:
    evidence = row.get("evidence", [])
    _require(isinstance(evidence, list), "evidence must be a list")
    if base is not None:
        base = base.resolve()
    for entry in evidence:
        _require(isinstance(entry, Mapping), "evidence entry must be an object")
        _require(isinstance(entry.get("path"), str), "evidence path must be text")
        _require(_valid_hex(entry.get("sha256"), 64), "evidence sha256 is invalid")
        if base is not None:
            path = (base / str(entry["path"])).resolve()
            _require(base == path or base in path.parents, "evidence escapes output directory")
            _require(path.is_file(), f"missing evidence file {entry['path']}")
            _require(sha256_file(path) == entry["sha256"], f"evidence hash mismatch {entry['path']}")


def validate_manifest(manifest: Mapping[str, Any], *, evidence_root: Path | None = None) -> None:
    """Validate all structural, binding and blocking invariants.

    ``AuditError`` is raised for every rejected manifest.  In particular, a
    nonzero blocker cannot be hidden by changing the top-level status.
    """
    _require(isinstance(manifest, Mapping), "manifest must be an object")
    _require(manifest.get("schema") == SCHEMA, "unsupported schema")
    _require(manifest.get("rounds") == 5, "M3-W1 requires five rounds")
    for key in ("commit_sha", "tree_sha", "parent_sha"):
        _require(_valid_hex(manifest.get(key), 40), f"invalid {key}")
    _require(_valid_hex(manifest.get("sample_manifest_sha256"), 64), "invalid sample manifest hash")
    _require(isinstance(manifest.get("toolchain"), Mapping), "toolchain must be an object")
    _require(isinstance(manifest.get("device"), Mapping), "device must be an object")
    samples = manifest.get("sample_manifest")
    _require(isinstance(samples, list), "sample_manifest must be a list")
    normalized_samples: list[dict[str, Any]] = []
    sample_paths: set[str] = set()
    for row in samples:
        _require(isinstance(row, Mapping), "sample manifest row must be an object")
        _require(isinstance(row.get("path"), str) and not Path(str(row["path"])).is_absolute(),
                 "sample path must be relative")
        _require(_valid_hex(row.get("sha256"), 64), "sample hash is invalid")
        _require(isinstance(row.get("bytes"), int) and row["bytes"] >= 0, "sample size is invalid")
        sample_path = str(row["path"])
        _require(sample_path not in sample_paths, "duplicate sample path")
        sample_paths.add(sample_path)
        normalized_samples.append({"path": sample_path, "sha256": str(row["sha256"]),
                                   "bytes": int(row["bytes"])})
    _require(normalized_samples == sorted(normalized_samples, key=lambda row: row["path"]),
             "sample manifest is not sorted")
    _require(sample_manifest_digest(normalized_samples) == manifest["sample_manifest_sha256"],
             "sample manifest hash mismatch")
    matrices = manifest.get("matrices")
    _require(isinstance(matrices, Mapping), "matrices must be an object")
    _require(set(matrices) == set(MATRICES), "the four required matrices are missing or altered")
    base_binding = make_binding(str(manifest["commit_sha"]), str(manifest["tree_sha"]),
                                str(manifest["parent_sha"]), manifest["toolchain"],
                                manifest["device"], str(manifest["sample_manifest_sha256"]))
    expected_ids = {matrix: {item_id for item_id, _ in CHECKS[matrix]} for matrix in MATRICES}
    total_blockers = 0
    for matrix in MATRICES:
        rows = matrices[matrix]
        _require(isinstance(rows, list) and rows, f"matrix {matrix} is empty")
        seen: set[str] = set()
        for row in rows:
            _require(isinstance(row, Mapping), f"matrix {matrix} row must be an object")
            item_id = row.get("id")
            _require(isinstance(item_id, str) and item_id in expected_ids[matrix],
                     f"unknown or missing item in {matrix}")
            _require(item_id not in seen, f"duplicate item {matrix}/{item_id}")
            seen.add(item_id)
            _require(_binding_from(row) == base_binding, f"binding drift in {matrix}/{item_id}")
            _require(row.get("status") in ("PASS", "FAIL", "BLOCKED"),
                     f"invalid status in {matrix}/{item_id}")
            blocker = row.get("blocking_count")
            _require(isinstance(blocker, int) and blocker >= 0,
                     f"invalid blocking count in {matrix}/{item_id}")
            _validate_evidence(row, evidence_root)
            if row["status"] != "PASS":
                _require(blocker > 0, f"non-PASS item has no blocker in {matrix}/{item_id}")
            else:
                _require(blocker == 0, f"PASS item has a blocker in {matrix}/{item_id}")
                _require(row.get("evidence"), f"PASS item has no evidence in {matrix}/{item_id}")
            total_blockers += blocker
        _require(seen == expected_ids[matrix], f"matrix {matrix} has missing items")
    _require(manifest.get("blocking_count") == total_blockers, "blocking_count does not match details")
    _require(manifest.get("status") == "PASS" if total_blockers == 0 else manifest.get("status") == "FAIL",
             "top-level status does not match blockers")
    _require(total_blockers == 0, f"audit contains {total_blockers} unresolved blockers")


def _run(argv: Sequence[str], *, cwd: Path, env: Mapping[str, str], log: Path) -> int:
    started = time.time()
    result = subprocess.run(list(argv), cwd=cwd, env=dict(env), text=True,
                            capture_output=True, check=False)
    payload = {"argv": list(argv), "returncode": result.returncode,
               "elapsed_seconds": round(time.time() - started, 3),
               "stdout": result.stdout, "stderr": result.stderr}
    log.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return result.returncode


def execute_checks(out: Path, *, binding: Mapping[str, Any], bin_dir: Path | None,
                   corpus: Path | None, commands: Mapping[str, Sequence[str]],
                   rounds: int) -> dict[str, list[dict[str, Any]]]:
    env = os.environ.copy()
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    if bin_dir is not None:
        env["ENERGON_D5_BIN_DIR"] = str(bin_dir)
    if corpus is not None:
        env["ENERGON_M0_CORPUS_DIR"] = str(corpus)
    target = os.environ.get("CARGO_TARGET_DIR")
    if target:
        target_path = Path(target).expanduser().resolve()
        if target_path == ROOT or ROOT in target_path.parents:
            raise AuditError("CARGO_TARGET_DIR must be outside the repository")
        env["CARGO_TARGET_DIR"] = str(target_path)
    matrices = default_items(binding)
    for matrix, rows in matrices.items():
        for row in rows:
            argv = commands.get(row["id"])
            if argv is None:
                row["status"] = "BLOCKED"
                row["blocking_count"] = 1
                row["failure"] = "no command supplied for required gate"
                continue
            row["evidence"] = []
            codes: list[int] = []
            for round_number in range(1, rounds + 1):
                log = out / f"{matrix}-{row['id']}-round-{round_number}.json"
                code = _run(argv, cwd=ROOT, env=env, log=log)
                codes.append(code)
                row["evidence"].append({"path": log.name, "sha256": sha256_file(log)})
            row["status"] = "PASS" if all(code == 0 for code in codes) else "FAIL"
            row["blocking_count"] = 0 if row["status"] == "PASS" else 1
            row["command"] = list(argv)
    return matrices


def build_manifest(*, commands: Mapping[str, Sequence[str]] | None = None,
                   bin_dir: Path | None = None, corpus: Path | None = None,
                   out: Path, rounds: int = 5) -> dict[str, Any]:
    _require(rounds == 5, "M3-W1 requires exactly five rounds")
    out = external_output(out)
    if bin_dir is None and os.environ.get("ENERGON_D5_BIN_DIR"):
        bin_dir = Path(os.environ["ENERGON_D5_BIN_DIR"])
    if bin_dir is None and os.environ.get("CARGO_TARGET_DIR"):
        bin_dir = Path(os.environ["CARGO_TARGET_DIR"]).expanduser() / "release"
    if corpus is None and os.environ.get("ENERGON_M0_CORPUS_DIR"):
        corpus = Path(os.environ["ENERGON_M0_CORPUS_DIR"])
    if bin_dir is not None:
        bin_dir = external_input(bin_dir, "bin directory")
    if corpus is not None:
        corpus = external_input(corpus, "corpus directory")
    before_status = git_value("status", "--porcelain", "--untracked-files=all")
    toolchain, device = host_metadata()
    commit_sha = git_value("rev-parse", "HEAD")
    tree_sha = git_value("rev-parse", "HEAD^{tree}")
    parent_sha = git_value("rev-parse", "HEAD^")
    samples = file_manifest(corpus) if corpus else []
    sample_sha = sample_manifest_digest(samples)
    binding = make_binding(commit_sha, tree_sha, parent_sha, toolchain, device, sample_sha)
    matrices = execute_checks(out, binding=binding, bin_dir=bin_dir, corpus=corpus,
                              commands=commands or {}, rounds=rounds)
    after_status = git_value("status", "--porcelain", "--untracked-files=all")
    _require(before_status == after_status, "repository changed during audit")
    blockers = sum(int(row["blocking_count"]) for rows in matrices.values() for row in rows)
    manifest = {"schema": SCHEMA, **binding, "sample_manifest": samples,
                "rounds": rounds, "matrices": matrices, "blocking_count": blockers,
                "status": "PASS" if blockers == 0 else "FAIL"}
    (out / "m3-w1-audit-manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return manifest


def parse_command(value: str) -> tuple[str, list[str]]:
    if "=" not in value:
        raise argparse.ArgumentTypeError("--command requires id=argv")
    item_id, command = value.split("=", 1)
    argv = shlex.split(command)
    if not item_id or not argv:
        raise argparse.ArgumentTypeError("--command requires a non-empty id and argv")
    return item_id, argv


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser(description=__doc__)
    result.add_argument("--out", type=Path)
    result.add_argument("--bin-dir", type=Path)
    result.add_argument("--corpus", type=Path)
    result.add_argument("--manifest", type=Path, help="validate an existing manifest")
    result.add_argument("--rounds", type=int, default=5)
    result.add_argument("--commands-file", type=Path,
                        help="JSON object mapping required item ids to argv arrays")
    result.add_argument("--command", action="append", type=parse_command, default=[])
    return result


def main(argv: Sequence[str] | None = None) -> int:
    args = parser().parse_args(argv)
    try:
        if args.manifest:
            path = args.manifest.expanduser().resolve()
            root = path.parent
            validate_manifest(json.loads(path.read_text(encoding="utf-8")), evidence_root=root)
            print("PASS M3-W1 manifest validation")
            return 0
        if args.out is None:
            raise AuditError("--out is required unless --manifest is used")
        commands: dict[str, Sequence[str]] = {}
        if args.commands_file:
            command_data = json.loads(args.commands_file.read_text(encoding="utf-8"))
            if not isinstance(command_data, Mapping):
                raise AuditError("commands file must contain an object")
            for item_id, command in command_data.items():
                if not isinstance(item_id, str) or not isinstance(command, list) or not command:
                    raise AuditError("commands file values must be non-empty argv arrays")
                if not all(isinstance(part, str) and part for part in command):
                    raise AuditError("commands file argv values must be non-empty strings")
                commands[item_id] = command
        commands.update(dict(args.command))
        known_ids = {item_id for checks in CHECKS.values() for item_id, _ in checks}
        unknown = sorted(set(commands) - known_ids)
        if unknown:
            raise AuditError("unknown command ids " + ", ".join(unknown))
        manifest = build_manifest(commands=commands, bin_dir=args.bin_dir,
                                  corpus=args.corpus, out=args.out, rounds=args.rounds)
        validate_manifest(manifest, evidence_root=args.out.expanduser().resolve())
        print("PASS M3-W1 audit")
        return 0
    except (AuditError, OSError, subprocess.SubprocessError, json.JSONDecodeError, RuntimeError) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
