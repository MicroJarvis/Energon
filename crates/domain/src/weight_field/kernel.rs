//! Wendland factors need more exponent range than the returned sample.
//! Keep a binary64 significand and carry the power of two separately until
//! all factors (including the inverse length scale) have been applied.
use super::N;
use std::ops::{Div, Mul};

// The last field carries the residual of a product at the lower end of
// binary64. It shares the exponent of the leading significand.
#[derive(Clone, Copy, Default)]
pub(crate) struct Scaled(f64, i32, f64);

impl Scaled {
    pub(crate) fn new(x: f64) -> Self {
        Self::normalize(x, 0)
    }

    fn normalize(x: f64, power: i32) -> Self {
        if x == 0. {
            return Self::default();
        }
        // Propagate an invalid factor to the public finite-result check.
        if !x.is_finite() {
            return Self(x, 0, 0.);
        }
        if x.is_subnormal() {
            return Self::normalize(x * (1u64 << 54) as f64, power - 54);
        }
        let bits = x.to_bits();
        let exponent = ((bits >> 52) & 2047) as i32;
        let mantissa = (bits & !(2047 << 52)) | (1023 << 52);
        Self(f64::from_bits(mantissa), power + exponent - 1023, 0.)
    }

    // Include the first normal binade to catch values that round up across
    // the boundary. The independent exponent also detects a future zero.
    pub(super) fn near_underflow(self) -> bool {
        self.1 <= -1022 && self.0 != 0.
    }

    pub(crate) fn rounded(self) -> f64 {
        match self.1 {
            ..=-1076 => 0f64.copysign(self.0),
            -1075..=-1023 if self.2 != 0. => self.wide().ratio(&N::new(1.)),
            -1075..=-1023 => self.0 * power_of_two(self.1 + 54) * power_of_two(-54),
            -1022..=1023 => self.0 * power_of_two(self.1),
            _ => f64::INFINITY.copysign(self.0),
        }
    }
}

fn power_of_two(exponent: i32) -> f64 {
    f64::from_bits(((exponent + 1023) as u64) << 52)
}

impl Mul for Scaled {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        let power = self.1 + rhs.1;
        let product = self.0 * rhs.0;
        let mut result = Self::normalize(product, power);
        if result.1 < -1022 {
            // Both significands are normal and their product is in [1,4)
            // in magnitude. FMA gives its exact tail. Restore the common
            // exponent only when rounding to the final subnormal grid.
            let error = self.0.mul_add(rhs.0, -product);
            // A subsequent change of scale (including a unit coefficient)
            // must not erase the tail before the final conversion.
            let error = self.2.mul_add(rhs.0, rhs.2.mul_add(self.0, error));
            result.2 = if result.1 == power {
                error
            } else {
                error * 0.5
            };
        }
        result
    }
}

impl Div for Scaled {
    type Output = Self;
    fn div(self, rhs: Self) -> Self {
        let power = self.1 - rhs.1;
        let quotient = self.0 / rhs.0;
        let mut result = Self::normalize(quotient, power);
        if result.1 < -1022 {
            let residual = (-quotient).mul_add(rhs.0, self.0) + self.2 - quotient * rhs.2;
            let correction = residual / rhs.0;
            result.2 = if result.1 == power {
                correction
            } else {
                correction * 2.
            };
        }
        result
    }
}

impl Scaled {
    pub(super) fn wide(self) -> N {
        if (-1022..=1023).contains(&self.1) {
            N::new(self.rounded())
        } else {
            let value = N::scaled(self.0, self.1);
            if self.2 == 0. {
                value
            } else {
                value.add(&N::scaled(self.2, self.1))
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Kernel {
    pub value: Scaled,
    // K'(t) = t * radial. RBF uses the normalized offset directly.
    pub radial: Scaled,
    pub slope: Scaled,
}

impl Kernel {
    pub(super) const OUTSIDE: Self = Self {
        value: Scaled(0., 0, 0.),
        radial: Scaled(0., 0, 0.),
        slope: Scaled(0., 0, 0.),
    };

    // Both arguments are supplied independently. In particular, the gap
    // may be positive even when the normalized distance rounds to one.
    pub(crate) fn new(t: Scaled, gap: Scaled) -> Self {
        let c = gap.rounded();
        let r = t.rounded();
        // 1-K = t²(10-20t+15t²-4t³), in a positive basis in c = 1-t.
        let complement = t * t * Scaled::new(1. + c * (2. + c * (3. + 4. * c)));
        let square = gap * gap;
        let cube = square * gap;
        let value = if r < 0.25 {
            Scaled::new(1. - complement.rounded())
        } else {
            // Preserve the original binary64 squaring order away from
            // underflow. Scaled keeps the exponent of the fourth power.
            square * square * Scaled::new(1. + 4. * r)
        };
        Self {
            value,
            radial: Scaled::new(-20.) * cube,
            slope: Scaled::new(-20.) * t * cube,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn products_round_once_at_subnormal_midpoints() {
        // Integer oracle: a is measured in 2^-1074 units, b in 1/256.
        // Cover halfway, both sides, the normal boundary and signed zero.
        let n = 1u64 << 52;
        for a in [
            1,
            3,
            n - 1,
            n,
            n + 1,
            n + 316,
            n + 350,
            n + 828,
            n + 862,
            2 * n - 1,
        ] {
            for b in [15, 63, 127, 128, 129, 255, 256] {
                let q = a * b;
                let whole = q / 256;
                let up = q % 256 > 128 || (q % 256 == 128 && whole % 2 == 1);
                for sign in [-1., 1.] {
                    let expected = sign * f64::from_bits(whole + u64::from(up));
                    let x = Scaled::new(f64::from_bits(a));
                    let y = Scaled::new(sign * b as f64 / 256.);
                    for v in [x * y, y * x, (x * y) / Scaled::new(1.) * Scaled::new(1.)] {
                        assert_eq!(v.rounded().to_bits(), expected.to_bits(), "{a} {b}");
                    }
                }
            }
        }
        let least = Scaled::new(f64::from_bits(1));
        let tiny = least * least;
        assert_eq!(tiny.rounded(), 0.);
        assert_eq!((tiny / least).rounded().to_bits(), 1);
        let max = Scaled::new(f64::MAX);
        assert_eq!(
            (max * Scaled::new(2.) / Scaled::new(2.)).rounded(),
            f64::MAX
        );
    }
}
