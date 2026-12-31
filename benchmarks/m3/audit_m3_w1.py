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
from concurrent.futures import ThreadPoolExecutor
import copy
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import signal
import shutil
import subprocess
import sys
import time
from typing import Any, Mapping, Sequence

ROOT = Path(__file__).resolve().parents[2]
SCHEMA = "energon.m3.w1.audit/2"
HEX40 = set("0123456789abcdef")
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

FROZEN_SHA = "cb54722f1a7ec646d60e2d1eabe5529cc65993c59f2c808ef9490218812fdd76"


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


def _binary_paths(directory: Path) -> dict[str, Path]:
    names = {"cli": "energon", "mcp": "energon-mcp", "gpu": "energon-gpu"}
    paths = {key: directory / name for key, name in names.items()}
    missing = [str(path) for path in paths.values() if not path.is_file() or not os.access(path, os.X_OK)]
    if missing:
        raise AuditError("missing executable " + ", ".join(missing))
    return paths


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
    result = subprocess.run(["git", "--no-optional-locks", *args], cwd=ROOT, text=True,
                            capture_output=True, check=True)
    return result.stdout.strip()


def host_metadata() -> tuple[dict[str, Any], dict[str, Any]]:
    def read(*args: str) -> str:
        return subprocess.check_output(args, cwd=ROOT, text=True).strip()

    return ({"python": platform.python_version(), "rustc": read("rustc", "-V"),
             "cargo": read("cargo", "-V")},
            {"system": platform.system(), "release": platform.release(),
             "machine": platform.machine(), "model": read("sysctl", "-n", "hw.model"),
             "chip": read("sysctl", "-n", "machdep.cpu.brand_string"),
             "memory_bytes": int(read("sysctl", "-n", "hw.memsize")),
             "macos": read("sw_vers", "-productVersion"), "build": read("sw_vers", "-buildVersion")})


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


