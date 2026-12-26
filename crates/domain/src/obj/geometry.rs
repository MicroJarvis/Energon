//! Certify a triangle's area without treating a rounded zero as proof of
//! collinearity. Source intervals include the decimal input and its shortest
//! output. Editable f32 coordinates start as exact points.

// The same row occurs twice, so both corners always move together.
pub(super) fn repeated_index([a, b, c]: [u32; 3]) -> bool {
    a == b || b == c || c == a
}

#[derive(Clone, Copy)]
struct Interval {
    lo: f64,
    hi: f64,
}

impl Interval {
    fn around(x: f64, error: f64) -> Self {
        if error == 0. {
            return Self { lo: x, hi: x };
        }
        Self {
            lo: (x - error).next_down(),
            hi: (x + error).next_up(),
        }
    }

    fn point(self) -> bool {
        self.lo == self.hi && self.lo.is_finite()
    }

    fn difference(self, other: Self) -> Self {
        let lo = self.lo - other.hi;
        let hi = self.hi - other.lo;
        if self.point() && other.point() && lo.is_finite() {
            // FastTwoSum: keep a singleton only if no low part was lost.
            let (x, y) = (self.lo, -other.lo);
            let (big, small) = if x.abs() >= y.abs() { (x, y) } else { (y, x) };
            if lo - big == small {
                return Self { lo, hi };
            }
        }
        Self {
            lo: lo.next_down(),
            hi: hi.next_up(),
        }
    }

    fn product(self, other: Self) -> Self {
        let a = self.lo;
        let b = other.lo;
        // A singleton zero annihilates the whole other interval, even if
        // subtraction rounded its endpoints. Merely containing zero does not.
        if (self.point() && a == 0.) || (other.point() && b == 0.) {
            return Self { lo: 0., hi: 0. };
        }
        let p = a * b;
        // At these magnitudes the product residual cannot underflow.
        if self.point()
            && other.point()
            && p.is_finite()
            && p.abs() >= 1e-280
            && a.mul_add(b, -p) == 0.
        {
            return Self { lo: p, hi: p };
        }
        let products = [p, a * other.hi, self.hi * b, self.hi * other.hi];
        if !products.iter().all(|p| p.is_finite()) {
            return Self {
                lo: f64::NEG_INFINITY,
                hi: f64::INFINITY,
            };
        }
        Self {
            lo: products
                .into_iter()
                .fold(f64::INFINITY, f64::min)
                .next_down(),
            hi: products
                .into_iter()
                .fold(f64::NEG_INFINITY, f64::max)
                .next_up(),
        }
    }
}

// Compare the two products of each minor directly. Retry a different
// origin when a distant first vertex makes an edge difference ambiguous.
pub(super) fn nondegenerate(points: [[f64; 3]; 3], errors: [[f64; 3]; 3]) -> Option<bool> {
    let mut p = [0, 1, 2].map(|i| [0, 1, 2].map(|j| Interval::around(points[i][j], errors[i][j])));
    for _ in 0..3 {
        let [a, b, c] = p;
        let edge = |v: [Interval; 3]| [0, 1, 2].map(|i| v[i].difference(a[i]));
        let (u, v) = (edge(b), edge(c));
        let mut flat = true;
        for (i, j) in [(0, 1), (1, 2), (2, 0)] {
            let lhs = u[i].product(v[j]);
            let rhs = u[j].product(v[i]);
            if lhs.lo > rhs.hi || rhs.lo > lhs.hi {
                return Some(true);
            }
            flat &= lhs.point() && rhs.point() && lhs.lo == rhs.lo;
        }
        if flat {
            return Some(false);
        }
        p.rotate_left(1);
    }
    None
}
