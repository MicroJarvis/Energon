//! Exact area, orientation signs and sum of det(a,b,c) over a closed, oriented mesh. Computing
//! the normals in f64 first can lose the entire determinant of thin shells.
//! Use the stored binary32 coordinates directly and round only the final /6.

use crate::Mesh;

const AREA_BASE_EXPONENT: i32 = -600;
const AREA_LIMBS: usize = 80;
const LIMB_MASK: i128 = 0xffff;

#[derive(Clone, Copy, Default)]
struct AreaPart {
    mantissa: i128,
    exponent: i32,
}

#[derive(Clone, Copy, Default)]
struct DifferenceTerm {
    sign: i128,
    value: AreaPart,
}

#[derive(Clone, Copy, Default)]
struct ProductTerm {
    sign: i128,
    left: AreaPart,
    right: AreaPart,
}

/// Exact non-negative squared area or squared bounding-box-diagonal value.
/// The integer bins use a fixed binary point so values spanning the full f32
/// range remain exact without a dependency on a big-integer crate.
#[derive(Clone, Copy)]
pub(crate) struct ExactAreaSquared {
    bins: [i128; AREA_LIMBS],
}

fn area_part(x: f32) -> AreaPart {
    debug_assert!(x.is_finite());
    let bits = x.to_bits();
    let exponent = (bits >> 23) & 255;
    let fraction = bits & 0x7f_ffff;
    let hidden = u32::from(exponent != 0) << 23;
    let shift = exponent.saturating_sub(1) as i32;
    let magnitude = i128::from(fraction | hidden);
    AreaPart {
        mantissa: if x.is_sign_negative() {
            -magnitude
        } else {
            magnitude
        },
        exponent: shift - 149,
    }
}

fn difference_terms(hi: f32, lo: f32) -> [DifferenceTerm; 2] {
    [
        DifferenceTerm {
            sign: 1,
            value: area_part(hi),
        },
        DifferenceTerm {
            sign: -1,
            value: area_part(lo),
        },
    ]
}

fn cross_terms(
    first: [DifferenceTerm; 2],
    second: [DifferenceTerm; 2],
    third: [DifferenceTerm; 2],
    fourth: [DifferenceTerm; 2],
) -> [ProductTerm; 8] {
    let mut terms = [ProductTerm::default(); 8];
    let mut index = 0;
    for left in first {
        for right in second {
            terms[index] = ProductTerm {
                sign: left.sign * right.sign,
                left: left.value,
                right: right.value,
            };
            index += 1;
        }
    }
    for left in third {
        for right in fourth {
            terms[index] = ProductTerm {
                sign: -left.sign * right.sign,
                left: left.value,
                right: right.value,
            };
            index += 1;
        }
    }
    terms
}

fn add_four_factor_product(bins: &mut [i128; AREA_LIMBS], sign: i128, factors: [AreaPart; 4]) {
    let exponent = factors.iter().map(|part| part.exponent).sum::<i32>();
    let product = factors.iter().map(|part| part.mantissa).product::<i128>();
    if product == 0 {
        return;
    }
    let offset = usize::try_from(exponent - AREA_BASE_EXPONENT)
        .expect("area exponent is within the fixed exact range");
    let limb = offset / 16;
    let shift = offset % 16;
    debug_assert!(limb < AREA_LIMBS);
    bins[limb] += sign * (product << shift);
}

fn normalize_area(bins: &mut [i128; AREA_LIMBS]) {
    for index in 0..AREA_LIMBS - 1 {
        bins[index + 1] += bins[index] >> 16;
        bins[index] &= LIMB_MASK;
    }
}

fn absolute_area_digits(mut bins: [i128; AREA_LIMBS]) -> ([u64; AREA_LIMBS], bool) {
    normalize_area(&mut bins);
    let negative = bins[AREA_LIMBS - 1] < 0;
    if negative {
        for bin in &mut bins {
            *bin = -*bin;
        }
        normalize_area(&mut bins);
    }
    let mut digits = [0_u64; AREA_LIMBS];
    for (digit, bin) in digits.iter_mut().zip(bins) {
        *digit = bin as u64;
    }
    (digits, negative)
}

fn any_below(digits: &[u64; AREA_LIMBS], exclusive: usize) -> bool {
    let whole = exclusive / 16;
    if digits[..whole].iter().any(|digit| *digit != 0) {
        return true;
    }
    let remainder = exclusive % 16;
    remainder != 0 && whole < AREA_LIMBS && digits[whole] & ((1_u64 << remainder) - 1) != 0
}

fn bit(digits: &[u64; AREA_LIMBS], index: usize) -> bool {
    index / 16 < AREA_LIMBS && digits[index / 16] & (1_u64 << (index % 16)) != 0
}

