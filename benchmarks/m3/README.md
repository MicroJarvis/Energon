# M3-V2 cold-start and package benchmark

Run the benchmark from the repository root with

```sh
python3 benchmarks/m3/bench_m3_v2.py
```

The command performs an offline, locked release build of the CLI, MCP and GPU
executables. It then launches a fresh process for every sample. The default
run collects 50 cold samples, warms the local file cache with 10 more fresh
processes, and collects 200 first-packet samples. Use `--skip-build` when the
release binaries are already present. `--bin-dir` selects an explicit binary
directory. Without it, the script uses `CARGO_TARGET_DIR/release` when that
variable is set and otherwise uses `target/release`.

The JSON output includes the individual executable sizes, the core install set
(`energon` plus `energon-mcp`), and the complete install set with the sibling
GPU executable. Timing values are in milliseconds and use nearest-rank P50,
nearest-rank P95, and maximum values. No report or binary is written by the
script.

The CLI and MCP paths remain CPU-only. Each run checks a CLI inspect plus
load/on/select sequence and a real MCP initialize, initialized notification,
tools/list, and tools/call inspect exchange. A temporary `energon-gpu` probe in
the process environment and `DYLD_PRINT_LIBRARIES` on macOS verify that these
non-render paths do not launch the GPU sibling or load Metal. The script fails
without printing `PASS` when the core package exceeds 15 MiB, CLI first-packet
P95 exceeds 30 ms, or CLI business and MCP round-trip P95 exceed 75 ms.

Run the offline negative controls with

```sh
python3 -B benchmarks/m3/test_bench_m3_v2.py -v
```

# M3-V3 stress evidence

`bench_m3_v3.py` is the reproducible entry point for the large-scene and hot-history measurements. It writes stdout, stderr, and JSON summaries only to the directory supplied with `--out`. Keep that directory outside the repository, for example `$(mktemp -d)`.

The frozen M0 corpus is supplied with `--corpus`. The script exports `ENERGON_M0_CORPUS_DIR` and selects the matching `target/debug` or `target/release` directory under `CARGO_TARGET_DIR` for `ENERGON_D5_BIN_DIR`. If `CARGO_TARGET_DIR` is set, the same absolute directory is used for both Cargo and the selected profile.

## Standard mixed scene

Run the 1M-face, 1M-SH3 Metal fixture with process-tree RSS sampling and the R6 384² control sample.

```sh
EVIDENCE_DIR="$(mktemp -d)"
python3 -B benchmarks/m3/bench_m3_v3.py \
  --standard --standard-faces 1000000 --standard-gaussians 1000000 \
  --r6-samples 800 --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out "$EVIDENCE_DIR/standard-debug"
python3 -B benchmarks/m3/bench_m3_v3.py --release \
  --standard --standard-faces 1000000 --standard-gaussians 1000000 \
  --r6-samples 800 --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out "$EVIDENCE_DIR/standard-release"
```

The standard fixture records eight immediate frames across initial, two mixed edits, both undo steps, both redo steps, and redo-repeat. Each record includes scene revision, Mesh and Gaussian object revisions, marker geometry, pixel hash, owner hash, depth hash, and logical GPU upload bytes. The fixture rejects a mismatched frame revision, rejects reused hashes on forward edits with a stale-frame negative control, compares undo and redo payloads with their semantic source frames, and requires the repeated redo frame to be byte-identical.

RSS is sampled across the Cargo process and descendants for the complete process lifetime. `summary.json` records the valid sample count, sampling failures, and `peak_rss_bytes`. A standard run fails with a nonzero exit code when sampling fails, no valid sample is obtained, or the process-tree peak exceeds 768 MiB. GPU bytes are the explicit logical upload accounting returned by each frame and are reported separately from Apple unified-memory device allocation and residency. The Metal allocation measurement boundary is the GPU fixture's device-side counter and capture window, while the process-tree RSS boundary is the Cargo test process and all descendants.

`allocation_exact` validates only conservation of the logical upload ledger. It does not claim a Metal device allocation, resident byte count, or GPU footprint. For the 1M-face, 1M-row fixture, the logical upload ledger is `152002452 + 4 * dynamic_reference_count` bytes. The fixed value is a property of this standard fixture's components, and no artificial fixed GPU limit is applied. `upload_breakdown` in each frame line records all components and the test asserts that their sum equals `upload_bytes`. Metal device allocation and residency must be recorded by an independent capture with its stated measurement boundary.

