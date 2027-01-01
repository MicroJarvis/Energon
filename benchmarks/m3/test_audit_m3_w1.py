#!/usr/bin/env python3
"""Offline M3-W1 controls. No test writes to the checkout or caller's CWD."""
from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("audit_m3_w1_target", HERE / "audit_m3_w1.py")
assert SPEC is not None and SPEC.loader is not None
AUDIT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(AUDIT)


def synthetic_measurement(kind, profile):
    """Synthetic logs for parser tests only. Never invoke a compiler or GPU."""
    result = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;'
    if kind == 'metal':
        fixture = AUDIT.ROOT/'crates/gpu/tests/m3_v3_standard.rs'
        lines = ['renderer_sha256=' + 'f'*64 + ' rss_bytes=[1024,4096]',
                 f'renderer pid=7 profile={profile} fixture_sha256={AUDIT.sha256_file(fixture)}',
                 'metal pid=7 registry=42 initial=512 device=fixture']
        for index, label in enumerate(AUDIT.FRAME_LABELS):
            rev = min(index, 6)
            pose = (1, 2, 3, 2, 1, 2, 3, 3)[index]
            lines.append(f'frame label={label} scene_rev={rev} mesh_rev={rev+1} gaussian_rev={rev+1} '
                         f'mesh_marker=[{pose}] gaussian_marker=[{pose}] pixel_hash={pose:016x} '
                         f'owner_hash={pose:016x} depth_hash={pose:016x} '
                         'upload_bytes=152002488 mesh_vertex_bytes=88000000 mesh_uniform_bytes=64 '
                         'mesh_patch_bytes=0 gaussian_input_bytes=64000000 gaussian_parameters_bytes=80 '
                         'gaussian_directory_bytes=2308 gaussian_reference_bytes=36 tile_references=9 '
                         f'allocation_exact=true stale=false pid=7 profile={profile} currentAllocatedSize_peak=400000000 '
                         'end=1024 polls=99')
        lines += ['stale_negative_control=detected reused_hashes=true', 'stale_revision_negative_control=detected']
        lines.append('standard_faces=1000000 gaussian_rows=1000000 adapter=fixture gpu_peak_upload=152002488 '
                     'zero_stale_frames=8 repeat_equal=true')
        return '\n'.join([*lines, result]), ''
    # Exactly ten high observations in opposite tails. Index 190 is the first
    # high element in either independently sorted column. Equality must pass.
    lines = ['test m3_hot_undo_probe ... ' + AUDIT.GRID_DEFINITION]
    for i in range(200):
        undo = 5000000 if i < 10 else 1500000
        redo = 5000000 if i >= 190 else 2000000
        lines.append(f'sample fixture=grid index={i} undo_ns={undo} redo_ns={redo}')
    lines.append('faces=10000000 fixture=grid warmup_pairs=10 measured_pairs=200 '
                 'undo_us_p50=1500 undo_us_p95=5000 undo_us_max=5000 redo_us_p50=2000 '
                 'redo_us_p95=5000 redo_us_max=5000 usage=(182000000, 0) '
                 'usage_stable=true path=root_switch_incremental_cow')
    stderr = f'Running tests/m3_v3_stress.rs (/fixture/{profile}/deps/m3_v3_stress-test)'
    return '\n'.join([*lines, result]), stderr


class AuditTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name).resolve()
        self.paths = dict(out=self.out, corpus=self.out/'corpus', target=self.out/'cargo-target',
                          release=self.out/'release')
        self.plan = AUDIT.command_map(**self.paths)

    def fixture(self):
        # Simulate host discovery and isolate structural validation from the per-suite parsers.
        samples = [dict(path=f'{i:02}.obj', bytes=1, sha256='d'*64) for i in range(42)]
        git = ('a'*40, 'b'*40, 'c'*40)
        host = ({'rustc': 'test'}, {'chip': 'fixture', 'memory_bytes': 2**30})
        digest = AUDIT.sample_manifest_digest(samples)
        binding = AUDIT.make_binding(*git, *host, digest)
        for key, value in [('FROZEN_SHA', digest), ('checkout', lambda: git),
                           ('host_metadata', lambda: host), ('check_output', lambda *args: None)]:
            mock = patch.object(AUDIT, key, value)
            mock.start()
            self.addCleanup(mock.stop)
        m = dict(schema=AUDIT.SCHEMA, **binding, rounds=5, status='PASS', blocking_count=0,
                 sample_manifest=samples, matrices=AUDIT.default_items(binding),
                 controls={'id': 'audit-controls', **binding}, bootstrap=[], binary_sha256={},
                 paths={k: str(v) for k, v in self.paths.items()})
        for name in ['generate', 'release']:
            path = self.out/f'bootstrap-{name}.json'
            log = dict(binding=binding, returncode=0)
            if name == 'generate':
                log['argv'] = [sys.executable, '-B', str(AUDIT.ROOT/'benchmarks/m0/generate.py'),
                               str(self.paths['corpus'])]
            else:
                log['argv'] = AUDIT.BUILD
                log['binary_sha256'] = m['binary_sha256'][name] = dict.fromkeys(('cli','mcp','gpu'), 'a'*64)
            log['environment'] = AUDIT.runtime_env(self.paths, name, log['argv'])
            AUDIT.write_json(path, log)
            m['bootstrap'].append(AUDIT.evidence(path))
        self.plan['audit-controls'] = AUDIT.control_commands()
        for row in [m['controls'], *(r for rows in m['matrices'].values() for r in rows)]:
            name = row['id']
            row.update(status='PASS', blocking_count=0, command=self.plan[name], evidence=[])
            for index, argv in enumerate(row['command'], 1):
                path = self.out/f'{name}-{index}.json'
                log = dict(argv=argv, binding=binding, returncode=0, stdout='',
                           environment=AUDIT.runtime_env(self.paths, name, argv))
                log.update(binary_sha256=m['binary_sha256'], cwd_entries=0)
                kind = AUDIT.measured_gate(argv)
                if kind:
                    profile = 'release'
                    log['stdout'], log['stderr'] = synthetic_measurement(kind, profile)
                AUDIT.write_json(path, log)
                entry = AUDIT.evidence(path)
                row['evidence'].append(entry)
                if kind:
                    key, values = AUDIT.measure(log)
                    row.setdefault('measurements', {})[key] = dict(values=values, evidence=entry, binding=binding)
        self.validate(m)
        return m

    def validate(self, manifest):
        AUDIT.validate_manifest(manifest, evidence_root=self.out)

    def reject(self, manifest):
        with self.assertRaises(AUDIT.AuditError):
            self.validate(manifest)

    def test_missing_matrix(self):
        m = self.fixture()
        del m['matrices']['quality']
        self.reject(m)

    def test_unknown_row(self):
        m = self.fixture()
        m['matrices']['protocol'][0]['id'] = 'unknown'
        self.reject(m)

    def test_duplicate_and_missing_rows(self):
        m = self.fixture()
        rows = m['matrices']['recovery']
        rows.pop()
        self.reject(m)
        rows.append(rows[0])
        self.reject(m)

    def test_row_identity_drift(self):
        m = self.fixture()
        for key in ['profile', 'commit_sha', 'tree_sha', 'parent_sha', 'toolchain', 'device', 'sample_manifest_sha256']:
            with self.subTest(key=key), patch.dict(m['matrices']['benchmarks'][0], {key: 'changed'}):
                self.reject(m)

    def test_frozen_hash_and_paths(self):
        m = self.fixture()
        for key, value in [('path', '../outside'), ('path', '/abs'), ('bytes', 2), ('sha256', 'e'*64)]:
            with patch.dict(m['sample_manifest'][0], {key: value}):
                self.reject(m)

    def test_missing_round(self):
        m = self.fixture()
        m['controls']['evidence'].pop()
        self.reject(m)

    def test_unclosed_blockers(self):
        m = self.fixture()
        m['blocking_count'] = 1
        self.reject(m)
        m['blocking_count'] = 0
        for status, count in [('FAIL', 0), ('BLOCKED', 1), ('PASS', 1), ('PASS', False)]:
            with patch.dict(m['matrices']['quality'][0], status=status, blocking_count=count):
                self.reject(m)

    def test_tampered_evidence(self):
        m = self.fixture()
        (self.out/'protocol-judge-1.json').write_text('{}')
        self.reject(m)

    def test_rehashed_nonzero_exit(self):
        m = self.fixture()
        path = self.out/'gpu-check-1.json'
        data = json.loads(path.read_text())
        data['returncode'] = 1
        AUDIT.write_json(path, data)
        m['matrices']['quality'][-2]['evidence'][0] = AUDIT.evidence(path)
        self.reject(m)

    def test_invalid_binary_hash(self):
        m = self.fixture()
        m['binary_sha256']['release']['gpu'] = 'b'*64
        self.reject(m)

    def test_injected_command(self):
        m = self.fixture()
        m['matrices']['recovery'][0]['command'] = [['true']]
        self.reject(m)

    def test_cli_fail_closed_and_cwd_clean(self):
        manifest = self.out/'manifest.json'
        AUDIT.write_json(manifest, {'status': 'PASS', 'blocking_count': 1})
        for args in [['--manifest', manifest], ['--out', HERE], ['--out', self.out, '--rounds', '4']]:
            result = subprocess.run([sys.executable, '-B', HERE/'audit_m3_w1.py', *args], cwd=self.out,
                                    capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn('PASS', result.stdout + result.stderr)
        self.assertEqual(list(self.out.iterdir()), [manifest])

    def test_unsafe_out(self):
        (self.out/'link').symlink_to(HERE)
        for path in [self.out, self.out/'link', HERE]:
            with self.assertRaises(AUDIT.AuditError):
                AUDIT.external_output(path)

    def test_complete_map(self):
        self.assertEqual(set(self.plan), {key for rows in AUDIT.CHECKS.values() for key, _ in rows})
        for commands in self.plan.values():
            self.assertTrue(commands and all(c[0] in [sys.executable, 'cargo', 'file', 'otool']
                                             or c[0].startswith(str(self.out)) for c in commands))
        self.assertNotIn('debug', str(self.plan))
        self.assertIn('--release', AUDIT.BUILD)
        for commands in self.plan.values():
            for cmd in commands:
                if cmd[:2] in (['cargo', 'test'], ['cargo', 'clippy']) or '--standard' in cmd or '--fixture' in cmd:
                    self.assertIn('--release', cmd)
        self.assertEqual(self.plan['cargo-tests-release'], [[
            'cargo', 'test', '--release', '--workspace', '--all-targets', '--offline', '--locked',
            '--', '--include-ignored', '--test-threads=1']])

    def test_aggregate_counts(self):
        name = 'cargo-tests-release'
        log = dict(argv=self.plan[name][0], returncode=0, stderr='')
        def result(n):
            return f'test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;\n'
        required = AUDIT.CANCEL_UNIT | AUDIT.CANCEL_PROTOCOL
        lines = ''.join(f'test {case} ... ok\n' for case in required) + ''.join(
            f'test other_{i} ... ok\n' for i in range(986-len(required)))
        AUDIT.check_output(name, dict(log, stdout=lines+result(205)+result(781)))
        for output in [lines+result(205), lines+result(974), lines+result(987), result(986),
                       lines+result(986).replace('0 ignored', '1 ignored'),
                       lines+result(986).replace('0 failed', '1 failed'),
                       lines.replace('engine::cancel_test', 'other')+result(986),
                       lines+result(986)+'test result: FAILED', '986 passed']:
            with self.assertRaises(AUDIT.AuditError):
                AUDIT.check_output(name, dict(log, stdout=output))

    def test_duplicate_test_names_do_not_change_result_count(self):
        name = 'cargo-tests-release'
        log = dict(argv=self.plan[name][0], returncode=0, stderr='')
        def result(n):
            return f'test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;\n'
        required = sorted(AUDIT.CANCEL_UNIT | AUDIT.CANCEL_PROTOCOL)
        names = required + ['front_end::same_name'] * 3 + [f'other_{i}' for i in range(986 - len(required) - 3)]
        output = ''.join(f'test {case} ... ok\n' for case in names) + result(986)
        AUDIT.check_output(name, dict(log, stdout=output))
        with self.assertRaises(AUDIT.AuditError):
            AUDIT.check_output(name, dict(log, stdout=''.join(
                f'test {case} ... ok\n' for case in names) + result(985)))

    def test_two_post_commit_targets_required(self):
        name = 'post-commit-release'
        with self.assertRaises(AUDIT.AuditError):
            AUDIT.check_output(name, dict(argv=self.plan[name][0], returncode=0, stderr='',
                stdout='test result: ok. 91 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;'))

    def test_failed_round_cannot_be_overwritten(self):
        row = dict(id='fmt', evidence=[])
        env = AUDIT.runtime_env(self.paths, 'fmt', [])
        AUDIT.record_row(row, [[sys.executable, '-c', f'raise SystemExit({code})'] for code in [1, 0]],
                         self.out, env, {})
        self.assertEqual((row['status'], row['blocking_count']), ('FAIL', 1))
        self.assertIn('fmt-1.json', row['failure'][0])

    def test_missing_executable(self):
        with self.assertRaises(AUDIT.AuditError):
            AUDIT._binary_paths(self.out)

    def test_skipped_suite(self):
        with self.assertRaises(AUDIT.AuditError):
            AUDIT.check_output('test-judge', dict(argv=self.plan['test-judge'][0], returncode=0,
                               stdout='', stderr='Ran 14 tests in 1.0s\n\nOK (skipped=1)'))

    def corrupt_measurement(self, key, change, reason):
        """Re-seal every affected digest so only semantic rejection can pass."""
        m = self.fixture()
        row = next(r for r in m['matrices']['benchmarks'] if r['id'] == 'm3-v3')
        entry = row['measurements'][key]['evidence']
        path = self.out/entry['path']
        log = json.loads(path.read_text())
        original = log['stdout']
        log['stdout'] = change(original)
        self.assertNotEqual(log['stdout'], original)
        AUDIT.write_json(path, log)
        entry.update(AUDIT.evidence(path))
        self.cli_reject(m, reason)

    def cli_reject(self, manifest, reason, edit_report=None):
        path = self.out/'m3-w1-audit-manifest.json'
        AUDIT.write_json(path, manifest)
        AUDIT.write_audit_artifacts(self.out, manifest)
        if edit_report:
            report = self.out/'audit-report.json'
            data = json.loads(report.read_text())
            edit_report(data)
            AUDIT.write_json(report, data)
            (self.out/'SHA256SUMS').write_text(AUDIT.inventory(self.out))
        for source in (path, self.out/'audit-report.json'):
            proc = subprocess.run([sys.executable, '-B', HERE/'audit_m3_w1.py', '--manifest', source],
                                  cwd=self.out, text=True, capture_output=True)
            self.assertNotEqual(proc.returncode, 0)
            self.assertNotIn('PASS', proc.stdout + proc.stderr)
            self.assertIn(reason, proc.stderr)

    def test_metal_peak_missing(self):
        self.corrupt_measurement('metal-release', lambda s: s.replace('currentAllocatedSize_peak=',
                                                                    'upload_bytes=', 1),
                                 'Metal missing peak or frame-end observation')

    def test_metal_incomplete_frames(self):
        self.corrupt_measurement('metal-release', lambda s: s.replace('frame label=edited ', 'lost '),
                                 'Metal missing frame')

    def test_metal_end_missing(self):
        self.corrupt_measurement('metal-release', lambda s: s.replace(' end=', ' absent=', 1),
                                 'Metal missing peak or frame-end observation')

    def test_metal_growth(self):
        def growth(raw):
            for i in range(8):
                raw = raw.replace(' end=1024 ', f' end={1100+i} ', 1)
            return raw
        self.corrupt_measurement('metal-release', growth, 'Metal accumulating frame-end allocations')

    def test_metal_zero_polls(self):
        self.corrupt_measurement('metal-release', lambda s: s.replace('polls=99', 'polls=0', 1),
                                 'Metal invalid peak or frame-end observation')

    def test_missing_grid_profile(self):
        manifest = self.fixture()
        row = next(r for r in manifest['matrices']['benchmarks'] if r['id'] == 'm3-v3')
        row['command'] = [cmd for cmd in row['command'] if not (
            AUDIT.measured_gate(cmd) == 'grid' and '--release' in cmd)]
        self.cli_reject(manifest, 'V3 missing profile command')

    def test_grid_duplicate_disguised(self):
        self.corrupt_measurement('grid-release', lambda s: s.replace('fixture=grid', 'fixture=duplicate'),
                                 'grid sample identity')
        self.corrupt_measurement('grid-release', lambda s: s.replace('shared_vertices=5004501',
                                                                     'shared_vertices=4'),
                                 'grid topology mismatch')
        self.corrupt_measurement('grid-release', lambda s: s.replace('182000000', '121000000'),
                                 'grid storage mismatch')

    def test_grid_short_series(self):
        self.corrupt_measurement('grid-release', lambda s: '\n'.join(
            l for l in s.splitlines() if 'index=199 ' not in l), 'grid requires 200 pairs')

    def test_grid_undo_only_slow(self):
        self.corrupt_measurement('grid-release', lambda s: s.replace('undo_ns=5000000', 'undo_ns=5000001'),
                                 'grid undo P95 exceeds 5000 us')

    def test_grid_redo_only_slow(self):
        self.corrupt_measurement('grid-release', lambda s: s.replace('redo_ns=5000000', 'redo_ns=5000001'),
                                 'grid redo P95 exceeds 5000 us')

    def test_report_measurement_missing(self):
        self.cli_reject(self.fixture(), 'audit report drift',
                        lambda report: report['v3_measurements'].pop('metal-release'))

    def test_probe_pid_drift(self):
        self.corrupt_measurement('metal-release', lambda s: s.replace('metal pid=7', 'metal pid=8'),
                                 'Metal renderer identity')

    def test_grid_profile_switch(self):
        m = self.fixture()
        row = next(r for r in m['matrices']['benchmarks'] if r['id'] == 'm3-v3')
        entry = row['measurements']['grid-release']['evidence']
        path = self.out/entry['path']
        log = json.loads(path.read_text())
        log['stderr'] = log['stderr'].replace('/release/', '/debug/')
        AUDIT.write_json(path, log)
        entry.update(AUDIT.evidence(path))
        self.cli_reject(m, 'grid profile mismatch')

    def test_v3_threshold_and_percentile(self):
        for argv in self.plan['m3-v3']:
            if AUDIT.measured_gate(argv) != 'grid':
                continue
            profile = 'release'
            raw, stderr = synthetic_measurement('grid', profile)
            key, result = AUDIT.check_output('m3-v3', dict(argv=argv, stdout=raw, stderr=stderr,
                                                           returncode=0))
            self.assertEqual(key, 'grid-' + profile)
            self.assertEqual(result['p95_ns'], dict(undo=5000000, redo=5000000))

    def test_debug_cannot_substitute_metal(self):
        self.corrupt_measurement('metal-release', lambda s: s.replace('profile=release', 'profile=debug'),
                                 'Metal renderer identity')

    def test_metal_missing_profile(self):
        m = self.fixture()
        row = next(r for r in m['matrices']['benchmarks'] if r['id'] == 'm3-v3')
        row['measurements'].pop('metal-release')
        self.cli_reject(m, 'V3 measurement or profile drift')

    def test_upload_and_rss(self):
        self.corrupt_measurement('metal-release', lambda s: s.replace('tile_references=9', 'tile_references=8'),
                                 'logical upload mismatch')
        self.corrupt_measurement('metal-release', lambda s: s.replace('1024,4096', '1024,805306369'),
                                 'Metal RSS sampling or limit')

    def test_evidence_binding_and_blocker_cli(self):
        m = self.fixture()
        row = next(r for r in m['matrices']['benchmarks'] if r['id'] == 'm3-v3')
        with patch.dict(row, profile='debug'):
            self.cli_reject(m, 'V3 binding drift')
        m['blocking_count'] = 1
        self.cli_reject(m, 'audit incomplete or blocked')

    def test_missing_sample(self):
        m = self.fixture()
        m['sample_manifest'].pop()
        self.reject(m)


if __name__ == '__main__':
    unittest.main()
