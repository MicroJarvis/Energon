//! Garland–Heckbert plane quadrics. All arithmetic except final storage
//! uses f64. Rank deficient systems are minimized on the edge segment.
use super::Point;

pub(super) type Vector = [f64; 3];

pub(super) fn point_order(a: Point, b: Point) -> std::cmp::Ordering {
    a[1].total_cmp(&b[1])
        .then_with(|| a[0].total_cmp(&b[0]))
        .then_with(|| a[2].total_cmp(&b[2]))
}

pub(super) fn diff(a: Point, b: Point) -> Vector {
    std::array::from_fn(|i| f64::from(a[i]) - f64::from(b[i]))
}
pub(super) fn dot(a: Vector, b: Vector) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(super) fn normal([a, b, c]: [Point; 3]) -> Vector {
    let [x, y, z] = diff(b, a);
    let [u, v, w] = diff(c, a);
    [y * w - z * v, z * u - x * w, x * v - y * u]
}

#[derive(Clone, Copy, Default)]
pub(super) struct Quadric([f64; 10]);

impl std::ops::Add for Quadric {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] + other.0[i]))
    }
}

impl Quadric {
    pub fn plane(p: [Point; 3]) -> Option<Self> {
        let n = normal(p);
        let len = dot(n, n).sqrt();
        if len == 0. {
            return None;
        }
        let [x, y, z] = n.map(|v| v / len);
        let d = -dot([x, y, z], p[0].map(f64::from));
        Some(Self([
            x * x,
            x * y,
            x * z,
            x * d,
            y * y,
            y * z,
            y * d,
            z * z,
            z * d,
            d * d,
        ]))
    }

    fn rows(self) -> [[f64; 4]; 3] {
        let [xx, xy, xz, xd, yy, yz, yd, zz, zd, _] = self.0;
        [[xx, xy, xz, xd], [xy, yy, yz, yd], [xz, yz, zz, zd]]
    }

    fn solve(self) -> Option<Vector> {
        let mut m = self.rows();
        let eps = 1e-12 * (m[0][0] + m[1][1] + m[2][2]);
        for i in 0..3 {
            for j in i + 1..3 {
                if m[j][i].abs() > m[i][i].abs() {
                    m.swap(i, j);
                }
            }
            let divisor = m[i][i];
            if divisor.abs() <= eps {
                return None;
            }
            for x in &mut m[i] {
                *x /= divisor;
            }
            for j in 0..3 {
                if j != i {
                    let scale = m[j][i];
                    let pivot = m[i];
                    for (value, x) in m[j].iter_mut().zip(pivot).skip(i) {
                        *value -= scale * x;
                    }
                }
            }
        }
        Some(m.map(|r| -r[3]))
    }

    fn cost(self, p: Point) -> f64 {
        let v = p.map(f64::from);
        let r = self.rows().map(|[x, y, z, d]| dot([x, y, z], v) + 2. * d);
        let cost = dot(v, r) + self.0[9];
        if cost > 0. { cost } else { 0. }
    }

    pub fn best(self, a: Point, b: Point) -> (f64, Point) {
        // Even the singular line search must start at the same point when
        // the caller reverses the edge. Compare normalized finite positions.
        let [a, b] = [a, b].map(|p| p.map(|x| x + 0.));
        let (a, b) = if point_order(a, b).is_gt() {
            (b, a)
        } else {
            (a, b)
        };
        let v = diff(b, a);
        let start = a.map(f64::from);
        let along = |t: f64| std::array::from_fn(|i| start[i] + t * v[i]);
        let p = self.solve().unwrap_or_else(|| {
            let gradient = self.rows().map(|[x, y, z, d]| dot([x, y, z], start) + d);
            let slope = self.rows().map(|[x, y, z, _]| dot([x, y, z], v));
            let h = dot(v, slope);
            if h > 1e-12 * dot(v, v) * (self.0[0] + self.0[4] + self.0[7]) {
                along((-dot(v, gradient) / h).clamp(0., 1.))
            } else {
                along(0.5)
            }
        });
        // Compare after quantization. Prefer the minimizer on ties, then
        // the midpoint and endpoints in geometric order.
        let mut best = (f64::INFINITY, a);
        for q in [p, along(0.5), start, b.map(f64::from)] {
            let q = q.map(|x| x as f32 + 0.);
            if q.iter().all(|v| v.is_finite()) {
                let cost = self.cost(q);
                if cost < best.0 {
                    best = (cost, q);
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_rank_and_singular() -> Result<(), &'static str> {
        let p = Quadric::plane([[1., 0., 0.], [1., 1., 0.], [1., 0., 1.]])
            .ok_or("degenerate test plane")?;
        let q = Quadric::plane([[0., 2., 0.], [1., 2., 0.], [0., 2., 1.]])
            .ok_or("degenerate test plane")?;
        let r = Quadric::plane([[0., 0., 3.], [0., 1., 3.], [1., 0., 3.]])
            .ok_or("degenerate test plane")?;
        assert_eq!((p + q + r).best([0.; 3], [4.; 3]), (0., [1., 2., 3.]));
        assert_eq!(p.best([0.; 3], [4.; 3]), (0., [1.; 3]));
        assert_eq!(p.best([1., 0., 0.], [1., 2., 2.]), (0., [1.; 3]));
        assert_eq!(p.cost([3.; 3]), 4.);
        // Starting at the large endpoint can lose the minimizer by cancellation.
        for (a, b) in [([-0.; 3], [1e30; 3]), ([1e30; 3], [0.; 3])] {
            assert_eq!(p.best(a, b), (0., [1.; 3]));
        }
        Ok(())
    }
}
