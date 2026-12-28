use super::*;

pub(super) type Point = [f64; 3];
pub(super) fn add(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] + b[i])
}
pub(super) fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}
pub(super) fn scale(a: Point, k: f64) -> Point {
    a.map(|x| x * k)
}
pub(super) fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(super) fn cross([x, y, z]: Point, [a, b, c]: Point) -> Point {
    [y * c - z * b, z * a - x * c, x * b - y * a]
}
pub(super) fn area([a, b, c]: [Point; 3]) -> Point {
    cross(sub(b, a), sub(c, a))
}
pub(super) fn norm(a: Point) -> f64 {
    dot(a, a).sqrt()
}
pub(super) fn unit(a: Point) -> Option<Point> {
    let n = norm(a);
    (n > 0. && n.is_finite()).then(|| scale(a, 1. / n))
}
pub(super) fn stored(a: Point) -> [f32; 3] {
    a.map(|x| x as f32)
}
pub(super) fn rounded(a: Point) -> Point {
    stored(a).map(f64::from)
}

// Signed area ratios on the supporting triangle. A rounded proposal that
// lands outside the fan cannot borrow attributes from a nearby sheet.
pub(super) fn barycentric([a, b, c]: [Point; 3], p: Point) -> Option<Point> {
    let n = area([a, b, c]);
    let w = [area([p, b, c]), area([a, p, c]), area([a, b, p])].map(|x| dot(x, n) / dot(n, n));
    w.iter().all(|x| *x >= 0. && *x <= 1.).then_some(w)
}

fn uv_sign([a, b, c]: [[f32; 2]; 3]) -> i8 {
    intersection::orient([a, b, c].map(|p| [p[0], p[1], 1.]), [0.; 3])
}

impl Patch {
    /// The input passed R4. Keep the same oriented disk and the same
    /// polygonal boundary, in the *exact* supporting plane. Positive signed
    /// areas then give coverage one inside and zero outside (winding number).
    /// This certifies the whole linear sweep of a moved star: its signed
    /// areas are affine in time, including the two vanishing collapse faces.
    pub(super) fn planar(&self, f: Face, p: Point) -> bool {
        intersection::orient(self.points(f).map(stored), stored(p)) == 0
    }
    pub(super) fn clear(&self, v: usize, p: Point, n: Point) -> bool {
        self.clear_path(self.point(v), p, n)
    }

    pub(super) fn clear_path(&self, start: Point, p: Point, n: Point) -> bool {
        let radius = norm(sub(start, p)) / 0.35;
        self.surface
            .clear(self.cover.as_ref(), start, radius, |row| {
                if self.cover.is_none() {
                    return dot(self.normals[row as usize], n) < -0.5;
                }
                let f = self.faces[row as usize];
                if !f.live {
                    return false;
                }
                let points = self.points(f);
                close(points, start, radius)
                    && unit(area(points)).is_none_or(|opp| dot(opp, n) < -0.5)
            })
    }

    // A linearly moving triangle with one moving vertex sweeps a
    // tetrahedron. For a flip this is the hull of both diagonals. Check
    // all four facets against the *current* mesh plus strict containment
    // (a tiny disconnected sheet can fit entirely inside). R4 allows only
    // contacts along shared topology. Coplanar hulls have no interior.
    pub(super) fn swept(&self, ids: [usize; 4], removed: &[usize]) -> bool {
        let Some(cover) = &self.cover else {
            return false;
        };
        let points = ids.map(|v| self.point(v));
        let center = points[0];
        let radius = points
            .iter()
            .map(|&p| norm(sub(p, center)))
            .fold(0., f64::max);
        let mut facets = Vec::new();
        for i in 0..4 {
            let tri = [ids[(i + 1) % 4], ids[(i + 2) % 4], ids[(i + 3) % 4]];
            let p = tri.map(|v| stored(self.point(v)));
            if let Some(f) = intersection::Face::new(0, tri.map(|v| v as u32), p) {
                facets.push((f, p, intersection::orient(p, stored(points[i]))));
            }
        }
        if facets.is_empty() {
            return false;
        }
        self.surface.clear(Some(cover), center, radius, |row| {
            let f = self.faces[row as usize];
            if !f.live || removed.contains(&(row as usize)) {
                return false;
            }
            let test = self.points(f);
            if !close(test, center, radius) {
                return false;
            }
            let Some(other) =
                intersection::Face::new(row, f.ids.map(|v| v as u32), test.map(stored))
            else {
                return true;
            };
            facets
                .iter()
                .any(|(facet, _, _)| intersection::intersects(facet, &other))
                || test.into_iter().any(|p| {
                    facets.iter().all(|(_, tri, sign)| {
                        *sign != 0 && intersection::orient(*tri, stored(p)) == *sign
                    })
                })
        })
    }

