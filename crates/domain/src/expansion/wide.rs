//! Exact dyadic arithmetic for polynomial predicates with wide intermediate
//! exponents. Use the usual expansion while all products (including their
//! tails) fit binary64. Very small cages can have a cubed width below 2^-1074.
use super::{Exact, Ordering};

#[derive(Debug, Clone)]
pub(crate) enum Number {
    Normal(Exact),
    Extended(Digits),
}

// Balanced radix 2^32, least significant limb first. The largest expression
// here is a determinant of three tensor cubics, far below 2^60 products per
// coefficient, so a convolution of 32-bit limbs fits comfortably in i128.
#[derive(Debug, Clone)]
pub(crate) struct Digits {
    base: i32,
    limbs: Vec<i128>,
}

impl Digits {
    fn normalize(mut self) -> Number {
        let mut carry = 0;
        for d in &mut self.limbs {
            *d += carry;
            carry = (*d + (1 << 31)) >> 32;
            *d -= carry << 32;
        }
        while carry != 0 {
            let next = (carry + (1 << 31)) >> 32;
            self.limbs.push(carry - (next << 32));
            carry = next;
        }
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
        if self.limbs.is_empty() {
            return Number::new(0.);
        }
        let start = self.limbs.iter().take_while(|&&v| v == 0).count();
        self.limbs.drain(..start);
        self.base += start as i32;
        Number::Extended(self)
    }

    fn from_exact(value: &Exact) -> Self {
        // The finite binary64 inputs have powers from -1074 through 1023.
        let mut out = Self {
            base: -34,
            limbs: vec![0; 67],
        };
        for &v in value.low.iter().chain([&value.hi]) {
            let bits = v.to_bits();
            let exp = ((bits >> 52) & 2047) as i32;
            let power = exp.max(1) - 1075;
            let mantissa = (bits & ((1 << 52) - 1)) | (u64::from(exp != 0) << 52);
            let signed = if v < 0. {
                -i128::from(mantissa)
            } else {
                i128::from(mantissa)
            };
            let index = (power.div_euclid(32) - out.base) as usize;
            // Split before accumulation so these limbs can also be multiplied.
            let mut n = signed << power.rem_euclid(32);
            for digit in &mut out.limbs[index..index + 3] {
                *digit += n % (1 << 32);
                n /= 1 << 32;
            }
        }
        out
    }

    fn combine(&self, rhs: &Self, sign: i128) -> Number {
        let base = self.base.min(rhs.base);
        let end = (self.base + self.limbs.len() as i32).max(rhs.base + rhs.limbs.len() as i32);
        let mut out = Self {
            base,
            limbs: vec![0; (end - base) as usize],
        };
        for (x, s) in [(self, 1), (rhs, sign)] {
            let start = (x.base - base) as usize;
            for (dest, v) in out.limbs[start..].iter_mut().zip(&x.limbs) {
                *dest += s * v;
            }
        }
        out.normalize()
    }

    fn product(&self, rhs: &Self) -> Number {
        let mut out = Self {
            base: self.base + rhs.base,
            limbs: vec![0; self.limbs.len() + rhs.limbs.len()],
        };
        for (i, &a) in self.limbs.iter().enumerate() {
            if a != 0 {
                for (dest, b) in out.limbs[i..].iter_mut().zip(&rhs.limbs) {
                    *dest += a * b;
                }
            }
        }
        out.normalize()
    }
}

impl Number {
    pub fn new(v: f64) -> Self {
        Self::Normal(Exact::new(v))
    }

    pub fn sign(&self) -> Ordering {
        match self {
            Self::Normal(x) => x.sign(),
            Self::Extended(x) => x.limbs.last().copied().unwrap_or_default().cmp(&0),
        }
    }

