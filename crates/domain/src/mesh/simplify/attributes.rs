use super::{
    Edge, Fault, Mesh, Point, Tri,
    quadric::{diff, dot},
};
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
        Some(Sample {
            uv: self.uv.iter().map(|set| lerp(set[i], set[j], t)).collect(),
            normal,
            vertex_normal,
            rgb,
        })
    }
    pub fn preserves_uv(&self, face: u32, tri: Tri, slot: usize, sample: &Sample) -> bool {
        let i = super::first(tri);
        self.uv.iter().zip(&sample.uv).all(|(set, &uv)| {
            let mut points = [0, 1, 2].map(|j| set[face as usize * 3 + (i + j) % 3]);
            let before = crate::mesh_diagnostics::intersection::uv_orientation(points);
            points[(slot + 3 - i) % 3] = uv;
            let after = crate::mesh_diagnostics::intersection::uv_orientation(points);
            before == 0 || before == after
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
