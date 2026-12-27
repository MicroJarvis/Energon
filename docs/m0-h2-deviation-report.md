# Energon M0-H2 Deviation Report

This report records limits observed during the real same-version Release measurement on December 28, 2026.

## Tokenizer availability

No offline standard tokenizer was available in the existing locked workspace without adding a dependency or using network access. No tokenizer dependency was added and no network tokenizer was used.

The replay harness captured the complete request and response lines for all four routes and both repetitions. The external archive includes `replay-results.json` with the raw payload strings and `pv9-counts.json` with exact UTF-8 byte and Unicode character counts.

The real `inspect topic=core` response contained four tool definitions. The exact raw `tools` JSON array was 1,448 UTF-8 bytes and 1,448 Unicode characters in every route. Complete three-call round counts from G01-1 were

| Route | Complete request and response bytes | Complete request and response characters | Tool calls |
|---|---:|---:|---:|
| CLI JSON | 2,302 | 2,302 | 3 |
| CLI Pipe | 2,225 | 2,225 | 3 |
| MCP JSON | 4,969 | 4,969 | 3 |
| MCP Pipe | 4,969 | 4,969 | 3 |

These are raw payload counts. They are not model-token counts. PV9 tokenizer thresholds therefore remain unclaimed for this run.

## Implemented operation coverage

The current registry rejects `tint` during real execution with `unsupported`. G03 measurement consequently used the implemented path of loading G03-1, selecting `splat` rows with `opacity > 0.5`, and applying `gs.opacity` to the frozen selection. The measured run changed 480,000 rows and passed the transport and transaction checks. It does not claim the frozen G03 local base-color and alpha tint requirement.

The current adapter exposes `gs.soft_clip` and does not expose a separate hard-center G02 crop operation. G02 measurement therefore used the implemented `gs.soft_clip` operation on G02-1. The run committed and left three rows. It does not claim the frozen G02 hard-center membership result.

## GPU upload accounting

The X02 adapter response reported Metal, four cameras, a 768×768 PNG, and passed staged and independent readback. It did not report the internal per-frame `MeshFrame.upload_bytes` field. The exact X02 upload byte count is left unavailable. The built-in `energon-gpu --gpu-check` independently reported `upload_bytes=44` for its own two-point hardware fixture.

No upload total was derived from PNG size, file size, or an uninstrumented estimate.

## Corpus and gate execution

The first exact Debug all-target command without `ENERGON_M0_CORPUS_DIR` failed at an intentionally ignored generated-corpus test because that required environment variable was absent. The failure output is preserved. The same command was rerun with the external generated corpus and passed. Release was run with that corpus from the start and passed.

The full frozen generation used the repository scripts and produced `42 inputs verified`. Generated files stayed under `/private/tmp` and were never copied into the worktree.
