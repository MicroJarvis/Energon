//! Sampled UV displacement on the same material and chart. Source centroids,
//! closest points and distribution match R5. This is never a strict bound.
use super::*;
use crate::mesh_diagnostics::HalfEdge;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Texture {
    pub set: usize,
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub direction: Direction,
    pub geometry: Witness,
    pub material: Option<u32>,
    /// Local minimum physical face IDs, for inspection only.
    pub islands: [u32; 2],
    pub uv: [[f64; 2]; 2],
    pub texels: f64,
}
#[derive(Debug, PartialEq)]
pub struct Stats {
    pub maximum: Sample,
    pub rms: f64,
    pub p95: f64,
}
#[derive(Debug, PartialEq)]
pub struct Observations {
    pub live: usize,
    pub samples: usize,
    /// Includes degenerate geometry and missing UVs.
    pub missing: usize,
    /// Unresolved chart/geometry correspondence, excluded and fails the gate.
    pub ambiguous: usize,
    /// Subset of samples with multiple equally close adjacent sites inside
    /// one proven chart. Each contributes the worst error across those sites.
    pub tied: usize,
    pub statistics: Option<Stats>,
}
impl Observations {
    /// Benchmark check on complete sampled evidence only.
    pub fn p95_within(&self, limit: f64) -> bool {
        self.samples == self.live && self.statistics.as_ref().is_some_and(|s| s.p95 <= limit)
    }
}
#[derive(Debug, PartialEq)]
pub struct Report {
    pub texture: Texture,
    pub a_to_b: Observations,
    pub b_to_a: Observations,
    pub symmetric: Observations,
}