The R6 values are conservative whole-render upper bounds for CPU-side preparation at 384². They include the synchronous render call and are reported separately for orthographic and perspective cameras. Run the command twice on the same host when a repeatability control is needed. This change does not alter the #58 production algorithm or its exact-zero occlusion contract, so there is no claimed algorithmic speedup. The repeat run is a same-host control and documents the safe decision to retain the existing path.

## Hot undo and redo

```sh
EVIDENCE_DIR="$(mktemp -d)"
python3 -B benchmarks/m3/bench_m3_v3.py --faces 10000000 \
  --fixture duplicate --samples 100 --warmup 10 \
  --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out "$EVIDENCE_DIR/hot-undo-duplicate-debug"
python3 -B benchmarks/m3/bench_m3_v3.py --release --faces 10000000 \
  --fixture grid --samples 200 --warmup 10 \
  --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out "$EVIDENCE_DIR/hot-undo-grid-release"
```

The Rust fixture retains the four-vertex repeated-face fixture and adds the 2500 × 2000 shared regular grid with 5,004,501 vertices and 10,000,000 triangles. Each run uses 10 warm-up pairs and measures 100 pairs by default. Repeat with `--samples 200` for the 200-pair run. Every measured pair is printed as a raw `undo_ns` and `redo_ns` sample, then each column is sorted independently. P50, P95, and max use the order statistic at `floor(n * percentile / 100)`, clamped to the final sample. The test asserts stable storage usage after every measured pair.

The complete gate command uses the same frozen corpus and also sets `ENERGON_D5_BIN_DIR` explicitly before running all ignored targets. Raw logs, PNGs, and generated assets stay outside the repository.

# M3-V4 same-machine ten-task comparison

`bench_m3_v4.py` is the M3-V4 runner and report gate. It keeps the three
comparison modes as `per-tool`, `json`, and `pipe`, and records both CLI and MCP
wire routes. Every sample stores complete request and response lines, decoded
receipts, `structuredContent`, `content[0].text` validation for MCP, elapsed
milliseconds, both offline tokenizer counts, retry attempts, and failure
reasons. The validator includes the session-initialization cost in a separate
field while the ordinary-task P95 gate uses the complete successful task wire.

The runner requires the frozen ten-task corpus to contain at least five samples
per task. It refuses to run when a task, asset companion, operation plan, route,
mode, retry record, or tokenizer is missing. A missing frozen asset is reported
as a failure and cannot be counted as a skipped or successful sample.

Use an external empty output directory and the release binary directory.

```sh
python3 -B benchmarks/m3/bench_m3_v4.py \
  --bin-dir "${CARGO_TARGET_DIR}/release" \
  --corpus "${ENERGON_M0_CORPUS_DIR}" \
  --output "$(mktemp -d)"
```

The command prints `PASS` only after all ten tasks, five samples, two repeats,
three modes, two wire routes, dual tokenizers, and all three hard thresholds
pass. To review a saved report without executing binaries, run

```sh
python3 -B benchmarks/m3/bench_m3_v4.py --validate-report /path/to/m3-v4-report.json
```

The M3-V4 runner now prepares and verifies the complete ten-task set. G01,
G02, G03, M03, and X02 are read from the frozen M0 corpus generated by
`benchmarks/m0/generate.py`, then checked by `benchmarks/m0/verify.py`. M01,
M02, M04, G04, and X01 are five-per-task deterministic compact fixtures built
from the existing M1/M2 fixture generators. Their manifest records SHA-256
values and explicitly marks them as synthetic compact fixtures. They are
useful for a reproducible same-machine protocol comparison and must not be
described as externally collected million-face assets.

Each configuration is run twice in a fresh process for every sample, mode, and
wire route. The resulting report contains 600 records, complete request and
response transcripts, all retry attempts and failures, and both `o200k_base`
and `cl100k_base` token counts. The report exposes P95 values with and without
session initialization, per-mode P95 values, and the relative `json` and
`pipe` savings versus `per-tool`. Validation enforces the equal-weighted 95%
gate, the 90% gate for every task, ordinary-task P95 of 3500 tokens including
initialization for every mode, and diagnostic-task P95 of 6000 tokens including
initialization for every mode.

The completed evidence package is kept outside the repository. A typical
replay command is

