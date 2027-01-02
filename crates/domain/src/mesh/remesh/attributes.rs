use super::*;
use crate::mesh::frame;
use energon_core::{ActiveRows, Column};
use std::sync::Arc;

fn read<const N: usize>(columns: &[Column<f32>; N], row: usize) -> Result<[f32; N], Fault> {
    let mut result = [0.; N];
    for (x, c) in result.iter_mut().zip(columns) {
        *x = c.get(row)?;
    }
    Ok(result)
}

fn append<const N: usize>(columns: &mut [Column<f32>; N], values: [f32; N]) -> Result<(), Fault> {
    for (col, x) in columns.iter_mut().zip(values) {
        col.extend_from_slice(&[x])?;
    }
    Ok(())
}

fn blend<const N: usize>(values: [[f32; N]; 3], weights: Point) -> [f32; N] {
    std::array::from_fn(|k| dot(values.map(|v| f64::from(v[k])), weights) as f32)
}

fn normal(values: [Option<[f32; 3]>; 3], weights: Point) -> Result<Option<[f32; 3]>, Fault> {
    if let [Some(a), Some(b), Some(c)] = values {
        let n = unit(blend([a, b, c], weights).map(f64::from)).ok_or(Fault::InvalidField)?;
        return Ok(Some(n.map(|x| x as f32)));
    }
    Ok(None)
}

impl Patch {
    pub(super) fn load(
        mesh: &Mesh,
        selected: Vec<bool>,
        target: f64,
        metric: Option<metric::CurvatureMetricField>,
        feature_graph: Option<FeatureGraph>,
        frozen_reference: Option<FrozenReference>,
        deviation_factor: Option<f64>,
    ) -> Result<Self, Fault> {
        let c = mesh.columns();
        let mut vertices = vec![Vertex::default(); c.positions[0].len()];
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for v in mesh.vertices.iter()? {
            let point = mesh.position(v)?.map(f64::from);
            let normal = mesh.vertex_normal(v)?;
            if !point.into_iter().all(f64::is_finite)
                || normal.is_some_and(|n| unit(n.map(f64::from)).is_none())
            {
                return Err(Fault::InvalidField);
            }
            for k in 0..3 {
                lo[k] = lo[k].min(point[k]);
                hi[k] = hi[k].max(point[k]);
            }
            vertices[v as usize] = Vertex {
                point,
                normal,
                rgb: mesh.vertex_rgb(v)?,
                live: true,
                ..Default::default()
            };
        }
        let diag = norm(sub(hi, lo));
        if diag <= 0. || !diag.is_finite() || target > diag * 2. || target < diag * 1e-6 {
            return Err(Fault::InvalidField);
        }
        validate(mesh, false)?;
        let mut faces = Vec::with_capacity(selected.len());
        let mut corners = Vec::with_capacity(selected.len() * 3);
        let mut normals = vec![[0.; 3]; selected.len()];
        let mut surface = Vec::new();
        for (i, selected) in selected.into_iter().enumerate() {
            let live = mesh.faces.is_active(i as u32)?;
            // Carry physical tombstones as-is, even when their vertices died.
            let mut ids = [0; 3];
            c.corner_vertices.read(i * 3, &mut ids)?;
            let f = Face {
                ids: ids.map(|x| x as usize),
                corners: [i * 3, i * 3 + 1, i * 3 + 2],
                parent: i,
                selected,
                live,
            };
            if live {
                for v in f.ids {
                    let fan = &mut vertices[v].fan;
                    if fan.len() >= MAX_FAN {
                        return Err(Fault::ResourceLimit);
                    }
                    fan.push(i);
                }
                let points = f.canonical().ids.map(|v| vertices[v].point);
                normals[i] = unit(area(points)).ok_or(Fault::InvalidField)?;
                surface.push(
                    intersection::Face::new(
                        i as u32,
                        f.canonical().ids.map(|v| v as u32),
                        points.map(stored),
                    )
                    .ok_or(Fault::InvalidField)?,
                );
            }
            for row in f.corners {
                let uv = c
                    .uv_sets
                    .iter()
                    .map(|cols| read(cols, row))
                    .collect::<Result<Vec<_>, _>>()?;
                let normal = c
                    .corner_normals
                    .as_ref()
                    .map(|cols| read(cols, row))
                    .transpose()?;
                if live
                    && (!uv.iter().flatten().all(|x| x.is_finite())
                        || normal.is_some_and(|n| unit(n.map(f64::from)).is_none()))
                {
                    return Err(Fault::InvalidField);
                }
                let refs = mesh
                    .source
                    .obj
                    .as_ref()
                    .map(|obj| obj.corner(row))
                    .transpose()?
                    .unwrap_or_default();
                corners.push(Corner { uv, normal, refs });
            }
            faces.push(f);
        }
        let surface = intersection::Tree::new(surface);
        if !surface.visit_pairs(|_, _| false) {
            return Err(Fault::InvalidField);
        }
        Ok(Self {
            vertices,
            faces,
            corners,
            source: (*mesh.source).clone(),
            surface,
            cover: None,
            reference: None,
            frozen_reference,
            metric,
            feature_graph,
            deviation_factor,
            normals,
            target,
            min_area: 2e-12 * diag * diag,
            marks: HashMap::new(),
            report: Report::default(),
            merged: Vec::new(),
            invalid_faces: HashSet::new(),
        })
    }

