# M2-U3 acceptance report

## Scope

This acceptance run starts from upright, unmodified assets and exercises the
production deformation and publication paths. M04 sends a non-zero cubic FFD
field through the Release CLI and MCP. X01 uses the production
`proxy::bind` and `proxy::follow_checked` API from
`crates/domain/examples/m2_u3_x01_driver.rs` with a non-zero weighted affine
field. The resulting assets are published as U2 dual-asset version bundles and
reopened in fresh CLI processes before Metal rendering.

The Python replay is a standard-library checker. It independently decodes
binary PLY, PNG RGBA and enDZ bytes. Receipt summaries identify files and
versions, while angle, fixed drift, binding, SH change, seam SSIM, occlusion,
IoU and replay values are recomputed from the reloaded artifacts.

## Environment

| Item | Value |
| --- | --- |
| Host | Apple Mac17,7 |
| OS | macOS 27.3 |
| GPU backend | Metal |
| Rust | 1.99.0 |
| Python | 3.11.2 standard library |
| Resolution | 768 × 768 PNG, four 384 × 384 tiles |
| Release binaries | `energon`, `energon-mcp`, `energon-gpu` |

## M04 hard gates

The initial Mesh and Gaussian assets are upright. The M04 FFD request carries
non-zero cage offsets. The independent Python cubic-clamped reference evaluates
the same declared cage control witness from the upright input without reading
the published result.

| Gate | Measured value | Limit | Result |
| --- | ---: | ---: | --- |
| Backrest angle from reloaded Mesh | 10.068838212° | 9.5–10.5° | Pass |
| Changed Mesh rows | 12 | > 0 | Pass |
| Maximum moving Mesh displacement | 0.262993689 m | > 0 | Pass |
| Fixed Mesh drift | 0% D | ≤ 0.02% D | Pass |
| Fixed 3DGS drift | 0% D | ≤ 0.02% D | Pass |

The seam SSIM values compare the reloaded Metal render with the independent
analytic FFD reference render, one tile at a time.

| View | SSIM |
| --- | ---: |
| front | 1.000000000 |
| right | 1.000000000 |
| back | 1.000000000 |
| left | 1.000000000 |

The CLI and MCP M04 renders were byte-identical. Both routes published a U2
bundle with `staged_readback=passed` and `readback=passed`.

## X01 hard gates

X01 begins with an unmodified registered Mesh and complete SH3 Gaussian input.
The domain example executes a non-zero weighted affine handle deformation.
The output confirms non-zero handle displacement, Gaussian pose transport and
SH1–SH3 coefficient changes before the Release CLI publishes the U2 bundle.

| Gate | Measured value | Limit | Result |
| --- | ---: | ---: | --- |
| Changed handle displacement | 0.104528465 m | > 0 | Pass |
| SH coefficient maximum delta | 0.0023609342752 | > 0 | Pass |
| Binding P95 | 0.000000231243% D | ≤ 0.2% D | Pass |
| Fixed Mesh and Gaussian drift | exactly 0 | exactly 0 | Pass |
| P5 coverage | 12/12 entries, 70/70 checks | every `checked == required` | Pass |

The X01 seam comparison uses an independently generated analytic handle
rotation reference. Each Metal tile passed individually.

| View | SSIM |
| --- | ---: |
| front | 1.000000000 |
| right | 1.000000000 |
| back | 1.000000000 |
| left | 1.000000000 |

## X02 hard gates

X02 uses a closed cube Mesh and Gaussian layers on both sides of each camera
axis. Every camera sees both cases. The actual hybrid frame is compared with
two independently rendered layer truth frames. One truth frame contains the
Mesh plus an off-frustum Gaussian companion. The other contains the Gaussians
plus an off-frustum Mesh companion. The predicted owner at each pixel is the
nearer independently rendered layer depth.

| Gate | Measured value | Limit | Result |
| --- | ---: | ---: | --- |
| Occlusion owner correctness | 1.000000000 | ≥ 0.99 | Pass |
| Foreground mask IoU | 1.000000000 | ≥ 0.98 | Pass |
| Same-camera reload error | 0 px | ≤ 1 px | Pass |
| Mesh truth foreground pixels | 116872 | both directions present | Pass |
| Gaussian truth foreground pixels | 39360 | both directions present | Pass |

## U2, parsing and negative controls

The script verifies the U2 current pointer, manifest self-hash, artifact byte
counts and hashes, then independently reloads the Mesh and Gaussian artifacts.
It rejects duplicate JSON keys, trailing JSON data, invalid PNG bounds or CRC,
wrong camera metadata, raw RGBA/enDZ changes and invalid integer timing order.

There were 18 independent negative-control subprocesses. All exited non-zero,
printed no `PASS`, and created no `results.json`. They cover zero-operation
M04 and X01, both angle limits, fixed drift, single-view SSIM for M04 and X01,
X01 P95, X01 fixed drift, incomplete P5, all X02 limits, U2 tamper and
truncation, raw pixel tamper, receipt identity mismatch and timing tail data.

The same replay passed in two independent output directories named `clean` and
`standalone`, each created outside the repository.

## Engineering gates

The final gate run used separate Debug and Release target directories and separate
`TMPDIR` values. Both workspace all-target test commands included ignored tests
and returned zero failures. Both workspace doc-test commands also returned zero
failure.

| Gate | Result |
| --- | --- |
| M0 corpus generation and verification | 42/42 inputs verified |
| Protocol judge | 57 cases passed |
| Protocol mutation unit tests | 14/14 passed |
| Hybrid GPU regression | Debug 17/17, Release 17/17 |
| Cargo format checks | both passed |
| Clippy with warnings denied | passed |
| License audit | four scopes repeated with byte-identical output |
| License audit unit tests | 9/9 passed |
| Cold history | Debug and Release, default and FFD, all passed |
| Release self-checks | CLI, MCP and GPU all passed |
| Release CPU linkage | CLI and MCP each link only `/usr/lib/libSystem.B.dylib` |

The tree-external evidence package retains the raw command logs, protocol
verdict, license inventories, cold-history transcripts, two replay captures and
SHA-256 checksums. The package also contains parameterized scripts that were
run from new empty directories.

## Reproduction

```sh
python3 -B "$repo/benchmarks/m2/replay_m2_u3.py" --repo "$repo" --out .
```

The command accepts any empty output directory. It builds Release siblings
under the output directory only when the repository Release siblings are
absent. Generated assets, bundles, PNG files and logs remain outside the
repository.
