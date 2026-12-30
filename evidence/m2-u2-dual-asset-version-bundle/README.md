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

Four license audits passed and `PYTHONPATH="$PWD/tools" python3 -m unittest tools/test_license_audit.py -v` passed 9 tests. The hybrid test binaries were built in Debug and Release, but all 17 tests are hardware-gated in this environment and therefore reported as ignored.

The Debug and Release workspace `--include-ignored` logs each stop at the pre-existing generated A3 corpus test in `crates/domain/tests/gaussian_diagnostics.rs:442`. The test calls `unwrap()` after the required `ENERGON_M0_CORPUS_DIR` corpus is absent. This is recorded as an environment limitation and is unrelated to the U2 implementation.
