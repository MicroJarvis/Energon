# SPZ v2 codec and quantization contract

This document freezes Energon's SPZ support for M1-I4. Energon emits and reads the legacy gzip SPZ **version 2** payload. Version 2 is an official SPZ version and is used here because this workspace has no gzip or Zstandard dependency. The implementation uses a pure-Rust gzip writer and DEFLATE reader, so Cargo.toml and Cargo.lock stay unchanged.

## Format and coordinate contract

- The payload magic is `NGSP` (`0x5053474e` little endian), followed by version `2`.
- The payload uses the standard 16-byte SPZ v1-v3 header, followed by attribute arrays in this order: positions, alpha, color/DC, log-scale, rotation, and SH.
- Energon supports versions 2 only. Versions 1 and 3 are rejected with `UnsupportedVersion`. Version 4 requires independent Zstandard streams and is outside this dependency-free implementation.
- Coordinates are canonical Energon metres in a right-handed RUB frame. `+X` is right, `+Y` is up, and `+Z` is back. This is the same canonical frame used by the domain contract. No source PLY frame is guessed or silently retained in the SPZ bytes.
- Gaussian storage is `wxyz` quaternion order. The v2 wire format stores the normalized quaternion's `xyz` components and reconstructs a non-negative `w`.
- SH coefficients are planar in domain storage, with RGB channel blocks and basis order `l = 1..degree`, `m = -l..+l`. The wire format is coefficient-major with RGB as the inner axis. SH0 has no rest stream. SH1, SH2, and SH3 contain 9, 24, and 45 signed-byte values per Gaussian.

## Per-attribute quantization

| Attribute | Wire representation | Quantization and clipping | Precision bound after decode |
| --- | --- | --- | --- |
| Position | Three signed 24-bit integers per Gaussian | `fractionalBits` is normally 12. Energon lowers it only when needed to represent a large offset. Each value is rounded to `round(position * 2^fractionalBits)` and clipped to `[-8,388,608, 8,388,607]`. | Per-axis absolute error is at most `0.5 * 2^-fractionalBits` plus floating-point epsilon. At the default setting this is `0.0001220703125 m` plus epsilon. |
| Log-scale | Three unsigned bytes | `round((log_scale + 10) * 16)`, clipped to byte range. The representable log-scale range is `[-10, 5.9375]`. | At most `1/32` in log-scale before clipping. Linear scale follows the exponential of the decoded log-scale. |
| Rotation | Three unsigned bytes for quaternion `xyz` | Normalize and canonicalize the quaternion first. Store `round(component * 127.5 + 127.5)` for `x`, `y`, and `z`. Decode `w = sqrt(max(0, 1 - x² - y² - z²))`. | Each stored component has approximately half-byte precision. The derived quaternion is renormalized and compared as an equivalent rotation, so `q` and `-q` are identical. |
| Opacity | One unsigned byte | Convert logit to alpha with sigmoid. Store `round(alpha * 255)`, clipped to bytes `1..254` so the domain logit remains finite on readback. | Alpha step is at most `1/255`. The finite logit interval is approximately `[-5.541, 5.541]`. |
| SH DC | Three unsigned bytes | Treat each DC value as the SPZ base-color encoding. Store `round(dc * (0.15 * 255) + 127.5)`, clipped to `[0,255]`. | Step is `1 / (0.15 * 255)`, with half-step error before clipping. |
| SH degree 1 | Three signed-byte streams interleaved by coefficient | Assume the standard `[-1,1]` coefficient range. Quantize to 8 bits, then use 5-bit bucket precision. | Bucket spacing is `32/128 = 0.25`, so half-step is `0.125` before clipping. |
| SH degrees 2 and 3 | Three signed-byte streams interleaved by coefficient | Assume `[-1,1]`. Quantize to 8 bits, then use 4-bit bucket precision. | Bucket spacing is `16/128 = 0.125`, so half-step is `0.0625` before clipping. |

Values outside an attribute's representable range are clipped according to this table. Non-finite values, malformed rows, invalid quaternions, unsupported SH degree, unsupported version, bad magic, truncated streams, checksum failures, and excessive counts are rejected before a destination writer receives any bytes. Empty Gaussian input is accepted and round-trips with count zero.

## I/O integration

`energon-domain` exposes byte, reader, and path functions named `read_spz_*` and `write_spz_*`. The adapter accepts `.spz` in every Gaussian load path and accepts `gs-spz-v1` for export. The four transport combinations use the same dispatcher and output verifier:

- CLI JSON
- CLI pipe
- MCP JSON-RPC
- MCP pipe

Output is staged, read back, decoded, and checked before publication. SPZ output never mutates the scene. PLY continues to use `gs-v1` and retains its source-frame preservation rules.
