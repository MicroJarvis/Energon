//! Rare boundary cases. Exact signed base-2^32 expansions of the input
//! dyadics. Keep the projection height and pixel count separate; no
//! rounded slopes or divisions enter a midpoint comparison.
use crate::{Camera, Projection};

#[derive(Clone, Default)]
struct Number {
    start: i32,
    digits: Vec<i128>,
}

impl Number {
    fn new(x: f64) -> Self {
        if x == 0. {
            return Self::default();
        }
        let bits = x.to_bits();
        let field = ((bits >> 52) & 2047) as i32;
        let exp = field.max(1) - 1075;
        let mut m = i128::from(bits & ((1 << 52) - 1));
        if field != 0 {
            m |= 1 << 52;
        }
        Self {
            start: exp.div_euclid(32),
            digits: vec![if x < 0. { -m } else { m } << exp.rem_euclid(32)],
        }
        .normalized()
    }

    // Each digit is in [-2^31,2^31). The highest nonzero digit determines
    // the sign. Even a product spanning all f64 exponents in each of the
    // three transformed points has fewer than 1024 overlapping products.
    fn normalized(mut self) -> Self {
        let mut carry = 0;
        for d in &mut self.digits {
            let v = *d + carry;
            *d = i128::from(v as i32);
            carry = (v - *d) >> 32;
        }
        while carry != 0 {
            let d = i128::from(carry as i32);
            self.digits.push(d);
            carry = (carry - d) >> 32;
        }
        while self.digits.last() == Some(&0) {
            self.digits.pop();
        }
        self
    }

    fn sign(&self) -> i128 {
        self.digits.last().map_or(0, |x| x.signum())
    }

    fn sum(&self, b: &Self, sign: i128) -> Self {
        let start = self.start.min(b.start);
        let mut digits = Vec::new();
        for (a, scale) in [(self, 1), (b, sign)] {
            let pos = (a.start - start) as usize;
            digits.resize(digits.len().max(pos + a.digits.len()), 0);
            for (v, d) in digits[pos..].iter_mut().zip(&a.digits) {
                *v += d * scale;
            }
        }
        Self { start, digits }.normalized()
    }

    fn mul(&self, b: &Self) -> Self {
        if self.sign() == 0 || b.sign() == 0 {
            return Self::default();
        }
        let mut digits = vec![0; self.digits.len() + b.digits.len()];
        for (i, x) in self.digits.iter().enumerate() {
            for (dst, y) in digits[i..].iter_mut().zip(&b.digits) {
                *dst += x * y;
            }
        }
        Self {
            start: self.start + b.start,
            digits,
        }
        .normalized()
    }

    fn scale(&self, x: f64) -> Self {
        self.mul(&Self::new(x))
    }

    // Locate adjacent positive f32 codes. Compare twice the numerator
    // with the sum times the denominator. The midpoint itself is exact
    // in f64, including at a binade change. Saturation outside the finite
    // range is safe because the far plane is finite and exclusive.
    fn rounded(&self, den: &Self) -> u32 {
        if self.sign() <= 0 || den.sign() <= 0 {
            return 0;
        }
        let value = |i| f64::from(f32::from_bits(i));
        let compare = |x| self.sum(&den.scale(x), -1).sign();
        let (mut lo, mut hi) = (0, f32::MAX.to_bits());
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if compare(value(mid)) < 0 {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let side = compare((value(lo) + value(hi)) * 0.5);
        if side > 0 || (side == 0 && lo & 1 != 0) {
            hi
        } else {
            lo
        }
    }
}

pub(super) fn span(camera: Camera) -> f64 {
    match camera.projection {
        Projection::Orthographic { height_m } => height_m,
        Projection::Perspective { fov_y_radians } => 2. * (0.5 * fov_y_radians).tan(),
    }
}

type Vector = [Number; 3];
pub(super) struct Intersection {
    coeff: [Number; 4],
    camera: Camera,
}

impl Intersection {
    pub(super) fn new(points: [[f32; 3]; 3], camera: Camera, shift: [f64; 3]) -> Self {
        let m = camera.world_to_view;
        let [p, q, r]: [Vector; 3] = points.map(|point| {
            std::array::from_fn(|i| {
                let mut x = Number::new(m.translation()[i]);
                for ((col, s), v) in m.linear().cols.iter().zip(shift).zip(point) {
                    let w = Number::new(s).sum(&Number::new(f64::from(v)), 1);
                    x = x.sum(&w.scale(col[i]), 1);
                }
                x
            })
        });
        let a: Vector = std::array::from_fn(|i| q[i].sum(&p[i], -1));
        let b: Vector = std::array::from_fn(|i| r[i].sum(&p[i], -1));
        let n: Vector = std::array::from_fn(|i| {
            let (j, k) = ((i + 1) % 3, (i + 2) % 3);
            a[j].mul(&b[k]).sum(&a[k].mul(&b[j]), -1)
        });
        let mut k = Number::default();
        for (c, x) in n.iter().zip(&p) {
            k = k.sum(&c.mul(x), -1);
        }
        let step = span(camera);
        let h = f64::from(camera.height);
        Self {
            coeff: [
                n[0].scale(step),
                n[1].scale(-step),
                n[2].scale(h),
                k.scale(h),
            ],
            camera,
        }
    }

    pub(super) fn depth(&self, x: u32, y: u32) -> u32 {
        let [a, b, c, k] = &self.coeff;
        let u = f64::from(x) + 0.5 - 0.5 * f64::from(self.camera.width);
        let v = f64::from(y) + 0.5 - 0.5 * f64::from(self.camera.height);
        let delta = a.scale(u).sum(&b.scale(v), 1);
        match self.camera.projection {
            Projection::Orthographic { .. } => k.sum(&delta, 1).rounded(c),
            Projection::Perspective { .. } => k.rounded(&c.sum(&delta, -1)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_residual_selects_the_side_of_an_exact_midpoint() {
        for left in [8_f32, 8_f32.next_up()] {
            let right = left.next_up();
            let mid = Number::new((f64::from(left) + f64::from(right)) * 0.5);
            let tiny = Number::new(f64::from_bits(1));
            let one = Number::new(1.);
            assert_eq!(mid.sum(&tiny, -1).rounded(&one), left.to_bits());
            assert_eq!(mid.sum(&tiny, 1).rounded(&one), right.to_bits());
            assert_eq!(mid.rounded(&one), left.to_bits() + (left.to_bits() & 1));
        }
    }
}
