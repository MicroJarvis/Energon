//! Closed world-space tests. Page bounds are conservative only. For a face
//! the final test includes its entire triangle, including edges and vertices.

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
    pub fn overlaps(self, bounds: Bounds) -> bool {
        if bounds.lo[0] > bounds.hi[0] {
            return false;
        }
        match self {
            Self::Box(b) => (0..3).all(|i| b.lo[i] <= bounds.hi[i] && bounds.lo[i] <= b.hi[i]),
            Self::Sphere(c, r) => {
                let nearest = std::array::from_fn(|i| c[i].clamp(bounds.lo[i], bounds.hi[i]));
                norm(sub(c, nearest)) <= r
            }
        }
    }

    pub fn contains(self, p: Point) -> bool {
        match self {
            Self::Box(b) => b.contains(p),
            Self::Sphere(c, r) => norm(sub(c, p)) <= r,
        }
    }

    pub fn triangle(self, tri: [Point; 3]) -> bool {
        if tri.into_iter().any(|p| self.contains(p)) {
            return true;
        }
        match self {
            Self::Box(b) => clip(tri, b),
            Self::Sphere(c, r) => sphere_triangle(c, r, tri),
        }
    }
}

// Clip a convex polygon against six half-spaces. Each adds at most one
// vertex. Even a single point of contact counts as a hit.
fn clip(tri: [Point; 3], b: Bounds) -> bool {
    let mut polygon = [[0.; 3]; 9];
    polygon[..3].copy_from_slice(&tri);
    let mut n = 3;
    for axis in 0..3 {
        for (plane, lower) in [(b.lo[axis], true), (b.hi[axis], false)] {
            let inside = |p: Point| {
                if lower {
                    p[axis] >= plane
                } else {
                    p[axis] <= plane
                }
            };
            let mut previous = polygon[n - 1];
            let input = polygon;
            let len = n;
            n = 0;
            for &p in &input[..len] {
                if inside(p) != inside(previous) {
                    let t = (plane - previous[axis]) / (p[axis] - previous[axis]);
                    polygon[n] = std::array::from_fn(|i| previous[i] + t * (p[i] - previous[i]));
                    polygon[n][axis] = plane;
                    n += 1;
                }
                if inside(p) {
                    polygon[n] = p;
                    n += 1;
                }
                previous = p;
            }
            if n == 0 {
                return false;
            }
        }
    }
    true
}

fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}
fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: Point, b: Point) -> Point {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn norm(p: Point) -> f64 {
    p[0].hypot(p[1]).hypot(p[2])
}

pub(super) fn normal([a, b, c]: [Point; 3]) -> Option<Point> {
    let n = cross(sub(b, a), sub(c, a));
    let len = norm(n);
    (len > 0.).then(|| n.map(|v| v / len))
}

fn sphere_triangle(center: Point, r: f64, tri: [Point; 3]) -> bool {
    let n = normal(tri);
    let mut inside = n.is_some();
    for i in 0..3 {
        let edge = sub(tri[(i + 1) % 3], tri[i]);
        let v = sub(center, tri[i]);
        let len2 = dot(edge, edge);
        if len2 > 0. {
            let t = (dot(v, edge) / len2).clamp(0., 1.);
            if norm(sub(v, edge.map(|x| t * x))) <= r {
                return true;
            }
        }
        if let Some(n) = n {
            inside &= dot(cross(edge, v), n) >= 0.;
        }
    }
    inside && n.is_some_and(|n| dot(n, sub(center, tri[0])).abs() <= r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interiors_tangencies_degeneracy_and_false_positive_bounds() {
        let triangle = [[0., 0., 0.], [4., 0., 0.], [0., 4., 0.]];
        assert!(Shape::Sphere([1., 1., 1.], 1.).triangle(triangle));
        assert!(!Shape::Sphere([1., 1., 1.], 0.999).triangle(triangle));
        assert!(Shape::Sphere([2., 1., 0.], 1.).triangle([triangle[0], triangle[1], triangle[0]]));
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
                .triangle(triangle),
                hit
            );
        }
    }
}
