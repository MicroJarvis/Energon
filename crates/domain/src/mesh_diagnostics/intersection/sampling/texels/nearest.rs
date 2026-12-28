//! Conservative nearest-face set for a centroid. Scale every position by
//! three so that S=A+B+C is exact, including its low expansion components.
//! Compare enclosures of 9 * squared distance, never rounded hit points.
use super::super::{
    Bounds, EDGES, Face, Search, Surface,
    exact::{Exact, Vector, cross, diff, dot},
};
use std::array::from_fn;

// Nonnegative numerator and strictly positive denominator. Dividing
// outward intervals avoids degree-ten cross products of two distances.
fn ratio(n: Exact, d: Exact) -> [f64; 2] {
    let [lo, hi] = n.interval();
    let [a, b] = d.interval();
    [(lo / b).next_down(), (hi / a).next_up()]
}

#[derive(PartialEq)]
pub(super) enum Site {
    Interior(u32),
    Edge([u32; 2]),
    Vertex(u32),
}
pub(super) struct Candidate<'a> {
    pub face: &'a Face,
    pub site: Site,
    lower: f64,
}

fn squared(sum: &Vector, face: &Face) -> ([f64; 2], Site) {
    // In these coordinates the query is the origin. All signs are exact
    // and all expressions have degree <= 6 in the stored binary32 inputs.
    let p: [Vector; 3] = face
        .xyz()
        .map(|x| from_fn(|i| Exact::new(3. * x[i]).sub(&sum[i])));
    let n = cross(&diff(&p[1], &p[0]), &diff(&p[2], &p[0]));
    // The nearest point is unique on each closed triangle. A projection
    // strictly between the endpoints of a supporting edge is the minimizer
    // iff the query lies on or outside that edge's half-plane.
    let mut interior = true;
    for (i, j) in EDGES {
        let (x, y) = (&p[i], &p[j]);
        let area = cross(x, y);
        if dot(&area, &n).sign().is_gt() {
            continue;
        }
        interior = false;
        let e = diff(y, x);
        if dot(x, &e).sign().is_lt() && dot(y, &e).sign().is_gt() {
            let mut ids = [face.ids[i], face.ids[j]];
            ids.sort_unstable();
            return (ratio(dot(&area, &area), dot(&e, &e)), Site::Edge(ids));
        }
    }
    if interior {
        let h = dot(&p[0], &n);
        return (ratio(h.mul(&h), dot(&n, &n)), Site::Interior(face.row));
    }
    // Otherwise the minimizer is a vertex. Resolve its identity exactly
    // so a shared vertex (or edge above) counts as one geometric site.
    let mut best = dot(&p[0], &p[0]);
    let mut id = face.ids[0];
    for (v, &row) in p[1..].iter().zip(&face.ids[1..]) {
        let d = dot(v, v);
        if d.clone().sub(&best).sign().is_lt() {
            best = d;
            id = row;
        }
    }
    (best.interval(), Site::Vertex(id))
}

struct Candidates<'a, 'b> {
    sum: Vector,
    bounds: [[f64; 2]; 3],
    upper: f64,
    faces: &'b mut Vec<Candidate<'a>>,
}
impl<'a> Search<'a> for Candidates<'a, '_> {
    fn lower(&self, bounds: Bounds) -> f64 {
        // L-infinity distance to the box bounds Euclidean distance from
        // below. Each scaled binary32 endpoint fits exactly in binary64.
        let mut gap = 0_f64;
        for (i, &[lo, hi]) in self.bounds.iter().enumerate() {
            gap = gap
                .max(3. * f64::from(bounds.lo[i]) - hi)
                .max(lo - 3. * f64::from(bounds.hi[i]));
        }
        let gap = gap.next_down().max(0.);
        (gap * gap).next_down()
    }
    fn limit(&self) -> f64 {
        self.upper
    }
    fn consider(&mut self, face: &'a Face) {
        if self.lower(face.bounds) > self.upper {
            return;
        }
        let ([lo, hi], site) = squared(&self.sum, face);
        if lo <= self.upper {
            self.upper = self.upper.min(hi);
            self.faces.push(Candidate {
                lower: lo,
                face,
                site,
            });
        }
    }
}

pub(super) fn collect<'a>(source: &Face, target: &'a Surface, faces: &mut Vec<Candidate<'a>>) {
    faces.clear();
    if target.nodes.is_empty() {
        return;
    }
    let [a, b, c] = source.xyz();
    let sum: Vector = from_fn(|i| {
        Exact::new(a[i])
            .add(&Exact::new(b[i]))
            .add(&Exact::new(c[i]))
    });
    let mut search = Candidates {
        bounds: from_fn(|i| sum[i].interval()),
        sum,
        upper: f64::INFINITY,
        faces,
    };
    target.visit(0, &mut search);
    // Refilter against the final upper bound. Overlapping distance
    // intervals are not a transitive relation; traversal order cannot
    // decide which ties survive.
    search.faces.retain(|c| c.lower <= search.upper);
    search.faces.sort_unstable_by(|a, b| a.face.order(b.face));
}
