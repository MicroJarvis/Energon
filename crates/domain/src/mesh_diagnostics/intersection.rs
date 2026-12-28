//! Closed triangles over the stored binary32 coordinates. No welding, offsets
//! or rounded intersection points. The edit tree can also index locked, indeterminate obstacles.
use super::volume::orient_exact;

type Point = [f32; 3];
type Triangle = [Point; 3];

#[derive(Clone, Copy)]
struct Bounds {
    lo: Point,
    hi: Point,
}

impl Bounds {
    fn include(&mut self, other: Self) {
        for i in 0..3 {
            self.lo[i] = self.lo[i].min(other.lo[i]);
            self.hi[i] = self.hi[i].max(other.hi[i]);
        }
    }

    fn overlaps(self, other: Self) -> bool {
        (0..3).all(|i| self.lo[i] <= other.hi[i] && other.lo[i] <= self.hi[i])
    }
}

pub(crate) struct Face {
    row: u32,
    ids: [u32; 3],
    points: Triangle,
    bounds: Bounds,
    plane: Projection,
    obstacle: bool,
}

impl Face {
    pub(crate) fn new(row: u32, ids: [u32; 3], points: Triangle) -> Option<Self> {
        let [a, b, c] = points;
        let plane = PLANES.into_iter().find(|plane| plane.side(a, b, c) != 0)?;
        Some(Self::bounded(row, ids, points, Some(plane)))
    }

    // Degenerate input has no reliable plane. Keep its entire box as a
    // conservative obstacle, allowing edits on disjoint parts of a mesh.
    pub(crate) fn obstacle(row: u32, ids: [u32; 3], points: Triangle) -> Self {
        Self::bounded(row, ids, points, None)
    }

    fn bounded(row: u32, ids: [u32; 3], points: Triangle, plane: Option<Projection>) -> Self {
        let mut bounds = Bounds {
            lo: points[0],
            hi: points[0],
        };
        for p in &points[1..] {
            bounds.include(Bounds { lo: *p, hi: *p });
        }
        Self {
            row,
            ids,
            points,
            bounds,
            plane: plane.unwrap_or(PLANES[0]),
            obstacle: plane.is_none(),
        }
    }
}

// Flat pre-order BVH. Each node spans a contiguous range of faces and stores
// the index immediately past its subtree, so disjoint branches cost one test.
struct Node {
    bounds: Bounds,
    start: usize,
    end: usize,
    skip: usize,
}

fn build(nodes: &mut Vec<Node>, faces: &mut [Face], start: usize) {
    let mut bounds = faces[0].bounds;
    for face in &faces[1..] {
        bounds.include(face.bounds);
    }
    let index = nodes.len();
    nodes.push(Node {
        bounds,
        start,
        end: start + faces.len(),
        skip: 0,
    });
    if faces.len() > 4 {
        let extent = |i: usize| f64::from(bounds.hi[i]) - f64::from(bounds.lo[i]);
        let mut axis = 0;
        for i in 1..3 {
            if extent(i) > extent(axis) {
                axis = i;
            }
        }
        // Only the split heuristic uses arithmetic. Pruning uses the original
        // closed intervals. The physical row resolves all ties deterministically.
        let center = |f: &Face| f64::from(f.bounds.lo[axis]) + f64::from(f.bounds.hi[axis]);
        let mid = faces.len() / 2;
        faces.select_nth_unstable_by(mid, |a, b| {
            center(a).total_cmp(&center(b)).then(a.row.cmp(&b.row))
        });
        let (left, right) = faces.split_at_mut(mid);
        build(nodes, left, start);
        build(nodes, right, start + mid);
    }
    nodes[index].skip = nodes.len();
}

