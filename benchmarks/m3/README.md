# M3-V2 cold-start and package benchmark

Run the benchmark from the repository root with

```sh
python3 benchmarks/m3/bench_m3_v2.py
```

The command performs an offline, locked release build of the CLI, MCP and GPU
executables. It then launches a fresh process for every sample. The default
run collects 50 cold samples, warms the local file cache with 10 more fresh
processes, and collects 200 first-packet samples. Use `--skip-build` when the
release binaries are already present. `--bin-dir` selects an explicit binary
directory. Without it, the script uses `CARGO_TARGET_DIR/release` when that
variable is set and otherwise uses `target/release`.

The JSON output includes the individual executable sizes, the core install set
(`energon` plus `energon-mcp`), and the complete install set with the sibling
GPU executable. Timing values are in milliseconds and use nearest-rank P50,
nearest-rank P95, and maximum values. No report or binary is written by the
script.

The CLI and MCP paths remain CPU-only. Each run checks a CLI inspect plus
load/on/select sequence and a real MCP initialize, initialized notification,
tools/list, and tools/call inspect exchange. A temporary `energon-gpu` probe in
the process environment and `DYLD_PRINT_LIBRARIES` on macOS verify that these
non-render paths do not launch the GPU sibling or load Metal. The script fails
without printing `PASS` when the core package exceeds 15 MiB, CLI first-packet
P95 exceeds 30 ms, or CLI business and MCP round-trip P95 exceed 75 ms.

Run the offline negative controls with

```sh
python3 -B benchmarks/m3/test_bench_m3_v2.py -v
```