def sigkill_recovery(binary: Path, work: Path) -> None:
    """Kill only our private MCP after two acknowledged loads, then reconnect."""
    work.mkdir()
    (work / 'a.obj').write_text('v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n')
    for attempt, names in enumerate((("m1", "m2"), ("m3",)), 1):
        with subprocess.Popen([binary, '--session-dir', 'session'], cwd=work,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
            try:
                for name in names:
                    plan = ([{"op": "load", "args": ["a.obj", "mesh"]}] if name == 'm1'
                            else 'load("a.obj","mesh")')
                    req = {"jsonrpc": "2.0", "id": attempt, "method": "tools/call",
                           "params": {"name": "eval", "arguments": {"key": name, "p": plan}}}
                    print(canonical(req), file=proc.stdin, flush=True)
                    response = json.loads(proc.stdout.readline())
                    print(canonical({"request": req, "response": response}), flush=True)
                    receipt = response['result']['structuredContent']
                    _require(receipt.get('ok') is True and receipt.get('loaded') == [name],
                             'unexpected recovered object')
                if attempt == 1:
                    proc.kill()
                    _require(proc.wait(timeout=10) == -signal.SIGKILL, 'expected SIGKILL')
                    print('SIGKILL verified')
                else:
                    proc.stdin.close()
                    _require(proc.wait(timeout=10) == 0, 'reconnected MCP failed')
            finally:
                if proc.poll() is None:
                    proc.kill()


def command_map(*, target: Path, debug: Path, release: Path, corpus: Path, out: Path):
    """Each row owns ordered commands. Counts below refer to actual test suites."""
    py = [sys.executable, '-B']
    m3 = ROOT / 'benchmarks/m3'
    protocol = ROOT / 'benchmarks/m0/protocol'
    locked = ['--locked', '--offline', '--target-dir', str(target)]
    test = ['cargo', 'test', *locked]
    post = [*test, '-p', 'energon-cli', '-p', 'energon-mcp', '--test', 'post_commit']
    full = [*test, '--workspace', '--all-targets', '--no-fail-fast']
    args = ['--', '--include-ignored', '--test-threads=1']
    bins = ['--bin-dir', release]
    frozen = ['--corpus', corpus]
    standard = [*py, m3/'bench_m3_v3.py', *frozen, '--standard', '--standard-faces', '1000000',
                '--standard-gaussians', '1000000', '--r6-samples', '800']
    hot = [*py, m3/'bench_m3_v3.py', *frozen, '--faces', '10000000', '--warmup', '10']
    executables = [release / b for b in ('energon', 'energon-mcp', 'energon-gpu')]
    plan = {
        'protocol-judge': [[*py, protocol/'judge.py', protocol/'example.json', '--inputs', corpus]],
        'test-judge': [[*py, protocol/'test_judge.py', '-v']],
        'post-commit-debug': [[*post, *args]],
        'post-commit-release': [[*post, '--release', *args]],
        'm3-v1': [[*py, m3/'replay_m3_v1.py', *bins, *frozen, '--output', out/'v1']],
        'm3-v1-five-of-five': [[*py, m3/'test_replay_m3_v1.py', '-v']],
        'm3-w2-docs': [[*py, m3/'verify_m3_w2_docs.py', *bins],
                       [*py, m3/'test_verify_m3_w2_docs.py', '-v']],
        'm0-corpus': [[*py, ROOT/'benchmarks/m0/verify.py', corpus]],
        'm2-u3': [[*py, ROOT/'benchmarks/m2/replay_m2_u3.py', '--repo', ROOT, '--out', out/'u3']],
        'm3-v2': [[*py, m3/'bench_m3_v2.py', '--skip-build', *bins],
                  [*py, m3/'test_bench_m3_v2.py', '-v']],
        'm3-v3': [[*standard, '--out', out/'standard-debug'],
                  [*standard, '--release', '--out', out/'standard-release'],
                  [*hot, '--fixture', 'duplicate', '--samples', '100', '--out', out/'duplicate'],
                  [*hot, '--release', '--fixture', 'grid', '--samples', '200', '--out', out/'grid'],
                  [*py, m3/'test_bench_m3_v3.py', '-v']],
        'm3-v4': [[*py, m3/'bench_m3_v4.py', *bins, *frozen, '--output', out/'v4'],
                  [*py, m3/'test_bench_m3_v4.py', '-v']],
        'cold-history': [[*py, ROOT/'tools/test_cold_history.py', directory,
                          out/f'history-{profile}-{kind}', *extra]
                         for profile, directory in [('debug', debug), ('release', release)]
                         for kind, extra in [('move', []), ('ffd', ['--ffd'])]],
        'cold-eof': [[*py, ROOT/'tools/test_cold_eof.py', release]],
        'version-bundle-directory-sync': [[*test, '-p', 'energon-domain', '--lib', 'output::', *args]],
        'sigkill-recovery': [[*py, Path(__file__).resolve(), '--probe-session', release/'energon-mcp',
                             '--out', out/'session-probe']],
        'bad-file-rejection': [[*test, '-p', 'energon-domain', '--test', 'm0_fixtures_contract', *args],
                               [*test, '-p', 'energon-mcp', '--test', 'session', *args]],
        'fmt': [['cargo', 'fmt', '--all', '--', '--check']],
        'clippy': [['cargo', 'clippy', *locked, '--workspace', '--all-targets', *extra, '--', '-D', 'warnings']
                   for extra in ([], ['--release'])],
        'cargo-tests-debug': [[*full, *args]],
        'cargo-tests-release': [[*full, '--release', *args]],
        'license': [[*py, ROOT/'tools/license_audit.py', scope] for scope in
                    ('energon-cli', 'energon-mcp', 'energon-gpu', 'workspace')] + [
                        [*py, out/'fixture/tools/test_license_audit.py', '-v']],
        'self-check': [[binary, '--self-check'] for binary in executables],
        'gpu-check': [[release/'energon-gpu', '--gpu-check']],
        'mach-o': [['file', *executables], *[['otool', '-L', binary] for binary in executables]],
    }
    return {name: [list(map(str, command)) for command in commands] for name, commands in plan.items()}


SUITES = {'test_judge.py': 14, 'test_replay_m3_v1.py': 5, 'test_verify_m3_w2_docs.py': 8,
          'test_bench_m3_v2.py': 19, 'test_bench_m3_v3.py': 1, 'test_bench_m3_v4.py': 16,
          'test_license_audit.py': 9}


def rust_counts(stdout: str) -> list[int]:
    results = re.findall(r'^test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;',
                         stdout, re.M)
    _require(results and len(results) == stdout.count('test result:'), 'incomplete Rust results')
    return list(map(int, results))


def check_output(name: str, log: Mapping[str, Any]) -> None:
    argv = log['argv']
    _require(type(log['returncode']) is int and log['returncode'] == 0,
             f"{name} exit {log['returncode']}")
    stdout, stderr = log['stdout'], log['stderr']
    script = Path(argv[2]).name if len(argv) > 2 and argv[1] == '-B' else ''
    if script in SUITES or name == 'audit-controls':
        count = re.search(r'^Ran (\d+) tests? in ', stderr, re.M)
        _require(count and int(count[1]) == SUITES.get(script, CONTROL_COUNT)
                 and stderr.rstrip().endswith('\nOK'), f'{name} suite count or result')
    elif name == 'protocol-judge':
        data = json.loads(stdout)
        _require(data['verdict'] == 'pass' and data['inputs_checked'] == 42
                 and set(data['groups']) == {f'PV{i}' for i in range(1, 10)}
                 and len(data['cases']) == len({c['id'] for c in data['cases']}) == 57,
                 'expected 57 protocol cases')
    elif name.startswith('post-commit-'):
        _require(rust_counts(stdout) == [91, 91], 'expected 91 tests each for CLI and MCP')
    elif name.startswith('cargo-tests-'):
        total = sum(rust_counts(stdout))
        _require(total == 974, f'expected 974 tests, observed {total}')
    elif name == 'm0-corpus':
        _require('42 inputs verified' in stdout.splitlines(), 'expected 42 inputs')
    elif name == 'm3-v1':
        _require(set(json.loads(stdout)['routes']) == {'cli-json', 'cli-pipe', 'mcp-json', 'mcp-pipe'},
                 'missing V1 route')
    elif name in ('m3-w2-docs', 'm2-u3', 'm3-v2'):
        _require(stdout.rstrip().endswith('\nPASS'), f'{name} verdict missing')
        if name == 'm2-u3':
            _require('negative_controls=18/18' in stdout.splitlines(), 'missing U3 negatives')
    elif name == 'm3-v3':
        result = json.loads(stdout)
        if '--standard' in argv:
            _require(result['rss_limit_pass'] and len(result['r6']) == 2 and
                     result['standard_faces'] == result['standard_gaussian_rows'] == 1000000,
                     'V3 mixed scene')
        else:
            _require(result['undo_p95_pass'] and result['redo_p95_pass'] and
                     result['measured_pairs'] == int(argv[argv.index('--samples') + 1]), 'V3 history')
    elif name == 'm3-v4':
        line = stdout.strip().splitlines()[-1]
        _require(line.startswith('PASS ') and json.loads(line[5:]) == dict(
            records=600, total_samples=600, retries=0, failed_records=0, tasks=10), 'V4 coverage')
    elif name == 'cold-history':
        records = [json.loads(line) for line in stdout.splitlines()]
        _require(len(records) == 4 and len({r['route'] for r in records}) == 4 and all(
            r['final']['cold_failed'] == 3 and r['restored']['verified_pages'] == 1 and
            r['files_after_exit'] == [] for r in records), 'cold history incomplete')
    elif name == 'cold-eof':
        _require(len(stdout.splitlines()) == 8, 'cold EOF incomplete')
    elif name == 'version-bundle-directory-sync':
        _require(stdout.count('output::version_bundle::tests::') == 11 and
                 'directory_sync_failure_before_switch' in stdout and
                 'directory_sync_failure_after_switch' in stdout, 'directory sync tests')
    elif name == 'bad-file-rejection':
        needle = ('all_12_m0_negative_fixtures_are_rejected_with_exact_stage_and_reason'
                  if 'm0_fixtures_contract' in argv else 'restart_restores_names_versions_history_receipts_and_selection')
        _require(needle + ' ... ok' in stdout, 'bad file test absent')
    elif name == 'sigkill-recovery':
        _require('SIGKILL verified' in stdout and '"loaded":["m3"]' in stdout, 'restart failed')
    elif name == 'license':
        result = json.loads(stdout)
        _require(result['target'] == argv[-1] and result['passed'] is True, 'license rejected')
    elif name == 'self-check':
        _require('rev=' in stdout, 'self check incomplete')
    elif name == 'gpu-check':
        _require('backend=Metal' in stdout and 'mesh=Wire' in stdout, 'Metal check incomplete')
    elif name == 'mach-o':
        if argv[0] == 'file':
            _require(stdout.count('Mach-O') == stdout.count('arm64') == 3, 'expected arm64 Mach-O')
        else:
            libs = [line.split()[0] for line in stdout.splitlines()[1:]]
            _require('/usr/lib/libSystem.B.dylib' in libs and
                     (len(libs) == 1 if argv[-1].endswith(('energon', 'energon-mcp')) else
                      all(lib.startswith(('/usr/lib/', '/System/Library/')) for lib in libs)),
                     'unexpected dylib dependency')


def write_json(path: Path, data: Any) -> None:
    path.write_text(json.dumps(data, indent=2, sort_keys=True, ensure_ascii=False) + '\n', encoding='utf-8')


def run_command(path: Path, argv: Sequence[str], env: Mapping[str, str], binding: Mapping[str, Any]):
    started = time.monotonic()
    try:
        process = subprocess.run(argv, cwd=ROOT, env=env, text=True, capture_output=True, check=False,
                                 stdin=subprocess.DEVNULL)
        code, stdout, stderr = process.returncode, process.stdout, process.stderr
    except OSError as exc:
        code, stdout, stderr = 127, '', str(exc)
    log = dict(argv=list(argv), returncode=code, stdout=stdout, stderr=stderr,
               elapsed_seconds=round(time.monotonic() - started, 3), binding=binding,
               environment={k: env[k] for k in ('CARGO_TARGET_DIR', 'ENERGON_D5_BIN_DIR',
                                                  'ENERGON_M0_CORPUS_DIR')})
    write_json(path, log)
    return log


def evidence(path: Path):
    return {'path': path.name, 'sha256': sha256_file(path)}


def record_row(row, commands, out, env, binding, debug):
    name = row['id']
    row['command'] = commands
    failures = []
    for index, argv in enumerate(commands, 1):
        path = out / f'{name}-{index}.json'
        selected = dict(env)
        if debug_command(name, argv, debug):
            selected['ENERGON_D5_BIN_DIR'] = str(debug)
        log = run_command(path, argv, selected, binding)
        row['evidence'].append(evidence(path))
        try:
            check_output(name, log)
        except (ValueError, KeyError, IndexError, TypeError) as exc:
            failures.append(f'{path.name} {exc}')
    row['status'] = 'FAIL' if failures else 'PASS'
    row['blocking_count'] = len(failures)
    if failures:
        row['failure'] = failures


def checkout():
    _require(not git_value('status', '--porcelain', '--untracked-files=all'), 'dirty checkout')
    return tuple(git_value('rev-parse', ref) for ref in ('HEAD', 'HEAD^{tree}', 'HEAD^'))


def binaries(debug, release):
    return {profile: {k: sha256_file(p) for k, p in _binary_paths(directory).items()}
            for profile, directory in [('debug', debug), ('release', release)]}


def build_manifest(*, out: Path, corpus=None, debug_bin_dir=None, release_bin_dir=None, rounds=5):
    _require(rounds == 5, 'expected five audit control rounds')
    out = external_output(out)
    target = _outside_root(Path(os.environ.get('CARGO_TARGET_DIR', out/'cargo-target')), 'target')
    _require(out != target and target not in out.parents and
             (out not in target.parents or target == out/'cargo-target'), 'unsafe output/target overlap')
    _require(not (ROOT/'target/release/energon').exists(), 'U3 could select stale checkout binaries')
    corpus = corpus or os.getenv('ENERGON_M0_CORPUS_DIR')
    generate = not corpus
    corpus = out/'corpus' if generate else external_input(Path(corpus), 'corpus')
    _require(target != corpus and corpus not in target.parents and target not in corpus.parents,
             'target overlaps corpus')
    release_bin_dir = release_bin_dir or os.getenv('ENERGON_D5_BIN_DIR')
    debug = external_input(Path(debug_bin_dir), 'debug') if debug_bin_dir else target/'debug'
    release = external_input(Path(release_bin_dir), 'release') if release_bin_dir else target/'release'
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE='1', CARGO_TARGET_DIR=str(target),
               ENERGON_D5_BIN_DIR=str(release), ENERGON_M0_CORPUS_DIR=str(corpus))
    env.pop('PYTHONOPTIMIZE', None)
    commit, tree, parent = checkout()
    toolchain, device = host_metadata()
    binding = make_binding(commit, tree, parent, toolchain, device, FROZEN_SHA)
    paths = dict(target=target, debug=debug, release=release, corpus=corpus, out=out)
    commands = command_map(**paths)
    matrices = default_items(binding)
    manifest = dict(schema=SCHEMA, **binding, paths={k: str(v) for k, v in paths.items()},
                    rounds=rounds, matrices=matrices, bootstrap=[], sample_manifest=[])
    try:
        if generate:
            corpus.mkdir()
            path = out/'bootstrap-generate.json'
            result = run_command(path, [sys.executable, '-B', str(ROOT/'benchmarks/m0/generate.py'),
                                       str(corpus)], env, binding)
            manifest['bootstrap'].append(evidence(path))
            _require(result['returncode'] == 0, 'generation failed')
        sample_row = next(r for r in matrices['benchmarks'] if r['id'] == 'm0-corpus')
        record_row(sample_row, commands['m0-corpus'], out, env, binding, debug)
        samples = manifest['sample_manifest'] = file_manifest(corpus)
        _require(not sample_row['blocking_count'] and sample_manifest_digest(samples) == FROZEN_SHA,
                 'frozen corpus mismatch')
        for profile, extra in [('debug', []), ('release', ['--release'])]:
            path = out/f'bootstrap-{profile}.json'
            result = run_command(path, ['cargo', 'build', '--locked', '--offline', '--workspace',
                                        '--all-targets', *extra], env, binding)
            _require(result['returncode'] == 0, f'{profile} build failed')
            result['binary_sha256'] = {k: sha256_file(v) for k, v in _binary_paths(target/profile).items()}
            write_json(path, result)
            manifest['bootstrap'].append(evidence(path))
        built = binaries(target/'debug', target/'release')
        _require(built == binaries(debug, release), 'supplied binaries differ from this build')
        manifest['binary_sha256'] = built
        # The license test creates fixtures relative to its own file, even with an external target.
        shutil.copytree(ROOT/'tools', out/'fixture/tools')
        controls = {'id': 'audit-controls', 'evidence': [], **binding}
        manifest['controls'] = controls
        record_row(controls, control_commands(), out, env, binding, debug)
        def run(row):
            record_row(row, commands[row['id']], out, env, binding, debug)

        # Time V2/V3 in isolation. V4 is a transcript/token gate. Its immutable
        # release executables can serve requests while Cargo runs Debug tests.
        with ThreadPoolExecutor(max_workers=1) as executor:
            full_tests = []
            for rows in matrices.values():
                for row in rows:
                    if row['id'] == 'm3-v4':
                        full_tests = [executor.submit(run, r) for r in matrices['quality']
                                      if r['id'].startswith('cargo-tests-')]
                    if row is not sample_row and not row['id'].startswith('cargo-tests-'):
                        run(row)
            for task in full_tests:
                task.result()
        _require(checkout() == (commit, tree, parent) and host_metadata() == (toolchain, device)
                 and file_manifest(corpus) == samples and binaries(debug, release) == built,
                 'checkout, host, corpus or binary drift')
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        manifest['failure'] = str(exc)
    finally:
        if 'CARGO_TARGET_DIR' not in os.environ and target.exists():
            shutil.rmtree(target)
        if generate and corpus.exists():
            shutil.rmtree(corpus)
        for asset in (out/'u3').rglob('*'):
            if asset.suffix in {'.ply', '.obj', '.png', '.glb'} and asset.is_file():
                asset.unlink()
        for directory in ['v4/work', 'v4/m0-prepared', 'v4/synthetic-assets', 'u3/.release-target', 'fixture']:
            if (out/directory).is_dir():
                shutil.rmtree(out/directory)
    count = sum(row['blocking_count'] for rows in matrices.values() for row in rows)
    count += manifest.get('controls', {}).get('blocking_count', 0) + int('failure' in manifest)
    manifest.update(blocking_count=count, status='FAIL' if count else 'PASS')
    return manifest


