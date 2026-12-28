//! Frozen input charts. The overlay expands BVH nodes but leaves the original
//! leaf triangles and their boxes intact. Query without the overlay here.
use super::*;

pub(super) struct Reference {
    charts: Vec<usize>,
    faces: Vec<Face>,
    vertices: Vec<Vertex>,
    corners: Vec<Corner>,
}

impl Reference {
    pub(super) fn freeze(patch: &Patch) -> Self {
        let mut charts = vec![usize::MAX; patch.faces.len()];
        for (i, f) in patch.faces.iter().enumerate() {
            if !f.live || !f.selected || charts[i] != usize::MAX {
                continue;
            }
            charts[i] = i;
            let mut stack = vec![i];
            while let Some(row) = stack.pop() {
                for k in 0..3 {
                    let [a, b, _] = patch.faces[row].rotate(k).ids;
                    if !patch.marked([a, b])
                        && let Some((j, g)) = patch.side(b, a)
                        && g.selected
                        && charts[j] == usize::MAX
                    {
                        charts[j] = i;
                        stack.push(j);
                    }
                }
            }
        }
        Self {
            charts,
            faces: patch.faces.iter().map(|f| f.canonical()).collect(),
            vertices: patch
                .vertices
                .iter()
                .map(|v| Vertex {
                    point: v.point,
                    normal: v.normal,
                    rgb: v.rgb,
                    ..Vertex::default()
                })
                .collect(),
            corners: patch.corners.clone(),
        }
    }
}

impl Patch {
    // Intersect a short normal line with the *input*, not the most recently
    // moved fan. Reject a second layer, even if nearer or similarly oriented.
    // At shared edges/vertices only coincident hits on one simplex count.
    fn support(&self, parent: usize, p: Point, n: Point) -> Option<(Face, Point, Point)> {
        let reference = self.reference.as_ref()?;
        let radius = self.target / 16.;
        let mut hit: Option<(Face, Point, Point)> = None;
        let unique = self.surface.clear(None, p, radius, |row| {
            let row = row as usize;
            let f = reference.faces[row];
            let tri = f.ids.map(|i| reference.vertices[i].point);
            let normal = self.normals[row];
            let cosine = dot(normal, n);
            let distance = dot(normal, sub(tri[0], p));
            if distance.abs() > radius * cosine.abs() {
                return false;
            }
            if cosine.abs() < 1e-10 {
                return true;
            }
            let q = add(p, scale(n, distance / cosine));
            let Some(w) = barycentric(tri, q) else {
                return false;
            };
            if cosine < 0.9 || reference.charts[row] != reference.charts[parent] {
                return true;
            }
            if let Some((other, _, point)) = hit {
                if !other.ids.iter().any(|id| f.ids.contains(id))
                    || norm(sub(point, q)) > self.target * 1e-10
                {
                    return true;
                }
                if other.ids < f.ids {
                    return false;
                }
            }
            hit = Some((f, w, q));
            false
        });
        unique.then_some(hit).flatten()
    }

    pub(super) fn project(
        &self,
        parent: usize,
        p: Point,
        n: Point,
    ) -> Result<Option<(Corner, Vertex)>, Fault> {
        let Some(reference) = &self.reference else {
            return Ok(None);
        };
        let Some((f, w, q)) = self.support(parent, p, n) else {
            return Ok(None);
        };
        let q = rounded(q);
        if norm(sub(p, q)) > self.target / 16. {
            return Ok(None);
        }
        let corner = Self::sample_corner(&reference.corners, f, w)?;
        let vertex = Self::interpolate(&reference.vertices, f, w, q)?;
        Ok(Some((corner, vertex)))
    }

    // Sample inside each replacement triangle, including near its three
    // edges. Bounded against the initial surface across *all* rounds.
    pub(super) fn follows_surface(&self, f: Face) -> bool {
        if self.reference.is_none() {
            return true;
        }
        let tri = self.points(f.canonical());
        let Some(n) = unit(area(tri)) else {
            return false;
        };
        let center = scale(add(add(tri[0], tri[1]), tri[2]), 1. / 3.);
        self.support(f.parent, center, n).is_some()
            && (0..3).all(|i| {
                let mid = scale(add(tri[i], tri[(i + 1) % 3]), 0.5);
                self.support(f.parent, add(mid, scale(sub(center, mid), 0.1)), n)
                    .is_some()
            })
    }
}
