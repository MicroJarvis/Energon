# SPZ v2 codec and quantization contract

Energon reads and writes the [legacy SPZ version 2 layout](https://github.com/nianticlabs/spz/blob/main/src/cc/load-spz.cc). The pure Rust reader supports stored, fixed Huffman and dynamic Huffman DEFLATE blocks. The writer emits a single gzip member with stored blocks. File size therefore reflects quantization and packing without additional entropy compression.

## Format and coordinates

The 16-byte header contains little-endian u32 magic `NGSP` (0x5053474e), version 2 and point count N, then one byte each for SH degree D, fractionalBits F, flags and zero padding. D is 0 through 3 and F is 0 through 23 on input. The reader accepts the antialiasing bit (bit 0) as metadata. The Gaussian domain does not retain that hint and the writer clears it. Other flags, extensions, nonzero padding, other versions and concatenated gzip members are unsupported.

Each array covers **all N splats** before the next array begins. The offsets below are measured in uncompressed bytes. Only active rows are written, in iteration order, with no pruning.

| Array | Offset | Bytes per splat | Order within a splat |
| --- | ---: | ---: | --- |
| Position | 16 | 9 | signed little-endian int24 X, Y, Z |
| Alpha | 16 + 9N | 1 | opacity |
| Color | 16 + 10N | 3 | DC RGB |
| Log-scale | 16 + 13N | 3 | X, Y, Z |
| Rotation | 16 + 16N | 3 | quaternion x, y, z |
| Higher SH | 16 + 19N | 0, 9, 24 or 45 | increasing degree l, then m from −l through +l, then RGB |

The domain uses planar SH channel blocks. For K = (D+1)² − 1 and zero-based basis index k, domain index `channel*K+k` maps to byte `3*k+channel` in a splat's higher SH array. DC is separate. All coefficient bytes are unsigned.

Coordinates use the right-handed RUB frame in metres, with +X right, +Y up and +Z back. The writer adds the world origin shift before quantizing. PLY imports require a resolved frame for SPZ export. Use the explicit `world` load argument only for canonical PLY data. A file with a different source frame needs its frame metadata.

## Per-attribute quantization

Rounding uses nearest integer with ties away from zero unless specified. Byte saturation clamps to [0,255]. Bounds apply before saturation and allow floating-point rounding at domain storage precision. Errors are absolute, in the units shown. Clipping can cause larger errors.

| Attribute | Encoding and range | Step and error bound |
| --- | --- | --- |
| Position | Choose the largest F in 0 through 12 for which round(coordinate × 2^F) fits [−8388608,8388607] on every axis. Reject overflow even at F=0. | Step 2^−F m. Each axis must be within 0.5 × 2^−F + 0.000001 m. At F=12 the half-step is 0.0001220703125 m. |
| Natural log-scale | Saturate round((s + 10) × 16). Decode byte/16 − 10, range [−10,5.9375]. | Step 1/16, error ≤ 1/32 in log space. The linear scale ratio is in [exp(−1/32),exp(1/32)] before clipping. |
| Rotation | Normalize domain wxyz and choose the sign with nonnegative w. Store round((v + 1) × 127.5) for each xyz in [−1,1]. Derive w = sqrt(max(0,1 − x² − y² − z²)) and normalize. | Step 2/255 and error ≤ 1/255 per stored component before normalization. The equivalent rotation angle error is below 13.5° even near w=0, where reconstruction is most sensitive. |
| Opacity | Store round(255 × sigmoid(logit)). Decode alpha = byte/255. Map codes 0 and 255 to 0.000001 and 0.999999 before taking finite logits. Both re-encode to their original codes. | Alpha step 1/255, error ≤ 1/510. Decoded logits are approximately [−13.816,13.816]. The alpha bound does not imply a uniform logit bound. |
| SH DC | Saturate round(dc × 0.15 × 255 + 127.5). Decode (byte/255 − 0.5)/0.15, range [−10/3,10/3]. | Step 1/38.25, error ≤ 1/76.5. |
| SH band 1 | Use B=8 in the two-stage rule below. Decoded range [−1,127/128]. | Nominal step 8/128 = 0.0625. Error ≤ 4.5/128 = 0.03515625. |
| SH bands 2 and 3 | Use B=16. Decoded range [−1,127/128]. | Nominal step 16/128 = 0.125. Error ≤ 8.5/128 = 0.06640625. |

For higher SH, clamp the input to [−1,1], compute q = round(128 × value) + 128, then saturate B × floor((q + B/2)/B). Decode (byte − 128)/128. The first rounding contributes up to 0.5/128 in addition to the half-bucket. The last bucket saturates at 255.

For the angular bound, let e = sqrt(3)/255. The quantized xyz vector is within e of the original. Projection onto the unit ball cannot increase that distance. The squared change in the reconstructed nonnegative w is at most 2e, by the difference of squared vector norms. Thus the quaternion chord is bounded by sqrt(e² + 2e) and the rotation error by 4 asin(sqrt(e² + 2e)/2) radians. Compare rotations modulo quaternion sign.

## Validation and integration

A member may contain at most 1 GiB of inflated data and 1 GiB + 1 MiB of input. N must fit the payload budget of 16 + N × (19 + 3K) bytes and the 100 million point ceiling. Empty clouds retain their SH degree. Both header and full reads validate the exact payload length, gzip checksum and size. Invalid attributes, unresolved frames and out-of-range positions fail before writing or creating a destination.

CLI and MCP share JSON and Pipe loading via `load("input.spz","gs")`. Use `gs-spz-v1` as the output verification profile and a new `.spz` path. The profile suffix identifies the verification contract. The payload version remains 2. Publication checks staged and final bytes, count, degree and every world-space position. A gzip payload with a different SPZ version returns `unsupported`, excessive declared counts return `resource_limit`, and malformed data returns `bad_args`. Rejected loads leave the scene and child output untouched. The separate `gs-v1` PLY profile requires a retained source PLY document.
