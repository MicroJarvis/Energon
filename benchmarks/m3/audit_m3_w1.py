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
import re
import signal
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any, Mapping, Sequence

ROOT = Path(__file__).resolve().parents[2]
SCHEMA = "energon.m3.w1.audit/4"
HEX40 = set("0123456789abcdef")
MATRICES = ("protocol", "benchmarks", "recovery", "quality")

CHECKS: dict[str, tuple[tuple[str, str], ...]] = {
    "protocol": (
        ("protocol-judge", "protocol judge 57/57"),
        ("test-judge", "test_judge 14/14"),
        ("protocol-release", "CLI/MCP protocol release 13+9"),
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
        ("cold-history", "cold history 8/8"),
        ("cold-eof", "cold_eof"),
        ("version-bundle-directory-sync", "version_bundle/DirectorySync"),
        ("sigkill-recovery", "SIGKILL recovery"),
        ("bad-file-rejection", "bad file rejection and restore"),
    ),
    "quality": (
        ("fmt", "cargo fmt --check"),
        ("clippy", "cargo clippy"),
        ("cargo-tests-release", "Release include-ignored 986/986"),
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
             "cargo": read("cargo", "-V"), "apple_clang": read("xcrun", "clang", "--version").splitlines()[0],
             "node": read("node", "--version")},
            {"system": platform.system(), "release": platform.release(),
             "machine": platform.machine(), "model": read("sysctl", "-n", "hw.model"),
             "chip": read("sysctl", "-n", "machdep.cpu.brand_string"),
             "memory_bytes": int(read("sysctl", "-n", "hw.memsize")),
             "macos": read("sw_vers", "-productVersion"), "build": read("sw_vers", "-buildVersion")})


def make_binding(commit_sha: str, tree_sha: str, parent_sha: str,
                 toolchain: Mapping[str, Any], device: Mapping[str, Any],
                 sample_sha: str) -> dict[str, Any]:
    return {"profile": "release", "commit_sha": commit_sha, "tree_sha": tree_sha, "parent_sha": parent_sha,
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
            ("profile", "commit_sha", "tree_sha", "parent_sha", "toolchain", "device", "sample_manifest_sha256")}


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


# The frozen test prints each label after synchronous readback. Compile a
# separate test harness from stdin, importing that module unchanged. Only the
# renderer process owns the sampler. No third-party Python or probe files.
METAL_OBSERVER = r'''
#import <Metal/Metal.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

static id<MTLDevice> device;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_t observer;
static unsigned long long peak, polls, frames;

static void *observe(void *unused) {
    for (;;) {
        pthread_mutex_lock(&lock);
        if (frames == 8) {
            pthread_mutex_unlock(&lock);
            return NULL;
        }
        unsigned long long value = device.currentAllocatedSize;
        if (value > peak) peak = value;
        polls++;
        pthread_mutex_unlock(&lock);
        usleep(200);
    }
}

__attribute__((constructor)) static void start(void) {
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        // A second adapter would make the default-device attribution ambiguous.
        if (!device || MTLCopyAllDevices().count != 1 || !device.registryID) abort();
        printf("metal pid=%d registry=%llu initial=%llu device=%s\n", getpid(),
               (unsigned long long)device.registryID,
               (unsigned long long)device.currentAllocatedSize, device.name.UTF8String);
        fflush(stdout);
        if (pthread_create(&observer, NULL, observe, NULL)) abort();
    }
}

void finish_frame(unsigned long long *values) {
    pthread_mutex_lock(&lock);
    values[0] = peak;
    values[1] = device.currentAllocatedSize;
    values[2] = polls;
    peak = polls = 0;
    frames++;
    pthread_mutex_unlock(&lock);
    if (frames == 8) pthread_join(observer, NULL);
}
'''

METAL_HARNESS = r'''
unsafe extern "C" { fn finish_frame(values: *mut u64); }
macro_rules! println {
    ($($arg:tt)*) => {{
        let line = format!($($arg)*);
        if line.starts_with("frame label=") {
            let mut values = [0u64; 3];
            // SAFETY: the linked observer writes three u64s synchronously.
            unsafe { crate::finish_frame(values.as_mut_ptr()) };
            std::println!("{} pid={} profile={} currentAllocatedSize_peak={} end={} polls={}",
                line, std::process::id(), if cfg!(debug_assertions) {"debug"} else {"release"},
                values[0], values[1], values[2]);
        } else {
            std::println!("{}", line);
        }
    }};
}
#[path = FIXTURE_PATH]
mod frozen;
'''

FRAME_LABELS = ('initial', 'edited', 'edited-again', 'undo-second', 'undo-first',
                'redo-first', 'redo-second', 'redo-repeat')
GRID_ENV = dict(M3_FACES='10000000', M3_FIXTURE='grid', M3_WARMUP='10', M3_SAMPLES='200')
GRID_DEFINITION = ('grid_definition=cells:2500x2000 shared_vertices=5004501 triangles=10000000 '
                   'first_point_x_delta=-0.125')