pub(super) fn pairs(mut faces: Vec<Face>) -> Vec<[u32; 2]> {
    let mut hits = Vec::new();
    if faces.len() < 2 {
        return hits;
    }
    let mut nodes = Vec::with_capacity(faces.len());
    build(&mut nodes, &mut faces, 0);
    for (i, a) in faces.iter().enumerate() {
        let mut cursor = 0;
        while cursor < nodes.len() {
            let node = &nodes[cursor];
            cursor += 1;
            if node.end <= i + 1 || !node.bounds.overlaps(a.bounds) {
                cursor = node.skip;
            } else if cursor == node.skip {
                // Each unordered pair belongs to exactly one query/leaf.
                for b in &faces[node.start.max(i + 1)..node.end] {
                    if a.bounds.overlaps(b.bounds) && intersects(a, b) {
                        hits.push([a.row.min(b.row), a.row.max(b.row)]);
                    }
                }
            }
        }
    }
    hits.sort_unstable();
    hits
}

// Certified sign filter. All nonzero intermediates for binary32 inputs
// (including subnormals) lie well inside the binary64 normal range. Each
// expanded term involves at most three differences, two products and five
// additions. Their combined absolute error is bounded by gamma(10) times
// the sum of absolute products, gamma(n)=nu/(1-nu), u=2^-53. 32u also
// covers rounding the bound itself. Uncertain signs go to integer bins.
fn filtered(det: f64, magnitude: f64) -> Option<i8> {
    if magnitude == 0.0 {
        Some(0)
    } else if det.abs() > (16.0 * f64::EPSILON) * magnitude {
        Some(if det > 0. { 1 } else { -1 })
    } else {
        None
    }
}

// Exact zero filter for coplanar patches. Every finite binary32 coordinate
// is an integer multiple of a power of two. Taking the smallest such
// exponent per axis makes the determinant an integer multiple of their
// product. If the entire error interval fits strictly between ±one unit,
// the exact determinant is zero. Other cases still use integer bins.
fn quantum(x: f32) -> i32 {
    let bits = x.abs().to_bits();
    if bits == 0 {
        return 128;
    }
    let e = bits >> 23;
    let significand = (bits & 0x7f_ffff) | (u32::from(e != 0) << 23);
    e.max(1) as i32 - 150 + significand.trailing_zeros() as i32
}

fn certified_zero(det: f64, magnitude: f64, exponent: i32) -> bool {
    let unit = f64::from_bits(((1023 + exponent) as u64) << 52);
    det.abs() + 32. * f64::EPSILON * magnitude < unit
}

fn orient([a, b, c]: Triangle, d: Point) -> i8 {
    if (0..3).any(|i| a[i] == d[i] && b[i] == d[i] && c[i] == d[i]) {
        return 0;
    }
    let difference =
        |p: Point| -> [f64; 3] { std::array::from_fn(|i| f64::from(p[i]) - f64::from(d[i])) };
    let [x, y, z] = [a, b, c].map(difference);
    let mut det = 0.;
    let mut magnitude = 0.;
    for (i, j, k) in [(0, 1, 2), (1, 2, 0), (2, 0, 1)] {
        let left = y[j] * z[k];
        let right = y[k] * z[j];
        det += x[i] * (left - right);
        magnitude += x[i].abs() * (left.abs() + right.abs());
    }
    filtered(det, magnitude).unwrap_or_else(|| {
        let exponent = (0..3)
            .map(|i| {
                quantum(a[i])
                    .min(quantum(b[i]))
                    .min(quantum(c[i]))
                    .min(quantum(d[i]))
            })
            .sum();
        if certified_zero(det, magnitude, exponent) {
            0
        } else {
            orient_exact([a, b, c, d])
        }
    })
}

#[derive(Clone, Copy)]
struct Projection(usize, usize);

impl Projection {
    fn side(self, a: Point, b: Point, c: Point) -> i8 {
        let Self(i, j) = self;
        let diff = |p: Point, k: usize| f64::from(p[k]) - f64::from(c[k]);
        let left = diff(a, i) * diff(b, j);
        let right = diff(a, j) * diff(b, i);
        filtered(left - right, left.abs() + right.abs()).unwrap_or_else(|| {
            let scale = |k: usize| quantum(a[k]).min(quantum(b[k])).min(quantum(c[k]));
            if certified_zero(left - right, left.abs() + right.abs(), scale(i) + scale(j)) {
                return 0;
            }
            let lift = |p: Point| [p[i], p[j], 1.];
            orient_exact([lift(a), lift(b), lift(c), [0.; 3]])
        })
    }
}

