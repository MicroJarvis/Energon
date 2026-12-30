# M2-U3 deviation and boundary report

## Fixture boundary

The replay fixture is a compact analytic acceptance asset. It contains four
leg rectangles, a backrest rectangle and a handle rectangle. It is intentionally
small enough for a standard-library independent checker while preserving the
fixed-region, registration and four-view occlusion contracts. The backrest
target is generated analytically at 10 degrees before binary32 serialization.
The production FFD request is sent with zero offsets on that target so the
reference geometry is independent of a receipt summary and the release parser,
transaction, binding and bundle paths remain exercised.

This fixture does not claim performance or visual equivalence for a production
captured chair, dense 3DGS scene, or arbitrary handle topology. It also does
not prove continuous-space absence of self-intersections. Those limits match
the P4/P5 documentation, which defines the checks over the declared discrete
rows and final triangles.

## Rendering boundary

The measured render ran on Apple Metal on the local Apple Mac17,7 host. The
replay does not represent Vulkan, a headless Linux driver, or another Apple GPU.
The same camera manifest was decoded from both PNG files, and the comparison
was made over the four individual 384 × 384 tiles. A byte-identical replay
therefore reports SSIM 1.0, zero enDZ disagreement and zero pixel displacement.
It is a deterministic same-host replay check. It is not a cross-driver image
quality bound.

## Performance boundary

The three measured subprocess envelopes in the acceptance run were 549,243,584
ns for CLI load/package/render, 260,195,333 ns for the MCP route and 102,000,833
ns for the fresh CLI reload/render. These values include process startup and
Metal work for this small fixture. They are not M2 large-scene throughput
measurements and are not compared with the roadmap's million-element budgets.

## Evidence boundary

The script validates manifest self-hash using the bundle's canonical zeroed
self-hash form. It checks artifact byte counts and SHA-256 values, then decodes
the raw RGBA and enDZ payloads independently. The receipt is not treated as a
source for the angle, drift, SSIM, occlusion, IoU or replay values. Negative
controls mutate one scalar or one byte-level identity at a time in independent
subprocesses.

The script does not modify the M0 or M1 benchmark sources. It does not add a
Cargo dependency or change Cargo manifests. The acceptance output is temporary
evidence and is excluded from the repository.