def probe_metal(out: Path) -> None:
    """Use Cargo's current-profile artifacts, never glob stale dependency hashes."""
    target = external_input(Path(os.environ['CARGO_TARGET_DIR']), 'target')
    from bench_m3_v3 import process_tree_rss_bytes
    profile = 'release'
    fixture = ROOT/'crates/gpu/tests/m3_v3_standard.rs'
    build = ['cargo', 'test', '--offline', '--locked', '-p', 'energon-gpu', '--test',
             'm3_v3_standard', '--no-run', '--message-format=json']
    build.append('--release')
    print(canonical(build), file=sys.stderr, flush=True)
    artifacts = subprocess.check_output(build, cwd=ROOT, text=True)
    libraries = {}
    required = {'energon_gpu', 'energon_core', 'energon_domain'}
    for line in artifacts.splitlines():
        obj = json.loads(line)
        if obj['reason'] != 'compiler-artifact' or obj['target']['name'] not in required:
            continue
        for filename in obj['filenames']:
            path = Path(filename).resolve()
            if path.suffix == '.rlib' and target/profile in path.parents:
                libraries[obj['target']['name']] = path
    _require(set(libraries) == required, 'Metal profile libraries missing')
    with tempfile.TemporaryDirectory(dir=out) as directory:
        work = Path(directory)
        native, exe = work/'observer.o', work/'frames'
        clang = ['xcrun', 'clang', '-fobjc-arc', '-x', 'objective-c', '-c', '-', '-o', str(native)]
        # Resolve the checkout's pinned compiler before changing directory.
        sysroot = subprocess.check_output(['rustc', '--print', 'sysroot'], cwd=ROOT, text=True).strip()
        rustc = [str(Path(sysroot)/'bin/rustc'), '--edition=2024', '--test', '--crate-name', 'w1_frames', '-',
                 '-L', f'dependency={target/profile/"deps"}', '-C', f'link-arg={native}',
                 '-l', 'framework=Metal', '-l', 'framework=Foundation', '-l', 'objc', '-o', str(exe)]
        rustc.extend(['-C', 'opt-level=3', '-C', 'debug-assertions=no', '-C', 'lto=thin',
                          '-C', 'codegen-units=1'])
        for name, path in sorted(libraries.items()):
            rustc.extend(['--extern', f'{name}={path}'])
        harness = METAL_HARNESS.replace('FIXTURE_PATH', json.dumps(str(fixture), ensure_ascii=False))
        for cmd, source in ((clang, METAL_OBSERVER), (rustc, harness)):
            print(canonical(cmd), file=sys.stderr, flush=True)
            subprocess.run(cmd, input=source, cwd=work, text=True, check=True)
        env = dict(os.environ, M3_STANDARD_FACES='1000000', M3_STANDARD_GAUSSIANS='1000000',
                   M3_R6_SAMPLES='0')
        with subprocess.Popen([exe, '--ignored', '--nocapture', '--test-threads=1'], cwd=work,
                              env=env, stdout=subprocess.PIPE, text=True) as proc:
            rss = []
            while proc.poll() is None:
                rss.append(process_tree_rss_bytes(proc.pid))
                time.sleep(0.02)
            output, _ = proc.communicate()
            print(f'renderer_sha256={sha256_file(exe)} rss_bytes={canonical(rss)}')
            print(f'renderer pid={proc.pid} profile={profile} fixture_sha256={sha256_file(fixture)}')
            print(output, end='')
            _require(proc.returncode == 0, 'Metal renderer failed')


def frame_ledger(raw):
    frames = [line for line in raw.splitlines() if 'frame label=' in line]
    _require(len(frames) == len(FRAME_LABELS), 'Metal missing frame')
    signatures, uploads = [], []
    for index, (label, line) in enumerate(zip(FRAME_LABELS, frames)):
        rev = min(index, 6)
        _require(f'frame label={label} scene_rev={rev} mesh_rev={rev+1} gaussian_rev={rev+1} ' in line
                 and 'allocation_exact=true stale=false' in line, 'Metal frame identity')
        payload = re.search(r'mesh_marker=\[.+?\] gaussian_marker=\[.+?\] pixel_hash=[a-f0-9]{16} '
                            r'owner_hash=[a-f0-9]{16} depth_hash=[a-f0-9]{16}', line)
        _require(payload, 'missing frame signature')
        signatures.append(payload[0])
        fields = re.search(r'upload_bytes=(\d+) mesh_vertex_bytes=(\d+) mesh_uniform_bytes=(\d+) '
                           r'mesh_patch_bytes=(\d+) gaussian_input_bytes=(\d+) gaussian_parameters_bytes=(\d+) '
                           r'gaussian_directory_bytes=(\d+) gaussian_reference_bytes=(\d+) tile_references=(\d+)', line)
        _require(fields, 'missing upload breakdown')
        total, *fixed, refs, tiles = map(int, fields.groups())
        _require(sum(fixed) == 152002452 and refs == tiles * 4 and total == sum(fixed) + refs,
                 'logical upload mismatch')
        uploads.append(total)
    _require(len({s.split('pixel_hash=')[1] for s in signatures[:3]}) == 3 and
             signatures == [signatures[i] for i in (0, 1, 2, 1, 0, 1, 2, 2)] and
             'stale_negative_control=detected reused_hashes=true' in raw and
             'stale_revision_negative_control=detected' in raw and
             f'gpu_peak_upload={max(uploads)} zero_stale_frames=8 repeat_equal=true' in raw,
             'stale or inconsistent frame evidence')
    return uploads