    pub(super) fn sample(&self, f: Face, weights: Point) -> Result<Corner, Fault> {
        Self::sample_corner(&self.corners, f, weights)
    }

    pub(super) fn sample_corner(
        corners: &[Corner],
        f: Face,
        weights: Point,
    ) -> Result<Corner, Fault> {
        let data = f.corners.map(|i| &corners[i]);
        let uv = (0..data[0].uv.len())
            .map(|k| blend(data.map(|c| c.uv[k]), weights))
            .collect();
        Ok(Corner {
            uv,
            normal: normal(data.map(|c| c.normal), weights)?,
            refs: data[0].refs,
        })
    }
    pub(super) fn sample_vertex(
        &self,
        f: Face,
        weights: Point,
        point: Point,
    ) -> Result<Vertex, Fault> {
        Self::interpolate(&self.vertices, f, weights, point)
    }

    pub(super) fn interpolate(
        vertices: &[Vertex],
        f: Face,
        weights: Point,
        point: Point,
    ) -> Result<Vertex, Fault> {
        let v = f.ids.map(|i| &vertices[i]);
        let rgb = if let [Some(a), Some(b), Some(c)] = v.map(|v| v.rgb) {
            Some(std::array::from_fn(|k| {
                dot([a, b, c].map(|p| p[k] as f64), weights).round() as u8
            }))
        } else {
            None
        };
        Ok(Vertex {
            point,
            normal: normal(v.map(|v| v.normal), weights)?,
            rgb,
            live: true,
            ..Default::default()
        })
    }