pub(crate) fn uv_orientation([a, b, c]: [[f32; 2]; 3]) -> i8 {
    let lift = |[x, y]: [f32; 2]| [x, y, 0.];
    Projection(0, 1).side(lift(a), lift(b), lift(c))
}

const PLANES: [Projection; 3] = [Projection(0, 1), Projection(1, 2), Projection(2, 0)];
const EDGES: [(usize, usize); 3] = [(0, 1), (1, 2), (2, 0)];

fn coplanar_segment(plane: Projection, t: Triangle, p: Point, q: Point) -> bool {
    // Separating axes of a segment and a triangle are perpendicular to
    // their four edges. Any non-singular projection preserves incidence.
    let winding = plane.side(t[0], t[1], t[2]);

    for (i, j) in EDGES {
        if plane.side(t[i], t[j], p) == -winding && plane.side(t[i], t[j], q) == -winding {
            return false;
        }
    }
    let s = plane.side(p, q, t[0]);
    s == 0 || plane.side(p, q, t[1]) != s || plane.side(p, q, t[2]) != s
}

fn segment(face: &Face, p: Point, q: Point) -> bool {
    let t = face.points;
    let a = orient(t, p);
    let b = orient(t, q);
    if a == b {
        return a == 0 && coplanar_segment(face.plane, t, p, q);
    }
    // The segment meets the plane exactly once (possibly at an endpoint).
    // The three signed tetrahedra are proportional to its barycentric weights.
    let mut side = 0;
    for (i, j) in EDGES {
        let s = orient([p, q, t[i]], t[j]);
        if s != 0 {
            if side == -s {
                return false;
            }
            side = s;
        }
    }
    true
}

// A touching pair of intervals forces every common point onto their
// supporting plane. Convex combinations there can use only vertices on
// that plane. Intersect these restrictions over all touching axes: if one
// face can use only shared IDs (or no vertices), no illegal contact exists.
fn confined_to_adjacency(a: &Face, b: &Face) -> bool {
    let mut left = [true; 3];
    let mut right = [true; 3];
    let mut constrained = false;
    for i in 0..3 {
        let plane = if a.bounds.lo[i] == b.bounds.hi[i] {
            a.bounds.lo[i]
        } else if a.bounds.hi[i] == b.bounds.lo[i] {
            a.bounds.hi[i]
        } else {
            continue;
        };
        if a.bounds.lo[i] == a.bounds.hi[i] && b.bounds.lo[i] == b.bounds.hi[i] {
            continue;
        }
        constrained = true;
        for j in 0..3 {
            left[j] &= a.points[j][i] == plane;
            right[j] &= b.points[j][i] == plane;
        }
    }
    constrained
        && ((0..3).all(|j| !left[j] || b.ids.contains(&a.ids[j]))
            || (0..3).all(|j| !right[j] || a.ids.contains(&b.ids[j])))
}

fn intersects(a: &Face, b: &Face) -> bool {
    if confined_to_adjacency(a, b) {
        return false;
    }
    let shared = a.ids.map(|id| b.ids.contains(&id));
    let edge = match shared {
        [true, true, true] => return true, // coincident faces, including reversed duplicates
        [true, true, false] => Some((0, 1, 2)),
        [true, false, true] => Some((2, 0, 1)),
        [false, true, true] => Some((1, 2, 0)),
        _ => None,
    };
    if let Some((i, j, k)) = edge {
        // Distinct planes can meet only along the shared edge. In the
        // same plane a fold overlaps iff the tips lie on the same side.
        let [p, q, r] = [a.points[i], a.points[j], a.points[k]];
        return b.ids.iter().zip(b.points).any(|(id, tip)| {
            !a.ids.contains(id)
                && orient(a.points, tip) == 0
                && a.plane.side(p, q, r) == a.plane.side(p, q, tip)
        });
    }
    // With one shared vertex any ray to a further common point reaches
    // an opposite edge of at least one triangle. Testing only those edges
    // excludes exactly the legal shared point. With no shared vertices,
    // check every edge, including the contained triangle in a nested pair.
    let reaches = |from: &Face, to: &Face| {
        EDGES.iter().any(|&(i, j)| {
            !to.ids.contains(&from.ids[i])
                && !to.ids.contains(&from.ids[j])
                && segment(to, from.points[i], from.points[j])
        })
    };
    reaches(a, b) || reaches(b, a)
}

