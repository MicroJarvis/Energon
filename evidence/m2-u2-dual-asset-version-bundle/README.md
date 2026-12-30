# M2-U2 dual asset version bundle evidence

This evidence set covers the independent review fixes for commit `2f85977a456d1835cc21989b58b7f42b74196b9f`.

The implementation now provides the following behavior.

- The manifest records its own byte length and SHA-256. The self hash is calculated over the canonical manifest with the self-hash field replaced by 64 zeroes. Independent readback validates the manifest bytes, canonical self hash, and all three artifact byte lengths and hashes.
- A version-keyed staging directory is cleaned before a retry. A valid orphaned target package is independently verified and reused, while an invalid orphan is removed and rebuilt. A switch interruption leaves the previous current pointer intact and permits a same-key retry.
- The dual asset publication request is reachable through the shared adapter output path used by CLI JSON, CLI Pipe, MCP JSON, and MCP Pipe. It accepts `verify:"dual-asset-v1"`, two pinned assets, package version metadata, and an optional finite registration distance. The fixed `TOOLS_JSON` shape and `CORE_SHA` compatibility contract remain unchanged.

Focused tests cover first publication, v1 to v2 upgrade, manifest self-hash tampering, all four artifact write failures, independent hash and parse corruption, switch failure, staging cleanup, orphan package reuse, and byte-for-byte preservation of v1. The CLI and MCP process test covers the dual asset output path and verifies all four package files and the current pointer.

The focused commands used for this revision are

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline --locked -- -D warnings
cargo test --offline --locked -p energon-domain --lib output::version_bundle -- --test-threads=1 --nocapture
cargo test --offline --locked --release -p energon-domain --lib output::version_bundle -- --test-threads=1 --nocapture
cargo test --offline --locked -p energon-adapter --test plans -- --test-threads=1
cargo test --offline --locked -p energon-cli --test post_commit process::dual_asset -- --test-threads=1
cargo test --offline --locked -p energon-mcp --test post_commit process::dual_asset -- --test-threads=1
```

The full Debug and Release workspace runs used the local frozen corpus and the matching D5 endpoint directory.

```sh
ENERGON_M0_CORPUS_DIR=/Users/tfjiang/m1-l2-evidence.u0AoVHQP/corpus \
ENERGON_D5_BIN_DIR="$PWD/target/debug" \
cargo test --workspace --all-targets --offline --locked -- \
  --include-ignored --test-threads=1

ENERGON_M0_CORPUS_DIR=/Users/tfjiang/m1-l2-evidence.u0AoVHQP/corpus \
ENERGON_D5_BIN_DIR="$PWD/target/release" \
cargo test --workspace --all-targets --release --offline --locked -- \
  --include-ignored --test-threads=1
```

`workspace-debug-full-rerun.log` records the Debug command with `exit_code=0` from 2026-12-30T06:04:52Z through 2026-12-30T06:25:12Z. `workspace-release-full-rerun.log` records the Release command with `exit_code=0` from 2026-12-30T06:25:31Z through 2026-12-30T06:28:42Z. Both runs include the generated A3 corpus, M04/X01, Metal, hybrid, X02, and D5 endpoint paths.

The earlier `ignored-workspace-debug-rerun.log` is retained only as a diagnostic record. It failed because the D5 endpoint variable was missing and must not be counted as a pass. The corrected full rerun supplied both required variables and passed with exit code 0.

The M0 frozen negative corpus check is recorded in `m0-42-42-rerun.log` and ends with `42 inputs verified` and exit code 0. The corrected Debug hybrid run is recorded in `hybrid-debug-d5-rerun.log` with 17 passed tests and exit code 0. The Release hybrid 17-test result is included in the successful Release full rerun.

Cold history replay produced 16 successful route transcripts across Debug and Release, default and `--ffd`, covering CLI and MCP over JSON and Pipe. The four logs are `cold-debug-default-rerun.log`, `cold-debug-ffd-rerun.log`, `cold-release-default-rerun.log`, and `cold-release-ffd-rerun.log`. Each ends with exit code 0 and has no remaining cold-history files after exit.

The four scoped license audits are stored under `licenses/` and passed. `license-tests.log` records `PYTHONPATH="$PWD/tools" python3 -m unittest tools/test_license_audit.py -v` with 9 tests passing. `release-link-gate.log` records `otool -L` for both Release binaries, each with only `/usr/lib/libSystem.B.dylib`.

No production source or frozen M0/M1 benchmark files were changed by the evidence reruns. Build caches and temporary cold-history directories are disposable and will be removed before the final clean-tree check.