type Result<T> = std::result::Result<T, ContractError>;
struct Charts<'a> {
    mesh: &'a Mesh,
    surface: Surface,
    island: Vec<Option<u32>>,
    pairs: HashMap<u32, Option<u32>>,
    texture: Texture,
}
impl<'a> Charts<'a> {
    fn read(mesh: &'a Mesh, texture: Texture) -> Result<Self> {
        let mut surface = Surface::read(mesh)?;
        surface.index();
        let mut island = vec![None; mesh.columns().corner_vertices.len() / 3];
        let mut sets = Sets::new(island.len());
        let mut edges = Vec::new();
        let mut winding = vec![0_i8; island.len()];
        let set = texture.set;
        if set < mesh.columns().uv_sets.len() && texture.width > 0 && texture.height > 0 {
            for f in &surface.faces {
                let row = f.row;
                let tri = mesh.triangle(row)?;
                let uv = crate::try_three([0, 1, 2], |k| mesh.corner_uv(set, 3 * row + k))?;
                if !uv.iter().flatten().all(|x| x.is_finite()) {
                    continue;
                }
                let sign = super::super::uv_orientation(uv);
                if sign == 0 {
                    continue;
                }
                winding[row as usize] = sign;
                island[row as usize] = Some(row);
                for (i, j) in EDGES {
                    edges.push(HalfEdge {
                        from: tri[i],
                        to: tri[j],
                        corner: 3 * row + i as u32,
                    });
                }
            }
        }
        edges.sort_unstable_by_key(HalfEdge::key);
        for group in edges.chunk_by(|a, b| a.key() == b.key()) {
            let [a, b] = group else {
                continue;
            };
            let (i, j) = (a.corner / 3, b.corner / 3);
            if a.from == b.from
                || mesh.seam_marked(a.corner)?
                || mesh.seam_marked(b.corner)?
                || mesh.face_material(i)? != mesh.face_material(j)?
                || winding[i as usize] != winding[j as usize]
            {
                continue;
            }
            let mut continuous = true;
            for v in a.key() {
                let (x, y) = (a.at(v), b.at(v));
                continuous &= mesh.obj_corner_indices(x)?.0 == mesh.obj_corner_indices(y)?.0
                    && mesh.corner_uv(set, x)? == mesh.corner_uv(set, y)?;
            }
            if continuous {
                sets.join(i, j);
            }
        }
        for id in island.iter_mut().flatten() {
            *id = sets.root(*id);
        }
        Ok(Self {
            mesh,
            surface,
            island,
            pairs: HashMap::new(),
            texture,
        })
    }
    fn pair(&mut self, i: u32, j: u32) {
        let p = self.pairs.entry(i).or_insert(Some(j));
        if *p != Some(j) {
            *p = None;
        }
    }
    fn interpolate(&self, f: &Face, w: V) -> Result<[f64; 2]> {
        // The BVH rotates for stable tie breaking. Restore the corresponding
        // corner permutation before interpolating each face-varying channel.
        let tri = self.mesh.triangle(f.row)?;
        let mut uv = crate::try_three([0, 1, 2], |k| {
            self.mesh.corner_uv(self.texture.set, 3 * f.row + k)
        })?;
        uv.rotate_left(if tri[0] == f.ids[0] {
            0
        } else if tri[1] == f.ids[0] {
            1
        } else {
            2
        });
        Ok(from_fn(|i| {
            let channel = uv.map(|p| f64::from(p[i]));
            if w == [1. / 3.; 3] {
                channel.iter().sum::<f64>() / 3.
            } else {
                dot(w, channel)
            }
        }))
    }
}
fn weights(hit: &Hit<'_>) -> V {
    if hit.point == hit.face.center() {
        return [1. / 3.; 3];
    }
    let [a, b, c] = hit.face.xyz();
    let normal = hit.face.normal();
    let area =
        |a, b| dot(normal, cross(sub(a, hit.point), sub(b, hit.point))) / dot(normal, normal);
    [area(b, c), area(c, a), area(a, b)]
}
// Sharing the projected edge or vertex gives one geometric site. Interior
// overlaps cannot use that proof, even if the coordinates coincide.
fn same_site(a: &Hit<'_>, b: &Hit<'_>) -> bool {
    if a.point != b.point {
        return false;
    }
    [(a, b), (b, a)].iter().all(|(x, y)| {
        x.face
            .ids
            .into_iter()
            .zip(weights(x))
            .all(|(v, w)| w.abs() <= 64. * f64::EPSILON || y.face.ids.contains(&v))
    })
}
fn summarize(
    live: usize,
    ambiguous: usize,
    tied: usize,
    values: &mut [f64],
    max: Option<Sample>,
) -> Observations {
    let statistics = max.map(|maximum| {
        let (rms, p95) = distribution(values, maximum.texels);
        Stats { maximum, rms, p95 }
    });
    Observations {
        live,
        ambiguous,
        tied,
        samples: values.len(),
        missing: live - values.len() - ambiguous,
        statistics,
    }
}
fn observe(
    a: &Charts<'_>,
    b: &Charts<'_>,
    direction: Direction,
    values: &mut Vec<f64>,
) -> Result<Observations> {
    let start = values.len();
    let mut maximum: Option<Sample> = None;
    let mut ambiguous = 0;
    let mut tied = 0;
    let mut ties = Vec::new();
    for f in &a.surface.faces {
        let Some(i) = a.island[f.row as usize] else {
            continue;
        };
        let Some(pair) = a.pairs.get(&i) else {
            continue;
        };
        let Some(j) = *pair else {
            ambiguous += 1;
            continue;
        };
        if b.pairs.get(&j) != Some(&Some(i)) {
            ambiguous += 1;
            continue;
        }
        let query = Query {
            p: add(f.center(), sub(a.surface.origin, b.surface.origin)),
        };
        if !query.p.into_iter().all(|x| x.abs() <= 1e150) {
            continue;
        }
        let mut best = None;
        b.surface.visit(0, &query, &mut best, &mut ties);
        let Some(hit) = best else {
            continue;
        };
        let matches = |h: &Hit<'_>| b.island[h.face.row as usize] == Some(j);
        let compatible = |h: &Hit<'_>| {
            let adjacent = h
                .face
                .ids
                .iter()
                .filter(|v| hit.face.ids.contains(v))
                .count()
                == 2;
            // R4 distinguishes legal shared simplices from overlapping
            // interiors without a tolerance on reconstructed coordinates.
            matches(h)
                && (adjacent || same_site(h, &hit))
                && !super::super::intersects(h.face, hit.face)
        };
        if !ties.is_empty() && (!matches(&hit) || !ties.iter().all(compatible)) {
            ambiguous += 1;
            continue;
        }
        if !matches(&hit) {
            continue;
        }
        let x = a.interpolate(f, [1. / 3.; 3])?;
        let displacement = |h: &Hit<'_>| -> Result<_> {
            let y = b.interpolate(h.face, weights(h))?;
            let error = ((x[0] - y[0]) * a.texture.width as f64)
                .hypot((x[1] - y[1]) * a.texture.height as f64);
            Ok((error, y))
        };
        // Never pick the best UV. Bound a multi-valued projection on an
        // adjacent pair conservatively, preserving one vote per source face.
        let mut worst = &hit;
        let (mut error, mut y) = displacement(worst)?;
        let mut multiple = false;
        for h in &ties {
            multiple |= !same_site(h, &hit);
            let (delta, uv) = displacement(h)?;
            if delta > error {
                worst = h;
                error = delta;
                y = uv;
            }
        }
        if !error.is_finite() {
            continue;
        }
        tied += usize::from(multiple);
        values.push(error);
        if maximum.is_none_or(|m| error > m.texels) {
            maximum = Some(Sample {
                direction,
                geometry: worst.witness(f, add(f.center(), a.surface.origin), b.surface.origin)?,
                material: a.mesh.face_material(f.row)?,
                islands: [i, j],
                uv: [x, y],
                texels: error,
            });
        }
    }
    Ok(summarize(
        a.surface.live,
        ambiguous,
        tied,
        &mut values[start..],
        maximum,
    ))
}
/// Compare two versions with stable topology or a direct recorded edit A→B.
/// Unrelated meshes have no proof of correspondence, even with identical UVs.
pub fn compare(before: &Mesh, after: &Mesh, texture: Texture) -> Result<Report> {
    Mesh::verify_inputs(&[before, after])?;
    let mut a = Charts::read(before, texture)?;
    let mut b = Charts::read(after, texture)?;
    if before.materials() == after.materials() && before.glb_resources == after.glb_resources {
        for row in after.faces().iter()? {
            let Some(parent) = after.face_parent(before, row) else {
                continue;
            };
            if let (Some(i), Some(j)) = (a.island[parent as usize], b.island[row as usize])
                && before.face_material(parent)? == after.face_material(row)?
            {
                a.pair(i, j);
                b.pair(j, i);
            }
        }
    }
    let mut values = Vec::new();
    let ab = observe(&a, &b, Direction::AToB, &mut values)?;
    let ba = observe(&b, &a, Direction::BToA, &mut values)?;
    let maximum = [&ba, &ab]
        .into_iter()
        .filter_map(|s| s.statistics.as_ref().map(|s| s.maximum))
        .max_by(|x, y| x.texels.total_cmp(&y.texels));
    let symmetric = summarize(
        ab.live + ba.live,
        ab.ambiguous + ba.ambiguous,
        ab.tied + ba.tied,
        &mut values,
        maximum,
    );
    Ok(Report {
        texture,
        a_to_b: ab,
        b_to_a: ba,
        symmetric,
    })
}
