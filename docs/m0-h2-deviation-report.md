# Energon M0-H2 deviation report

## Timing and coverage

G01-5 took **2646.7–3058.4 ms** through publication. 8 of 8 samples exceeded the 2,500 ms roadmap target. The two fresh processes per route do not support a P95 estimate. Filesystem and GPU driver caches were left under OS control. Each endpoint timing excludes independent Python checks and tokenization. For F1 the measured `mesh.health` call took 1824.458 / 1795.299 ms on a generated planar grid. This isolates the diagnostic on one million triangles and says little about scanned geometry.

The 25 positive cases are the frozen synthetic fixtures. The four transport/plan combinations and two repetitions exercise real binaries. They do not measure natural-language agent success, model reasoning, a real-asset distribution or an independent reviewer’s decision. The protocol judge exercised the frozen contract example. The 12 negative corpus members were checked by the corpus verifier. The replay separately exercised a real engine rollback and refused substituted data.

Each endpoint was reaped with `wait4`. The Darwin `ru_maxrss` value was converted from bytes to KiB. For X02, `sampled_tree_peak_kib` also records the maximum observed sum from periodic process-tree snapshots with a 20 ms wait between polls. These can miss short-lived peaks and can count shared pages more than once. They do not measure Metal device memory. Frame uploads and extra landmark-pass uploads are reported separately. Other families do not invoke a renderer.

## PV9 limits

The two `dist` bundle entry points in the prior run could use the same vocabulary. This run loaded the named `cjs/encoding` modules of the existing MIT `gpt-tokenizer` 3.4.0 installation and checked that a multilingual probe produced different token sequences. No package was downloaded. The four tools alone cost 368/357 tokens in o200k_base / cl100k_base order. The report lists the absolute paths and the complete per-session counts.

Each `line_metrics` vector follows `requests` then `responses`. It counts each raw JSON line separately, without LF. Rejoining them before encoding would change token boundaries. The separate tool definition count must not be added to session totals. Generated file paths and process IDs can affect counts on later runs. Target-model client wrapping, prompt caching, image billing and server token usage remain unmeasured.

## Readback and implementation boundaries

- G01 physical IDs follow input order. Exported records must equal the exact retained prefix, including the full protected band and the tips. The detector receives the protected interval and the removal cap. The expected noise interval is only used during verification.
- G02 adds the manifest room-frame comments to a temporary copy. A centimeter-to-meter similarity rounded canonical log scales to f32 and the inverse conversion lost source bits. The shared PLY codec now retains source and canonical scale and quaternion records for non-identity linear transforms. This costs extra host memory. A hard crop must preserve all 14 fields byte for byte. The separate explicit soft clip checks its 3σ support with 10⁻⁶ m tolerance, preserves the non-scale fields, and must leave interior records unchanged. Soft clipping does not count toward the hard baseline.
- G03 interprets the two height parameters as a half-open world Y interval in front of the Z=0 plane. An existing selection narrows the interval. This gives the exact glass IDs on the frozen data. It is a geometric selection, with no semantic glass detector. Only the two edited floats have a 10⁻⁵ decoded-value tolerance.
- M03 independently checks the exported triangles, area, boundary components and non-manifold edges. The engine checks non-manifold vertices on the clipped scene. Neither result establishes self-intersection or wall thickness.
- X02 uses the frozen four-view order and the first 100,000 Gaussian IDs. The frozen render default is flat. Shaded adds a second mesh mode with the same cameras, selection and occlusion checks. The independent client verifies rectangular coverage with GPU bounds and hit counts. It also checks the one-ID marker moments and decoded PNG pixels. Bounds and counts alone would be insufficient for nonrectangular reference sets.

## Gates and negative controls

The literal workspace-root `cargo test --offline --locked --doc` returned **101** because the default members `energon-cli` and `energon-mcp` have no library targets. The unchanged workspace manifest selects only these two binaries by default. `test-doc.log` preserves that error. The workspace-wide command with `--workspace --doc` and the literal command in each of the four library directories exited 0 with zero doctests. The archive includes both sets of logs. No nonexistent doctest is counted as passed.

Debug and Release each ran 431 tests, including ignored cases, with one test thread. A pre-fix Debug failure exposed a difference between standalone and document PLY writers. Both now use the source geometry cache. The final runs passed. Both CPU executables link only `/usr/lib/libSystem.B.dylib`. The GPU renderer runs as a separate Metal process.

Replacing G02-1 with G02-2 failed corpus verification with exit 1. Flipping one low bit in the first retained G02 log scale also failed with exit 1. The in-session assertion failure is an expected protocol response. The replay succeeds only after checking the failure code, undo rejection, empty scene, revision and directory state.

An additional 44 mixed-output cleanup checks passed. Each route exercised one successful helper and ten error conditions, preserving an unrelated directory. These are fault-injection checks with a test helper. The separate X02 measurements use real Metal rendering.

## Output equivalence across processes

Each case and mode produced identical PLY or OBJ files across all eight sessions where applicable. The PNG files have distinct SHA-256 digests because the embedded `instance` identifies each renderer process. Comparing all eight images per case and mode yielded one decoded RGBA digest and identical metadata after removing only that identifier. The original PNG and RGBA digests remain in the raw JSON. The archive includes one representative PNG for every case and mode.

Flat and shaded produced the same RGBA pixels on each X02 box. The two modes ran through separate mesh pipelines and the PNG manifests identify each mode. An independent check of all 500,000 input triangles found the three vertex normals always equal to the face normal, so these boxes cannot demonstrate a visual difference between the modes. The archive includes `check-normals.py`, `normals.log` and the separate `gpu-check.log` fixture where the two colors differ.
