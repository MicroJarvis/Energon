//! Exact signs for homogeneous geometry predicates on finite binary inputs.
//! In one test, measure *all* lengths in the same power-of-two unit. This
//! makes even subnormals integral. Use checked i128 in the common case and
//! little-endian magnitude words if a value or intermediate needs more room.
//! The largest polynomial (squared plane distance) has degree six, so even
//! the full binary64 exponent range needs fewer than 200 words per value.

use std::{
    cmp::Ordering,
    ops::{Add, Mul, Sub},
};

// |x| = odd * 2^(power - 1074). Zero imposes no constraint on the unit.
fn parts(x: f64) -> (u64, u32) {
    debug_assert!(x.is_finite());
    if x == 0. {
        return (0, u32::MAX);
    }
    let bits = x.abs().to_bits();
    let exponent = (bits >> 52) as u32;
    let fraction = bits & ((1 << 52) - 1);
    let mantissa = if exponent == 0 {
        fraction
    } else {
        fraction | (1 << 52)
    };
    let zeros = mantissa.trailing_zeros();
    (mantissa >> zeros, exponent.saturating_sub(1) + zeros)
}

pub(crate) struct Unit(u32);

impl Unit {
    pub fn common(values: impl Iterator<Item = f64>) -> Self {
        Self(values.map(|x| parts(x).1).min().unwrap_or(u32::MAX))
    }

    pub(crate) fn value(&self, numerator: &Int, denominator: &Int) -> f64 {
        let (top, a) = numerator.scaled();
        let (bottom, b) = denominator.scaled();
        top / bottom * 2f64.powi(a - b + self.0 as i32 - 1074)
    }

    pub fn length(&self, x: f64) -> Int {
        let (odd, power) = parts(x);
        if odd == 0 {
            return Int::Small(0);
        }
        let shift = power - self.0;
        if shift + (64 - odd.leading_zeros()) <= 127 {
            let n = (odd as i128) << shift;
            return Int::Small(if x < 0. { -n } else { n });
        }
        let mut words = vec![0; (shift / 64) as usize];
        let n = (odd as u128) << (shift % 64);
        words.push(n as u64);
        words.push((n >> 64) as u64);
        Int::wide(x < 0., words)
    }
}

#[derive(Clone)]
pub(crate) enum Int {
    Small(i128),
    Wide(bool, Vec<u64>),
}

impl Int {
    fn wide(negative: bool, mut words: Vec<u64>) -> Self {
        while words.last() == Some(&0) {
            words.pop();
        }
        if words.is_empty() {
            Self::Small(0)
        } else {
            Self::Wide(negative, words)
        }
    }

    pub fn negative(&self) -> bool {
        match self {
            Self::Small(v) => *v < 0,
            Self::Wide(negative, _) => *negative,
        }
    }

    pub fn zero(&self) -> bool {
        matches!(self, Self::Small(0))
    }

    // Keep a separate exponent for determinants wider than binary64.
    // No cancellation occurs after extracting the leading words.
    fn scaled(&self) -> (f64, i32) {
        match self {
            Self::Small(n) => (*n as f64, 0),
            Self::Wide(negative, words) => {
                let start = words.len().saturating_sub(2);
                let top = words[start..]
                    .iter()
                    .rev()
                    .fold(0u128, |v, &w| (v << 64) | w as u128);
                (
                    (if *negative { -1. } else { 1. }) * top as f64,
                    (64 * start) as i32,
                )
            }
        }
    }

    pub(crate) fn ratio(&self, denominator: &Self) -> f64 {
        let (top, a) = self.scaled();
        let (bottom, b) = denominator.scaled();
        top / bottom * 2f64.powi(a - b)
    }

    fn words(&self) -> Vec<u64> {
        match self {
            Self::Small(v) => {
                let x = v.unsigned_abs();
                if x == 0 {
                    vec![]
                } else if x <= u64::MAX as u128 {
                    vec![x as u64]
                } else {
                    vec![x as u64, (x >> 64) as u64]
                }
            }
            Self::Wide(_, words) => words.clone(),
        }
    }