    // A single-valued fan in projection stays embedded if every remaining
    // oriented area in that projection stays positive throughout the move.
    pub(super) fn curved_collapse(
        &self,
        a: usize,
        b: usize,
        n: Point,
        edits: &[(usize, Face)],
    ) -> bool {
        let mut angle = 0.;
        let mut order = Vec::new();
        for &(i, new) in edits {
            let Some(old) = self.faces[i].at(a) else {
                return false;
            };
            let [p, x, y] = self.points(old);
            if unit(area([p, x, y]))
                .is_none_or(|m| dot(m, n) < 0.9 || !self.clear(a, self.point(b), m))
            {
                return false;
            }
            let u = sub(x, p);
            let v = sub(y, p);
            order.push((
                old.ids,
                dot(cross(u, v), n).atan2(dot(u, v) - dot(u, n) * dot(v, n)),
            ));
            if new.live
                && (unit(area(self.points(new))).is_none_or(|m| dot(m, n) < 0.9)
                    || !self.swept([a, b, old.ids[1], old.ids[2]], &self.vertices[a].fan))
            {
                return false;
            }
        }
        order.sort_unstable_by_key(|(ids, _)| *ids);
        for (_, radians) in order {
            angle += radians;
        }
        (angle - std::f64::consts::TAU).abs() < 1e-8
    }
    // In projection along n the unchanged outer cycle must wind once about
    // the new tip, with every sector positive. Hence the boundary is simple.
    // The old and intermediate triangulations of the disk have degree one
    // there as well, provided no projected area changes sign.
    pub(super) fn swept_disk(
        &self,
        edits: &[(usize, Face)],
        keep: usize,
        tip: usize,
        n: Point,
    ) -> bool {
        let q = self.point(tip);
        let removed: Vec<_> = edits.iter().map(|&(i, _)| i).collect();
        let mut sectors = Vec::new();
        for &(_, f) in edits {
            let [p, x, y] = self.points(f);
            let Some(m) = unit(area([p, x, y])) else {
                return false;
            };
            if dot(m, n) < 0.9
                || !self.clear_path(p, q, m)
                || !self.swept([f.ids[0], f.ids[1], f.ids[2], tip], &removed)
            {
                return false;
            }
            if f.live {
                let u = sub(x, q);
                let v = sub(y, q);
                let cross = cross(u, v);
                if unit(cross).is_none_or(|m| dot(m, n) < 0.9) {
                    return false;
                }
                sectors.push((
                    f.ids,
                    dot(cross, n).atan2(dot(u, v) - dot(u, n) * dot(v, n)),
                ));
            } else {
                // Both endpoints move. After factoring out (1-t) from
                // the shrinking edge, signed area is affine in t.
                let limit = if f.ids[1] == keep {
                    cross(sub(x, p), sub(y, q))
                } else {
                    cross(sub(x, q), sub(y, p))
                };
                if unit(limit).is_none_or(|m| dot(m, n) < 0.9)
                    || !self.clear_path(self.point(keep), q, m)
                {
                    return false;
                }
            }
        }
        sectors.sort_unstable_by_key(|(ids, _)| *ids);
        let angle: f64 = sectors.iter().map(|(_, theta)| theta).sum();
        (angle - std::f64::consts::TAU).abs() < 1e-8
    }

    pub(super) fn valid(&self, old: Face, new: Face) -> bool {
        let p = self.points(new.canonical());
        let n = area(p);
        let size = norm(n);
        let before = area(self.points(old.canonical()));
        if size <= self.min_area || dot(n, before) < 0.5 * size * norm(before) {
            return false;
        }
        // Twice area / product of incident side lengths = sin(angle).
        let lengths: [f64; 3] = std::array::from_fn(|i| norm(sub(p[i], p[(i + 1) % 3])));
        if (0..3).any(|i| size < 0.08715574274765817 * lengths[i] * lengths[(i + 1) % 3]) {
            return false;
        }
        self.follows_surface(new)
            && (0..self.corners[old.corners[0]].uv.len()).all(|k| {
                let orientation = |f: Face| uv_sign(f.corners.map(|c| self.corners[c].uv[k]));
                orientation(old) == orientation(new)
            })
    }
}

fn close(points: [Point; 3], p: Point, radius: f64) -> bool {
    (0..3).all(|i| {
        points.iter().any(|q| q[i] - p[i] <= radius) && points.iter().any(|q| p[i] - q[i] <= radius)
    })
}
