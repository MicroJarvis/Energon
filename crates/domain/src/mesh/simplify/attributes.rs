use super::{
    Edge, Fault, Mesh, Point, Tri,
    quadric::{Vector, diff, dot, point_order},
    topology::slot,
};
use crate::mesh_diagnostics::intersection::uv_orientation;
use energon_core::Column;

type Uv = [f32; 2];
pub(super) struct Attributes {
    uv: Vec<Vec<Uv>>,
    normals: Option<Vec<Point>>,
    vertex_normals: Option<Vec<Point>>,
    rgb: Option<Vec<u32>>,
    refs: Vec<(Option<u32>, Option<u32>)>,
}
pub(super) struct Sample {
    uv: Vec<Uv>,
    normal: Option<Point>,
    vertex_normal: Option<Point>,
    rgb: Option<u32>,
}

pub(super) fn rows<const N: usize>(columns: &[Column<f32>; N]) -> Result<Vec<[f32; N]>, Fault> {
    let mut values = vec![[0.; N]; columns[0].len()];
    for (i, col) in columns.iter().enumerate() {
        for (row, x) in values.iter_mut().zip(col.values()) {
            row[i] = x? + 0.;
        }
    }
    Ok(values)
}
fn write<const N: usize>(
    columns: &mut [Column<f32>; N],
    row: usize,
    p: [f32; N],
) -> Result<(), Fault> {
    for (c, x) in columns.iter_mut().zip(p) {
        c.set(row, x)?;
    }
    Ok(())
}
fn lerp<const N: usize>(a: [f32; N], b: [f32; N], t: f64) -> [f32; N] {
    std::array::from_fn(|i| ((1. - t) * f64::from(a[i]) + t * f64::from(b[i])) as f32 + 0.)
}
fn unit(a: Point, b: Point, t: f64) -> Option<Point> {
    let n = lerp(a, b, t).map(f64::from);
    let len = dot(n, n).sqrt();
    (len > 1e-12 && dot(n, a.map(f64::from)) > 0. && dot(n, b.map(f64::from)) > 0.)
        .then(|| n.map(|x| (x / len) as f32 + 0.))
}
impl Attributes {
    pub fn load(mesh: &Mesh, live: &[u32]) -> Result<Self, Fault> {
        let c = &mesh.columns;
        let mut refs = vec![(None, None); c.corner_vertices.len()];
        if mesh.source.obj.is_some() {
            for &f in live {
                for i in 3 * f..3 * f + 3 {
                    refs[i as usize] = mesh.obj_corner_indices(i)?;
                }
            }
        }
        Ok(Self {
            uv: c.uv_sets.iter().map(rows).collect::<Result<_, _>>()?,
            normals: c.corner_normals.as_ref().map(rows).transpose()?,
            vertex_normals: c.vertex_normals.as_ref().map(rows).transpose()?,
            rgb: c
                .vertex_rgb
                .as_ref()
                .map(|col| col.values().collect::<Result<_, _>>())
                .transpose()?,
            refs,
        })
    }
    // Only coincident positions need a secondary key. Include the entire
    // incident multiset, independent of physical face/vertex and OBJ indices.
    fn signature(&self, v: usize, pos: &[Point], tri: &[Tri], star: &[u32]) -> Vec<Vec<u32>> {
        let mut rows = Vec::with_capacity(star.len());
        for &f in star {
            let t = tri[f as usize];
            let i = slot(t, v as u32);
            let c = f as usize * 3 + i;
            let mut adjacent = [1, 2].map(|j| pos[t[(i + j) % 3] as usize].map(f32::to_bits));
            adjacent.sort_unstable();
            let mut row = adjacent.as_flattened().to_vec();
            row.extend(self.uv.iter().flat_map(|s| s[c].map(f32::to_bits)));
            row.extend(self.normals.iter().flat_map(|s| s[c].map(f32::to_bits)));
            row.extend(
                self.vertex_normals
                    .iter()
                    .flat_map(|s| s[v].map(f32::to_bits)),
            );
            row.extend(self.rgb.iter().map(|s| s[v]));
            rows.push(row);
        }
        rows.sort_unstable();
        rows
    }
    pub fn ranks(
        &self,
        pos: &[Point],
        tri: &[Tri],
        star: &[Vec<u32>],
        locked: &mut [bool],
    ) -> Vec<u32> {
        let mut vertices: Vec<_> = (0..pos.len()).filter(|&v| !star[v].is_empty()).collect();
        vertices.sort_unstable_by(|&a, &b| point_order(pos[a], pos[b]));
        let mut rank = vec![0; pos.len()];
        let mut next = 0;
        for group in vertices.chunk_by(|&a, &b| pos[a] == pos[b]) {
            if let [v] = group {
                rank[*v] = next;
                next += 1;
                continue;
            }
            let mut keys: Vec<_> = group
                .iter()
                .map(|&v| (self.signature(v, pos, tri, &star[v]), v))
                .collect();
            keys.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            for same in keys.chunk_by(|a, b| a.0 == b.0) {
                for &(_, v) in same {
                    rank[v] = next;
                    // No invariant tie-break remains for these coincident fans.
                    locked[v] |= same.len() > 1;
                }
                next += 1;
            }
        }
        rank
    }
    pub fn valid(&self, v: usize, c: usize) -> bool {
        self.uv
            .iter()
            .all(|set| set[c].iter().all(|v| v.is_finite()))
            && self
                .normals
                .iter()
                .map(|n| n[c])
                .chain(self.vertex_normals.iter().map(|n| n[v]))
                .all(|p| p.iter().all(|v| v.is_finite()) && p != [0.; 3])
    }
    pub fn uv_seam(&self, set: usize, a: usize, b: usize) -> bool {
        self.uv[set][a] != self.uv[set][b] || self.refs[a].0 != self.refs[b].0
    }
    pub fn normal_seam(&self, a: usize, b: usize) -> bool {
        self.normals.as_ref().is_some_and(|n| n[a] != n[b]) || self.refs[a].1 != self.refs[b].1
    }
    pub fn sample(
        &self,
        edge: Edge,
        [i, j]: [usize; 2],
        pos: &[Point],
        p: Point,
        incident: [([Point; 3], [usize; 3]); 2],
    ) -> Option<Sample> {
        let [a, b] = edge.map(|v| v as usize);
        let d = diff(pos[b], pos[a]);
        let t = (dot(diff(p, pos[a]), d) / dot(d, d)).clamp(0., 1.);
        let normal = if let Some(n) = &self.normals {
            Some(unit(n[i], n[j], t)?)
        } else {
            None
        };
        let vertex_normal = if let Some(n) = &self.vertex_normals {
            Some(unit(n[a], n[b], t)?)
        } else {
            None
        };
        let rgb = self.rgb.as_ref().map(|col| {
            let x = col[a].to_le_bytes().map(f32::from);
            let y = col[b].to_le_bytes().map(f32::from);
            u32::from_le_bytes(lerp(x, y, t).map(|v| v.round() as u8))
        });
        // A full-rank minimizer can leave the edge. Use the nearest
        // interior projection on its incident chart when closer than the
        // edge projection. Endpoints are seam-locked before this step.
        let mut uv: Vec<_> = self.uv.iter().map(|set| lerp(set[i], set[j], t)).collect();
        let displacement = diff(p, pos[a]);
        let delta: Vector = std::array::from_fn(|k| displacement[k] - t * d[k]);
        let mut best = dot(delta, delta);
        if best > 0. && !uv.is_empty() {
            for ([x, y, z], corners) in incident {
                let n = super::normal([x, y, z]);
                let den = dot(n, n);
                let distance = dot(diff(p, x), n).powi(2) / den;
                if distance >= best {
                    continue;
                }
                let w =
                    [[y, z], [z, x], [x, y]].map(|[r, s]| dot(super::normal([p, r, s]), n) / den);
                if w.iter().all(|v| (0.0..=1.0).contains(v)) {
                    best = distance;
                    for (value, set) in uv.iter_mut().zip(&self.uv) {
                        *value = std::array::from_fn(|k| {
                            dot(w, corners.map(|m| f64::from(set[m][k]))) as f32
                        });
                    }
                }
            }
        }
        Some(Sample {
            uv,
            normal,
            vertex_normal,
            rgb,
        })
    }
    pub fn uv_windings(&self, live: &[u32], faces: usize) -> Vec<Vec<i8>> {
        self.uv
            .iter()
            .map(|set| {
                let mut winding = vec![0; faces];
                for &f in live {
                    winding[f as usize] =
                        uv_orientation([0, 1, 2].map(|i| set[f as usize * 3 + i]));
                }
                winding
            })
            .collect()
    }
    pub fn preserves_uv(&self, face: u32, slot: usize, sample: &Sample) -> bool {
        self.uv.iter().zip(&sample.uv).all(|(set, &uv)| {
            let mut points = [0, 1, 2].map(|i| set[face as usize * 3 + i]);
            let before = uv_orientation(points);
            points[slot] = uv;
            before != 0 && before == uv_orientation(points)
        })
    }
    pub fn preserves_normals(
        &self,
        face: u32,
        tri: Tri,
        slot: usize,
        sample: &Sample,
        n: Vector,
    ) -> bool {
        let aligned = |p: Point| dot(n, p.map(f64::from)) > 0.;
        (0..3).all(|i| {
            if i == slot {
                sample.normal.is_none_or(aligned) && sample.vertex_normal.is_none_or(aligned)
            } else {
                self.normals
                    .as_ref()
                    .is_none_or(|s| aligned(s[face as usize * 3 + i]))
                    && self
                        .vertex_normals
                        .as_ref()
                        .is_none_or(|s| aligned(s[tri[i] as usize]))
            }
        })
    }
    pub fn update(&mut self, vertex: usize, corner: usize, source: usize, sample: &Sample) {
        for (set, &p) in self.uv.iter_mut().zip(&sample.uv) {
            set[corner] = p;
        }
        if let (Some(n), Some(p)) = (&mut self.normals, sample.normal) {
            n[corner] = p;
        }
        if let (Some(n), Some(p)) = (&mut self.vertex_normals, sample.vertex_normal) {
            n[vertex] = p;
        }
        if let (Some(rgb), Some(p)) = (&mut self.rgb, sample.rgb) {
            rgb[vertex] = p;
        }
        self.refs[corner] = self.refs[source];
    }
    pub fn store(&self, mesh: &mut Mesh, v: usize, c: usize) -> Result<(), Fault> {
        let cols = &mut mesh.columns;
        for (columns, values) in cols.uv_sets.iter_mut().zip(&self.uv) {
            write(columns, c, values[c])?;
        }
        if let (Some(columns), Some(values)) = (&mut cols.corner_normals, &self.normals) {
            write(columns, c, values[c])?;
            mesh.normals_edited = true;
        }
        if let (Some(columns), Some(values)) = (&mut cols.vertex_normals, &self.vertex_normals) {
            write(columns, v, values[v])?;
        }
        if let (Some(column), Some(values)) = (&mut cols.vertex_rgb, &self.rgb) {
            column.set(v, values[v])?;
        }
        if mesh.source.obj.is_some()
            && let Some(obj) = &mut std::sync::Arc::make_mut(&mut mesh.source).obj
        {
            obj.set_corner_refs(c, self.refs[c])?;
        }
        Ok(())
    }
}