fn multiply_small(mut digits: [u64; AREA_LIMBS], factor: u128) -> [u64; AREA_LIMBS] {
    let mut carry = 0_u128;
    for digit in &mut digits {
        let value = u128::from(*digit) * factor + carry;
        *digit = (value & 0xffff) as u64;
        carry = value >> 16;
    }
    debug_assert_eq!(carry, 0);
    digits
}

fn compare_digits(left: &[u64; AREA_LIMBS], right: &[u64; AREA_LIMBS]) -> std::cmp::Ordering {
    for (a, b) in left.iter().zip(right).rev() {
        match a.cmp(b) {
            std::cmp::Ordering::Equal => continue,
            ordering => return ordering,
        }
    }
    std::cmp::Ordering::Equal
}

fn digits_to_f64(digits: &[u64; AREA_LIMBS]) -> f64 {
    let Some(high_limb) = digits.iter().rposition(|digit| *digit != 0) else {
        return 0.;
    };
    let high = high_limb * 16 + (63 - digits[high_limb].leading_zeros() as usize);
    if high <= 52 {
        let mut value = 0_u64;
        for index in (0..=high).rev() {
            value = (value << 1) | u64::from(bit(digits, index));
        }
        return value as f64 * 2_f64.powi(AREA_BASE_EXPONENT);
    }
    let mut shift = high - 52;
    let mut significand = 0_u64;
    for index in (shift..=high).rev() {
        significand = (significand << 1) | u64::from(bit(digits, index));
    }
    let round_bit = bit(digits, shift - 1);
    if round_bit && (any_below(digits, shift - 1) || significand & 1 != 0) {
        significand += 1;
        if significand == 1_u64 << 53 {
            significand >>= 1;
            shift += 1;
        }
    }
    significand as f64 * 2_f64.powi(AREA_BASE_EXPONENT + shift as i32)
}

impl ExactAreaSquared {
    pub(crate) fn is_zero(self) -> bool {
        let (digits, _) = absolute_area_digits(self.bins);
        digits.iter().all(|digit| *digit == 0)
    }

    pub(super) fn area_m2(self) -> f64 {
        let (digits, _) = absolute_area_digits(self.bins);
        0.5 * digits_to_f64(&digits).sqrt()
    }

    pub(crate) fn below_threshold(self, diagonal_fourth: Self) -> bool {
        let (area, _) = absolute_area_digits(self.bins);
        let (diagonal, _) = absolute_area_digits(diagonal_fourth.bins);
        let area = multiply_small(area, 1_000_000_000_000_000_000_000_000_u128);
        let diagonal = multiply_small(diagonal, 4);
        compare_digits(&area, &diagonal) == std::cmp::Ordering::Less
    }
}

pub(crate) fn face_area_squared(points: [[f32; 3]; 3]) -> ExactAreaSquared {
    let [a, b, c] = points.map(|p| p.map(area_part));
    let u = [
        [
            DifferenceTerm {
                sign: 1,
                value: b[0],
            },
            DifferenceTerm {
                sign: -1,
                value: a[0],
            },
        ],
        [
            DifferenceTerm {
                sign: 1,
                value: b[1],
            },
            DifferenceTerm {
                sign: -1,
                value: a[1],
            },
        ],
        [
            DifferenceTerm {
                sign: 1,
                value: b[2],
            },
            DifferenceTerm {
                sign: -1,
                value: a[2],
            },
        ],
    ];
    let v = [
        [
            DifferenceTerm {
                sign: 1,
                value: c[0],
            },
            DifferenceTerm {
                sign: -1,
                value: a[0],
            },
        ],
        [
            DifferenceTerm {
                sign: 1,
                value: c[1],
            },
            DifferenceTerm {
                sign: -1,
                value: a[1],
            },
        ],
        [
            DifferenceTerm {
                sign: 1,
                value: c[2],
            },
            DifferenceTerm {
                sign: -1,
                value: a[2],
            },
        ],
    ];
    let components = [
        cross_terms(u[1], v[2], u[2], v[1]),
        cross_terms(u[2], v[0], u[0], v[2]),
        cross_terms(u[0], v[1], u[1], v[0]),
    ];
    let mut bins = [0_i128; AREA_LIMBS];
    for component in components {
        // Square the eight terms once per unordered pair. Off-diagonal
        // products occur twice, still well within the same bin bound.
        for (i, left) in component.iter().enumerate() {
            if left.left.mantissa == 0 || left.right.mantissa == 0 {
                continue;
            }
            for (j, right) in component[..=i].iter().enumerate() {
                let multiplicity = if i == j { 1 } else { 2 };
                add_four_factor_product(
                    &mut bins,
                    multiplicity * left.sign * right.sign,
                    [left.left, left.right, right.left, right.right],
                );
            }
        }
    }
    ExactAreaSquared { bins }
}

