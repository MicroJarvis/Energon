//! Exact sum of det(a,b,c) over a closed, oriented triangle mesh. Computing
//! the normals in f64 first can lose the entire determinant of thin shells.
//! Use the stored binary32 coordinates directly and round only the final /6.

use crate::Mesh;

// A finite f32 equals mantissa * 2^(shift - 149), including subnormals.
#[derive(Clone, Copy)]
struct Part {
    mantissa: i128,
    shift: usize,
}

fn split(x: f32) -> Part {
    debug_assert!(x.is_finite());
    let bits = x.to_bits();
    let exponent = (bits >> 23) & 255;
    let fraction = bits & 0x7f_ffff;
    let hidden = u32::from(exponent != 0) << 23;
    let magnitude = i128::from(fraction | hidden);
    Part {
        mantissa: if x.is_sign_negative() {
            -magnitude
        } else {
            magnitude
        },
        shift: exponent.saturating_sub(1) as usize,
    }
}

// Each triple product uses at most 72 significant bits. Its shift is
// 0..=3*253, so 48 bins spaced 16 bits apart suffice. Even with all
// 6 * (u32::MAX / 3) terms in one bin, 72 + 15 + 33 bits fit in i128.
const BINS: usize = 48;

pub(super) fn signed(mesh: &Mesh) -> f64 {
    let mut bins = [0_i128; BINS];
    for face in mesh.faces().iter() {
        let [a, b, c] = mesh
            .triangle(face)
            .expect("active mesh face")
            .map(|v| mesh.position(v).expect("active mesh vertex").map(split));
        let mut add = |x: Part, y: Part, z: Part, sign: i128| {
            let shift = x.shift + y.shift + z.shift;
            let product = x.mantissa * y.mantissa * z.mantissa;
            bins[shift / 16] += (sign * product) << (shift % 16);
        };
        for (i, j, k) in [(0, 1, 2), (1, 2, 0), (2, 0, 1)] {
            add(a[i], b[j], c[k], 1);
            add(a[i], b[k], c[j], -1);
        }
    }
    finish(bins)
}

// Propagate signed carries. The top bin keeps all remaining high bits,
// including the sign, while lower digits are in [0, 2^16).
fn normalize(bins: &mut [i128; BINS]) {
    for i in 0..BINS - 1 {
        bins[i + 1] += bins[i] >> 16;
        bins[i] &= 0xffff;
    }
}

fn finish(mut bins: [i128; BINS]) -> f64 {
    normalize(&mut bins);
    let negative = bins[BINS - 1] < 0;
    if negative {
        bins = bins.map(|x| -x);
        normalize(&mut bins);
    }

    // Keep prefix >= 2^57 before division, padding small integers with
    // zeros. The quotient then has >= 55 bits (or is zero). Even after
    // padding we use at most 114 bits for the short case.
    const MIN_PREFIX: u128 = 1 << 57;
    let mut prefix = 0_u128;
    let mut exponent = -3 * 149;
    let mut sticky = false;
    for digit in bins.into_iter().rev() {
        if prefix < MIN_PREFIX {
            prefix = (prefix << 16) | digit as u128;
        } else {
            exponent += 16;
            sticky |= digit != 0;
        }
    }
    if prefix < MIN_PREFIX {
        prefix <<= 57;
        exponent -= 57;
    }

    // Round to odd below the f64 rounding bit. This distinguishes an exact
    // tie from any discarded nonzero tail when casting to nearest-even.
    sticky |= !prefix.is_multiple_of(6);
    let quotient = (prefix / 6) | u128::from(sticky);
    let value = quotient as f64 * 2_f64.powi(exponent);
    if negative { -value } else { value }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_respects_ties_division_remainders_and_low_bins() {
        // 2^53 + 1 is exactly between adjacent f64 values. A single unit
        // in the least significant bin must still break the tie.
        for sign in [-1_i128, 1] {
            for (extra, up) in [(-1, false), (0, false), (1, true)] {
                for i in [0, 8, BINS - 1] {
                    let mut bins = [0_i128; BINS];
                    bins[i] = sign * 6 * ((1 << 53) + 1);
                    bins[0] += sign * extra;
                    let lower = 2_f64.powi(53 + 16 * i as i32 - 447);
                    let expected = if up { lower.next_up() } else { lower };
                    assert_eq!(finish(bins), sign as f64 * expected);
                }
            }
        }
    }
}
