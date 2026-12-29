//! Wendland factors need more exponent range than the returned sample.
//! Keep a binary64 significand and carry the power of two separately until
//! all factors (including the inverse length scale) have been applied.
use std::ops::{Add, Div, Mul};

#[derive(Clone, Copy, Default)]
pub(crate) struct Scaled(f64, i32);

impl Scaled {
    pub(super) const ONE: Self = Self(1., 0);

    pub(crate) fn new(x: f64) -> Self {
        Self::normalize(x, 0)
    }

    fn normalize(x: f64, power: i32) -> Self {
        if x == 0. {
            return Self::default();
        }
        // Propagate an invalid factor to the public finite-result check.
        if !x.is_finite() {
            return Self(x, 0);
        }
        if x.is_subnormal() {
            return Self::normalize(x * (1u64 << 54) as f64, power - 54);
        }
        let bits = x.to_bits();
        let exponent = ((bits >> 52) & 2047) as i32;
        let mantissa = (bits & !(2047 << 52)) | (1023 << 52);
        Self(f64::from_bits(mantissa), power + exponent - 1023)
    }

    pub(crate) fn rounded(self) -> f64 {
        match self.1 {
            ..=-1076 => 0.,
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
        Self::normalize(self.0 * rhs.0, self.1 + rhs.1)
    }
}

impl Div for Scaled {
    type Output = Self;
    fn div(self, rhs: Self) -> Self {
        Self::normalize(self.0 / rhs.0, self.1 - rhs.1)
    }
}

impl Add for Scaled {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        let (a, b) = if self.1 >= rhs.1 {
            (self, rhs)
        } else {
            (rhs, self)
        };
        if a.0 == 0. {
            return b;
        }
        if b.0 == 0. || a.1 - b.1 > 54 {
            return a;
        }
        Self::normalize(a.0 + b.0 * power_of_two(b.1 - a.1), a.1)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Kernel {
    pub value: Scaled,
    pub complement: Scaled,
    // K'(t) = t * radial. RBF uses the normalized offset directly.
    pub radial: Scaled,
    pub slope: Scaled,
}

impl Kernel {
    pub(super) const OUTSIDE: Self = Self {
        value: Scaled(0., 0),
        complement: Scaled::ONE,
        radial: Scaled(0., 0),
        slope: Scaled(0., 0),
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
            complement,
            radial: Scaled::new(-20.) * cube,
            slope: Scaled::new(-20.) * t * cube,
        }
    }
}
