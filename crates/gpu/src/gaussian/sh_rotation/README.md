# M2-P3 synchronous SH rotation on Metal

Run on Apple Metal with Python 3. Set ENERGON_P3_EVIDENCE_DIR to a fresh
path to retain the 768² frames and inputs (about 2.5 GiB).

    cargo test --offline --locked --release -p energon-gpu --lib synchronized_metal_png -- --ignored --test-threads=1 --nocapture

For docs/04-geometry-and-3dgs-algorithms-v1.md line 202, measure PSNR
on all decoded sRGB8 pixels and L∞ on linear RGB before quantization.
Each precise case (0–2 original orthographic, 3–5 perspective, 6 doublet,
7–9 coplanar) requires >55 dB in each channel and L∞ <1e-4 everywhere.
Carry the original centres through the rigid and camera transforms in f64
in the fixture. Use the stored quaternion, P1-driven SH and final f32 view
depth. The negative control omits only SH rotation. The production shader
renders first. A second Metal dispatch records the linear blend and ordered
positive contributors and must reproduce every production RGBA byte.

Also render the ordinary f32 writeback via render_quality or
render_hybrid_root. Require >55 dB for 0–5 on the full image. Report the
raw linear peak everywhere, and enforce <1e-4 on the continuous domain
(same ordered physical contributor IDs, determined independently of RGB).
Cases 3 and 4 each cross the frozen 3σ boundary at one pixel. Cases 6, 7
and 9 change overlap order and 6 and 9 fail full-image PSNR. Keep these
as counterexamples. Strict f32 sorting and mesh priority are unchanged.
Two other sources (tie and distinct) have ~41.61848 dB separation and
identical 472-byte transformed rows. By the triangle inequality a common
output has at least half the RGB error norm on one input, hence at most
~47.64 dB on that input. This bound applies only to that collision pair.

Files share the case and variant prefix. Binary data is little endian.
Each .rows row has 59 f32 values (xyz, wxyz, log scales, opacity logit,
DC RGB, channel-major SH rest). For precise variants read the original
centres from base.rows and the actual prepared 16-float splats from .upload.
.mask stores positive depth as bytes. Each .trace pixel has 16 u32 words
(RGBA8, depth bits, selection mask, three linear RGB floats, witness r²
float, contribution count, then 16 packed u16 row IDs, low half first).
.changed contains all differing contributor sequences as u32 pixel indices
y * 768 + x in row-major order. Empty means no changes.
