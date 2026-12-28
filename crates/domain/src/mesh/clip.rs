//! Closed world-space box intersection. Clip the surface only, never cap it.
//! Original vertex rows survive in place, new ones append, and face rows
//! are rebuilt in source order so OBJ declaration scopes remain ordered.
mod polygon;
mod topology;

use super::{Mesh, MeshColumns, MeshSource, frame};
use crate::{Fault, selection::closed_box};
use energon_core::Column;
use polygon::Sample;
use std::{collections::HashMap, sync::Arc};

#[derive(Debug, PartialEq)]
pub struct NewVertex {
    pub id: u32,
    pub source_vertices: [u32; 3],
    pub weights: [f64; 3],
}

/// An interpolated attribute row. Weights are in the input corner order
/// of face_sources[id / 3], even on the second side of a shared edge.
#[derive(Debug, PartialEq)]
pub struct NewCorner {
    pub id: u32,
    pub weights: [f64; 3],
}

#[derive(Default, Debug, PartialEq)]
pub struct Report {
    /// Output row to physical input row, including repeated split parents.
    pub face_sources: Vec<u32>,
    pub removed_faces: Vec<u32>,
    pub clipped_faces: usize,
    pub removed_vertices: Vec<u32>,
    pub new_vertices: Vec<NewVertex>,
    pub new_corners: Vec<NewCorner>,
    pub vertices: usize,
}

impl Report {
    pub fn changed(&self) -> usize {
        self.clipped_faces
            + self.removed_faces.len()
            + self.removed_vertices.len()
            + self.new_vertices.len()
    }
}

/// Returns no replacement for an unchanged mesh. A box retaining no
/// triangles fails closed so an empty target cannot destroy an asset.
pub fn clip_box(mesh: &Mesh, lo: [f64; 3], hi: [f64; 3]) -> Result<(Option<Mesh>, Report), Fault> {
    mesh.verify_pages()?;
    let inside = closed_box(lo, hi).map_err(|_| Fault::InvalidPlan)?;
    let shift = mesh.source_transform().origin_shift();
    let c = mesh.columns();
    let mut report = Report::default();
    let mut keep = vec![false; c.positions[0].len()];
    for v in mesh.vertices().iter()? {
        let p = mesh.position(v)?;
        if !p.iter().all(|x| x.is_finite()) {
            return Err(Fault::InvalidField);
        }
        if inside(p.map(f64::from), shift) {
            keep[v as usize] = true;
            report.vertices += 1;
        } else {
            report.removed_vertices.push(v);
        }
    }
    if report.removed_vertices.is_empty() {
        report.face_sources.extend(mesh.faces().iter()?);
        return Ok((None, report));
    }

    let mut source = (*mesh.source).clone();
    if let Some(obj) = &mut source.obj {
        obj.reset_corners();
    }
    let mut output = Builder {
        mesh,
        source,
        report,
        columns: MeshColumns {
            positions: c.positions.clone(),
            vertex_normals: c.vertex_normals.clone(),
            vertex_rgb: c.vertex_rgb.clone(),
            uv_sets: vec![Default::default(); c.uv_sets.len()],
            corner_normals: c.corner_normals.as_ref().map(|_| Default::default()),
            face_groups: c.face_groups.as_ref().map(|_| Default::default()),
            face_materials: c.face_materials.as_ref().map(|_| Default::default()),
            ..Default::default()
        },
        edges: HashMap::new(),
        uv_ids: HashMap::new(),
        normal_ids: HashMap::new(),
        marked: mesh.marked.as_ref().map(|_| Column::default()),
        repair_marked: mesh.repair_marked.as_ref().map(|_| Column::default()),
    };
    let mut intervals = topology::Intervals::default();
    let mut affected = vec![false; keep.len()];
    for face in mesh.faces().iter()? {
        let ids = mesh.triangle(face)?;
        if ids.iter().all(|&i| keep[i as usize]) {
            output.face(face, None)?;
            for (i, id) in ids.into_iter().enumerate() {
                output.copy_corner(face * 3 + i as u32, id)?;
            }
            continue;
        }
        let points = crate::try_three(ids, |v| mesh.position(v))?;
        for id in ids {
            affected[id as usize] = true;
        }
        let poly = polygon::clip(ids, &mut intervals, points, [lo, hi], shift)?;
        let before = output.report.face_sources.len();
        for i in 1..poly.len().saturating_sub(1) {
            let tri = [&poly[0], &poly[i], &poly[i + 1]];
            output.face(face, Some(tri))?;
            for sample in tri {
                if let Some(k) = sample.original() {
                    output.copy_corner(face * 3 + k as u32, ids[k])?;
                } else {
                    let id = output.vertex(sample, ids)?;
                    output.corner(face, id, sample, ids)?;
                }
            }
        }
        if output.report.face_sources.len() == before {
            output.report.removed_faces.push(face);
        } else {
            output.report.clipped_faces += 1;
        }
    }
    if output.report.face_sources.is_empty() {
        return Err(Fault::EmptySelection);
    }
    drop(intervals);
    let mut result = Mesh::new(output.columns).map_err(|e| match e {
        crate::LayoutError::Storage(e) => Fault::Storage(e),
        _ => Fault::ResourceLimit,
    })?;
    result.source = Arc::new(output.source);
    result.materials = mesh.materials.clone();
    result.glb_resources = mesh.glb_resources.clone();
    result.nodes = mesh.nodes.clone();
    result.normals_edited = mesh.normals_edited;
    result.marked = nonempty_marks(output.marked)?;
    result.repair_marked = nonempty_marks(output.repair_marked)?;
    for (i, active) in keep.into_iter().enumerate() {
        if !active {
            result.vertices.delete(i as u32)?;
        }
    }
    topology::check_links(&result, &affected)?;
    output.report.vertices += output.report.new_vertices.len();
    result.record_edit(mesh, output.report.face_sources.clone(), [], [], [])?;
    Ok((Some(result), output.report))
}