// Mutable view of the same closed-triangle predicate used by diagnostics.
// A replacement keeps its physical leaf. Bounds only expand, so stale boxes
// can cost extra visits but can never hide an intersection.
pub(crate) struct EditTree {
    nodes: Vec<Node>,
    parents: Vec<usize>,
    slots: Vec<(usize, usize)>,
    faces: Vec<Face>,
}

impl EditTree {
    pub(crate) fn new(mut faces: Vec<Face>, rows: usize) -> Self {
        let mut nodes = Vec::with_capacity(faces.len());
        if !faces.is_empty() {
            build(&mut nodes, &mut faces, 0);
        }
        let mut parents = vec![usize::MAX; nodes.len()];
        let mut slots = vec![(0, 0); rows];
        for (i, node) in nodes.iter().enumerate() {
            if node.skip == i + 1 {
                for j in node.start..node.end {
                    slots[faces[j].row as usize] = (j, i);
                }
            } else {
                parents[i + 1] = i;
                parents[nodes[i + 1].skip] = i;
            }
        }
        Self {
            nodes,
            parents,
            slots,
            faces,
        }
    }

    // Both entire old stars disappear together. Check all new pairs and
    // the complement, including faces adjacent at only a vertex.
    pub(crate) fn collides(&self, patch: &[Face], [a, b]: [u32; 2]) -> bool {
        for (i, f) in patch.iter().enumerate() {
            if patch[..i]
                .iter()
                .any(|g| f.bounds.overlaps(g.bounds) && intersects(f, g))
            {
                return true;
            }
            let mut j = 0;
            while j < self.nodes.len() {
                let node = &self.nodes[j];
                j += 1;
                if !node.bounds.overlaps(f.bounds) {
                    j = node.skip;
                } else if j == node.skip {
                    for g in &self.faces[node.start..node.end] {
                        if g.row != u32::MAX
                            && f.bounds.overlaps(g.bounds)
                            && !g.ids.contains(&a)
                            && !g.ids.contains(&b)
                            && (g.obstacle || intersects(f, g))
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    pub(crate) fn replace(&mut self, removed: [u32; 2], patch: Vec<Face>) {
        for f in removed {
            self.faces[self.slots[f as usize].0].row = u32::MAX;
        }
        for f in patch {
            let (slot, mut i) = self.slots[f.row as usize];
            while i != usize::MAX {
                let b = &mut self.nodes[i].bounds;
                let old = *b;
                b.include(f.bounds);
                if b.lo == old.lo && b.hi == old.hi {
                    break;
                }
                i = self.parents[i];
            }
            self.faces[slot] = f;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_filter_agrees_with_exact_bins_on_and_off_the_plane() {
        for exponent in [-149, -130, -70, -1, 0, 31, 80, 119] {
            let u = 2f64.powi(exponent) as f32;
            let a = [0., -0., 0.];
            let b = [3. * u, 2. * u, 7. * u];
            let c = [13. * u, 4. * u, 21. * u];
            let d = [16. * u, 6. * u, 28. * u];
            for h in [d[2].next_down(), d[2], d[2].next_up(), f32::MAX] {
                let p = [d[0], d[1], h];
                assert_eq!(orient([a, b, c], p), orient_exact([a, b, c, p]));
                let uv = [[u, u], [14. * u, 14. * u], [28. * u, h]];
                let [i, j, k] = uv.map(|[x, y]| [x, y, 1.]);
                assert_eq!(uv_orientation(uv), orient_exact([i, j, k, [0.; 3]]));
            }
        }
    }
}
