//! Enclose the few non-dyadic operations in a signed gradient. All additions
//! and products of endpoints are exact. Increase precision only while the
//! uncertainty matters to the final, possibly very small, binary64 result.
use super::N;

pub(super) struct Bounds {
    lo: N,
    hi: N,
}

impl Bounds {
    pub fn exact(x: N) -> Self {
        Self {
            lo: x.clone(),
            hi: x,
        }
    }

    pub fn zero() -> Self {
        Self::exact(N::new(0.))
    }

    pub fn add(&self, rhs: &Self) -> Self {
        Self {
            lo: self.lo.clone().add(&rhs.lo),
            hi: self.hi.clone().add(&rhs.hi),
        }
    }

    // The smaller endpoint of a support gap can be negative only due
    // to the enclosure. Membership is decided on exact squares first.
    pub fn gap(&self, distance: &Self) -> Self {
        let nonnegative = |n: N| if n.sign().is_lt() { N::new(0.) } else { n };
        Self {
            lo: nonnegative(self.lo.clone().sub(&distance.hi)),
            hi: nonnegative(self.hi.clone().sub(&distance.lo)),
        }
    }

    // Both operand ranges are nonnegative.
    pub fn mul(&self, rhs: &Self) -> Self {
        Self {
            lo: self.lo.mul(&rhs.lo),
            hi: self.hi.mul(&rhs.hi),
        }
    }

    pub fn scale(&self, n: f64) -> Self {
        self.signed(&N::new(n))
    }

    pub fn signed(&self, n: &N) -> Self {
        let mut result = Self {
            lo: self.lo.mul(n),
            hi: self.hi.mul(n),
        };
        if n.sign().is_lt() {
            std::mem::swap(&mut result.lo, &mut result.hi);
        }
        result
    }

    pub fn root(square: &N, seed: f64, steps: usize) -> Self {
        refine(square, &N::new(1.), Some(seed), steps)
    }

    pub fn div(&self, rhs: &Self, steps: usize) -> Self {
        Self {
            lo: refine(&self.lo, &rhs.hi, None, steps).lo,
            hi: refine(&self.hi, &rhs.lo, None, steps).hi,
        }
    }

    // Signed numerator, positive denominator. A true binary64 midpoint
    // can be straddled forever. Bound work even in that case: 64 refinement
    // steps give over 3000 bits for ordinary inputs. Use the interval centre
    // only as a last resort, never an absolute tolerance or zero threshold.
    pub fn rounded_ratio(&self, rhs: &Self, steps: usize) -> Option<f64> {
        let lo = self.lo.ratio(if self.lo.sign().is_lt() {
            &rhs.lo
        } else {
            &rhs.hi
        });
        let hi = self.hi.ratio(if self.hi.sign().is_gt() {
            &rhs.lo
        } else {
            &rhs.hi
        });
        if lo == hi {
            Some(lo)
        } else if steps >= 64 {
            Some(
                self.lo
                    .clone()
                    .add(&self.hi)
                    .ratio(&rhs.lo.clone().add(&rhs.hi)),
            )
        } else {
            None
        }
    }
}

// Solve d*x=n or x²=n for nonnegative x. Each Newton correction uses only
// leading bits. Certify the bracket by exact substitution on both sides,
// so neither the exponent range nor the accuracy of the seed is a premise.
fn refine(n: &N, d: &N, root: Option<f64>, steps: usize) -> Bounds {
    let residual = |x: &N| n.clone().sub(&x.mul(if root.is_some() { x } else { d }));
    let mut x = N::new(root.unwrap_or_default());
    let mut i = 0;
    loop {
        let r = residual(&x);
        if r.sign().is_eq() {
            return Bounds::exact(x);
        }
        let correction = if root.is_some() {
            r.estimate_ratio(&x.mul(&N::new(2.)))
        } else {
            r.estimate_ratio(d)
        };
        let next = x.clone().add(&correction);
        if i >= steps {
            let mut other = next.clone().add(&correction);
            if other.sign().is_lt() {
                other = N::new(0.);
            }
            let side = residual(&other).sign();
            if side != r.sign() {
                return if r.sign().is_gt() {
                    Bounds { lo: x, hi: other }
                } else {
                    Bounds { lo: other, hi: x }
                };
            }
        }
        i += 1;
        x = next;
    }
}