fn nonempty_marks(marks: Option<Column<u32>>) -> Result<Option<Column<u32>>, Fault> {
    if let Some(column) = &marks {
        let mut any = false;
        for chunk in column.chunks() {
            any |= chunk?.into_iter().any(|bits| bits != 0);
        }
        if any {
            return Ok(marks);
        }
    }
    Ok(None)
}

// The values at *both source endpoints* matter, even if two edited
// islands interpolate to exactly the same value at the cut.
type AttributeKey<const N: usize> = (u32, [Option<(u32, [u32; N])>; 3]);

struct Builder<'a> {
    mesh: &'a Mesh,
    columns: MeshColumns,
    source: MeshSource,
    report: Report,
    // Original support IDs keep disconnected but coincident surfaces apart.
    edges: HashMap<([u32; 3], [u32; 3]), u32>,
    uv_ids: HashMap<AttributeKey<2>, u32>,
    normal_ids: HashMap<AttributeKey<3>, u32>,
    marked: Option<Column<u32>>,
    repair_marked: Option<Column<u32>>,
}

fn append<const N: usize>(columns: &mut [Column<f32>; N], value: [f32; N]) -> Result<(), Fault> {
    for (axis, v) in columns.iter_mut().zip(value) {
        axis.extend_from_slice(&[v])?;
    }
    Ok(())
}

fn blend<const N: usize>(
    sample: &Sample,
    src: &[Column<f32>; N],
    rows: [u32; 3],
) -> Result<[f64; N], Fault> {
    let mut value = [0.; N];
    for (dst, col) in value.iter_mut().zip(src) {
        *dst = sample.blend(crate::try_three(rows, |i| col.get(i as usize))?)?;
    }
    Ok(value)
}

fn normal(sample: &Sample, src: &[Column<f32>; 3], rows: [u32; 3]) -> Result<[f32; 3], Fault> {
    let n = blend(sample, src, rows)?;
    let length = frame::length(n);
    if length == 0. || !length.is_finite() {
        return Err(Fault::InvalidField);
    }
    Ok(n.map(|x| (x / length) as f32))
}

