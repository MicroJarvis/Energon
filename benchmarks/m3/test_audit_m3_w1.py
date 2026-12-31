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


class AuditTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name).resolve()
        self.paths = dict(out=self.out, corpus=self.out/'corpus', target=self.out/'cargo-target',
                          debug=self.out/'debug', release=self.out/'release')
        self.plan = AUDIT.command_map(**self.paths)

    def fixture(self):
        # Simulate host discovery and isolate structural validation from the per-suite parsers.
        samples = [dict(path=f'{i:02}.obj', bytes=1, sha256='d'*64) for i in range(42)]
        git = ('a'*40, 'b'*40, 'c'*40)
        host = ({'rustc': 'test'}, {'chip': 'fixture'})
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
        for name in ['generate', 'debug', 'release']:
            path = self.out/f'bootstrap-{name}.json'
            log = dict(binding=binding, returncode=0)
            if name == 'generate':
                log['argv'] = [sys.executable, '-B', str(AUDIT.ROOT/'benchmarks/m0/generate.py'),
                               str(self.paths['corpus'])]
            else:
                log['argv'] = ['cargo', 'build', '--locked', '--offline', '--workspace', '--all-targets']
                if name == 'release':
                    log['argv'].append('--release')
                log['binary_sha256'] = m['binary_sha256'][name] = dict.fromkeys(('cli','mcp','gpu'), 'a'*64)
            AUDIT.write_json(path, log)
            m['bootstrap'].append(AUDIT.evidence(path))
        self.plan['audit-controls'] = AUDIT.control_commands()
        for row in [m['controls'], *(r for rows in m['matrices'].values() for r in rows)]:
            name = row['id']
            row.update(status='PASS', blocking_count=0, command=self.plan[name], evidence=[])
            for index, argv in enumerate(row['command'], 1):
                path = self.out/f'{name}-{index}.json'
                AUDIT.write_json(path, dict(argv=argv, binding=binding, returncode=0,
                                            environment=AUDIT.runtime_env(self.paths, name, argv)))
                row['evidence'].append(AUDIT.evidence(path))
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
        for key in ['commit_sha', 'tree_sha', 'parent_sha', 'toolchain', 'device', 'sample_manifest_sha256']:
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
        for profile in ['debug', 'release']:
            cmd, = self.plan['cargo-tests-' + profile]
            self.assertEqual(cmd[:2], ['cargo', 'test'])
            self.assertTrue({'--all-targets', '--include-ignored', '--workspace'} <= set(cmd))
            self.assertEqual('--release' in cmd, profile == 'release')

    def test_aggregate_counts(self):
        name = 'cargo-tests-debug'
        log = dict(argv=self.plan[name][0], returncode=0, stderr='')
        def result(n):
            return f'test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;\n'
        AUDIT.check_output(name, dict(log, stdout=result(205)+result(769)))
        for output in [result(205), result(975), result(974).replace('0 ignored', '1 ignored'),
                       result(974)+'test result: FAILED', '974 passed']:
            with self.assertRaises(AUDIT.AuditError):
                AUDIT.check_output(name, dict(log, stdout=output))

    def test_two_post_commit_targets_required(self):
        name = 'post-commit-release'
        with self.assertRaises(AUDIT.AuditError):
            AUDIT.check_output(name, dict(argv=self.plan[name][0], returncode=0, stderr='',
                stdout='test result: ok. 91 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;'))

    def test_failed_round_cannot_be_overwritten(self):
        row = dict(id='fmt', evidence=[])
        env = AUDIT.runtime_env(self.paths, 'fmt', [])
        AUDIT.record_row(row, [[sys.executable, '-c', f'raise SystemExit({code})'] for code in [1, 0]],
                         self.out, env, {}, self.paths['debug'])
        self.assertEqual((row['status'], row['blocking_count']), ('FAIL', 1))
        self.assertIn('fmt-1.json', row['failure'][0])

    def test_missing_executable(self):
        with self.assertRaises(AUDIT.AuditError):
            AUDIT._binary_paths(self.out)

    def test_skipped_suite(self):
        with self.assertRaises(AUDIT.AuditError):
            AUDIT.check_output('test-judge', dict(argv=self.plan['test-judge'][0], returncode=0,
                               stdout='', stderr='Ran 14 tests in 1.0s\n\nOK (skipped=1)'))

    def test_missing_sample(self):
        m = self.fixture()
        m['sample_manifest'].pop()
        self.reject(m)


if __name__ == '__main__':
    unittest.main()
