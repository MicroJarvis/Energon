//! Closed world-space tests. Index bounds enclose all local vertices of a
//! face, so one page summary serves both centroid and intersection queries.
//! Keep origin shift separate until the exact comparison.

pub(crate) mod integer;
use integer::{Int, Unit};

pub(super) type Point = [f64; 3];

#[derive(Clone, Copy, Debug)]
pub(super) struct Bounds {
    pub lo: Point,
    pub hi: Point,
}

impl Bounds {
    pub const EMPTY: Self = Self {
        lo: [f64::INFINITY; 3],
        hi: [f64::NEG_INFINITY; 3],
    };

    pub fn add(&mut self, point: Point) {
        for (i, p) in point.into_iter().enumerate() {
            self.lo[i] = self.lo[i].min(p);
            self.hi[i] = self.hi[i].max(p);
        }
    }

    pub fn valid(self) -> bool {
        (0..3).all(|i| self.lo[i].is_finite() && self.hi[i].is_finite() && self.lo[i] <= self.hi[i])
    }

    fn contains(self, p: Point) -> bool {
        (0..3).all(|i| self.lo[i] <= p[i] && p[i] <= self.hi[i])
    }
}

#[derive(Clone, Copy)]
pub(super) enum Shape {
    Box(Bounds),
    Sphere(Point, f64),
}

impl Shape {
    pub fn overlaps(self, bounds: Bounds, shift: Point) -> bool {
        // Only reject strictly separated coordinate intervals. Rounded
        // addition/subtraction is monotone, so these endpoint comparisons
        // stay conservative even if both endpoints round to the same value.
        if bounds.lo[0] > bounds.hi[0] {
            return false;
        }
        let outer = match self {
            Self::Box(b) => b,
            Self::Sphere(c, r) => Bounds {
                lo: c.map(|x| x - r),
                hi: c.map(|x| x + r),
            },
        };
        (0..3).all(|i| {
            bounds.lo[i] + shift[i] <= outer.hi[i] && outer.lo[i] <= bounds.hi[i] + shift[i]
        })
    }

    fn unit(self, points: &[Point], shift: Point) -> Unit {
        let (a, b) = match self {
            Self::Box(bounds) => (bounds.lo, bounds.hi),
            Self::Sphere(c, r) => (c, [r; 3]),
        };
        Unit::common(
            points
                .iter()
                .flatten()
                .copied()
                .chain(shift)
                .chain(a)
                .chain(b),
        )
    }

    pub fn contains(self, p: Point, shift: Point) -> bool {
        match self {
            Self::Box(b) => {
                if shift == [0.; 3] {
                    return b.contains(p);
                }
                // Rounded sums can only change membership when equal to a
                // boundary. Resolve those ties below without rounding.
                let world = std::array::from_fn(|i| p[i] + shift[i]);
                if !b.contains(world) {
                    return false;
                }
                if (0..3).all(|i| b.lo[i] < world[i] && world[i] < b.hi[i]) {
                    return true;
                }
            }
            Self::Sphere(c, r) if shift == [0.; 3] => {
                if let Some(hit) = sphere_filter(p, c, r) {
                    return hit;
                }
            }
            Self::Sphere(..) => {}
        }
        self.centroid([p], shift)
    }

    // Compare the sum of N coordinates to N times each bound. Never
    // round a barycenter or discard a small local offset at a large origin.
    pub fn centroid<const N: usize>(self, points: [Point; N], shift: Point) -> bool {
        let unit = self.unit(&points, shift);
        let n = Int::Small(N as i128);
        let world_sum: Vector = std::array::from_fn(|i| {
            points.iter().fold(&n * &unit.length(shift[i]), |sum, p| {
                &sum + &unit.length(p[i])
            })
        });
        match self {
            Self::Box(b) => (0..3).all(|i| {
                world_sum[i] >= &n * &unit.length(b.lo[i])
                    && world_sum[i] <= &n * &unit.length(b.hi[i])
            }),
            Self::Sphere(c, r) => {
                let v = sub(&world_sum, &c.map(|x| &n * &unit.length(x)));
                dot(&v, &v) <= square(&(&n * &unit.length(r)))
            }
        }
    }

    pub fn triangle(self, points: [Point; 3], shift: Point) -> bool {
        let unit = self.unit(&points, shift);
        let local = |p: Point| sub(&p.map(|x| unit.length(x)), &shift.map(|x| unit.length(x)));
        let tri = points.map(|p| p.map(|x| unit.length(x)));
        match self {
            Self::Box(b) => box_triangle(&tri, &local(b.lo), &local(b.hi)),
            Self::Sphere(c, r) => {
                let center = local(c);
                sphere_triangle(&tri.map(|v| sub(&v, &center)), &square(&unit.length(r)))
            }
        }
    }
}

