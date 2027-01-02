mod attributes;
pub mod clip;
pub mod features;
pub(crate) mod frame;
pub mod quad;
pub mod quality;
pub mod reference;
pub mod remesh;
pub mod repair;
pub mod simplify;
mod weld;

pub use attributes::{Material, MaterialLibrary, MeshNode, MeshNodes, NO_MATERIAL, TextureRef};
pub use weld::{WeldBlock, WeldIndex};

use crate::{Field, SourceTransform};
use crate::{LayoutError, row_count, set_components, validate_lengths, xyz};
use energon_core::{
    ActiveRows, Column, PageId, StorageError,
    transaction::{Asset, PagePatch},
};
use std::{collections::HashSet, sync::Arc};

/// Triangle corners are flattened in face order. A seam shares a vertex
/// index, never a corner row. Group and material IDs index importer tables.
#[derive(Clone, Default)]
pub struct MeshColumns {
    pub positions: [Column<f32>; 3],
    pub vertex_normals: Option<[Column<f32>; 3]>,
    /// Packed as u32::from_le_bytes([red, green, blue, 0]).
    pub vertex_rgb: Option<Column<u32>>,
    pub corner_vertices: Column<u32>,
    pub uv_sets: Vec<[Column<f32>; 2]>,
    pub corner_normals: Option<[Column<f32>; 3]>,
    pub face_materials: Option<Column<u32>>,
    pub face_groups: Option<Column<u32>>,
}

/// Original rows stay aligned with physical vertex IDs across deletions and history.
/// OBJ decimal input and transformed PLY retain source data across f32 conversion.
#[derive(Clone)]
pub(crate) struct MeshSource {
    pub transform: SourceTransform,
    pub diagonal_m: f64,
    pub anchor_source: [f64; 3],
    pub anchor_local: [f64; 3],
    pub obj: Option<crate::obj::Source>,
    pub ply_layout: Option<crate::ply::mesh_io::Layout>,
    pub positions: Option<[Column<f32>; 3]>,
    pub normals: Option<[Column<f32>; 3]>,
}

#[derive(Clone)]
pub struct Mesh {
    pub(crate) transition: Option<Arc<crate::selection::Transition>>,
    pub(crate) stamp: crate::selection::Stamp,
    pub(crate) source: Arc<MeshSource>,
    columns: MeshColumns,
    vertices: ActiveRows,
    faces: ActiveRows,
    materials: Option<Arc<MaterialLibrary>>,
    /// Immutable GLB image and sampling tables, invalidated on rebinding.
    pub(crate) glb_resources: Option<Arc<crate::glb::Resources>>,
    nodes: Option<Arc<MeshNodes>>,
    // Bit i protects the half-edge from corner i to (i + 1) % 3.
    marked: Option<Column<u32>>,
    // Repair-derived fan boundaries. These are internal topology barriers and
    // must not make an otherwise exportable mesh look like it has protected
    // user metadata.
    repair_marked: Option<Column<u32>>,
    // M0 OBJ can reuse normal IDs without transforming or hashing each row.
    pub(crate) normals_edited: bool,
}

impl Mesh {
    // Stable source/column/page order for verification. The transaction
    // layer uses the same enumeration with a set for unique page billing.
    fn extend_pages<'a>(&'a self, pages: &mut impl Extend<PageId<'a>>) {
        if let Some(obj) = &self.source.obj {
            obj.collect_pages(pages);
        }
        let c = &self.columns;
        for col in c
            .positions
            .iter()
            .chain(c.vertex_normals.iter().flatten())
            .chain(self.source.positions.iter().flatten())
            .chain(self.source.normals.iter().flatten())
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
        .chain(&c.vertex_rgb)
        .chain(&c.face_materials)
        .chain(&c.face_groups)
        .chain(&self.marked)
        .chain(&self.repair_marked)
        {
            pages.extend(col.page_ids());
        }
    }
}

impl Asset for Mesh {
    type Field = Field;

    fn collect_pages<'a>(&'a self, pages: &mut HashSet<PageId<'a>>) {
        self.extend_pages(pages);
    }

    fn verify_pages(&self) -> Result<(), StorageError> {
        Mesh::verify_pages(self)
    }
    fn active_rows(&self) -> &ActiveRows {
        self.vertices()
    }

    fn column(&self, field: Field) -> Option<&Column<f32>> {
        match field {
            Field::Position(axis) => Some(&self.columns.positions[axis as usize]),
            Field::LogScale(_) | Field::ShDc(_) | Field::OpacityLogit => None,
        }
    }

    fn apply(&mut self, field: Field, patch: PagePatch<f32>) {
        let Field::Position(axis) = field else {
            unreachable!()
        };
        patch.apply(&mut self.columns.positions[axis as usize]);
        self.stamp.edit();
    }
}

impl Mesh {
    pub(crate) fn stamp_revisions_for_quad(&self) -> (u64, u64) {
        self.stamp.revisions()
    }

