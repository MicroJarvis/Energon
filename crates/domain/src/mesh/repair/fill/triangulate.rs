use super::*;

pub(super) struct Geometry {
    space: Space,
    diagonal: volume::ExactAreaSquared,
    flat: Vec<[Point; 3]>,
}

impl Geometry {
    pub fn new(s: &Surface, mesh: &Mesh) -> Result<Self, Fault> {
        let diagonal = volume::bounding_diagonal_fourth(mesh).map_err(|error| match error {
            crate::ContractError::Storage(e) => Fault::Storage(e),
            _ => Fault::InvalidField,
        })?;
        let mut faces = Vec::with_capacity(s.rows.len());
        let mut flat = Vec::new();
        for &f in &s.rows {
            let tri = s.triangle(f);
            let points = tri.map(|v| s.points[v as usize]);
            if let Some(face) = Face::new(f, tri, points) {
                faces.push(face);
            } else {
                flat.push(points);
            }
        }
        Ok(Self {
            space: Space {
                input: Index::new(faces),
                added: Vec::new(),
            },
            diagonal,
            flat,
        })
    }

    fn validate(
        &self,
        mesh: &Mesh,
        s: &Surface,
        patch: &[Tri],
    ) -> Result<Result<Vec<Face>, &'static str>, StorageError> {
        let mut added = Vec::new();
        for &src in patch {
            let points = src.map(|c| s.position(c));
            let area = volume::face_area_squared(points);
            if area.is_zero() || area.below_threshold(self.diagonal) {
                return Ok(Err("degenerate"));
            }
            // R4 cannot certify a hit against a zero-area source. Fail
            // closed only where its closed bounds touch the proposed cap.
            if self.flat.iter().any(|flat| {
                (0..3).all(|axis| {
                    let interval = |tri: [Point; 3]| {
                        tri.map(|p| p[axis])
                            .into_iter()
                            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), v| {
                                (lo.min(v), hi.max(v))
                            })
                    };
                    let (a, b) = interval(*flat);
                    let (c, d) = interval(points);
                    a <= d && c <= b
                })
            }) {
                return Ok(Err("degenerate_source"));
            }
            let Some(face) = Face::new(0, src.map(|c| s.vertex(c)), points) else {
                return Ok(Err("degenerate"));
            };
            if self.space.blocked(&face) || added.iter().any(|p| face.hits(p)) {
                return Ok(Err("intersection"));
            }
            for c in src {
                for n in [mesh.corner_normal(c)?, mesh.vertex_normal(s.vertex(c))?]
                    .into_iter()
                    .flatten()
                {
                    if !n.into_iter().all(f32::is_finite) || !volume::faces_normal(points, n) {
                        return Ok(Err("normal_conflict"));
                    }
                }
            }
            added.push(face);
        }
        Ok(Ok(added))
    }
}

// A disk over a simple boundary closes each link path into one cycle.
// No interior diagonal may already exist in the input mesh. The last
// triangle is also tested against R4 (including duplicate faces).
fn ears(s: &Surface, l: &Loop, axis: usize, reverse: bool) -> Option<Vec<Tri>> {
    let project = |c: u32| {
        let p = s.position(c);
        [p[axis], p[(axis + 1) % 3], 0.]
    };
    let mut ring = l.sources.clone();
    let mut result = Vec::new();
    let turn = |t: Tri| side(t.map(project));
    let extreme = (0..ring.len()).min_by(|&i, &j| {
        let a = project(ring[i]);
        let b = project(ring[j]);
        a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1]))
    })?;
    let triple = |r: &[u32], i: usize| [r[(i + r.len() - 1) % r.len()], r[i], r[(i + 1) % r.len()]];
    let sign = turn(triple(&ring, extreme));
    if sign == 0 {
        return None;
    }
    while ring.len() >= 3 {
        let n = ring.len();
        let i = (0..n)
            .map(|i| if reverse { n - 1 - i } else { i })
            .find(|&i| {
                let t @ [a, b, c] = triple(&ring, i);
                if turn(t) != sign {
                    return false;
                }
                if n == 3 {
                    return true;
                }
                let u = s.vertex(a);
                let v = s.vertex(c);
                if s.fans[&u]
                    .iter()
                    .any(|&k| s.vertex(next(k)) == v || s.vertex(next(next(k))) == v)
                {
                    return false;
                }
                !ring.iter().any(|&p| {
                    !t.contains(&p)
                        && [[a, b, p], [b, c, p], [c, a, p]]
                            .into_iter()
                            .all(|q| turn(q) != -sign)
                })
            })?;
        result.push(triple(&ring, i));
        ring.remove(i);
    }
    Some(result)
}

/// Try each coordinate projection in fixed order and both ear priorities.
/// The projection is only a candidate generator. Certify the entire disk
/// in stored 3-D and in every chart before publishing even one triangle.
pub(super) fn cap(
    mesh: &Mesh,
    s: &Surface,
    l: &Loop,
    geometry: &mut Geometry,
    charts: &mut [Chart],
) -> Result<Result<Vec<Tri>, &'static str>, Fault> {
    let mut reason = "no_safe_triangulation";
    for axis in 0..3 {
        for reverse in [false, true] {
            let Some(patch) = ears(s, l, axis, reverse) else {
                continue;
            };
            let faces = match geometry.validate(mesh, s, &patch)? {
                Err(error) => {
                    reason = error;
                    continue;
                }
                Ok(faces) => faces,
            };
            let Some(uv) = charts
                .iter_mut()
                .map(|chart| chart.validate(s, l, &patch))
                .collect::<Option<Vec<_>>>()
            else {
                reason = "uv_orientation_or_overlap";
                continue;
            };
            for (chart, patch_uv) in charts.iter_mut().zip(uv) {
                chart.accept(l.sources[0], patch_uv)?;
            }
            geometry.space.added.extend(faces);
            return Ok(Ok(patch));
        }
    }
    Ok(Err(reason))
}