    fn digits(&self) -> std::borrow::Cow<'_, Digits> {
        match self {
            Self::Normal(x) => std::borrow::Cow::Owned(Digits::from_exact(x)),
            Self::Extended(x) => std::borrow::Cow::Borrowed(x),
        }
    }

    pub fn add(self, rhs: &Self) -> Self {
        match (self, rhs) {
            (Self::Normal(a), Self::Normal(b)) if a.hi.abs().max(b.hi.abs()) < f64::MAX / 4. => {
                Self::Normal(a.add(b))
            }
            (a, b) => a.digits().combine(&b.digits(), 1),
        }
    }

    pub fn sub(self, rhs: &Self) -> Self {
        match (self, rhs) {
            (Self::Normal(a), Self::Normal(b)) if a.hi.abs().max(b.hi.abs()) < f64::MAX / 4. => {
                Self::Normal(a.sub(b))
            }
            (a, b) => a.digits().combine(&b.digits(), -1),
        }
    }

    pub fn mul(&self, rhs: &Self) -> Self {
        // Even the product of the two least significant bits must fit.
        let bounded = |x: &Exact| {
            let lo = x.low.first().copied().unwrap_or(x.hi);
            x.hi.abs() <= f64::from_bits((1023 + 480) << 52)
                && lo.abs() >= f64::from_bits((1023 - 480) << 52)
        };
        if self.sign().is_eq() || rhs.sign().is_eq() {
            return Self::new(0.);
        }
        if let (Self::Normal(a), Self::Normal(b)) = (self, rhs)
            && bounded(a)
            && bounded(b)
        {
            return Self::Normal(a.mul(b));
        }
        self.digits().product(&rhs.digits())
    }

    /// An exact binary scale, including exponents outside binary64.
    pub(crate) fn scaled(value: f64, power: i32) -> Self {
        if power == 0 || value == 0. {
            return Self::new(value);
        }
        let scale = Digits {
            base: power.div_euclid(32),
            limbs: vec![1i128 << power.rem_euclid(32)],
        };
        Self::new(value).digits().product(&scale)
    }

    /// A correction seed for refinement. Callers bound the error by
    /// substituting back into the original polynomial with exact arithmetic.
    pub(crate) fn estimate_ratio(&self, denominator: &Self) -> Self {
        let (n, ne) = self.leading();
        let (d, de) = denominator.leading();
        let power = ne - de;
        let q = n / d;
        if (-900..=900).contains(&power) {
            Self::new(q * 2f64.powi(power))
        } else {
            Self::scaled(q, power)
        }
    }

    /// Log of a positive ratio without rounding the quotient to zero or
    /// infinity. Subtract exponents before conversion to avoid cancellation.
    pub(crate) fn ln_ratio(&self, denominator: &Self) -> f64 {
        let (n, ne) = self.leading();
        let (d, de) = denominator.leading();
        f64::from(ne - de).mul_add(std::f64::consts::LN_2, (n / d).ln())
    }

    // Approximate mantissa and exponent. Division refines this estimate.
    fn leading(&self) -> (f64, i32) {
        match self {
            Self::Normal(x) => {
                let value = x.estimate();
                let exponent = ((value.to_bits() >> 52) & 2047).max(1) as i32 - 1023;
                (value * 2f64.powi(-exponent), exponent)
            }
            Self::Extended(d) => {
                let lead = d
                    .limbs
                    .iter()
                    .rev()
                    .take(3)
                    .enumerate()
                    .map(|(i, &v)| v as f64 * 2f64.powi(-32 * i as i32))
                    .sum();
                (lead, 32 * (d.base + d.limbs.len() as i32 - 1))
            }
        }
    }

    /// Divide by a positive denominator, rounding once, ties to even.
    pub fn ratio(&self, denominator: &Self) -> f64 {
        if self.sign().is_eq() {
            return 0.;
        }
        if let (Self::Normal(n), Self::Normal(d)) = (self, denominator)
            && n.low.is_empty()
            && d.low.is_empty()
        {
            return n.hi / d.hi;
        }
        let (n, ne) = self.leading();
        let (d, de) = denominator.leading();
        let mut v = n / d;
        let mut power = ne - de;
        while power != 0 && v.is_finite() && v != 0. {
            let step = power.clamp(-1022, 1023);
            v *= 2f64.powi(step);
            power -= step;
        }
        if !v.is_finite() {
            v = f64::MAX.copysign(n);
        }
        loop {
            let residual = self.clone().sub(&denominator.mul(&Self::new(v)));
            let sign = residual.sign();
            if sign.is_eq() {
                return v;
            }
            let next = if sign.is_gt() {
                v.next_up()
            } else {
                v.next_down()
            };
            let gap = if next.is_finite() {
                next - v
            } else {
                (f64::MAX - f64::MAX.next_down()).copysign(v)
            };
            let mid = residual
                .clone()
                .add(&residual)
                .sub(&denominator.mul(&Self::new(gap)))
                .sign();
            if mid != sign && !(mid.is_eq() && v.to_bits() & 1 != 0) {
                return v;
            }
            if !next.is_finite() {
                return next;
            }
            v = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_division_matches_binary64_at_exponent_extremes() {
        let scale = Number::new(2f64.powi(1000));
        let values = [f64::from_bits(1), f64::MIN_POSITIVE, 3.25, f64::MAX];
        for x in values.into_iter().chain(values.map(|v| -v)) {
            for d in values {
                let a = Number::new(x).mul(&scale);
                let b = Number::new(d).mul(&scale);
                assert_eq!(a.ratio(&b).to_bits(), (x / d).to_bits());
            }
        }
    }

    #[test]
    fn exponent_limits_and_rounded_quotients() {
        let tiny = Number::new(f64::from_bits(1));
        let huge = Number::new(f64::MAX);
        let one = Number::new(1.);
        for x in [&tiny, &huge] {
            let square = x.mul(x);
            let cube = square.mul(x);
            assert_eq!(cube.ratio(&square), x.ratio(&one));
            assert_eq!(
                cube.clone().add(&one).sub(&one).sub(&cube).sign(),
                Ordering::Equal
            );
        }
        let tail = tiny.mul(&tiny);
        let half = one.clone().add(&Number::new(2f64.powi(-53)));
        assert_eq!(half.clone().add(&tail).ratio(&one), 1f64.next_up());
        assert_eq!(half.sub(&tail).ratio(&one), 1.);
        assert_eq!(tiny.ratio(&Number::new(2.)), 0.);
        assert_eq!(
            tiny.clone().add(&tail).ratio(&Number::new(2.)),
            f64::from_bits(1)
        );
        assert_eq!(huge.ratio(&tiny), f64::INFINITY);
        assert_eq!(tiny.ratio(&huge), 0.);
    }
}