CONTROL_COUNT = 20


def control_commands():
    return [[sys.executable, '-B', str(ROOT/'benchmarks/m3/test_audit_m3_w1.py'), '-v'] for _ in range(5)]


def read_log(root, entry, expected, binding):
    path = root / expected
    _require(not path.is_symlink() and path.is_file() and entry == evidence(path),
             f'missing or altered log {expected}')
    data = json.loads(path.read_text(encoding='utf-8'))
    _require(data.get('binding') == binding and data.get('returncode') == 0, f'failed log {expected}')
    return data


def validate_manifest(manifest, *, evidence_root: Path):
    """Recheck the original command plan, every log, identity and verdict."""
    _require(isinstance(manifest, dict) and manifest.get('schema') == SCHEMA, 'invalid schema')
    _require(manifest.get('rounds') == 5 and manifest.get('status') == 'PASS' and
             type(manifest.get('blocking_count')) is int and manifest['blocking_count'] == 0
             and 'failure' not in manifest, 'audit incomplete or blocked')
    samples = manifest.get('sample_manifest')
    _require(isinstance(samples, list) and len(samples) == 42 and sample_manifest_digest(samples) == FROZEN_SHA,
             'frozen samples differ')
    binding = make_binding(*checkout(), *host_metadata(), FROZEN_SHA)
    _require(_binding_from(manifest) == binding, 'checkout or host drift')
    paths = {k: Path(v) for k, v in manifest['paths'].items()}
    plan = command_map(**paths)
    names = ['debug', 'release']
    if paths['corpus'] == paths['out']/'corpus':
        names.insert(0, 'generate')
    _require(len(manifest['bootstrap']) == len(names), 'missing bootstrap evidence')
    for name, entry in zip(names, manifest['bootstrap']):
        log = read_log(evidence_root, entry, f'bootstrap-{name}.json', binding)
        if name == 'generate':
            expected = [sys.executable, '-B', str(ROOT/'benchmarks/m0/generate.py'), str(paths['corpus'])]
        else:
            expected = ['cargo', 'build', '--locked', '--offline', '--workspace', '--all-targets']
            if name == 'release':
                expected.append('--release')
            hashes = manifest['binary_sha256'][name]
            _require(set(hashes) == {'cli', 'mcp', 'gpu'} and all(_valid_hex(h, 64) for h in hashes.values())
                     and log['binary_sha256'] == hashes, 'binary drift')
        _require(log['argv'] == expected, 'bootstrap command drift')
    matrices = manifest['matrices']
    _require(set(matrices) == set(MATRICES), 'incomplete matrices')
    for matrix in MATRICES:
        _require([r['id'] for r in matrices[matrix]] == [k for k, _ in CHECKS[matrix]],
                 'missing, duplicate or unknown check')
    plan['audit-controls'] = control_commands()
    _require(manifest['controls']['id'] == 'audit-controls', 'missing audit controls')
    for row in [manifest['controls'], *(r for rows in matrices.values() for r in rows)]:
        name = row['id']
        _require(_binding_from(row) == binding and row['status'] == 'PASS' and
                 type(row['blocking_count']) is int and row['blocking_count'] == 0 and 'failure' not in row,
                 f'blocked or drifted row {name}')
        _require(row['command'] == plan[name] and len(row['evidence']) == len(plan[name]),
                 f'missing command or evidence for {name}')
        for index, entry in enumerate(row['evidence'], 1):
            log = read_log(evidence_root, entry, f'{name}-{index}.json', binding)
            argv = plan[name][index-1]
            _require(log['argv'] == argv, f'command drift {name}')
            _require(log['environment'] == runtime_env(paths, name, argv), f'environment drift {name}')
            check_output(name, log)


