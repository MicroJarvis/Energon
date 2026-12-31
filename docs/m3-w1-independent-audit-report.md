# M3-W1 independent same-SHA audit report

## Scope and baseline

This report records the independent audit implementation created from the
exact `origin/main` baseline `a4ece0e53c229085640516457f49f62f51bd57f0`.
The implementation is confined to the M3 benchmark script, its negative
controls and this report. It does not modify Cargo manifests, lock files,
crate sources or earlier benchmark directories.

The audit uses Python standard library modules only. It supports an external
binary directory, `CARGO_TARGET_DIR`, `ENERGON_M0_CORPUS_DIR` and an external
output directory. It refuses repository paths for the binary, corpus, target
and output locations. Commands execute with the repository as their working
directory, while the runner compares Git status before and after execution to
catch writes or CWD pollution.

## Manifest contract

The stable top-level fields are `commit_sha`, `tree_sha`, `parent_sha`,
`toolchain`, `device`, `sample_manifest_sha256`, `matrices`,
`blocking_count` and `status`. The manifest also records `schema`, `rounds` and
the complete frozen `sample_manifest`. Every row repeats all binding fields.

The four matrices are `protocol`, `benchmarks`, `recovery` and `quality`.
They contain 25 required rows covering the protocol, M3-V1 through M3-V4,
M3-W2 documentation, M0 and M2-U3, recovery controls, and engineering and
license gates listed in the dispatch. A row is accepted only when its status,
blocker count and evidence hashes agree. The validator recomputes the sample
manifest digest and every evidence digest, checks all row bindings for drift,
and rejects any missing or unknown row. A nonzero blocker forces `FAIL`.

## Reproducible commands

Run the negative controls with

```sh
python3 -B -m unittest -v benchmarks/m3/test_audit_m3_w1.py
```

Run the existing M3 regression controls together with the new audit controls
with

```sh
python3 -B -m unittest -v \
  benchmarks/m3/test_audit_m3_w1.py \
  benchmarks/m3/test_bench_m3_v2.py \
  benchmarks/m3/test_bench_m3_v3.py \
  benchmarks/m3/test_bench_m3_v4.py \
  benchmarks/m3/test_replay_m3_v1.py \
  benchmarks/m3/test_verify_m3_w2_docs.py
```

Prepare an external JSON command map for the required project gates, then run

```sh
python3 -B benchmarks/m3/audit_m3_w1.py \
  --commands-file "$EVIDENCE_DIR/commands.json" \
  --bin-dir "$EVIDENCE_DIR/release" \
  --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out "$EVIDENCE_DIR/m3-w1-audit"
```

Validate the resulting manifest independently with

```sh
python3 -B benchmarks/m3/audit_m3_w1.py \
  --manifest "$EVIDENCE_DIR/m3-w1-audit/m3-w1-audit-manifest.json"
```

## Results from this checkout

The new test module passed 15 tests. The combined M3 control run passed 64
tests. `cargo metadata --locked --offline --no-deps --format-version 1` passed.
Debug and Release all-target include-ignored runs each passed 205 tests with
zero failures and zero ignored tests. The script syntax check and diff
whitespace check are part of the local review.

The audit runner was also invoked without a command map as a deliberate
blocking control. It produced a structured manifest with all 25 required rows
and returned nonzero with `status=FAIL` and `blocking_count=25`. This is the
expected result because no gate command was supplied. The runner did not print
`PASS`, and the unresolved rows remain visible in the manifest.

The complete protocol, post-commit, M0, M2-U3, M3-V1, M3-W2, M3-V2, M3-V3,
M3-V4, cold-history, cold-EOF, version-bundle, DirectorySync, SIGKILL,
bad-file, self-check, GPU and Mach-O command set was not executed in this
implementation session. The available baseline exposes 205 Rust tests per
profile, so the requested 974/974 count is not present in this checkout. No
external frozen corpus, D5 binary set, hardware capture and command map were
provided to this child worktree.
Those items remain explicit blockers. The validator is designed to preserve
that `FAIL` state until every command has five successful rounds with matching
metadata and hashed evidence.

## Negative controls

The tests cover missing and unknown matrix rows, commit and tree drift,
toolchain and device drift, sample and evidence hash tampering, absolute sample
paths, unsorted or duplicate samples, inconsistent blocker counts, unresolved
blockers, nonempty output directories, repository output paths, missing command
maps and round counts other than five. A failing subprocess or missing command
cannot be hidden by editing a summary field.

## Changed files

- `benchmarks/m3/audit_m3_w1.py`
- `benchmarks/m3/test_audit_m3_w1.py`
- `benchmarks/m3/README.md`
- `docs/m3-w1-independent-audit-report.md`
