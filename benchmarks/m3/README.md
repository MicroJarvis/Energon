# M3-V2 cold-start and package benchmark

Run the benchmark from the repository root with

```sh
python3 benchmarks/m3/bench_m3_v2.py
```

The command performs an offline, locked release build of the CLI, MCP and GPU
executables. It then launches a fresh process for every sample. The default
run collects 50 cold samples, warms the local file cache with 10 more fresh
processes, and collects 200 first-packet samples. Use `--skip-build` when the
release binaries are already present.

The JSON output includes the individual executable sizes, the core install set
(`energon` plus `energon-mcp`), and the complete install set with the sibling
GPU executable. Timing values are in milliseconds and use nearest-rank P50,
nearest-rank P95, and maximum values. No report or binary is written by the
script.

The CLI and MCP paths remain CPU-only. Rendering is started only by an
explicit output request through the trusted `energon-gpu` sibling process, and
the GPU self-check path does not create a device.