// Outward rounding encloses the exact squared distance and squared radius.
// When intervals touch (including underflow/overflow), defer to exact signs.
fn sphere_filter(p: Point, c: Point, r: f64) -> Option<bool> {
    let (mut lo, mut hi) = (0., 0.);
    for i in 0..3 {
        let d = (p[i] - c[i]).abs();
        let a = d.next_down().max(0.);
        let b = d.next_up();
        lo = (lo + (a * a).next_down()).next_down();
        hi = (hi + (b * b).next_up()).next_up();
    }
    let rr = r * r;
    if hi <= rr.next_down() {
        Some(true)
    } else if lo > rr.next_up() {
        Some(false)
    } else {
        None
    }
}

pub(crate) type Vector = [Int; 3];

fn square(v: &Int) -> Int {
    v * v
}

pub(crate) fn sub(a: &Vector, b: &Vector) -> Vector {
    std::array::from_fn(|i| &a[i] - &b[i])
}

pub(crate) fn dot(a: &Vector, b: &Vector) -> Int {
    let xy = &(&a[0] * &b[0]) + &(&a[1] * &b[1]);
    &xy + &(&a[2] * &b[2])
}

pub(crate) fn cross(a: &Vector, b: &Vector) -> Vector {
    std::array::from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        &(&a[j] * &b[k]) - &(&a[k] * &b[j])
    })
}

// Separating axes: three coordinate axes, the triangle normal and each
// triangle edge crossed with each box axis. A zero axis cannot separate.
fn box_triangle(tri: &[Vector; 3], lo: &Vector, hi: &Vector) -> bool {
    for i in 0..3 {
        if tri.iter().all(|p| p[i] < lo[i]) || tri.iter().all(|p| p[i] > hi[i]) {
            return false;
        }
    }
    let overlaps = |axis: Vector| {
        let corner = |upper: bool| {
            let p = std::array::from_fn(|i| {
                if upper ^ axis[i].negative() {
                    hi[i].clone()
                } else {
                    lo[i].clone()
                }
            });
            dot(&axis, &p)
        };
        let (min, max) = (corner(false), corner(true));
        let mut below_max = false;
        let mut above_min = false;
        for p in tri {
            let x = dot(&axis, p);
            below_max |= x <= max;
            above_min |= x >= min;
            if below_max && above_min {
                return true;
            }
        }
        false
    };
    let edges: [Vector; 3] = std::array::from_fn(|i| sub(&tri[(i + 1) % 3], &tri[i]));
    overlaps(cross(&edges[0], &edges[1]))
        && edges.iter().all(|edge| {
            (0..3).all(|i| {
                let axis = std::array::from_fn(|j| Int::Small(i128::from(i == j)));
                overlaps(cross(edge, &axis))
            })
        })
}

// Coordinates relative to the sphere center. Endpoints are tested directly.
// Interior edge projections use a squared rational distance. For an interior
// face projection the signed edge tests are invariant along the normal.
fn sphere_triangle(tri: &[Vector; 3], rr: &Int) -> bool {
    for i in 0..3 {
        let p = &tri[i];
        let excess = &dot(p, p) - rr;
        if excess.negative() || excess.zero() {
            return true;
        }
        let edge = sub(&tri[(i + 1) % 3], p);
        let length2 = dot(&edge, &edge);
        let projection = &Int::Small(0) - &dot(p, &edge);
        if projection > Int::Small(0)
            && projection < length2
            && square(&projection) >= &excess * &length2
        {
            return true;
        }
    }
    let [a, b, c] = tri;
    let n = cross(&sub(b, a), &sub(c, a));
    let norm2 = dot(&n, &n);
    !norm2.zero()
        && square(&dot(a, &n)) <= rr * &norm2
        && (0..3).all(|i| !dot(&cross(&tri[i], &tri[(i + 1) % 3]), &n).negative())
}

// Only the normal attribute needs a unit vector. It is never used to
// classify a geometric hit.
pub(super) fn normal([a, b, c]: [Point; 3]) -> Option<Point> {
    let edge = |p: Point| -> Point { std::array::from_fn(|i| p[i] - a[i]) };
    let (u, v) = (edge(b), edge(c));
    let n: Point = std::array::from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        u[j] * v[k] - u[k] * v[j]
    });
    let len = n.iter().map(|x| x * x).sum::<f64>().sqrt();
    (len > 0.).then(|| n.map(|v| v / len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interiors_tangencies_degeneracy_and_false_positive_bounds() {
        let triangle = [[0., 0., 0.], [4., 0., 0.], [0., 4., 0.]];
        assert!(Shape::Sphere([1., 1., 1.], 1.).triangle(triangle, [0.; 3]));
        assert!(!Shape::Sphere([1., 1., 1.], 0.999).triangle(triangle, [0.; 3]));
        assert!(
            Shape::Sphere([2., 1., 0.], 1.)
                .triangle([triangle[0], triangle[1], triangle[0]], [0.; 3])
        );
        for (point, hit) in [
            ([1., 1., 0.], true),
            ([2., 2., 0.], true),
            ([3., 3., 0.], false),
        ] {
            assert_eq!(
                Shape::Box(Bounds {
                    lo: point,
                    hi: point
                })
                .triangle(triangle, [0.; 3]),
                hit
            );
        }
    }
}