    fn signed_sum(&self, rhs: &Self, subtract: bool) -> Self {
        let (mut a, mut b) = (self.words(), rhs.words());
        let mut sign = self.negative();
        let mut other = rhs.negative() ^ subtract;
        // Ensure magnitude subtraction cannot underflow.
        if a.len() < b.len() || (a.len() == b.len() && a.iter().rev().lt(b.iter().rev())) {
            std::mem::swap(&mut a, &mut b);
            std::mem::swap(&mut sign, &mut other);
        }
        let mut carry = 0i128;
        for (i, word) in a.iter_mut().enumerate() {
            let v = b.get(i).copied().unwrap_or(0) as i128;
            let sum = *word as i128 + if sign == other { v } else { -v } + carry;
            *word = sum as u64;
            carry = sum >> 64;
        }
        debug_assert!((0..=1).contains(&carry));
        if carry != 0 {
            a.push(carry as u64);
        }
        Self::wide(sign, a)
    }
}

// A subtraction can leave a small value in Wide, so compare magnitudes
// independently of storage. Common comparisons never allocate.
impl Ord for Int {
    fn cmp(&self, rhs: &Self) -> Ordering {
        if let (Self::Small(a), Self::Small(b)) = (self, rhs) {
            return a.cmp(b);
        }
        if self.negative() != rhs.negative() {
            return rhs.negative().cmp(&self.negative());
        }
        let (a, b) = (self.words(), rhs.words());
        let order = a
            .len()
            .cmp(&b.len())
            .then_with(|| a.iter().rev().cmp(b.iter().rev()));
        if self.negative() {
            order.reverse()
        } else {
            order
        }
    }
}

impl PartialOrd for Int {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}

impl PartialEq for Int {
    fn eq(&self, rhs: &Self) -> bool {
        self.cmp(rhs).is_eq()
    }
}

impl Eq for Int {}

impl Add for &Int {
    type Output = Int;
    fn add(self, rhs: Self) -> Int {
        if let (Int::Small(a), Int::Small(b)) = (self, rhs)
            && let Some(n) = a.checked_add(*b)
        {
            return Int::Small(n);
        }
        self.signed_sum(rhs, false)
    }
}

impl Sub for &Int {
    type Output = Int;
    fn sub(self, rhs: Self) -> Int {
        if let (Int::Small(a), Int::Small(b)) = (self, rhs)
            && let Some(n) = a.checked_sub(*b)
        {
            return Int::Small(n);
        }
        self.signed_sum(rhs, true)
    }
}

impl Mul for &Int {
    type Output = Int;
    fn mul(self, rhs: Self) -> Int {
        if let (Int::Small(a), Int::Small(b)) = (self, rhs)
            && let Some(n) = a.checked_mul(*b)
        {
            return Int::Small(n);
        }
        if self.zero() || rhs.zero() {
            return Int::Small(0);
        }
        let (a, b) = (self.words(), rhs.words());
        let mut out = vec![0u64; a.len() + b.len()];
        for (i, &x) in a.iter().enumerate() {
            if x == 0 {
                continue;
            }
            let mut carry = 0;
            for (j, &y) in b.iter().enumerate() {
                let product = x as u128 * y as u128 + out[i + j] as u128 + carry;
                out[i + j] = product as u64;
                carry = product >> 64;
            }
            out[i + b.len()] = carry as u64;
        }
        Int::wide(self.negative() ^ rhs.negative(), out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carry_borrow_and_cancellation_across_exponent_extremes() {
        let tiny = f64::from_bits(1);
        let unit = Unit::common([tiny, f64::MAX].into_iter());
        let x = unit.length(f64::MAX);
        let one = unit.length(tiny);
        assert!(one == Int::Small(1));
        assert!(&x + &unit.length(f64::MIN) == Int::Small(0));
        let next = &x + &one;
        let prev = &x - &one;
        assert!(prev < x && x < next);
        assert!(&next - &x == one && &prev - &x == Int::Small(-1));
        assert!(&(&x * &x) - &(&prev * &next) == one);

        let min = Int::Small(i128::MIN);
        let max = Int::Small(i128::MAX);
        assert!(&(&max + &one) + &min == Int::Small(0));
        assert!(&(&min - &one) + &one == min);
        assert!(&(&min * &min) - &(&max * &max) == &(&max + &max) + &one);
    }
}