def metal_measurement(log, profile):
    raw = log['stdout']
    header = re.findall(r'^renderer pid=([1-9]\d*) profile=(\w+) fixture_sha256=(\w+)$', raw, re.M)
    device = re.findall(r'^metal pid=(\d+) registry=([1-9]\d*) initial=(\d+) device=(.+)$', raw, re.M)
    fixture = ROOT/'crates/gpu/tests/m3_v3_standard.rs'
    _require(len(header) == len(device) == 1 and header[0][1:] == (profile, sha256_file(fixture))
             and header[0][0] == device[0][0], 'Metal renderer identity')
    pid, registry, initial, adapter = device[0]
    renderer = re.findall(r'^renderer_sha256=([a-f0-9]{64}) rss_bytes=(\[.*\])$', raw, re.M)
    _require(len(renderer) == 1, 'Metal renderer or RSS evidence missing')
    digest, samples = renderer[0]
    rss = json.loads(samples)
    _require(rss and all(type(n) is int and n >= 0 for n in rss) and 0 < max(rss) <= 768 * 2**20,
             'Metal RSS sampling or limit')
    _require(adapter == log['binding']['device']['chip'] and
             f'standard_faces=1000000 gaussian_rows=1000000 adapter={adapter} ' in raw and
             'zero_stale_frames=8 repeat_equal=true' in raw and
             'test result: ok. 1 passed; 0 failed; 0 ignored;' in raw, 'Metal standard scene')
    uploads = frame_ledger(raw)
    peaks, ends, counts = [], [], []
    for line in (line for line in raw.splitlines() if 'frame label=' in line):
        _require(f'stale=false pid={pid} profile={profile} ' in line, 'Metal frame identity')
        match = re.search(r' currentAllocatedSize_peak=(\d+) end=(\d+) polls=(\d+)$', line)
        _require(match, 'Metal missing peak or frame-end observation')
        peak, end, polls = map(int, match.groups())
        _require(polls > 0 and 0 < end < peak <= log['binding']['device']['memory_bytes']
                 and peak > int(initial), 'Metal invalid peak or frame-end observation')
        peaks.append(peak)
        ends.append(end)
        counts.append(polls)
    # Compare identical poses, including the final immediate repeat. A later
    # return to an earlier pose must not retain an extra high-water mark.
    repeats = ((0, 4), (1, 3), (3, 5), (2, 6), (6, 7))
    _require(ends[-1] <= ends[0] and all(ends[j] <= ends[i] for i, j in repeats),
             'Metal accumulating frame-end allocations')
    return dict(pid=int(pid), registry_id=registry, labels=list(FRAME_LABELS),
                renderer_sha256=digest, rss_peak_bytes=max(rss), rss_samples=len(rss), upload_bytes=uploads,
                peak_bytes=max(peaks), frame_peaks_bytes=peaks, frame_end_bytes=ends, polls=counts)


