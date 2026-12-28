# M1-L1 Multi-view importance statistics

`energon_gpu::compute_importance` evaluates active Gaussians over an explicit
`ImportanceCameraSet`. The `statistical` list is the train/evaluation set and is
reduced in its stored order. The `holdout` list is validated and retained in the
manifest, but never enters the importance accumulator.

Each camera is processed in this order.

1. Active rows are projected in physical row order.
2. Projected rows are sorted by positive view depth, then physical row ID.
3. Pixels are visited in row-major order.
4. Each pixel consumes front-to-back rows and adds `T_i * alpha_i` to the row's
   contribution. `T_(i+1) = T_i * (1 - alpha_i)` and accumulation stops below
   `1/255`, matching the existing Gaussian renderer's early-stop contract.
5. Per-camera row sums are reduced into the report in statistical camera order.

Reduction uses `f64` and has no parallel or unordered map boundary. Active rows
are returned in ascending physical row order. Tombstones are absent, so physical
row IDs remain stable when rows are deleted.

`ImportanceCameraSet::to_json` and `from_json` provide a canonical, dependency-free
manifest. View IDs are restricted to ASCII letters, digits, `_`, `-`, and `.` so
there is no implicit escaping rule. Parsing validates cameras, rejects duplicate
IDs, and requires a byte-for-byte canonical re-encoding.

`verify_spz_psnr` uses the existing pure-Rust SPZ v2 encoder and decoder and
renders both statistical and holdout cameras with the same CPU projection and
compositing rules. `verify_spz_psnr_14_view` requires exactly six statistical and
eight holdout views. It reports every view's measured linear-RGB PSNR, along with
mean and minimum values. It does not impose or lower a threshold.