    pub fn new(columns: MeshColumns) -> Result<Self, LayoutError> {
        let vertices = columns.positions[0].len();
        let corners = columns.corner_vertices.len();
        let faces = corners / 3;
        let vertex_count = row_count(vertices)?;
        row_count(corners)?;
        if !corners.is_multiple_of(3) {
            return Err(LayoutError::InvalidTriangle);
        }
        for v in columns.corner_vertices.values() {
            if v? >= vertex_count {
                return Err(LayoutError::InvalidTriangle);
            }
        }
        validate_lengths(&columns.positions, vertices)?;
        validate_lengths(columns.vertex_normals.iter().flatten(), vertices)?;
        if let Some(rgb) = &columns.vertex_rgb {
            if rgb.len() != vertices {
                return Err(LayoutError::LengthMismatch);
            }
            for color in rgb.values() {
                if color? > 0x00ff_ffff {
                    return Err(LayoutError::InvalidVertexColor);
                }
            }
        }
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
            transition: None,
            stamp: crate::selection::Stamp::new(),
            source: Arc::new(MeshSource {
                transform: SourceTransform::identity(),
                diagonal_m: 0.,
                anchor_source: [0.; 3],
                anchor_local: [0.; 3],
                obj: None,
                ply_layout: None,
                positions: None,
                normals: None,
            }),
            columns,
            vertices: ActiveRows::new(vertex_count),
            faces: ActiveRows::new(faces as u32),
            materials: None,
            glb_resources: None,
            nodes: None,
            marked: None,
            repair_marked: None,
            normals_edited: false,
        })
    }

    /// Verify all payloads (including masks and importer caches) before
    /// topology work. Mixed faults must be independent of page hash order.
    pub fn verify_pages(&self) -> Result<(), StorageError> {
        Self::verify_inputs(&[self])
    }
    pub(crate) fn verify_inputs(inputs: &[&Mesh]) -> Result<(), StorageError> {
        let mut pages = Vec::new();
        for mesh in inputs {
            mesh.extend_pages(&mut pages);
        }
        match pages
            .into_iter()
            .filter_map(|page| page.verify().err())
            .min_by_key(|e| (*e != StorageError::ColdCorrupt, e.code()))
        {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
    /// Positions are stored in canonical meters relative to this frame's origin shift.
    pub fn source_transform(&self) -> &SourceTransform {
        &self.source.transform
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

    pub fn vertex_normal(&self, vertex: u32) -> Result<Option<[f32; 3]>, StorageError> {
        self.vertices.require_active(vertex)?;
        self.columns
            .vertex_normals
            .as_ref()
            .map(|c| xyz(&self.vertices, c, vertex))
            .transpose()
    }

    pub fn vertex_rgb(&self, vertex: u32) -> Result<Option<[u8; 3]>, StorageError> {
        self.vertices.require_active(vertex)?;
        self.columns
            .vertex_rgb
            .as_ref()
            .map(|c| {
                let [r, g, b, _] = c.get(vertex as usize)?.to_le_bytes();
                Ok([r, g, b])
            })
            .transpose()
    }

    pub fn set_position(&mut self, vertex: u32, xyz: [f32; 3]) -> Result<(), StorageError> {
        set_components(&self.vertices, &mut self.columns.positions, vertex, xyz)?;
        self.stamp.edit();
        Ok(())
    }

    pub fn triangle(&self, face: u32) -> Result<[u32; 3], StorageError> {
        self.faces.require_active(face)?;
        let mut triangle = [0; 3];
        self.columns
            .corner_vertices
            .read(face as usize * 3, &mut triangle)?;
        Ok(triangle)
    }

    /// A physical corner is 3 * face + local slot in canonical winding.
    pub fn corner_vertex(&self, corner: u32) -> Result<u32, StorageError> {
        self.faces.require_active(corner / 3)?;
        self.columns.corner_vertices.get(corner as usize)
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

    /// Raw M0 column write (including non-finite test data). For a checked
    /// transaction use edited_corner, which validates the whole edit first.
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
        v.set(corner as usize, uv[1])?;
        self.stamp.edit();
        Ok(())
    }

    pub fn delete_face(&mut self, face: u32) -> Result<bool, StorageError> {
        let changed = self.faces.delete(face)?;
        if changed {
            self.stamp.topology_changed();
        }
        Ok(changed)
    }

    /// Keep live triangles valid without compacting or renumbering any rows.
    pub fn delete_vertex(&mut self, vertex: u32) -> Result<bool, StorageError> {
        if !self.vertices.delete(vertex)? {
            return Ok(false);
        }
        self.stamp.topology_changed();
        for (corner, index) in self.columns.corner_vertices.values().enumerate() {
            if index? == vertex && self.faces.is_active(corner as u32 / 3)? {
                self.faces.delete(corner as u32 / 3)?;
            }
        }
        Ok(true)
    }
}
