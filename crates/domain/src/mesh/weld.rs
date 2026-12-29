//! Attribute gate for topology tools. Build once per immutable input, then
//! query candidates without repeatedly scanning the mesh. This gate does
//! not certify geometric proximity, manifoldness or orientation.
use super::Mesh;
use energon_core::{Column, StorageError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeldBlock {
    Storage(StorageError),
    NoIncidentFace,
    Material,
    Marked,
    Uv(usize),
    Normal,
    Color,
}

impl From<StorageError> for WeldBlock {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

#[derive(Clone, Copy)]
struct Fan {
    first: u32,
    blocked: Option<WeldBlock>,
}

pub struct WeldIndex<'a> {
    mesh: &'a Mesh,
    fans: Vec<Fan>,
}

impl Mesh {
    /// Protect both endpoints of the outgoing half-edge, even if attributes
    /// happen to agree. Derived locks cannot be cleared with this method.
    pub fn mark_seam(&mut self, corner: u32) -> Result<(), StorageError> {
        let face = corner / 3;
        self.faces.require_active(face)?;
        let marks = self
            .marked
            .get_or_insert_with(|| Column::filled(self.columns.corner_vertices.len() / 3, 0));
        let old = marks.get(face as usize)?;
        let new = old | (1 << (corner % 3));
        if new != old {
            marks.set(face as usize, new)?;
            self.stamp.edit();
        }
        Ok(())
    }

    pub fn seam_marked(&self, corner: u32) -> Result<bool, StorageError> {
        self.faces.require_active(corner / 3)?;
        Ok(self
            .marked
            .as_ref()
            .map(|m| m.get((corner / 3) as usize))
            .transpose()?
            .unwrap_or(0)
            & (1 << (corner % 3))
            != 0)
    }

    pub(crate) fn mark_repair_seam(&mut self, corner: u32) -> Result<(), StorageError> {
        let face = corner / 3;
        self.faces.require_active(face)?;
        let marks = self
            .repair_marked
            .get_or_insert_with(|| Column::filled(self.columns.corner_vertices.len() / 3, 0));
        let old = marks.get(face as usize)?;
        let new = old | (1 << (corner % 3));
        if new != old {
            marks.set(face as usize, new)?;
            self.stamp.edit();
        }
        Ok(())
    }

    // Compare source identity AND current values: equal numbers can belong
    // to different OBJ islands, and one shared vt/vn can split on edit.
    pub(crate) fn difference(&self, a: u32, b: u32) -> Result<Option<WeldBlock>, StorageError> {
        if self.face_material(a / 3)? != self.face_material(b / 3)? {
            return Ok(Some(WeldBlock::Material));
        }
        let (ua, na) = self.obj_corner_indices(a)?;
        let (ub, nb) = self.obj_corner_indices(b)?;
        for set in 0..self.columns.uv_sets.len() {
            let uv = self.corner_uv(set, a)?;
            if ua != ub || !uv.into_iter().all(f32::is_finite) || uv != self.corner_uv(set, b)? {
                return Ok(Some(WeldBlock::Uv(set)));
            }
        }
        let [x, y] = [self.corner_vertex(a)?, self.corner_vertex(b)?];
        if na != nb
            || self.corner_normal(a)? != self.corner_normal(b)?
            || self.vertex_normal(x)? != self.vertex_normal(y)?
        {
            return Ok(Some(WeldBlock::Normal));
        }
        if self.vertex_rgb(x)? != self.vertex_rgb(y)? {
            return Ok(Some(WeldBlock::Color));
        }
        Ok(None)
    }

    /// All incident live faces participate, including disconnected fans.
    /// Borrowing the mesh prevents reuse of an index after an attribute edit.
    pub fn weld_index(&self) -> Result<WeldIndex<'_>, StorageError> {
        let mut fans = vec![
            Fan {
                first: u32::MAX,
                blocked: None
            };
            self.columns.positions[0].len()
        ];
        for face in self.faces.iter()? {
            let marks = self.seam_bits(face)?;
            for (i, v) in self.triangle(face)?.into_iter().enumerate() {
                let fan = &mut fans[v as usize];
                let corner = face * 3 + i as u32;
                if fan.first == u32::MAX {
                    fan.first = corner;
                } else if let Some(reason) = self.difference(fan.first, corner)?
                    && (fan.blocked.is_none() || reason == WeldBlock::Material)
                {
                    fan.blocked = Some(reason);
                }
                if marks & ((1 << i) | (1 << ((i + 2) % 3))) != 0 && fan.blocked.is_none() {
                    fan.blocked = Some(WeldBlock::Marked);
                }
            }
        }
        Ok(WeldIndex { mesh: self, fans })
    }

    pub(crate) fn seam_bits(&self, face: u32) -> Result<u32, StorageError> {
        Ok(self
            .marked
            .as_ref()
            .map(|m| m.get(face as usize))
            .transpose()?
            .unwrap_or(0)
            | self
                .repair_marked
                .as_ref()
                .map(|m| m.get(face as usize))
                .transpose()?
                .unwrap_or(0))
    }
}

impl WeldIndex<'_> {
    fn fan(&self, v: u32) -> Result<Fan, WeldBlock> {
        self.mesh.vertices.require_active(v)?;
        let fan = self.fans[v as usize];
        if fan.first == u32::MAX {
            return Err(WeldBlock::NoIncidentFace);
        }
        Ok(fan)
    }

    /// A mixed fan is locked even against another fan with the exact same
    /// material set. No choice of representative can waive a boundary.
    pub fn check_vertices(&self, a: u32, b: u32) -> Result<(), WeldBlock> {
        let [x, y] = [self.fan(a)?, self.fan(b)?];
        let pair = self.mesh.difference(x.first, y.first)?;
        let reasons = [x.blocked, y.blocked, pair];
        if reasons.contains(&Some(WeldBlock::Material)) {
            return Err(WeldBlock::Material);
        }
        reasons.into_iter().flatten().next().map_or(Ok(()), Err)
    }

    /// Oppositely oriented outgoing half-edges identified by *corner* IDs.
    /// Both endpoint pairs must pass before a caller may stage either weld.
    pub fn check_edges(&self, a: u32, b: u32) -> Result<(), WeldBlock> {
        let edge = |c: u32| -> Result<_, StorageError> {
            let tri = self.mesh.triangle(c / 3)?;
            let i = (c % 3) as usize;
            Ok([tri[i], tri[(i + 1) % 3]])
        };
        let [a0, a1] = edge(a)?;
        let [b0, b1] = edge(b)?;
        self.check_vertices(a0, b1)?;
        self.check_vertices(a1, b0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeshColumns;

    #[test]
    fn unbound_m0_labels_are_opaque_including_max() {
        let mut mesh = Mesh::new(MeshColumns {
            positions: std::array::from_fn(|_| Column::filled(4, 0.)),
            corner_vertices: Column::from_slice(&[0, 1, 2, 1, 0, 3]),
            face_materials: Some(Column::from_slice(&[u32::MAX, 7])),
            ..MeshColumns::default()
        })
        .unwrap();
        assert_eq!(mesh.face_material(0), Ok(Some(u32::MAX)));
        assert_eq!(
            mesh.weld_index().unwrap().check_edges(0, 3),
            Err(WeldBlock::Material)
        );
        assert_eq!(mesh.corner_vertex(4), Ok(0));
        mesh.delete_vertex(0).unwrap();
        assert_eq!(mesh.corner_vertex(4), Err(StorageError::InactiveRow));
        assert_eq!(mesh.corner_vertex(u32::MAX), Err(StorageError::OutOfBounds));
    }
}
