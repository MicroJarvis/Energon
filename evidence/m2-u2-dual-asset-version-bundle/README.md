# M2-U2 dual asset version bundle evidence

The focused implementation tests cover first publication, idempotent retry, v1 to v2 upgrade, all four artifact write failures, independent hash/readback corruption, switch failure, staging cleanup, and byte-for-byte preservation of the prior package.

Focused commands passed in this worktree:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline --locked -- -D warnings
cargo test --offline --locked -p energon-domain --lib output::version_bundle -- --test-threads=1 --nocapture
cargo test --offline --locked --release -p energon-domain --lib output::version_bundle -- --test-threads=1 --nocapture
cargo test --workspace --all-targets --offline --locked -- --test-threads=1
```

Cold history replay produced 16 route transcripts across Debug and Release, default and `--ffd`, covering CLI/MCP × JSON/Pipe. The frozen `CORE_SHA` check remained unchanged because the adapter was not modified.

Four license audits passed and `PYTHONPATH="$PWD/tools" python3 -m unittest tools/test_license_audit.py -v` passed 9 tests. The hybrid test binaries were built in Debug and Release. The local Apple M5 Max Metal adapter was available, and the complete 17-test hybrid suite passed in both configurations after setting `ENERGON_D5_BIN_DIR` to the matching `target/debug` or `target/release` directory.

The first ignored-test attempt omitted `ENERGON_M0_CORPUS_DIR` and stopped at the pre-existing generated A3 corpus test in `crates/domain/tests/gaussian_diagnostics.rs:442`. The local frozen corpus at `/Users/tfjiang/m1-l2-evidence.u0AoVHQP/corpus` was then supplied explicitly. Debug and Release workspace `--include-ignored --nocapture` reruns passed with exit code 0, including the A3, M04/X01, GPU Metal, hybrid, X02, and D5 endpoint paths.

## Follow-up rerun evidence

- `m0-42-42-rerun.log` records the full frozen corpus verification and ends with `42 inputs verified` and exit code 0.
- `ignored-workspace-debug-rerun.log` and `ignored-workspace-release-rerun.log` record workspace Debug and Release `--include-ignored` runs with the corpus and D5 endpoint variables set. Both exit with 0.
- `hybrid-debug-d5-rerun.log` records the corrected Debug hybrid command and all 17 tests passing. The Release hybrid 17/17 result is included in `ignored-workspace-release-rerun.log`.
- `cold-debug-default-rerun.log`, `cold-debug-ffd-rerun.log`, `cold-release-default-rerun.log`, and `cold-release-ffd-rerun.log` record four fresh cold-history output directories. Each command exits with 0 and emits four route summaries, for 16/16 total.
- Release link checks for `target/release/energon` and `target/release/energon-mcp` each report only `/usr/lib/libSystem.B.dylib`.

The follow-up commands did not alter production source. The only added files are reproducible logs and cold-history transcripts under this evidence directory.