```sh
ENERGON_M0_CORPUS_DIR="$EVIDENCE_DIR/corpus" \
ENERGON_D5_BIN_DIR="$EVIDENCE_DIR/release" \
python3 -B benchmarks/m3/bench_m3_v4.py \
  --bin-dir "$EVIDENCE_DIR/release" \
  --corpus "$EVIDENCE_DIR/corpus" \
  --output "$EVIDENCE_DIR/v4-output"
```

Use an empty output directory outside the repository. The script also supports
automatic M0 generation when the supplied corpus directory is empty and can
validate a saved report with `--validate-report` without launching binaries.

The V4 wire accounting keeps request and response lines in separate contiguous
segments. The initialization-free distribution removes only the first request
and first response, and the report validator checks that the difference between
the initialized and uninitialized totals equals those two initialization lines
for both tokenizers. M0 plans contribute their core inspection exactly once
through the session prologue.

MCP receipts are checked against the M3-V1 contract. Successful responses omit
`isError` and use the exact `ok` or `ok:<scene>` text summary. Failed responses
set `isError` to true and carry a JSON summary object. A successful task also
needs the expected non-zero edit receipt, export readback and non-empty output,
dual-asset bundle manifest when applicable, and `render=ready` for render
tasks. The M01 mesh export uses a `.ply` output name to match its PLY input.

# M3-W1 independent same-SHA audit

R3 audits Release only. Use a clean checkout on a Mac with one Metal device,
the pinned Rust toolchain, Apple Clang, cached Cargo dependencies and both
offline Node tokenizer resources. Run from the checkout with an empty external
directory. Every Cargo build, test, Clippy check and native probe uses Release.

~~~sh
EVIDENCE_DIR="$(mktemp -d)"
unset CARGO_TARGET_DIR ENERGON_D5_BIN_DIR ENERGON_M0_CORPUS_DIR
export CARGO_BUILD_JOBS=6
python3 -B benchmarks/m3/audit_m3_w1.py --out "$EVIDENCE_DIR/audit"
python3 -B benchmarks/m3/audit_m3_w1.py   --manifest "$EVIDENCE_DIR/audit/m3-w1-audit-manifest.json"
(cd "$EVIDENCE_DIR/audit" && shasum -a 256 -c SHA256SUMS)
~~~

The runner generates and verifies the 42 frozen M0 inputs, builds all Release
targets, sets ENERGON_D5_BIN_DIR and runs the W1 controls five times in empty,
read-only directories. Each machine gate runs once with its required sample
count. The manifest binds every row to the Git commit, tree, parent, profile,
toolchain, device and frozen input digest. Logs after the build also record the
three executable hashes. The runner removes its own target and large generated
fixtures. An external CARGO_TARGET_DIR supplied by the caller is retained.
Optional --corpus and --bin-dir inputs must match the frozen digest and local
Release build respectively.

* Protocol covers PV1–PV9, 57 cases, 14 judge tests, both protocol targets and
  91 post-commit tests per client. V1 wire and W2 guide checks appear in the
  benchmark matrix alongside M0, U3, V2, V3 and all 600 V4 records.
* V3 keeps the standard RSS and upload checks. A separate native harness links
  the same Release libraries and imports the unchanged standard fixture. It
  samples MTLDevice.currentAllocatedSize inside the renderer and reads it at
  each of eight synchronous frame boundaries. The validator checks process-tree
  RSS, repeated poses, revision and payload identity, and the upload ledger.
  A separate 2500 × 2000 grid run measures 200 undo/redo pairs after ten warm-ups.
  The two sorted columns must each have index 190 at or below 5,000,000 ns.
  The additional repeated-face control cannot satisfy the grid requirement.
* Recovery covers eight cold-history routes, eight EOF cases, directory sync,
  an actual MCP SIGKILL and restart, bad geometry and invalid arguments.
* Quality covers formatting, offline locked Clippy, exactly 986 executed Rust
  tests including ignored cases and cancellation coverage, four reproducible
  license reports with nine tests, three self-checks, GPU and Mach-O checks.

The audit prints PASS only after validating all commands, evidence and zero
blockers. It keeps audit-report.json, m3-w1-audit-manifest.json, raw logs,
SHA256SUMS and rerun-m3-w1.sh under --out. To replay a saved audit from the
report-only delivery commit, run the following command. It checks out the
recorded commit in a disposable clone, verifies its tree and runs a fresh audit.

~~~sh
"$EVIDENCE_DIR/audit/rerun-m3-w1.sh" "$PWD" "$(mktemp -d)"
~~~

See [the independent audit report](../../docs/m3-w1-independent-audit-report.md)
for the exact audited revision and evidence locations.