pub(crate) fn bounding_diagonal_fourth(
    mesh: &Mesh,
) -> Result<ExactAreaSquared, crate::ContractError> {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for vertex in mesh.vertices().iter()? {
        let point = mesh.position(vertex)?;
        for axis in 0..3 {
            if !point[axis].is_finite() {
                return Err(crate::ContractError::NonFiniteValue {
                    field: ["x", "y", "z"][axis],
                    index: Some(vertex as usize),
                });
            }
            lo[axis] = lo[axis].min(point[axis]);
            hi[axis] = hi[axis].max(point[axis]);
        }
    }
    if lo[0].is_infinite() {
        return Ok(ExactAreaSquared {
            bins: [0_i128; AREA_LIMBS],
        });
    }
    let differences = [
        difference_terms(hi[0], lo[0]),
        difference_terms(hi[1], lo[1]),
        difference_terms(hi[2], lo[2]),
    ];
    let mut bins = [0_i128; AREA_LIMBS];
    for first in differences {
        for second in differences {
            for a in first {
                for b in first {
                    for c in second {
                        for d in second {
                            add_four_factor_product(
                                &mut bins,
                                a.sign * b.sign * c.sign * d.sign,
                                [a.value, b.value, c.value, d.value],
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(ExactAreaSquared { bins })
}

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

fn add_det(bins: &mut [i128; BINS], [a, b, c]: [[Part; 3]; 3], scale: i128) {
    let mut add = |x: Part, y: Part, z: Part, sign: i128| {
        let shift = x.shift + y.shift + z.shift;
        let product = x.mantissa * y.mantissa * z.mantissa;
        bins[shift / 16] += (sign * product) << (shift % 16);
    };
    for (i, j, k) in [(0, 1, 2), (1, 2, 0), (2, 0, 1)] {
        add(a[i], b[j], c[k], scale);
        add(a[i], b[k], c[j], -scale);
    }
}

/// Sign of det(a-d,b-d,c-d). Multilinearity cancels terms containing d
/// twice. Never round the coordinate differences, even across exponent gaps.
pub(super) fn orient_exact(points: [[f32; 3]; 4]) -> i8 {
    let [a, b, c, d] = points.map(|p| p.map(split));
    let mut bins = [0_i128; BINS];
    add_det(&mut bins, [a, b, c], 1);
    add_det(&mut bins, [d, b, c], -1);
    add_det(&mut bins, [a, d, c], -1);
    add_det(&mut bins, [a, b, d], -1);
    normalize(&mut bins);
    if bins[BINS - 1] < 0 {
        -1
    } else {
        i8::from(bins.iter().any(|&n| n != 0))
    }
}

/// Exact sign of ((b-a) cross (c-a)) dot n, without rounding b-a or c-a.
pub(crate) fn faces_normal([a, b, c]: [[f32; 3]; 3], n: [f32; 3]) -> bool {
    let [a, b, c, n] = [a, b, c, n].map(|p| p.map(split));
    let mut bins = [0_i128; BINS];
    add_det(&mut bins, [a, b, n], 1);
    add_det(&mut bins, [b, c, n], 1);
    add_det(&mut bins, [c, a, n], 1);
    normalize(&mut bins);
    bins[BINS - 1] >= 0 && bins.iter().any(|&v| v != 0)
}

pub(super) fn signed(mesh: &Mesh) -> Result<f64, crate::ContractError> {
    let mut bins = [0_i128; BINS];
    for face in mesh.faces().iter()? {
        let points = crate::try_three(mesh.triangle(face)?, |v| mesh.position(v))?;
        add_det(&mut bins, points.map(|p| p.map(split)), 1);
    }
    Ok(finish(bins))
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

    fn integer(value: u128) -> ExactAreaSquared {
        let mut bins = [0_i128; AREA_LIMBS];
        let mut value = value;
        let mut index = 0;
        while value != 0 {
            bins[index] = (value & 0xffff) as i128;
            value >>= 16;
            index += 1;
        }
        ExactAreaSquared { bins }
    }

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

    #[test]
    fn threshold_comparison_is_strict_at_decimal_equality() {
        let diagonal_fourth = integer(1_000_000_000_000_000_000_000_000);
        assert!(integer(3).below_threshold(diagonal_fourth));
        assert!(!integer(4).below_threshold(diagonal_fourth));
        assert!(!integer(5).below_threshold(diagonal_fourth));
    }
}
