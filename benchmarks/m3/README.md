# M3-V3 stress evidence

`bench_m3_v3.py` is the reproducible entry point for the large-scene and hot-history measurements. It writes stdout, stderr, and JSON summaries only to the directory supplied with `--out`. Keep that directory outside the repository.

The frozen M0 corpus is supplied with `--corpus`. The script exports `ENERGON_M0_CORPUS_DIR` and selects `target/debug` or `target/release` for `ENERGON_D5_BIN_DIR` automatically.

## Standard mixed scene

Run the 1M-face, 1M-SH3 Metal fixture with process-tree RSS sampling and the R6 384² control sample.

```sh
python3 -B benchmarks/m3/bench_m3_v3.py \
  --standard --standard-faces 1000000 --standard-gaussians 1000000 \
  --r6-samples 800 --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out /private/tmp/energon-m3-v3-evidence/standard-debug
python3 -B benchmarks/m3/bench_m3_v3.py --release \
  --standard --standard-faces 1000000 --standard-gaussians 1000000 \
  --r6-samples 800 --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out /private/tmp/energon-m3-v3-evidence/standard-release
```

The standard fixture records eight immediate frames across initial, two mixed edits, both undo steps, both redo steps, and redo-repeat. Each record includes scene revision, Mesh and Gaussian object revisions, marker geometry, pixel hash, owner hash, depth hash, and logical GPU upload bytes. The fixture rejects a mismatched frame revision, rejects reused hashes on forward edits with a stale-frame negative control, compares undo and redo payloads with their semantic source frames, and requires the repeated redo frame to be byte-identical.

RSS is sampled across the Cargo process and descendants. It is reported in `summary.json` as `peak_rss_bytes`. GPU bytes are the explicit upload budget accounting returned by the frame and are reported as `gpu_peak_upload_bytes`. They are separate measurements on Apple unified memory.

The mixed-frame upload counter is an exact allocation sum. For the 1M-face,
1M-row fixture, the fixed terms are 88,000,064 bytes for the expanded Mesh
vertex stream and camera uniform, plus 64,002,388 bytes for Gaussian input,
parameters, and the 384² tile directory, for a fixed subtotal of 152,002,452
bytes. The visible Gaussian marker creates a required tile-reference stream.
Each reference is four bytes, so frames with six and nine references are
152,002,476 and 152,002,488 bytes respectively. The latter is the expected
same-host peak for this fixture. `upload_breakdown` in each frame line records
all components and the test asserts that their sum equals `upload_bytes`, so
the dynamic 36-byte difference cannot be hidden as a lifecycle or accounting
adjustment.

The R6 values are conservative whole-render upper bounds for CPU-side preparation at 384². They include the synchronous render call and are reported separately for orthographic and perspective cameras. Run the command twice on the same host when a repeatability control is needed. This change does not alter the #58 production algorithm or its exact-zero occlusion contract, so there is no claimed algorithmic speedup. The repeat run is a same-host control and documents the safe decision to retain the existing path.

## Hot undo and redo

```sh
python3 -B benchmarks/m3/bench_m3_v3.py --faces 10000000 \
  --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out /private/tmp/energon-m3-v3-evidence/hot-undo-debug
python3 -B benchmarks/m3/bench_m3_v3.py --release --faces 10000000 \
  --corpus "$ENERGON_M0_CORPUS_DIR" \
  --out /private/tmp/energon-m3-v3-evidence/hot-undo-release
```

The Rust fixture uses 100 warm-up iterations and 100 measured iterations. It prints P50, P95, and max for undo, P95 for redo, stable storage usage, and the root-switch incremental-CoW path marker. The test asserts that storage usage remains equal to the pre-sample value on every measured iteration.

The complete gate command uses the same frozen corpus and also sets `ENERGON_D5_BIN_DIR` explicitly before running all ignored targets. Raw logs, PNGs, and generated assets stay outside the repository.