def grid_measurement(log, profile):
    raw = log['stdout']
    runs = [line for line in log['stderr'].splitlines() if 'Running tests/' in line]
    _require(len(runs) == 1 and 'Running tests/m3_v3_stress.rs (' in runs[0] and
             f'/{profile}/deps/m3_v3_stress-' in runs[0], 'grid profile mismatch')
    _require([line[line.index('grid_definition='):] for line in raw.splitlines()
              if 'grid_definition=' in line] == [GRID_DEFINITION], 'grid topology mismatch')
    pairs = []
    for line in raw.splitlines():
        if 'sample fixture=' not in line:
            continue
        match = re.fullmatch(r'sample fixture=grid index=(\d+) undo_ns=(\d+) redo_ns=(\d+)', line)
        _require(match and int(match[1]) == len(pairs), 'grid sample identity')
        pair = int(match[2]), int(match[3])
        _require(min(pair) > 0, 'grid invalid sample')
        pairs.append(pair)
    _require(len(pairs) == 200, 'grid requires 200 pairs')
    summary = [line for line in raw.splitlines() if line.startswith('faces=')]
    _require(len(summary) == 1 and summary[0].startswith(
        'faces=10000000 fixture=grid warmup_pairs=10 measured_pairs=200 ')
        and 'usage_stable=true path=root_switch_incremental_cow' in summary[0]
        and 'test result: ok. 1 passed; 0 failed; 0 ignored;' in raw, 'grid fixture or warmup')
    usage = re.search(r'usage=\((\d+), 0\)', summary[0])
    # Even the bare xyz and corner columns exceed the repeated-face storage.
    _require(usage and int(usage[1]) >= (5004501 * 3 + 30000000) * 4, 'grid storage mismatch')
    p95 = {}
    for name, column in zip(('undo', 'redo'), zip(*pairs)):
        value = sorted(column)[len(pairs)*95//100]
        _require(value <= 5_000_000, f'grid {name} P95 exceeds 5000 us')
        reported = re.findall(rf' {name}_us_p95=([0-9.]+) ', summary[0])
        _require(len(reported) == 1 and float(reported[0]) == value/1000, f'grid {name} P95 mismatch')
        p95[name] = value
    return dict(cells=[2500, 2000], vertices=5004501, triangles=10000000, warmup=10,
                pairs=len(pairs), p95_ns=p95)


def measured_gate(argv):
    if '--probe-metal' in argv:
        return 'metal'
    if 'm3_v3_stress' in argv:
        return 'grid'
    return None


def measure(log):
    argv = log['argv']
    _require('--release' in argv, 'expected Release measurement')
    profile = 'release'
    kind = measured_gate(argv)
    _require(type(log['returncode']) is int and log['returncode'] == 0, f'{kind} {profile} failed')
    _require(kind in ('metal', 'grid'), 'unknown measurement')
    result = (metal_measurement if kind == 'metal' else grid_measurement)(log, profile)
    return f'{kind}-{profile}', result


def command_map(*, target: Path, release: Path, corpus: Path, out: Path):
    """Each row owns ordered commands. Counts below refer to actual test suites."""
    py = [sys.executable, '-B']
    m3 = ROOT / 'benchmarks/m3'
    protocol = ROOT / 'benchmarks/m0/protocol'
    locked = ['--release', '--workspace', '--all-targets', '--offline', '--locked']
    test = ['cargo', 'test', '--release', '--locked', '--offline', '--target-dir', str(target)]
    pair = [*test, '-p', 'energon-cli', '-p', 'energon-mcp', '--test']
    args = ['--', '--include-ignored', '--test-threads=1']
    bins = ['--bin-dir', release]
    frozen = ['--corpus', corpus]
    standard = [*py, m3/'bench_m3_v3.py', *frozen, '--standard', '--standard-faces', '1000000',
                '--standard-gaussians', '1000000', '--r6-samples', '800']
    hot = [*py, m3/'bench_m3_v3.py', *frozen, '--faces', '10000000', '--warmup', '10']
    metal = [*py, Path(__file__).resolve(), '--probe-metal', '--out', out]
    # The frozen Python wrapper uses a strict < 5 ms threshold. Read the
    # frozen Rust test's ns pairs directly for W1's inclusive grid limits.
    grid = [*test, '-p', 'energon-domain', '--test', 'm3_v3_stress']
    sample = ['--', '--ignored', '--nocapture', '--test-threads=1']
    executables = [release / b for b in ('energon', 'energon-mcp', 'energon-gpu')]
    plan = {
        'protocol-judge': [[*py, protocol/'judge.py', protocol/'example.json', '--inputs', corpus]],
        'test-judge': [[*py, protocol/'test_judge.py', '-v']],
        'protocol-release': [[*pair, 'protocol', *args]],
        'post-commit-release': [[*pair, 'post_commit', *args]],
        'm3-v1': [[*py, m3/'replay_m3_v1.py', *bins, *frozen, '--output', out/'v1']],
        'm3-v1-five-of-five': [[*py, m3/'test_replay_m3_v1.py', '-v']],
        'm3-w2-docs': [[*py, m3/'verify_m3_w2_docs.py', *bins],
                       [*py, m3/'test_verify_m3_w2_docs.py', '-v']],
        'm0-corpus': [[*py, ROOT/'benchmarks/m0/verify.py', corpus]],
        'm2-u3': [[*py, ROOT/'benchmarks/m2/replay_m2_u3.py', '--repo', ROOT, '--out', out/'u3']],
        'm3-v2': [[*py, m3/'bench_m3_v2.py', '--skip-build', *bins],
                  [*py, m3/'test_bench_m3_v2.py', '-v']],
        'm3-v3': [[*standard, '--release', '--out', out/'standard-release'],
                  [*hot, '--release', '--fixture', 'duplicate', '--samples', '100', '--out', out/'duplicate'],
                  [*metal, '--release'], [*grid, *sample],
                  [*py, m3/'test_bench_m3_v3.py', '-v']],
        'm3-v4': [[*py, m3/'bench_m3_v4.py', *bins, *frozen, '--output', out/'v4'],
                  [*py, m3/'test_bench_m3_v4.py', '-v']],
        'cold-history': [[*py, ROOT/'tools/test_cold_history.py', release,
                          out/f'history-release-{kind}', *extra]
                         for kind, extra in [('move', []), ('ffd', ['--ffd'])]],
        'cold-eof': [[*py, ROOT/'tools/test_cold_eof.py', release]],
        'version-bundle-directory-sync': [[*test, '-p', 'energon-domain', '--lib', 'output::', *args]],
        'sigkill-recovery': [[*py, Path(__file__).resolve(), '--probe-session', release/'energon-mcp',
                             '--out', out/'session-probe']],
        'bad-file-rejection': [[*test, '-p', 'energon-domain', '--test', 'm0_fixtures_contract', *args],
                               [*test, '-p', 'energon-mcp', '--test', 'session', *args]],
        'fmt': [['cargo', 'fmt', '--all', '--', '--check']],
        'clippy': [['cargo', 'clippy', *locked, '--', '-D', 'warnings']],
        'cargo-tests-release': [['cargo', 'test', *locked, *args]],
        'license': [[*py, ROOT/'tools/license_audit.py', scope] for _ in range(2) for scope in
                    ('energon-cli', 'energon-mcp', 'energon-gpu', 'workspace')] + [
                        [*py, out/'fixture/tools/test_license_audit.py', '-v']],
        'self-check': [[binary, '--self-check'] for binary in executables],
        'gpu-check': [[release/'energon-gpu', '--gpu-check']],
        'mach-o': [['file', *executables], *[['otool', flag, binary] for flag in ('-L', '-l') for binary in executables]],
    }
    return {name: [list(map(str, command)) for command in commands] for name, commands in plan.items()}


SUITES = {'test_judge.py': 14, 'test_replay_m3_v1.py': 5, 'test_verify_m3_w2_docs.py': 8,
          'test_bench_m3_v2.py': 19, 'test_bench_m3_v3.py': 1, 'test_bench_m3_v4.py': 16,
          'test_license_audit.py': 9}


CANCEL_PROTOCOL = {f'{route}_cancelled_{case}' for route in ('cli', 'mcp') for case in (
    'after_commit_preserves_receipt', 'before_first_write_aborts_and_session_continues',
    'in_flight_request_rolls_back_and_session_continues')} | {
    'mcp_cancelled_rejects_malformed_controls_and_reclaims_timeout_threads',
    'mcp_cancelled_request_id_isolates_unknown_completed_and_reused_ids'}
CANCEL_UNIT = {'engine::cancel_test::' + case for case in (
    'cli_pending_cancel_before_registration', 'mcp_control_line_requires_jsonrpc_2_0_notification_without_id',
    'mcp_queued_cancel_and_request_id_isolation', 'mcp_timeout_coalesces_deadlines_and_releases_worker_immediately',
    'queued_mcp_request_id_validates_envelope', 'transport')}
ROUTES = ['cli-json', 'cli-pipe', 'mcp-json', 'mcp-pipe']


def rust_counts(stdout: str) -> list[int]:
    pattern = re.compile(
        r'^test result: (?P<status>ok|FAILED)\. (?P<passed>\d+) passed; '
        r'(?P<failed>\d+) failed; (?P<ignored>\d+) ignored; '
        r'(?P<measured>\d+) measured; (?P<filtered>\d+) filtered out;',
        re.M,
    )
    records = list(pattern.finditer(stdout))
    _require(records and len(records) == stdout.count('test result:'),
             'incomplete Rust results')
    counts = []
    for record in records:
        _require(record['status'] == 'ok' and record['failed'] == '0' and
                 record['ignored'] == '0',
                 'Rust test failures or ignored tests')
        counts.append(int(record['passed']))
    return counts


def check_output(name: str, log: Mapping[str, Any]) -> tuple[str, dict] | None:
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
    elif name == 'protocol-release':
        _require(rust_counts(stdout) == [13, 9] and all(f'test {case} ... ok' in stdout
                 for case in CANCEL_PROTOCOL), 'expected CLI + MCP protocol and cancellation tests')
    elif name == 'post-commit-release':
        _require(rust_counts(stdout) == [91, 91], 'expected 91 tests each for CLI and MCP')
        _require(stdout.count('mesh_health_is_discoverable_read_only_and_preserves_undefined_evidence ... ok') == 2,
                 'missing bad geometry and bad_args probes')
    elif name == 'cargo-tests-release':
        total = sum(rust_counts(stdout))
        cases = re.findall(r'^test (\S+) \.\.\. ok$', stdout, re.M)
        _require(total == 986, f'expected 986 tests, observed {total}')
        _require(CANCEL_PROTOCOL | CANCEL_UNIT <= set(cases), 'missing #69 cancellation coverage')
    elif name == 'm0-corpus':
        _require('42 inputs verified' in stdout.splitlines(), 'expected 42 inputs')
    elif name == 'm3-v1':
        data = json.loads(stdout)
        _require(data['routes'] == ROUTES, 'missing V1 route')
        directory = Path(argv[argv.index('--output')+1])
        report = json.loads((directory/'m3-v1-measurements.json').read_text())
        _require(report['schema'] == data['definition'] and
                 [r['route'] for r in report['routes']] == ROUTES, 'V1 report drift')
        for route in report['routes']:
            lines = (directory/(route['route']+'.jsonl')).read_text().splitlines()
            _require(route['calls'] == 7 and len(lines) == 16 and lines[9:] == route['response_lines']
                     and all(isinstance(json.loads(line), dict) for line in lines), 'V1 incomplete wire')
        for values, limit in [(data['definition']['definition_tokens'], 1200),
                              (data['success_summary_max_tokens'], 80), (data['normal_wire_p95_tokens'], 100)]:
            _require(set(values) == {'cl100k_base', 'o200k_base'} and
                     all(0 < v <= limit for v in values.values()), 'V1 token limit')
    elif name in ('m3-w2-docs', 'm2-u3', 'm3-v2'):
        _require(stdout.rstrip().endswith('\nPASS'), f'{name} verdict missing')
        if name == 'm2-u3':
            _require('negative_controls=18/18' in stdout.splitlines(), 'missing U3 negatives')
            capture = json.loads((Path(argv[-1])/'results.json').read_text())
            checks = capture['negative_controls']
            _require(len(checks) == len({r['case'] for r in checks}) == 18 and all(
                r['exit'] != 0 and r['pass_output'] is False for r in checks), 'U3 negative control drift')
        elif name == 'm3-w2-docs':
            _require(re.findall(r'^(\S+): 11 receipts, .*OBJ verified$', stdout, re.M) == ROUTES,
                     'expected 44 W2 receipts')
        else:
            data = json.loads(stdout.rsplit('PASS', 1)[0])
            sizes, probes = data['sizes_bytes'], data['non_render_evidence']
            _require(0 < sizes['core_install'] == sizes['cli'] + sizes['mcp'] <= 15 * 2**20 and
                     probes['gpu_probe'] == probes['metal_library_probe'] == 'absent', 'V2 bytes or Metal')
            for key, limit in [('cold_cli_first_packet', 30), ('cold_cli_business', 75), ('cold_mcp_roundtrip', 75)]:
                sample = data['benchmarks_ms'][key]
                _require(sample['runs'] == 50 and 0 < sample['p95_ms'] <= limit, f'V2 {key}')
    elif name == 'm3-v3':
        if measured_gate(argv):
            return measure(log)
        result = json.loads(stdout)
        _require(result['profile'] == 'release' and '--release' in argv and result['exit'] == 0,
                 'V3 benchmark profile drift')
        if '--standard' in argv:
            directory = Path(argv[argv.index('--out')+1])
            raw = (directory/'stdout.log').read_text()
            _require(json.loads((directory/'summary.json').read_text()) == result and
                     max(frame_ledger(raw)) == result['gpu_peak_upload_bytes'] and
                     '/release/deps/m3_v3_standard-' in (directory/'stderr.log').read_text(),
                     'V3 standard raw evidence')
            _require(result['rss_limit_pass'] is True and result['rss_sampling_failures'] == 0 and
                     result['rss_valid_samples'] > 0 and 0 < result['peak_rss_bytes'] <= 768 * 2**20 and
                     result['build_exit'] == 0 and result['zero_stale_frames'] == 8 and
                     [(r['projection'], r['samples']) for r in result['r6']] ==
                     [('orthographic', 800), ('perspective', 800)] and
                     result['standard_faces'] == result['standard_gaussian_rows'] == 1000000,
                     'V3 mixed scene')
        else:
            _require(result['fixture'] == 'duplicate' and result['warmup_pairs'] == 10 and
                     result['undo_p95_pass'] and result['redo_p95_pass'] and
                     result['measured_pairs'] == int(argv[argv.index('--samples') + 1]), 'V3 history')
    elif name == 'm3-v4':
        from bench_m3_v4 import validate_report
        report = json.loads((Path(argv[argv.index('--output')+1])/'m3-v4-report.json').read_text())
        validate_report(report)
        line = stdout.strip().splitlines()[-1]
        _require(line.startswith('PASS ') and json.loads(line[5:]) == report['summary'] == dict(
            records=600, total_samples=600, retries=0, failed_records=0, tasks=10), 'V4 coverage')
    elif name == 'cold-history':
        records = [json.loads(line) for line in stdout.splitlines()]
        _require(len(records) == 4 and {r['route'] for r in records} == {
            f'{exe}-{mode}' for exe in ('energon', 'energon-mcp') for mode in ('json', 'pipe')} and all(
            r['final']['cold_failed'] == 3 and r['restored']['verified_pages'] == 1 and
            r['files_after_exit'] == [] for r in records), 'cold history incomplete')
    elif name == 'cold-eof':
        records = [json.loads(line) for line in stdout.splitlines()]
        _require(len(records) == 8 and {(r['binary'], r['mode'], r['exit']) for r in records} == {
            (exe, mode, code) for exe in ('energon', 'energon-mcp') for mode, code in
            [('normal', 0), ('repaired', 0), ('blocked', 1), ('broken_multi', 1)]}, 'cold EOF incomplete')
    elif name == 'version-bundle-directory-sync':
        _require(stdout.count('output::version_bundle::tests::') == 11 and
                 'directory_sync_failure_before_switch' in stdout and
                 'directory_sync_failure_after_switch' in stdout, 'directory sync tests')
    elif name == 'bad-file-rejection':
        needle = ('all_12_m0_negative_fixtures_are_rejected_with_exact_stage_and_reason'
                  if 'm0_fixtures_contract' in argv else 'restart_restores_names_versions_history_receipts_and_selection')
        _require(needle + ' ... ok' in stdout, 'bad file test absent')
        if 'session' in argv:
            _require('array_schema_and_invalid_envelopes_are_closed ... ok' in stdout, 'missing invalid envelope')
    elif name == 'sigkill-recovery':
        lines = stdout.splitlines()
        _require(len(lines) == 4 and lines[2] == 'SIGKILL verified', 'missing SIGKILL')
        replies = [json.loads(lines[i])['response']['result']['structuredContent'] for i in (0, 1, 3)]
        _require(all(r['ok'] is True and r['loaded'] == [f'm{i}'] for i, r in enumerate(replies, 1)),
                 'restart failed')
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
        elif argv[1] == '-l':
            for section in ('__unwind_info', '__eh_frame'):
                size = re.findall(rf'sectname {section}\s+segname __TEXT\s+addr \S+\s+size (0x\w+)', stdout)
                _require(len(size) == 1 and int(size[0], 16) > 0, f'empty or missing {section}')
        else:
            libs = [line.split()[0] for line in stdout.splitlines()[1:]]
            _require('/usr/lib/libSystem.B.dylib' in libs and
                     (len(libs) == 1 if argv[-1].endswith(('energon', 'energon-mcp')) else
                      all(lib.startswith(('/usr/lib/', '/System/Library/')) for lib in libs)),
                     'unexpected dylib dependency')


def write_json(path: Path, data: Any) -> None:
    path.write_text(json.dumps(data, indent=2, sort_keys=True, ensure_ascii=False) + '\n', encoding='utf-8')


def run_command(path: Path, argv: Sequence[str], env: Mapping[str, str], binding: Mapping[str, Any], *, cwd=ROOT):
    started = time.monotonic()
    try:
        process = subprocess.run(argv, cwd=cwd, env=env, text=True, capture_output=True, check=False,
                                 stdin=subprocess.DEVNULL)
        code, stdout, stderr = process.returncode, process.stdout, process.stderr
    except OSError as exc:
        code, stdout, stderr = 127, '', str(exc)
    log = dict(argv=list(argv), returncode=code, stdout=stdout, stderr=stderr,
               elapsed_seconds=round(time.monotonic() - started, 3), binding=binding,
               environment={k: env[k] for k in ('CARGO_BUILD_JOBS', 'CARGO_TARGET_DIR', 'ENERGON_D5_BIN_DIR',
                                                  'ENERGON_M0_CORPUS_DIR')})
    if measured_gate(argv) == 'grid':
        log['environment'].update({key: env[key] for key in GRID_ENV})
    write_json(path, log)
    return log


def evidence(path: Path):
    return {'path': path.name, 'sha256': sha256_file(path)}


def record_row(row, commands, out, env, binding, built=None):
    name = row['id']
    row['command'] = commands
    failures = []
    for index, argv in enumerate(commands, 1):
        path = out / f'{name}-{index}.json'
        selected = dict(env)
        if measured_gate(argv) == 'grid':
            selected.update(GRID_ENV)
        try:
            if name == 'audit-controls':
                with tempfile.TemporaryDirectory(dir=out) as directory:
                    cwd = Path(directory)
                    cwd.chmod(0o555)
                    try:
                        log = run_command(path, argv, selected, binding, cwd=cwd)
                        _require(not any(cwd.iterdir()), 'control CWD polluted')
                        log['cwd_entries'] = 0
                    finally:
                        cwd.chmod(0o700)
            else:
                log = run_command(path, argv, selected, binding)
            if built:
                log['binary_sha256'] = binaries(Path(env['ENERGON_D5_BIN_DIR']))
                write_json(path, log)
                _require(log['binary_sha256'] == built, 'release binary drift')
            entry = evidence(path)
            row['evidence'].append(entry)
            measurement = check_output(name, log)
            if measurement:
                key, values = measurement
                row.setdefault('measurements', {})[key] = dict(values=values, evidence=entry, binding=binding)
        except (OSError, ValueError, KeyError, IndexError, TypeError) as exc:
            failures.append(f'{path.name} {exc}')
            break
    row['status'] = 'FAIL' if failures else 'PASS'
    row['blocking_count'] = len(failures)
    if failures:
        row['failure'] = failures


def checkout():
    _require(not git_value('status', '--porcelain', '--untracked-files=all'), 'dirty checkout')
    return tuple(git_value('rev-parse', ref) for ref in ('HEAD', 'HEAD^{tree}', 'HEAD^'))


def binaries(release):
    return {'release': {k: sha256_file(p) for k, p in _binary_paths(release).items()}}


BUILD = ['cargo', 'build', '--release', '--locked', '--offline', '--workspace', '--all-targets']


def build_manifest(*, out: Path, corpus=None, release_bin_dir=None, rounds=5):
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
    release = external_input(Path(release_bin_dir), 'release') if release_bin_dir else target/'release'
    env = dict(os.environ, CARGO_BUILD_JOBS='6', PYTHONDONTWRITEBYTECODE='1', CARGO_TARGET_DIR=str(target),
               ENERGON_D5_BIN_DIR=str(release), ENERGON_M0_CORPUS_DIR=str(corpus))
    env.pop('PYTHONOPTIMIZE', None)
    commit, tree, parent = checkout()
    toolchain, device = host_metadata()
    binding = make_binding(commit, tree, parent, toolchain, device, FROZEN_SHA)
    paths = dict(target=target, release=release, corpus=corpus, out=out)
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
        record_row(sample_row, commands['m0-corpus'], out, env, binding)
        samples = manifest['sample_manifest'] = file_manifest(corpus)
        _require(not sample_row['blocking_count'] and sample_manifest_digest(samples) == FROZEN_SHA,
                 'frozen corpus mismatch')
        path = out/'bootstrap-release.json'
        result = run_command(path, BUILD, env, binding)
        _require(result['returncode'] == 0, 'release build failed')
        built = binaries(target/'release')
        _require(built == binaries(release), 'supplied binaries differ from this build')
        result['binary_sha256'] = built['release']
        write_json(path, result)
        manifest['bootstrap'].append(evidence(path))
        manifest['binary_sha256'] = built
        # The license test creates fixtures relative to its own file, even with an external target.
        shutil.copytree(ROOT/'tools', out/'fixture/tools')
        controls = {'id': 'audit-controls', 'evidence': [], **binding}
        manifest['controls'] = controls
        record_row(controls, control_commands(), out, env, binding, built)
        _require(not controls['blocking_count'], 'audit controls failed')
        # U3 explicitly selects this target. Use the same verified release build.
        u3_target = out/'u3/.release-target'
        u3_target.parent.mkdir()
        u3_target.symlink_to(target, target_is_directory=True)
        try:
            for rows in matrices.values():
                for row in rows:
                    if row is sample_row:
                        continue
                    record_row(row, commands[row['id']], out, env, binding, built)
                    if row['blocking_count']:
                        raise AuditError(row['failure'][0])
        finally:
            u3_target.unlink()
        _require(checkout() == (commit, tree, parent) and host_metadata() == (toolchain, device)
                 and file_manifest(corpus) == samples and binaries(release) == built,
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
        synthetic = out/'v4/synthetic-assets/manifest.json'
        if synthetic.is_file():
            synthetic.rename(out/'v4/synthetic-manifest.json')
        for directory in ['v4/work', 'v4/m0-prepared', 'v4/synthetic-assets', 'fixture']:
            if (out/directory).is_dir():
                shutil.rmtree(out/directory)
    count = sum(row['blocking_count'] for rows in matrices.values() for row in rows)
    count += manifest.get('controls', {}).get('blocking_count', 0) + int('failure' in manifest)
    manifest.update(blocking_count=count, status='FAIL' if count else 'PASS')
    return manifest


CONTROL_COUNT = 39


def control_commands():
    return [[sys.executable, '-B', str(ROOT/'benchmarks/m3/test_audit_m3_w1.py'), '-v'] for _ in range(5)]


def read_log(root, entry, expected, binding):
    path = root / expected
    _require(not path.is_symlink() and path.is_file() and entry == evidence(path),
             f'missing or altered log {expected}')
    data = json.loads(path.read_text(encoding='utf-8'))
    _require(data.get('binding') == binding and data.get('returncode') == 0, f'failed log {expected}')
    return data


def validate_v3(manifest, root, paths, plan):
    rows = [r for r in manifest['matrices']['benchmarks'] if r['id'] == 'm3-v3']
    _require(len(rows) == 1, 'missing V3 row')
    row = rows[0]
    binding = _binding_from(manifest)
    _require(_binding_from(row) == binding, 'V3 binding drift')
    _require(row.get('command') == plan and len(row.get('evidence', [])) == len(plan),
             'V3 missing profile command')
    expected = {}
    for index, argv in enumerate(plan, 1):
        if not measured_gate(argv):
            continue
        entry = row['evidence'][index-1]
        log = read_log(root, entry, f'm3-v3-{index}.json', binding)
        _require(log['argv'] == argv and log['environment'] == runtime_env(paths, 'm3-v3', argv),
                 'V3 profile command or environment drift')
        key, values = measure(log)
        expected[key] = dict(values=values, evidence=entry, binding=binding)
    _require(set(expected) == {'metal-release', 'grid-release'}, 'V3 missing Release measurement')
    _require(canonical(row.get('measurements')) == canonical(expected), 'V3 measurement or profile drift')


def validate_manifest(manifest, *, evidence_root: Path):
    """Recheck the original command plan, every log, identity and verdict."""
    _require(isinstance(manifest, dict) and manifest.get('schema') == SCHEMA, 'invalid schema')
    _require(manifest.get('rounds') == 5 and manifest.get('status') == 'PASS' and
             type(manifest.get('blocking_count')) is int and manifest['blocking_count'] == 0
             and 'failure' not in manifest, 'audit incomplete or blocked')
    _require(isinstance(manifest.get('matrices'), dict) and set(manifest['matrices']) == set(MATRICES),
             'incomplete matrices')
    paths = {k: Path(v) for k, v in manifest['paths'].items()}
    _require(paths['out'] == evidence_root and manifest['profile'] == 'release', 'evidence path or profile drift')
    plan = command_map(**paths)
    validate_v3(manifest, evidence_root, paths, plan['m3-v3'])
    samples = manifest.get('sample_manifest')
    _require(isinstance(samples, list) and len(samples) == 42 and sample_manifest_digest(samples) == FROZEN_SHA,
             'frozen samples differ')
    revision = checkout()
    # A direct report-only child may inspect its parent's unchanged evidence.
    if revision[0] != manifest['commit_sha']:
        _require(revision[2] == manifest['commit_sha'] and git_value('diff', '--name-only', 'HEAD^', 'HEAD')
                 == 'docs/m3-w1-independent-audit-report.md', 'checkout drift')
        revision = (revision[2], git_value('rev-parse', 'HEAD^^{tree}'), git_value('rev-parse', 'HEAD^^'))
    binding = make_binding(*revision, *host_metadata(), FROZEN_SHA)
    _require(_binding_from(manifest) == binding, 'checkout or host drift')
    _require(set(manifest['binary_sha256']) == {'release'}, 'expected only Release binaries')
    names = ['release']
    if paths['corpus'] == paths['out']/'corpus':
        names.insert(0, 'generate')
    _require(len(manifest['bootstrap']) == len(names), 'missing bootstrap evidence')
    for name, entry in zip(names, manifest['bootstrap']):
        log = read_log(evidence_root, entry, f'bootstrap-{name}.json', binding)
        if name == 'generate':
            expected = [sys.executable, '-B', str(ROOT/'benchmarks/m0/generate.py'), str(paths['corpus'])]
        else:
            expected = BUILD
            hashes = manifest['binary_sha256'][name]
            _require(set(hashes) == {'cli', 'mcp', 'gpu'} and all(_valid_hex(h, 64) for h in hashes.values())
                     and log['binary_sha256'] == hashes, 'binary drift')
        _require(log['argv'] == expected and log['environment'] == runtime_env(paths, name, expected),
                 'bootstrap command drift')
    matrices = manifest['matrices']
    for matrix in MATRICES:
        _require([r['id'] for r in matrices[matrix]] == [k for k, _ in CHECKS[matrix]],
                 'missing, duplicate or unknown check')
    plan['audit-controls'] = control_commands()
    licenses = {}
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
            if name != 'm0-corpus':
                _require(log['binary_sha256'] == manifest['binary_sha256'], f'binary drift {name}')
            if name == 'audit-controls':
                _require(log['cwd_entries'] == 0, 'control CWD polluted')
            check_output(name, log)
            if name == 'license' and argv[-1] != '-v':
                _require(licenses.setdefault(argv[-1], log['stdout']) == log['stdout'], 'license rerun drift')


def runtime_env(paths, name, argv):
    env = dict(CARGO_BUILD_JOBS='6', CARGO_TARGET_DIR=str(paths['target']), ENERGON_M0_CORPUS_DIR=str(paths['corpus']),
               ENERGON_D5_BIN_DIR=str(paths['release']))
    if measured_gate(argv) == 'grid':
        env.update(GRID_ENV)
    return env


def audit_report(manifest: Mapping[str, Any]) -> dict:
    """Derive the reviewer report from the same measurements used by the gate."""
    matrix_summary = {
        matrix: {
            "items": len(rows),
            "commands": sum(len(row["evidence"]) for row in rows),
            "passed": sum(row.get("status") == "PASS" for row in rows),
            "failed": sum(row.get("status") == "FAIL" for row in rows),
            "blocked": sum(row.get("status") == "BLOCKED" for row in rows),
            "blocking_count": sum(int(row.get("blocking_count", 0)) for row in rows),
        }
        for matrix, rows in manifest["matrices"].items()
    }
    return {
        "v3_measurements": next(r for r in manifest["matrices"]["benchmarks"]
                                if r["id"] == "m3-v3").get("measurements", {}),
        "schema": "energon.m3.w1.audit-report/3",
        "profile": manifest["profile"],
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


def write_audit_artifacts(out: Path, manifest: Mapping[str, Any]) -> None:
    write_json(out/'audit-report.json', audit_report(manifest))
    rerun = out / "rerun-m3-w1.sh"
    script = "#!/bin/sh\nset -eu\n"
    script += 'repo="${1:-$(git rev-parse --show-toplevel)}"\nout="${2:-$(mktemp -d)}"\n'
    script += f'sha={manifest["commit_sha"]}\ntree={manifest["tree_sha"]}\n'
    script += """unset CARGO_TARGET_DIR ENERGON_D5_BIN_DIR ENERGON_M0_CORPUS_DIR
export CARGO_BUILD_JOBS=6
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [ "$(git -C "$repo" rev-parse HEAD)" != "$sha" ]; then
    git clone --quiet --no-local --no-checkout "$repo" "$work/source"
    repo=$work/source
    git -C "$repo" checkout --quiet --detach "$sha"
fi
test "$(git -C "$repo" rev-parse HEAD)" = "$sha"
test "$(git -C "$repo" rev-parse 'HEAD^{tree}')" = "$tree"
echo "$out"
python3 -B "$repo/benchmarks/m3/audit_m3_w1.py" --out "$out"
(cd "$out" && shasum -a 256 -c SHA256SUMS)
"""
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
    parser.add_argument('--corpus', type=Path)
    parser.add_argument('--manifest', type=Path)
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--probe-session', type=Path, help=argparse.SUPPRESS)
    parser.add_argument('--probe-metal', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--release', action='store_true', help=argparse.SUPPRESS, dest='probe_release')
    args = parser.parse_args(argv)
    try:
        if args.manifest:
            root = args.manifest.resolve().parent
            path = args.manifest.resolve()
            if path.name == 'audit-report.json':
                path = root/'m3-w1-audit-manifest.json'
            manifest = json.loads(path.read_text())
            report = json.loads((root/'audit-report.json').read_text())
            _require(canonical(report) == canonical(audit_report(manifest)), 'audit report drift')
            validate_manifest(manifest, evidence_root=root)
            _require((root/'SHA256SUMS').read_text() == inventory(root), 'inventory mismatch')
        else:
            _require(args.out is not None, 'missing output directory')
            out = _outside_root(args.out, 'output')
            if args.probe_metal:
                _require(args.probe_release, 'Release probe required')
                probe_metal(out)
                return 0
            _require(not args.probe_release, 'unexpected profile')
            if args.probe_session:
                sigkill_recovery(args.probe_session, out)
                return 0
            manifest = build_manifest(out=out, corpus=args.corpus,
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
    except AuditError as exc:
        print('FAIL M3-W1 audit', str(exc).replace('PASS', '[redacted]'), file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError, TypeError, IndexError, AttributeError, StopIteration,
            subprocess.SubprocessError):
        print('FAIL M3-W1 audit', file=sys.stderr)
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
