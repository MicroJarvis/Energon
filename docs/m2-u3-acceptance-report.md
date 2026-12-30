# M2-U3 acceptance report

## Scope

This report records the M2-U3 replay from the feature worktree. The replay
uses a deterministic registered chair fixture with four fixed leg surfaces, an
analytic backrest, and a handle surface. The backrest reference is a 10 degree
rotation around the lower backrest edge. The target assets are written as
binary32 PLY files, then passed through the production release CLI and MCP
routes. The FFD request uses the same release parser and transaction path with
zero offsets on the already constructed analytic target. This keeps the
geometric reference independent from the receipt while exercising the M2
deformation entry and its fixed-row handling.

## Environment

| Item | Value |
| --- | --- |
| Host | Apple Mac17,7 |
| OS | macOS 27.3 |
| GPU backend | Metal |
| Rust | 1.99.0 |
| Python | 3.11.2 standard library |
| Resolution | 768 × 768 PNG, four 384 × 384 tiles |
| Build | Release CLI, MCP and GPU sibling |

## Hard gates

All values below were recomputed from the published PLY files, the independent
bundle readback, and decoded PNG/enDZ bytes. Receipt summaries were used only
to locate the files and identify the requested versions.

| Gate | Measured value | Limit | Result |
| --- | ---: | ---: | --- |
| M04 backrest angle | 10.000000742° | 9.5–10.5° | Pass |
| M04 fixed Mesh drift | 0% D | ≤ 0.02% D | Pass |
| M04 fixed 3DGS drift | 0% D | ≤ 0.02% D | Pass |
| X01 binding P95 | 0.000000991316% D | ≤ 0.2% D | Pass |
| X01 fixed Mesh and 3DGS drift | exactly 0 | exactly 0 | Pass |
| X02 occlusion sample correctness | 1.000000000 | ≥ 0.99 | Pass |
| X02 foreground mask IoU | 1.000000000 | ≥ 0.98 | Pass |
| X02 same-camera replay error | 0 px | ≤ 1 px | Pass |

The four independent seam SSIM values are as follows.

| View | SSIM |
| --- | ---: |
| front | 1.000000000 |
| right | 1.000000000 |
| back | 1.000000000 |
| left | 1.000000000 |

The independent RGBA SHA-256 is
`52bd765d72e8dfb7a0ce46ad44932ac6d1b5d416d16e4291756bf245c9cd6f86`.
The independent enDZ SHA-256 is
`d959fc536bc0b27ff3acee35263be026cfc987c702b92c31b718aad164770dfd`.

## U2 and transport

The version package was published as `versions/v1-1`. Its manifest, Mesh,
Gaussian and proxy-binding hashes were checked from the package bytes. A fresh
CLI process loaded `mesh.ply` and `gaussians.ply` from the `current` pointer and
rendered the four views again. A separate MCP process used the same assets and
produced byte-identical Metal RGBA and enDZ data.

The P5 section in the U2 manifest contained 12 `Checked` entries. Every entry
had `checked == required`. The measured counts were 1, 24, 24, 12, 12, 8, 8,
8, 24, 12, 8 and 1 in manifest order.

## Anti-fabrication checks

The replay parser rejects duplicate JSON keys, trailing JSON data, invalid PNG
chunk bounds, CRC failures, non-zero PNG filters, manifest hash mismatches,
wrong camera metadata, byte changes in RGBA or enDZ, and invalid timing order.
All timing values are integer nanoseconds and are checked using
`0 < stage_ns <= total_ns <= elapsed_ns`.

Fifteen independent negative-control subprocesses were run. Each exited
non-zero and emitted no `PASS` line or `results.json` file. The controls cover
both angle limits, fixed drift, single-view SSIM, X01 P95 and fixed drift, P5
incompleteness, all three X02 limits, U2 tampering, raw pixel tampering, receipt
identity mismatch, and timing trailing data.

## Reproduction

From any empty output directory, run

```sh
python3 -B "$repo/benchmarks/m2/replay_m2_u3.py" --repo "$repo" --out .
```

The script builds Release binaries into the output directory only when an
existing Release sibling set is unavailable. It leaves `capture.json` and
`results.json` in the requested output directory and places all generated PLY,
PNG, bundle and subprocess temporary files there or under the system temporary
directory. No repository source path is embedded in the generated evidence.
