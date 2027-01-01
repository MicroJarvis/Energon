# M3-W1 independent same-SHA audit

## Machine and revision

The R2 audit is a direct child of R1
`8a4e58b0ca245ed77470acf351c23dee47836308`, based on
`a4ece0e53c229085640516457f49f62f51bd57f0`. The machine report in
`$HOME/orca/evidence/energon-65-r2/audit/audit-report.json` records the
actual tested commit, Git tree, parent, four matrix totals, status and open
blockers. Keeping the final commit ID and verdict external allows the exact
commit containing this document to be tested without a subsequent edit.
Only a zero-blocker result on that checkout qualifies for release.

| Binding | Value observed on the audit host |
| --- | --- |
| Hardware | Mac17,7, Apple M5 Max, 68,719,476,736 bytes RAM, arm64, Metal |
| Operating system | macOS 27.3 build 26C62, Darwin 27.3.0 |
| Toolchain | rustc 1.99.0 (b940084d7 2026-09-28), cargo 1.99.0 (5f94df478 2026-08-27), Python 3.11.2 |
| Frozen M0 input manifest | `cb54722f1a7ec646d60e2d1eabe5529cc65993c59f2c808ef9490218812fdd76` |

M0 generation and verification reported `42 inputs verified`. The manifest
digest covers the sorted relative names, byte lengths and SHA-256 hashes of all
42 files, including the 12 rejection fixtures. The runner checks this frozen
digest before execution and repeats the file inventory afterwards. Every gate
and raw command log carries the same revision, host and sample binding. The
bootstrap logs additionally record six executable hashes. The validator
rechecks the local checkout, host, ordered commands, exit codes, evidence
hashes, suite counts and all five rounds of the W1 controls.

## Measurements and coverage

The local rehearsal established the following measurements. Final timing,
counts and exit values for the exact revision are in the external package.
Rehearsal logs are never imported into the release verdict.

| Matrix | Required rows | Local observations and acceptance checks |
| --- | ---: | --- |
| Protocol | 4 | PV1–PV9 cover 57 distinct cases. Judge tests cover 14 cases. Each profile must report two separate 91-test post-commit targets for CLI and MCP. |
| Benchmarks | 8 | V1 exercised all four routes and five controls. W2 verified four routes and eight controls. M0 verified 42 inputs. U3 rejected 18 negative controls. V2 ran 19 controls. V3 checked mixed frames and hot history. V4 produced 600 records across ten tasks with zero failed records or retries and requires 16 controls. |
| Recovery | 5 | Cold move and FFD exercises across two profiles produced 16 route transcripts. EOF covered eight shutdown cases. The bundle tests include directory sync failures before and after switching. The private MCP acknowledged m1 and m2, was killed with SIGKILL, then accepted m3 on reconnect. All 12 bad inputs were checked for exact rejection stage and reason. The session test also rejects corrupt and missing snapshots. |
| Quality | 8 | Formatting, both Clippy profiles, full Debug and Release tests, four license scopes and nine controls, three self-checks, Metal GPU check and Mach-O inspection. CLI and MCP linked only libSystem. The GPU helper also linked system frameworks including Metal. |

The V3 rehearsal used one million faces and one million SH3 rows, with eight
consistent frames in each profile. Debug and Release peak RSS measured
702,136,320 and 672,972,800 bytes respectively against the 805,306,368-byte
limit. The 10-million-face hot probes used 100 duplicate-mesh pairs in Debug
and 200 grid pairs in Release. V4 uses five samples, two repeats, three modes
and two routes per task. M01, M02, M04, G04 and X01 use the deterministic
compact fixtures documented in the M3 README.

The workspace lists 974 Rust tests per profile. The earlier count of 205
covered only the default members. The full gate uses `--workspace --all-targets`
and `--include-ignored`, sums every test-result line and requires exactly 974
passes with no failures, ignored or filtered cases. A listing alone cannot
satisfy this check. Five consecutive runs of the W1 suite are a separate gate.

## Reproduction and verification

Use a clean checkout with cached dependencies and offline tokenizer data.
Run the following from the checkout on the audit machine.

~~~sh
E="$HOME/orca/evidence/energon-65-r2/audit"
python3 -B benchmarks/m3/audit_m3_w1.py --manifest "$E/m3-w1-audit-manifest.json"
(cd "$E" && shasum -a 256 -c SHA256SUMS)
"$E/rerun-m3-w1.sh" "$PWD" "$(mktemp -d)"
~~~

For a fresh bootstrap without an existing package, run

~~~sh
unset CARGO_TARGET_DIR ENERGON_D5_BIN_DIR ENERGON_M0_CORPUS_DIR
python3 -B benchmarks/m3/audit_m3_w1.py --out "$(mktemp -d)"
~~~

The output holds the exact argv, relevant environment, duration, stdout,
stderr and return code for each step. A row with any failed step stays closed
to release even if a later step succeeds. Inspect the row's failure list and
its numbered command log to reproduce a failure. Reruns regenerate large
fixtures and build products. The runner preserves caller-owned binaries,
corpus and Cargo cache and removes its own disposable inputs and targets.
