//! Non-overlapping binary64 expansions. Callers must bound sums and
//! products so neither overflow nor underflow destroys a residual.
use std::cmp::Ordering;

pub(crate) mod wide;

#[derive(Clone, Debug)]
pub(crate) struct Exact {
    hi: f64,
    // Increasing magnitude. Dyadic values fitting one f64 allocate nothing.
    low: Vec<f64>,
}

fn two_sum(x: f64, y: f64) -> (f64, f64) {
    let s = x + y;
    let b = s - x;
    (s, (x - (s - b)) + (y - b))
}

impl Exact {
    pub fn new(hi: f64) -> Self {
        Self {
            hi,
            low: Vec::new(),
        }
    }

    // Grow an expansion in place. Each residual is disjoint from the
    // carried sum and from the higher components still to be processed.
    fn grow(&mut self, mut x: f64) {
        if x == 0. {
            return;
        }
        let mut end = 0;
        for i in 0..self.low.len() {
            let (sum, residual) = two_sum(self.low[i], x);
            if residual != 0. {
                self.low[end] = residual;
                end += 1;
            }
            x = sum;
        }
        self.low.truncate(end);
        let (sum, residual) = two_sum(self.hi, x);
        if residual != 0. {
            self.low.push(residual);
        }
        self.hi = if sum == 0. {
            self.low.pop().unwrap_or(0.)
        } else {
            sum
        };
    }

    pub fn add(mut self, other: &Self) -> Self {
        for &x in &other.low {
            self.grow(x);
        }
        self.grow(other.hi);
        self
    }

    pub fn sub(mut self, other: &Self) -> Self {
        for &x in &other.low {
            self.grow(-x);
        }
        self.grow(-other.hi);
        self
    }

    pub fn mul(&self, other: &Self) -> Self {
        let product = self.hi * other.hi;
        let mut result = Self::new(product);
        result.grow(self.hi.mul_add(other.hi, -product));
        if !self.low.is_empty() || !other.low.is_empty() {
            let mut accumulate = |a: f64, b: f64| {
                let p = a * b;
                result.grow(a.mul_add(b, -p));
                result.grow(p);
            };
            for &x in &self.low {
                accumulate(x, other.hi);
                for &y in &other.low {
                    accumulate(x, y);
                }
            }
            for &y in &other.low {
                accumulate(self.hi, y);
            }
        }
        result
    }

    pub fn sign(&self) -> Ordering {
        if self.hi == 0. {
            Ordering::Equal
        } else {
            self.hi.total_cmp(&0.)
        }
    }

    pub fn estimate(&self) -> f64 {
        self.low.iter().sum::<f64>() + self.hi
    }

    pub fn interval(&self) -> [f64; 2] {
        let mut range = [self.hi; 2];
        for &x in &self.low {
            range = [(range[0] + x).next_down(), (range[1] + x).next_up()];
        }
        range
    }

    /// Round once, including tails straddling a halfway case. The estimate
    /// only seeds the search. Test each midpoint with an exact residual,
    /// doubling the residual rather than halving a possibly subnormal gap.
    pub fn rounded(&self) -> f64 {
        if self.low.is_empty() {
            return self.hi;
        }
        let mut x = self.estimate();
        loop {
            let residual = self.clone().sub(&Self::new(x));
            let side = residual.sign();
            let next = match side {
                Ordering::Equal => return x,
                Ordering::Less => x.next_down(),
                Ordering::Greater => x.next_up(),
            };
            // Graph prefixes are below 2^162. A last segment at f64::MAX
            // cannot be moved beyond the overflow midpoint by a prefix.
            if !next.is_finite() {
                return x;
            }
            let midpoint = residual.clone().add(&residual).sub(&Self::new(next - x));
            let cmp = midpoint.sign();
            if cmp == side || (cmp.is_eq() && x.to_bits() & 1 != 0) {
                x = next;
            } else {
                return x;
            }
        }
    }
}

impl Ord for Exact {
    fn cmp(&self, other: &Self) -> Ordering {
        // Growth order can change the components of the same value.
        self.clone().sub(other).sign()
    }
}

impl PartialOrd for Exact {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Exact {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Exact {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noncanonical_midpoints_compare_by_value_and_round_once() {
        let half = 2f64.powi(-53);
        let tiny = Exact::new(f64::from_bits(1));
        let mid = Exact::new(1.).add(&Exact::new(half));
        let alternate = Exact {
            hi: 1f64.next_up(),
            low: vec![-half],
        };
        assert_eq!(mid, alternate);
        assert_eq!(alternate.rounded(), 1.);
        let above = mid.clone().add(&tiny);
        let below = alternate.clone().sub(&tiny);
        assert!(below < mid && mid < above);
        assert_eq!(below.rounded(), 1.);
        assert_eq!(above.rounded(), 1f64.next_up());
        assert_eq!(
            mid.add(&Exact::new(2. * half)).rounded(),
            1f64.next_up().next_up()
        );
    }

    #[test]
    fn exact_addition_preserves_order_association_and_commutation() {
        let terms = [
            f64::from_bits(1),
            2f64.powi(-149),
            2f64.powi(-54),
            1.,
            f32::MAX as f64,
            2f64.powi(162),
        ]
        .map(Exact::new);
        for a in &terms {
            for b in &terms {
                let sum = a.clone().add(b);
                assert!(sum > *a);
                assert_eq!(sum, b.clone().add(a));
                for c in &terms {
                    let longer = sum.clone().add(c);
                    assert!(longer > a.clone().add(c));
                    assert_eq!(longer, a.clone().add(&b.clone().add(c)));
                    assert_eq!(longer, c.clone().add(&sum));
                    assert_eq!(longer.sub(c), sum);
                }
            }
        }
    }
}
