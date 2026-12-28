//! Non-overlapping binary64 expansions for signs on stored binary32 points.
//! All expressions are homogeneous, at most degree seven (comparing two
//! ray parameters). Even the smallest quantum 2^(-149*7) is representable;
//! products and determinant sums stay below 2^930. Thus TwoSum and the
//! fused product residual lose no bits. Never feed rounded centres, unit
//! vectors, world offsets or quotients back into these predicates.
use std::cmp::Ordering;

#[derive(Clone)]
pub(super) struct Exact {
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
}

pub(super) type Vector = [Exact; 3];

pub(super) fn diff(a: &Vector, b: &Vector) -> Vector {
    std::array::from_fn(|i| a[i].clone().sub(&b[i]))
}

pub(super) fn cross(a: &Vector, b: &Vector) -> Vector {
    std::array::from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        a[j].mul(&b[k]).sub(&a[k].mul(&b[j]))
    })
}

pub(super) fn dot(a: &Vector, b: &Vector) -> Exact {
    a[0].mul(&b[0]).add(&a[1].mul(&b[1])).add(&a[2].mul(&b[2]))
}
