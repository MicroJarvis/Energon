use crate::Field;
use crate::{LayoutError, row_count, set_components, validate_lengths, xyz};
use energon_core::{
    ActiveRows, Column, PageId, StorageError,
    transaction::{Asset, PagePatch},
};
use std::collections::HashSet;

/// Triangle corners are flattened in face order. A seam shares a vertex
/// index, never a corner row. Group and material IDs index importer tables.
#[derive(Clone, Default)]
pub struct MeshColumns {
    pub positions: [Column<f32>; 3],
    pub corner_vertices: Column<u32>,
    pub uv_sets: Vec<[Column<f32>; 2]>,
    pub corner_normals: Option<[Column<f32>; 3]>,
    pub face_materials: Option<Column<u32>>,
    pub face_groups: Option<Column<u32>>,
}

#[derive(Clone)]
pub struct Mesh {
    columns: MeshColumns,
    vertices: ActiveRows,
    faces: ActiveRows,
}

impl Asset for Mesh {
    type Field = Field;

    fn collect_pages<'a>(&'a self, pages: &mut HashSet<PageId<'a>>) {
        let c = &self.columns;
        for col in c
            .positions
            .iter()
            .chain(c.uv_sets.iter().flatten())
            .chain(c.corner_normals.iter().flatten())
        {
            pages.extend(col.page_ids());
        }
        for col in [
            &c.corner_vertices,
            self.vertices.words(),
            self.faces.words(),
        ]
        .into_iter()
        .chain(&c.face_materials)
        .chain(&c.face_groups)
        {
            pages.extend(col.page_ids());
        }
    }

    fn active_rows(&self) -> &ActiveRows {
        self.vertices()
    }

    fn column(&self, field: Field) -> Option<&Column<f32>> {
        match field {
            Field::Position(axis) => Some(&self.columns.positions[axis as usize]),
            Field::OpacityLogit => None,
        }
    }

    fn apply(&mut self, field: Field, patch: PagePatch<f32>) {
        let Field::Position(axis) = field else {
            unreachable!()
        };
        patch.apply(&mut self.columns.positions[axis as usize]);
    }
}

impl Mesh {
    pub fn new(columns: MeshColumns) -> Result<Self, LayoutError> {
        let vertices = columns.positions[0].len();
        let corners = columns.corner_vertices.len();
        let faces = corners / 3;
        let vertex_count = row_count(vertices)?;
        row_count(corners)?;
        if !corners.is_multiple_of(3)
            || columns
                .corner_vertices
                .chunks()
                .flatten()
                .any(|&v| v >= vertex_count)
        {
            return Err(LayoutError::InvalidTriangle);
        }
        validate_lengths(&columns.positions, vertices)?;
        validate_lengths(
            columns
                .uv_sets
                .iter()
                .flatten()
                .chain(columns.corner_normals.iter().flatten()),
            corners,
        )?;
        for attr in [&columns.face_materials, &columns.face_groups]
            .into_iter()
            .flatten()
        {
            if attr.len() != faces {
                return Err(LayoutError::LengthMismatch);
            }
        }
        Ok(Self {
            columns,
            vertices: ActiveRows::new(vertex_count),
            faces: ActiveRows::new(faces as u32),
        })
    }

    /// Physical rows, including tombstones. Apply the matching masks below.
    pub fn columns(&self) -> &MeshColumns {
        &self.columns
    }
    pub fn vertices(&self) -> &ActiveRows {
        &self.vertices
    }
    pub fn faces(&self) -> &ActiveRows {
        &self.faces
    }

    pub fn position(&self, vertex: u32) -> Result<[f32; 3], StorageError> {
        xyz(&self.vertices, &self.columns.positions, vertex)
    }

    pub fn set_position(&mut self, vertex: u32, xyz: [f32; 3]) -> Result<(), StorageError> {
        set_components(&self.vertices, &mut self.columns.positions, vertex, xyz)
    }

    pub fn triangle(&self, face: u32) -> Result<[u32; 3], StorageError> {
        self.faces.require_active(face)?;
        let mut triangle = [0; 3];
        self.columns
            .corner_vertices
            .read(face as usize * 3, &mut triangle)?;
        Ok(triangle)
    }

    pub fn corner_uv(&self, set: usize, corner: u32) -> Result<[f32; 2], StorageError> {
        self.faces.require_active(corner / 3)?;
        let [u, v] = self
            .columns
            .uv_sets
            .get(set)
            .ok_or(StorageError::OutOfBounds)?;
        Ok([u.get(corner as usize)?, v.get(corner as usize)?])
    }

    pub fn set_corner_uv(
        &mut self,
        set: usize,
        corner: u32,
        uv: [f32; 2],
    ) -> Result<(), StorageError> {
        self.faces.require_active(corner / 3)?;
        let [u, v] = self
            .columns
            .uv_sets
            .get_mut(set)
            .ok_or(StorageError::OutOfBounds)?;
        u.set(corner as usize, uv[0])?;
        v.set(corner as usize, uv[1])
    }

    pub fn delete_face(&mut self, face: u32) -> Result<bool, StorageError> {
        self.faces.delete(face)
    }

    /// Keep live triangles valid without compacting or renumbering any rows.
    pub fn delete_vertex(&mut self, vertex: u32) -> Result<bool, StorageError> {
        if !self.vertices.delete(vertex)? {
            return Ok(false);
        }
        for (corner, &index) in self.columns.corner_vertices.chunks().flatten().enumerate() {
            if index == vertex {
                self.faces.delete(corner as u32 / 3)?;
            }
        }
        Ok(true)
    }
}
