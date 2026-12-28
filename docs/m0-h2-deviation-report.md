# Energon M0-H2 Deviation Report

R2 measurements were collected on December 28, 2026 from the current same-version Release build. This report records measured boundaries and implementation choices that affect interpretation.

## Token accounting

The machine had an offline MIT-licensed `gpt-tokenizer` 3.4.0 installation. The replay calls its local `dist/o200k_base.js` and `dist/cl100k_base.js` definitions directly. Counts are sums over complete raw request and response JSON lines. They exclude the trailing newline added by the line transport and exclude any target-model client wrapper, image token accounting, or server-side billing format. Exact raw payloads, UTF-8 bytes, Unicode character counts, and both tokenizer counts are preserved in `replay-results.json`.

## Measured performance deviation

G01-5 is measured end to end through load, preview, commit, and export. Its route medians range from the measured values in the baseline report and exceed the 2.5 s roadmap target on some routes. No P95 or fabricated target-compliance claim is made. RSS is sampled as a process-tree sum while the child is alive and reconciled with `ru_maxrss` from `wait4` on Darwin.

## Readback and GPU accounting

G02 uses the frozen room-frame header and the closed `crop_world_box` path. The reported result is 699,223 deletions and 300,777 retained rows for all five frozen cases. G03 uses `tint("-1m","1m",1.1,0.8)` and reports exactly the frozen 30,000, 60,000, 90,000, 120,000, and 150,000 changed-row counts across the five cases. M03 exports OBJ after clipping and runs `mesh.health` on the clipped scene. X02 runs all five Mesh plus Gaussian inputs and all four frozen views, with layer IoU and marker checks in every route. GPU `upload_bytes` comes from the independent `energon-gpu` subprocess and is never inferred from PNG size.

## Scope boundaries

The replay's independent file checks validate the engine's staged and independent readback receipts and require the exported file to exist and be non-empty. The repository's existing domain output verifier performs byte-exact encoded readback checks. The replay does not claim a separate third-party OBJ or PNG decoder beyond the repository verifier.

## Negative controls

A complete rollback trace is recorded in `failure_rollback`. The failed assertion returns nonzero semantic status, leaves revision zero and no objects, and leaves no `.energon-*` residue. The replay always invokes full corpus verification, including for a supplied existing corpus. A missing, renamed, or modified corpus member is therefore expected to terminate before baseline execution with a nonzero exit.

## Unchanged constraints

`Cargo.toml`, `Cargo.lock`, and all frozen benchmark files remain unchanged. No external dependency was added. `energon` and `energon-mcp` were checked with `otool -L` and each links only `/usr/lib/libSystem.B.dylib`. The final report must be read together with the archive manifest because generated gate logs and raw evidence are external to the worktree.
