# Energon M0-H2 five-baseline report

Measurement date was December 28, 2026 on the isolated child worktree `m0-h2-baselines-and-replay`.

## Reproducibility identity

| Item | Value |
|---|---|
| Repository | `MicroJarvis/Energon` |
| Branch | `feat/m0-h2-baselines-and-replay` |
| Baseline `HEAD` before edits | `1366e466a0cf8a38f178758955638f5234de838c` |
| `origin/main` before edits | `1366e466a0cf8a38f178758955638f5234de838c` |
| Worktree status before edits | clean |
| Rust | `rustc 1.99.0 (b940084d7 2026-09-28)` |
| Cargo | `cargo 1.99.0 (5f94df478 2026-08-27)` |
| Python | `Python 3.11.2` |
| Host | macOS Darwin 27.3.0, arm64, Apple M5 Max 40-core GPU, 64 GiB |
| Build profile | Release, locked and offline |
| Build isolation | `CARGO_TARGET_DIR=/private/tmp/energon-m0-h2-evidence-1366/target`, `TMPDIR=/private/tmp/energon-m0-h2-evidence-1366/tmp` |

## Measurement method

The replay harness is `benchmarks/m0/replay_m0_h2.py`. It uses only the Python standard library, accepts an external corpus, and writes Cargo and temporary files outside the worktree. Every baseline was run twice in a fresh Release child process for each of four routes.

Each route sent three tool calls. The first call inspected the live four-tool definition. The second call loaded and exercised the baseline. The third call completed the baseline or requested the pinned X02 render. Elapsed time covers the complete child session. RSS is the maximum process RSS sampled with `ps` while the child was alive. The values below show median elapsed time across the two repetitions and the maximum sampled RSS.

| Baseline | CLI JSON | CLI Pipe | MCP JSON | MCP Pipe | Real result |
|---|---:|---:|---:|---:|---|
| G01-1 | 1344.01 ms, 345.22 MiB | 1332.80 ms, 345.20 MiB | 1350.16 ms, 345.22 MiB | 1328.49 ms, 345.23 MiB | 10,100 rows committed after the floater preview, with 16 protected rows |
| G02-1 | 340.49 ms, 301.83 MiB | 338.27 ms, 301.98 MiB | 339.12 ms, 301.89 MiB | 338.91 ms, 302.06 MiB | 1,000,000 rows changed by the implemented soft-clip path, 3 rows remained |
| G03-1 | 198.81 ms, 122.80 MiB | 194.06 ms, 122.77 MiB | 195.29 ms, 121.91 MiB | 194.48 ms, 121.91 MiB | 480,000 selected rows changed through the implemented opacity edit |
| M03-1 | 199.09 ms, 70.80 MiB | 197.30 ms, 70.81 MiB | 198.70 ms, 70.89 MiB | 196.87 ms, 70.78 MiB | 10,000 changed mesh records, followed by core readback |
| X02-1 | 178.12 ms, 15.52 MiB | 138.98 ms, 15.38 MiB | 142.55 ms, 15.41 MiB | 142.89 ms, 15.50 MiB | Metal four-view render, 768×768 PNG, 2,364,379 bytes, staged and independent readback passed |

The two raw elapsed repetitions and all raw request and response payloads are in `replay-results.json` in the external replay archive. X02 returned the exact camera IDs and viewports `front`, `right`, `back`, and `left` in every route and repetition.

## Independent readback

| Check | Result |
|---|---|
| OBJ readback | `tools/check_mesh_obj.py` passed M03-1 through M03-5. Each had 200,000 faces, 4 groups, 404 seam vertices, exact corner indices, zero maximum world, UV, and normal error |
| Mesh PLY readback | `tools/check_mesh_ply.py` passed X02-1 through X02-5. Each had 51,106 vertices, 100,000 faces, and matching SHA-256 |
| PNG readback | Independent standard-library PNG parser verified signature, CRCs, 768×768 RGBA8, `sRGB`, `iTXt`, `IDAT`, and `IEND`. Decompressed RGBA payload was 2,360,064 bytes |
| Camera-list readback | All eight X02 transport repetitions matched the frozen camera IDs, view revisions, and viewports exactly |
| GPU self-check | `energon-gpu --gpu-check` passed with Metal and `upload_bytes=44` for its built-in hardware fixture |

The X02 adapter receipt does not expose the internal per-frame `MeshFrame.upload_bytes` field. The exact X02 GPU upload byte total is therefore recorded as unavailable in the Deviation Report. No value was inferred from the PNG size.

## Successful delivery and rollback trace

The replay harness recorded a complete successful delivery and a complete failure.

The successful delivery loaded a real binary Mesh PLY, exported it, and received `file=published`, `staged_readback=passed`, and `readback=passed`. The published file was 218 bytes and the output directory contained no `.energon-*` residue.

The failure loaded the same type of Mesh PLY, staged a 1 mm move, then asserted `vertices == 4` against a three-vertex input. The response was `scene=rolled_back`, `code=assert_failed`, `first_error_step=3`, and `changed=0`. The following core inspection reported revision zero and an empty object list. The output directory contained no `.energon-*` residue.

## Required gate results

| Gate | Result |
|---|---|
| `cargo fmt --check` | passed |
| `cargo fmt --all -- --check` | passed |
| Offline locked workspace check | passed |
| Offline locked workspace clippy with `-D warnings` | passed |
| M0 generation and verification | `42 inputs verified` |
| Protocol judge | passed all PV1 through PV9 groups |
| Protocol unit tests | `14/14` passed |
| Four-scope license audit, two byte-identical rounds | passed |
| License audit tests | `9/9` passed |
| Debug all-workspace all-target tests with ignored tests and one test thread | passed when `ENERGON_M0_CORPUS_DIR` pointed at the generated corpus |
| Release all-workspace all-target tests with ignored tests and one test thread | passed when `ENERGON_M0_CORPUS_DIR` pointed at the generated corpus |
| Workspace doc tests | passed, zero doctests were declared |
| `energon --self-check` | passed, `rev=0 mesh_vertices=0 gaussians=0` |
| `energon-mcp --self-check` | passed, `rev=0 mesh_vertices=0 gaussians=0` |
| `energon-gpu --gpu-check` | passed on Metal |
| `otool -L energon` | only `/usr/lib/libSystem.B.dylib` |
| `otool -L energon-mcp` | only `/usr/lib/libSystem.B.dylib` |

The first exact Debug all-target invocation without `ENERGON_M0_CORPUS_DIR` failed in the intentionally ignored generated-corpus test because the environment variable was absent. That failure is preserved in the external evidence log. The gate was rerun with the required generated corpus and passed.

## Evidence and replay

The lightweight replay script is `benchmarks/m0/replay_m0_h2.py`.

The external archive and SHA-256 are reported in the coordinator completion message. From a clean checkout, one command is

```sh
python3 -B benchmarks/m0/replay_m0_h2.py --out /private/tmp/energon-m0-h2-replay --corpus /private/tmp/energon-m0-h2-corpus
```

When the corpus directory is absent, the script generates one external representative case for each baseline. The full frozen 42-input generation and verification commands remain the commands shown in `benchmarks/m0/README.md`.
