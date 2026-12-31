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
