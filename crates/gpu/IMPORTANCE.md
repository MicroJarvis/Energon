# M1-L1 multi-view Gaussian importance

`compute_importance` takes a validated `ImportanceCameraSet`. Its canonical
JSON records ordered `statistical` and `holdout` arrays, IDs, column-major
world-to-view matrices, projection parameters, clip planes and viewport.
IDs use 1–64 ASCII letters, digits, underscores, dots or hyphens. Both IDs
and rigid poses must be unique across the entire manifest, including aliases
differing only in signed zero. At least one statistical view is required.
Only the statistical slice enters the reduction. Removing the holdouts,
adding valid holdouts or moving them leaves all score bits unchanged.

## Reduction contract

* G3 and the CPU evaluator share Gaussian preparation, including world
  rebasing, quaternion normalization, the screen Jacobian and opacity.
  The evaluator also validates active high-order SH channels. It rejects an
  unresolved frame, no active rows, invalid cameras and non-finite data.
  A viewport is limited to 16,777,216 pixels and 65,535 per dimension.
* In manifest order, clip to effective f32 depth [near, far), then order by
  positive f32 view depth and physical row ID. Each splat visits pixel
  centers in row-major order over the clipped 3σ box. Each pixel therefore
  sees the same front-to-back order as G3's sorted tiles. One compensated
  opacity sum per pixel bounds scratch space independently of overlap.
* For squared Mahalanobis distance r² ≤ 9, add
  `T × sigmoid(logit) × exp(−r²/2)` with the volume exponent β = 0.
  As in G3, f32 transmittance starts at one, is updated from compensated
  accumulated opacity, and stops contributing below 1/255. Each row reduces
  weights into f64 per-view sums and then sums these in manifest order.
  Active rows retain physical order, including zero scores for clipped or
  hidden rows. Tombstones are omitted.
* No parallel or hash iteration affects sums. Bitwise replay is for the
  same inputs, order, toolchain and platform. Reordering only permutes the
  per-view terms and can change rounding of the final sum. CPU and device
  floating point functions can differ near coverage boundaries.

## L1 verification proposal

M0 has no G04 asset or 14-camera manifest. The test uses the first frozen
million-row SH3 case, [G01-1](../../benchmarks/m0/manifest.json), in its
declared canonical world frame. It measures codec loss only. G04 redundancy,
pruning and full directional SH quality remain outside this measurement.

[Roadmap L1](../../docs/00-architecture-and-roadmap.md) and the
[PRD](../../docs/02-prd-v1.md) specify 768² linear RGB and individual
view gates. We use the six axes and eight octants from
[§2.6](../../docs/04-geometry-and-3dgs-algorithms-v1.md), applying the
roadmap's 42 dB minimum to each view instead of the earlier 512² mean.
The eight statistical directions are ppp, ppn, pnp, pnn, npp, npn, nnp,
nnn in XYZ sign order. The six independent holdouts are px, nx, py, ny,
pz, nz. Each direction points from the target to the eye. Cameras look
along local −Z from 9 m, up reference +Y (+Z at the poles), with [1,17) m
clipping. The 1.8 m square orthographic frame targets (0.4,0.4,0.5) m
to frame the dense canopy and leaf. Scattered outliers may fall outside the
viewport. Every active row enters the [SPZ v2](../../docs/06-spz-codec-and-quantization-v1.md)
round trip, with count and degree checked after decode.

Both sides use the same adapter and [G3 Color](GAUSSIAN.md) settings,
0 EV, linear gray 0.125, no jitter, no antialiasing, 256 MiB upload cap
and 32 million tile references. The production preview evaluates DC only
even for SH3. Invert the sRGB transfer function on the opaque RGBA8
readbacks, then compute f64 MSE over all 3 × 768² linear samples including
background. This includes output quantization. PSNR is −10 log10(MSE)
with peak 1 and positive infinity for identical images. The test checks
depth coverage and color variation on both sides, prints all rows before
enforcing the gate, and can archive the exact readbacks.

From the workspace root with Python 3.11 and hardware Metal or Vulkan:

```sh
work=$(mktemp -d)
export ENERGON_M0_CORPUS_DIR="$work/corpus" CARGO_TARGET_DIR="$work/target"
export ENERGON_L1_EVIDENCE_DIR="$work/images"
python3 -B benchmarks/m0/generate.py "$ENERGON_M0_CORPUS_DIR" --case G01-1
python3 -B benchmarks/m0/verify.py "$ENERGON_M0_CORPUS_DIR" --case G01-1
cargo test -p energon-gpu --locked --offline --release --lib importance -- --include-ignored --test-threads=1
cargo test -p energon-gpu --locked --offline --release --test importance_spz -- --include-ignored --test-threads=1 --nocapture
```

The evidence directory contains `cameras.json`, `views.csv` and 28
tightly packed top-left-origin RGBA8 images named by view and side.
