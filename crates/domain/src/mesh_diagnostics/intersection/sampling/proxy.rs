//! R5 BVH with Q3 closed-feature tests. Unlike a centroid query the
//! registered centre can span the full binary64 exponent range. Compare
//! rational distances by exact cross multiplication, including at ties.
use super::{Bounds, EDGES, Face, Search, Surface, V};
use crate::expansion::wide::Number as N;
use std::array::from_fn;

type Vector = [N; 3];

pub(crate) fn diff(x: &Vector, y: &Vector) -> Vector {
    from_fn(|i| x[i].clone().sub(&y[i]))
}

pub(crate) fn cross(x: &Vector, y: &Vector) -> Vector {
    from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        x[j].mul(&y[k]).sub(&x[k].mul(&y[j]))
    })
}

pub(crate) fn dot(x: &Vector, y: &Vector) -> N {
    x[0].mul(&y[0]).add(&x[1].mul(&y[1])).add(&x[2].mul(&y[2]))
}

pub(crate) struct Projection {
    pub face: u32,
    // Squared distance and three weights share one positive denominator.
    squared: N,
    weights: Vector,
    den: N,
}

impl Projection {
    fn project(face: &Face, query: &Vector) -> Self {
        let p = face.xyz().map(|x| diff(&x.map(N::new), query));
        let n = cross(&diff(&p[1], &p[0]), &diff(&p[2], &p[0]));
        let mut weights = [0.; 3].map(N::new);
        let mut interior = true;
        for (i, j) in EDGES {
            let area = cross(&p[i], &p[j]);
            let w = dot(&area, &n);
            if w.sign().is_gt() {
                weights[3 - i - j] = w;
                continue;
            }
            interior = false;
            let edge = diff(&p[j], &p[i]);
            let a = dot(&p[j], &edge);
            let b = dot(&p[i], &edge);
            if a.sign().is_gt() && b.sign().is_lt() {
                weights = [0.; 3].map(N::new);
                weights[i] = a;
                weights[j] = N::new(0.).sub(&b);
                return Self {
                    face: face.row,
                    squared: dot(&area, &area),
                    weights,
                    den: dot(&edge, &edge),
                };
            }
        }
        if interior {
            let h = dot(&p[0], &n);
            return Self {
                face: face.row,
                squared: h.mul(&h),
                weights,
                den: dot(&n, &n),
            };
        }
        let mut squared = dot(&p[0], &p[0]);
        let mut best = 0;
        for (i, x) in p.iter().enumerate().skip(1) {
            let d = dot(x, x);
            if d.clone().sub(&squared).sign().is_lt() {
                best = i;
                squared = d;
            }
        }
        weights = [0.; 3].map(N::new);
        weights[best] = N::new(1.);
        Self {
            face: face.row,
            squared,
            weights,
            den: N::new(1.),
        }
    }

    pub fn within(&self, metres: f64) -> bool {
        let r = N::new(metres);
        !r.mul(&r).mul(&self.den).sub(&self.squared).sign().is_lt()
    }

    pub fn barycentric(&self) -> V {
        // Quantize the two smaller coefficients to integer multiples of
        // 2^-53. The largest absorbs the rounding and stays positive. The
        // mathematical sum and every binary64 summation order equal one.
        const UNIT: f64 = (1u64 << 53) as f64;
        let mut w = from_fn(|i| (self.weights[i].ratio(&self.den) * UNIT).round_ties_even());
        let mut largest = 0;
        for i in 1..3 {
            if w[i] > w[largest] {
                largest = i;
            }
        }
        w[largest] = UNIT - w[(largest + 1) % 3] - w[(largest + 2) % 3];
        w.map(|v| v / UNIT)
    }
}

struct Query<'a> {
    p: &'a Vector,
    rounded: V,
    upper: f64,
    best: Option<Projection>,
}

impl<'a> Search<'a> for Query<'_> {
    fn lower(&self, bounds: Bounds) -> f64 {
        let mut sum = 0.;
        for (i, &x) in self.rounded.iter().enumerate() {
            let d = (f64::from(bounds.lo[i]) - x.next_up())
                .max(x.next_down() - f64::from(bounds.hi[i]))
                .next_down()
                .max(0.);
            sum = (sum + (d * d).next_down()).next_down();
        }
        sum
    }
    fn limit(&self) -> f64 {
        self.upper
    }
    fn consider(&mut self, face: &'a Face) {
        if self.lower(face.bounds) > self.upper {
            return;
        }
        let hit = Projection::project(face, self.p);
        if self.best.as_ref().is_none_or(|old| {
            hit.squared
                .mul(&old.den)
                .sub(&old.squared.mul(&hit.den))
                .sign()
                .then(hit.face.cmp(&old.face))
                .is_lt()
        }) {
            self.upper = hit.squared.ratio(&hit.den).next_up();
            self.best = Some(hit);
        }
    }
}

pub(crate) struct Index(Surface);
impl Index {
    /// Preserve the caller's corner order and physical IDs.
    pub fn new(faces: Vec<Face>) -> Self {
        let mut s = Surface {
            origin: [0.; 3],
            live: faces.len(),
            faces,
            nodes: Vec::new(),
        };
        s.index();
        Self(s)
    }
    pub fn nearest(&self, p: &Vector) -> Option<Projection> {
        let mut q = Query {
            p,
            rounded: from_fn(|i| p[i].ratio(&N::new(1.))),
            upper: f64::INFINITY,
            best: None,
        };
        if !self.0.nodes.is_empty() {
            self.0.visit(0, &mut q);
        }
        q.best
    }
}