def debug_command(name, argv, debug):
    return name.endswith('-debug') or str(debug) in argv or (name == 'm3-v3' and '--release' not in argv)


def runtime_env(paths, name, argv):
    use_debug = debug_command(name, argv, paths['debug'])
    return dict(CARGO_TARGET_DIR=str(paths['target']), ENERGON_M0_CORPUS_DIR=str(paths['corpus']),
                ENERGON_D5_BIN_DIR=str(paths['debug' if use_debug else 'release']))


def write_audit_artifacts(out: Path, manifest: Mapping[str, Any]) -> None:
    """Write reviewer-facing report, hash inventory and one-click rerun script."""
    matrix_summary = {
        matrix: {
            "items": len(rows),
            "passed": sum(row.get("status") == "PASS" for row in rows),
            "failed": sum(row.get("status") == "FAIL" for row in rows),
            "blocked": sum(row.get("status") == "BLOCKED" for row in rows),
            "blocking_count": sum(int(row.get("blocking_count", 0)) for row in rows),
        }
        for matrix, rows in manifest["matrices"].items()
    }
    report = {
        "schema": "energon.m3.w1.audit-report/1",
        "commit_sha": manifest["commit_sha"],
        "tree_sha": manifest["tree_sha"],
        "parent_sha": manifest["parent_sha"],
        "toolchain": manifest["toolchain"],
        "device": manifest["device"],
        "sample_manifest_sha256": manifest["sample_manifest_sha256"],
        "rounds": manifest["rounds"],
        "status": manifest["status"],
        "blocking_count": manifest["blocking_count"],
        "matrices": matrix_summary,
        "binary_sha256": manifest.get("binary_sha256"),
        "failure": manifest.get("failure"),
        "controls": manifest.get("controls"),
        "manifest": "m3-w1-audit-manifest.json",
    }
    (out / "audit-report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    rerun = out / "rerun-m3-w1.sh"
    script = "#!/bin/sh\nset -eu\n"
    script += 'repo="${1:-$(git rev-parse --show-toplevel)}"\nout="${2:-$(mktemp -d)}"\n'
    script += f'test "$(git -C "$repo" rev-parse HEAD)" = "{manifest["commit_sha"]}"\n'
    script += 'unset CARGO_TARGET_DIR ENERGON_D5_BIN_DIR ENERGON_M0_CORPUS_DIR\necho "$out"\n'
    script += 'exec python3 -B "$repo/benchmarks/m3/audit_m3_w1.py" --out "$out"\n'
    rerun.write_text(script, encoding="utf-8")
    rerun.chmod(0o755)
    (out / 'SHA256SUMS').write_text(inventory(out), encoding='utf-8')


def inventory(out: Path) -> str:
    rows: list[str] = []
    for path in sorted(out.rglob("*")):
        if path.is_file() and path != out / "SHA256SUMS":
            rows.append(f"{sha256_file(path)}  {path.relative_to(out).as_posix()}")
    return "\n".join(rows) + "\n"


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', type=Path)
    parser.add_argument('--bin-dir', '--release-bin-dir', dest='release', type=Path)
    parser.add_argument('--debug-bin-dir', type=Path)
    parser.add_argument('--corpus', type=Path)
    parser.add_argument('--manifest', type=Path)
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--probe-session', type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    try:
        if args.manifest:
            root = args.manifest.resolve().parent
            validate_manifest(json.loads(args.manifest.read_text()), evidence_root=root)
            _require((root/'SHA256SUMS').read_text() == inventory(root), 'inventory mismatch')
        else:
            _require(args.out is not None, 'missing output directory')
            out = _outside_root(args.out, 'output')
            if args.probe_session:
                sigkill_recovery(args.probe_session, out)
                return 0
            manifest = build_manifest(out=out, corpus=args.corpus, debug_bin_dir=args.debug_bin_dir,
                                      release_bin_dir=args.release, rounds=args.rounds)
            if manifest['status'] == 'PASS':
                try:
                    validate_manifest(manifest, evidence_root=out)
                except (ValueError, OSError, KeyError, TypeError, IndexError, subprocess.SubprocessError) as exc:
                    manifest.update(status='FAIL', blocking_count=1, failure=str(exc))
            write_json(out/'m3-w1-audit-manifest.json', manifest)
            write_audit_artifacts(out, manifest)
            _require(manifest['status'] == 'PASS', f"{manifest['blocking_count']} blockers")
        print('PASS M3-W1 audit')
        return 0
    except (OSError, ValueError, KeyError, TypeError, IndexError, AttributeError, subprocess.SubprocessError):
        print('FAIL M3-W1 audit', file=sys.stderr)
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