    // Two endpoint identities per channel: a normal-only seam must not
    // introduce a new UV seam (or vice versa).
    pub(super) fn split_refs(
        &mut self,
        left: Face,
        right: Face,
        mid: &mut [Corner; 2],
    ) -> Result<(), Fault> {
        let Some(obj) = &mut self.source.obj else {
            return Ok(());
        };
        let same = |uv: bool| {
            (0..2).all(|k| {
                let a = &self.corners[left.corners[k]];
                let b = &self.corners[right.corners[1 - k]];
                if uv {
                    a.refs.0 == b.refs.0 && a.uv == b.uv
                } else {
                    a.refs.1 == b.refs.1 && a.normal == b.normal
                }
            })
        };
        for i in 0..2 {
            if let Some(&uv) = mid[i].uv.first() {
                mid[i].refs.0 = if i == 1 && same(true) {
                    mid[0].refs.0
                } else {
                    Some(obj.append_uv(uv)?)
                };
            }
            if let Some(n) = mid[i].normal {
                mid[i].refs.1 = if i == 1 && same(false) {
                    mid[0].refs.1
                } else {
                    Some(
                        obj.append_normal(
                            self.source
                                .transform
                                .world_to_source_normal(n.map(f64::from))
                                .map_err(|_| Fault::InvalidField)?,
                        )?,
                    )
                };
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self, mesh: &Mesh) -> Result<Mesh, Fault> {
        let mut out = mesh.clone();
        let c = &mut out.columns;
        let old = c.positions[0].len();
        out.vertices = ActiveRows::new(self.vertices.len() as u32);
        for (i, v) in self.vertices.iter().enumerate() {
            if !v.live {
                out.vertices.delete(i as u32)?;
            }
            let p = stored(v.point);
            let rgb = v.rgb.map(|[r, g, b]| u32::from_le_bytes([r, g, b, 0]));
            if i < old {
                if !v.live {
                    continue;
                }
                for (col, x) in c.positions.iter_mut().zip(p) {
                    if col.get(i)? != x {
                        col.set(i, x)?;
                    }
                }
                if let (Some(cols), Some(n)) = (&mut c.vertex_normals, v.normal)
                    && read(cols, i)? != n
                {
                    for (col, x) in cols.iter_mut().zip(n) {
                        col.set(i, x)?;
                    }
                    if let Some(original) = &mut self.source.normals {
                        let source = self
                            .source
                            .transform
                            .world_to_source_normal(n.map(f64::from))
                            .map_err(|_| Fault::InvalidField)?;
                        for (col, x) in original.iter_mut().zip(stored(source)) {
                            col.set(i, x)?;
                        }
                    }
                }
                if let (Some(col), Some(x)) = (&mut c.vertex_rgb, rgb)
                    && col.get(i)? != x
                {
                    col.set(i, x)?;
                }
                continue;
            }
            append(&mut c.positions, p)?;
            let src = &mut self.source;
            let tx = &src.transform;
            if src.obj.is_some() || src.positions.is_some() {
                let xyz = frame::affine_difference(
                    tx.linear_inv(),
                    v.point,
                    src.anchor_local,
                    src.anchor_source,
                    [0.; 3],
                );
                if !xyz.iter().all(|x| x.is_finite()) {
                    return Err(Fault::InvalidField);
                }
                if let Some(obj) = &mut src.obj {
                    obj.append_position(xyz)?;
                }
                if let Some(cols) = &mut src.positions {
                    let value = stored(xyz);
                    if !value.iter().all(|x| x.is_finite()) {
                        return Err(Fault::InvalidField);
                    }
                    append(cols, value)?;
                }
            }
            if let (Some(cols), Some(n)) = (&mut c.vertex_normals, v.normal) {
                append(cols, n)?;
                if let Some(cols) = &mut src.normals {
                    append(
                        cols,
                        stored(
                            tx.world_to_source_normal(n.map(f64::from))
                                .map_err(|_| Fault::InvalidField)?,
                        ),
                    )?;
                }
            }
            if let (Some(col), Some(x)) = (&mut c.vertex_rgb, rgb) {
                col.extend_from_slice(&[x])?;
            }
        }
        // OBJ's declaration scopes must stay monotone, including on re-export.
        if let Some(obj) = &mut self.source.obj {
            obj.reset_corners();
            self.faces.sort_by_key(|f| f.parent);
        }
        c.corner_vertices = Column::default();
        c.uv_sets.fill_with(Default::default);
        c.corner_normals = c.corner_normals.as_ref().map(|_| Default::default());
        c.face_groups = c.face_groups.as_ref().map(|_| Column::default());
        c.face_materials = c.face_materials.as_ref().map(|_| Column::default());
        out.marked = mesh.marked.as_ref().map(|_| Column::default());
        out.repair_marked = mesh.repair_marked.as_ref().map(|_| Column::default());
        out.faces = ActiveRows::new(self.faces.len() as u32);
        for (i, f) in self.faces.iter().enumerate() {
            if !f.live {
                out.faces.delete(i as u32)?;
            }
            for (dst, src) in [
                (&mut c.face_groups, &mesh.columns.face_groups),
                (&mut c.face_materials, &mesh.columns.face_materials),
            ] {
                if let (Some(dst), Some(src)) = (dst, src) {
                    dst.extend_from_slice(&[src.get(f.parent)?])?;
                }
            }
            for (bit, dst, src) in [
                (1, &mut out.marked, &mesh.marked),
                (2, &mut out.repair_marked, &mesh.repair_marked),
            ] {
                if let (Some(dst), Some(src)) = (dst, src) {
                    let mut mask = 0;
                    for k in 0..3 {
                        let [a, b, _] = f.rotate(k).ids;
                        if self.marks.get(&[a, b]).is_some_and(|m| m & bit != 0) {
                            mask |= 1 << k;
                        }
                    }
                    if !f.live {
                        mask = src.get(f.parent)?;
                    }
                    dst.extend_from_slice(&[mask])?;
                }
            }
            c.corner_vertices
                .extend_from_slice(&f.ids.map(|v| v as u32))?;
            for k in f.corners {
                let corner = &self.corners[k];
                for (cols, &uv) in c.uv_sets.iter_mut().zip(&corner.uv) {
                    append(cols, uv)?;
                }
                if let (Some(cols), Some(n)) = (&mut c.corner_normals, corner.normal) {
                    append(cols, n)?;
                }
                if let Some(obj) = &mut self.source.obj {
                    obj.append_corner(corner.refs)?;
                }
            }
        }
        out.normals_edited |= c.corner_normals.is_some();
        out.source = Arc::new(self.source);
        out.stamp.topology_changed();
        out.record_edit(
            mesh,
            self.faces.iter().map(|f| f.parent as u32).collect(),
            self.merged,
            self.invalid_faces,
            [],
        )?;
        Ok(out)
    }
}