impl Builder<'_> {
    fn face(&mut self, face: u32, tri: Option<[&Sample; 3]>) -> Result<(), Fault> {
        if self.report.face_sources.len() >= u32::MAX as usize / 3 {
            return Err(Fault::ResourceLimit);
        }
        self.report.face_sources.push(face);
        if let (Some(out), Some(src)) = (&mut self.marked, &self.mesh.marked) {
            let old = src.get(face as usize)?;
            // Both samples must lie on the same protected input edge.
            // Never transfer a mark onto a fan diagonal or a new box cut.
            let mut marks = old;
            if let Some(t) = tri {
                marks = 0;
                for i in 0..3 {
                    for j in 0..3 {
                        let opposite = (j + 2) % 3;
                        if old & (1 << j) != 0
                            && !t[i].contributes(opposite)
                            && !t[(i + 1) % 3].contributes(opposite)
                        {
                            marks |= 1 << i;
                        }
                    }
                }
            }
            out.extend_from_slice(&[marks])?;
        }
        if let (Some(out), Some(src)) = (&mut self.repair_marked, &self.mesh.repair_marked) {
            let marks = if tri.is_none() {
                src.get(face as usize)?
            } else {
                0
            };
            out.extend_from_slice(&[marks])?;
        }
        let src = self.mesh.columns();
        for (dst, from) in [
            (&mut self.columns.face_groups, &src.face_groups),
            (&mut self.columns.face_materials, &src.face_materials),
        ] {
            if let (Some(dst), Some(from)) = (dst, from) {
                dst.extend_from_slice(&[from.get(face as usize)?])?;
            }
        }
        Ok(())
    }

    fn copy_corner(&mut self, corner: u32, id: u32) -> Result<(), Fault> {
        self.columns.corner_vertices.extend_from_slice(&[id])?;
        for (i, set) in self.columns.uv_sets.iter_mut().enumerate() {
            append(set, self.mesh.corner_uv(i, corner)?)?;
        }
        if let Some(n) = &mut self.columns.corner_normals {
            let Some(value) = self.mesh.corner_normal(corner)? else {
                return Err(Fault::InvalidField);
            };
            append(n, value)?;
        }
        if let Some(obj) = &mut self.source.obj {
            obj.append_corner(self.mesh.obj_corner_indices(corner)?)?;
        }
        Ok(())
    }

    fn vertex(&mut self, s: &Sample, ids: [u32; 3]) -> Result<u32, Fault> {
        let key = (s.support(ids), s.position.map(f32::to_bits));
        if let Some(&id) = self.edges.get(&key) {
            return Ok(id);
        }
        let c = &mut self.columns;
        let id = crate::row_count(c.positions[0].len() + 1).map_err(|_| Fault::ResourceLimit)? - 1;
        append(&mut c.positions, s.position)?;
        let tx = &self.source.transform;
        if self.source.obj.is_some() || self.source.positions.is_some() {
            let xyz = frame::affine_difference(
                tx.linear_inv(),
                s.position.map(f64::from),
                self.source.anchor_local,
                self.source.anchor_source,
                [0.; 3],
            );
            if !xyz.iter().all(|v| v.is_finite()) {
                return Err(Fault::InvalidField);
            }
            if let Some(obj) = &mut self.source.obj {
                obj.append_position(xyz)?;
            }
            if let Some(cols) = &mut self.source.positions {
                let stored = xyz.map(|x| x as f32);
                if !stored.iter().all(|v| v.is_finite()) {
                    return Err(Fault::InvalidField);
                }
                append(cols, stored)?;
            }
        }
        if let Some(n) = &mut c.vertex_normals {
            let Some(source_normals) = self.mesh.columns().vertex_normals.as_ref() else {
                return Err(Fault::InvalidField);
            };
            let value = normal(s, source_normals, ids)?;
            append(n, value)?;
            if let Some(cols) = &mut self.source.normals {
                append(
                    cols,
                    tx.world_to_source_normal(value.map(f64::from))
                        .map_err(|_| Fault::InvalidField)?
                        .map(|x| x as f32),
                )?;
            }
        }
        if let Some(rgb) = &mut c.vertex_rgb {
            let colors =
                crate::try_three(ids, |v| self.mesh.vertex_rgb(v)?.ok_or(Fault::InvalidField))?;
            let mut packed = [0; 4];
            for i in 0..3 {
                packed[i] = s.blend_byte(colors.map(|color| color[i]));
            }
            rgb.extend_from_slice(&[u32::from_le_bytes(packed)])?;
        }
        self.edges.insert(key, id);
        self.report.new_vertices.push(NewVertex {
            id,
            source_vertices: ids,
            weights: s.barycentric(),
        });
        Ok(id)
    }

    fn corner(&mut self, face: u32, id: u32, s: &Sample, ids: [u32; 3]) -> Result<(), Fault> {
        if !self.columns.uv_sets.is_empty() || self.columns.corner_normals.is_some() {
            self.report.new_corners.push(NewCorner {
                id: self.columns.corner_vertices.len() as u32,
                weights: s.barycentric(),
            });
        }
        self.columns.corner_vertices.extend_from_slice(&[id])?;
        let rows = [face * 3, face * 3 + 1, face * 3 + 2];
        let c = self.mesh.columns();
        let mut refs = (None, None);
        // Canonical vertex order aligns the two sides of a shared edge.
        // Key OBJ indices separately for each attribute, preserving even
        // numerically equal seams and independent UV edits.
        let mut order = [0, 1, 2];
        order.sort_unstable_by_key(|&i| (!s.contributes(i), ids[i]));
        let support = order.map(|i| s.contributes(i).then_some(rows[i]));
        for (dst, src) in self.columns.uv_sets.iter_mut().zip(&c.uv_sets) {
            let value = blend(s, src, rows)?.map(|x| x as f32);
            append(dst, value)?;
            let key = if self.source.obj.is_some() {
                let mut key = [None; 3];
                for (i, slot) in key.iter_mut().enumerate() {
                    if let Some(r) = support[i] {
                        let (Some(vt), _) = self.mesh.obj_corner_indices(r)? else {
                            return Err(Fault::InvalidField);
                        };
                        *slot = Some((vt, crate::obj::value_key(self.mesh.corner_uv(0, r)?)));
                    }
                }
                Some((id, key))
            } else {
                None
            };
            if let (Some(obj), Some(key)) = (&mut self.source.obj, key) {
                refs.0 = Some(if let Some(&vt) = self.uv_ids.get(&key) {
                    vt
                } else {
                    let vt = obj.append_uv(value)?;
                    self.uv_ids.insert(key, vt);
                    vt
                });
            }
        }
        if let Some(n) = &mut self.columns.corner_normals {
            let Some(source_normals) = c.corner_normals.as_ref() else {
                return Err(Fault::InvalidField);
            };
            let value = normal(s, source_normals, rows)?;
            append(n, value)?;
            let key = if self.source.obj.is_some() {
                let mut key = [None; 3];
                for (i, slot) in key.iter_mut().enumerate() {
                    if let Some(r) = support[i] {
                        let (_, Some(vn)) = self.mesh.obj_corner_indices(r)? else {
                            return Err(Fault::InvalidField);
                        };
                        let Some(normal) = self.mesh.corner_normal(r)? else {
                            return Err(Fault::InvalidField);
                        };
                        *slot = Some((vn, crate::obj::value_key(normal)));
                    }
                }
                Some((id, key))
            } else {
                None
            };
            if let (Some(obj), Some(key)) = (&mut self.source.obj, key) {
                refs.1 = Some(if let Some(&vn) = self.normal_ids.get(&key) {
                    vn
                } else {
                    let vn = obj.append_normal(
                        self.source
                            .transform
                            .world_to_source_normal(value.map(f64::from))
                            .map_err(|_| Fault::InvalidField)?,
                    )?;
                    self.normal_ids.insert(key, vn);
                    vn
                });
            }
        }
        if let Some(obj) = &mut self.source.obj {
            obj.append_corner(refs)?;
        }
        Ok(())
    }
}
