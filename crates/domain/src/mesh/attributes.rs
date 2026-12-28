//! Small immutable import tables travel with the mesh. Face IDs and edited
//! attributes live in the ordinary paged columns, including in old snapshots.
use super::Mesh;
use crate::{CANONICAL_UNIT, CANONICAL_UP, Fault, Mat4, SourceTransform, coord::normalize3};
use energon_core::{Column, StorageError};
use std::sync::Arc;

/// Unassigned face in a bound library. M0 without a library still treats
/// every supplied u32 (including MAX) as an opaque partition label.
pub const NO_MATERIAL: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureRef {
    pub texture: u32,
    pub uv_set: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Material {
    pub name: Option<String>,
    pub base_color: Option<TextureRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaterialLibrary {
    /// Opaque resource identifiers. No I/O or implicit path resolution.
    pub textures: Vec<String>,
    pub materials: Vec<Material>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeshNode {
    pub name: Option<String>,
    pub parent: Option<u32>,
    /// Column-major, local to parent. Roots map into canonical metres.
    pub local: Mat4,
}

/// One mesh instance. Parent IDs are indices, independent of name and order.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshNodes {
    pub nodes: Vec<MeshNode>,
    pub mesh_node: u32,
}

impl MeshNodes {
    /// Validate the entire forest, including disconnected roots. Walk each
    /// parent chain iteratively so deeply nested inputs cannot overflow the stack.
    pub fn source_transform(&self) -> Result<SourceTransform, Fault> {
        let mut world = vec![None; self.nodes.len()];
        let mut visiting = vec![false; self.nodes.len()];
        let mut path = Vec::new();
        for start in 0..self.nodes.len() {
            let mut next = Some(start);
            let mut transform = Mat4::IDENTITY;
            while let Some(i) = next {
                let node = self.nodes.get(i).ok_or(Fault::InvalidField)?;
                if let Some(t) = world[i] {
                    transform = t;
                    break;
                }
                if visiting[i]
                    || !node.local.is_affine(0.)
                    || node.local.try_inverse_affine().is_err()
                {
                    return Err(Fault::InvalidField);
                }
                visiting[i] = true;
                path.push(i);
                next = node.parent.map(|id| id as usize);
            }
            while let Some(i) = path.pop() {
                transform = transform.mul_mat(&self.nodes[i].local);
                transform
                    .try_inverse_affine()
                    .map_err(|_| Fault::InvalidField)?;
                world[i] = Some(transform);
            }
        }
        let matrix = world
            .get(self.mesh_node as usize)
            .copied()
            .flatten()
            .ok_or(Fault::InvalidField)?;
        SourceTransform::from_matrix(matrix, CANONICAL_UNIT, CANONICAL_UP)
            .map_err(|_| Fault::InvalidField)
    }
}

impl Mesh {
    /// Bind after decoding with nodes.source_transform(). Geometry is already
    /// canonical. The importer's precision shift is not a node translation.
    pub fn bind_nodes(&mut self, nodes: MeshNodes) -> Result<(), Fault> {
        let expected = nodes
            .source_transform()?
            .with_origin_shift(self.source_transform().origin_shift())
            .map_err(|_| Fault::InvalidField)?;
        if self.source_transform() != &expected {
            return Err(Fault::InvalidField);
        }
        self.nodes = Some(Arc::new(nodes));
        self.stamp.edit();
        Ok(())
    }

    pub fn nodes(&self) -> Option<&MeshNodes> {
        self.nodes.as_deref()
    }

    /// Explicitly separate a source-frame geometry payload from its required
    /// external node table. Bare OBJ/PLY writers refuse attached nodes.
    pub fn split_nodes(mut self) -> Option<(Self, Arc<MeshNodes>)> {
        let nodes = self.nodes.take()?;
        self.stamp.edit();
        Some((self, nodes))
    }

    /// Replace the table and physical face assignments as one validated unit.
    /// Tombstones are included to keep IDs aligned with the column layout.
    pub fn bind_materials(
        &mut self,
        library: MaterialLibrary,
        ids: Column<u32>,
    ) -> Result<(), Fault> {
        if ids.len() != self.columns.corner_vertices.len() / 3
            || library.materials.len() > u32::MAX as usize
            || library.textures.len() > u32::MAX as usize
            || library
                .textures
                .iter()
                .any(|s| s.trim().is_empty() || s.contains('\0'))
            || library
                .materials
                .iter()
                .filter_map(|m| m.base_color)
                .any(|r| {
                    r.texture as usize >= library.textures.len()
                        || r.uv_set >= self.columns.uv_sets.len()
                })
            || ids
                .chunks()
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .flatten()
                .any(|id| id != NO_MATERIAL && id as usize >= library.materials.len())
        {
            return Err(Fault::InvalidField);
        }
        self.columns.face_materials = Some(ids);
        self.glb_resources = None;
        self.materials = Some(Arc::new(library));
        self.stamp.edit();
        Ok(())
    }

    pub fn materials(&self) -> Option<&MaterialLibrary> {
        self.materials.as_deref()
    }

    /// Embedded image payloads in glTF image index order.
    pub fn texture_bytes(&self) -> Option<&[Vec<u8>]> {
        self.glb_resources.as_ref().map(|r| r.images.as_slice())
    }

    pub fn face_material(&self, face: u32) -> Result<Option<u32>, StorageError> {
        self.faces.require_active(face)?;
        let id = self
            .columns
            .face_materials
            .as_ref()
            .map(|c| c.get(face as usize))
            .transpose()?;
        Ok(id.filter(|&i| self.materials.is_none() || i != NO_MATERIAL))
    }

    pub fn set_face_material(&mut self, face: u32, id: Option<u32>) -> Result<(), Fault> {
        self.faces.require_active(face)?;
        let table = self.materials().ok_or(Fault::InvalidField)?;
        if id.is_some_and(|i| i as usize >= table.materials.len()) {
            return Err(Fault::InvalidField);
        }
        let Some(column) = self.columns.face_materials.as_mut() else {
            return Err(Fault::InvalidField);
        };
        column.set(face as usize, id.unwrap_or(NO_MATERIAL))?;
        self.stamp.edit();
        Ok(())
    }

    pub(crate) fn has_protected_metadata(&self) -> bool {
        self.nodes.is_some() || self.materials.is_some() || self.marked.is_some()
    }

    pub fn set_corner_normal(&mut self, corner: u32, value: [f32; 3]) -> Result<(), Fault> {
        self.faces.require_active(corner / 3)?;
        let unit = normalize3(value.map(f64::from)).map_err(|_| Fault::InvalidField)?;
        let cols = self
            .columns
            .corner_normals
            .as_mut()
            .ok_or(Fault::InvalidField)?;
        for (col, n) in cols.iter_mut().zip(unit) {
            col.set(corner as usize, n as f32)?;
        }
        self.normals_edited = true;
        self.stamp.edit();
        Ok(())
    }

    /// Checked copy-on-write replacement for Editor::edit_mesh. None means
    /// no effective change. Never change a shared importer table in place.
    pub fn edited_corner(
        &self,
        corner: u32,
        uv: Option<(usize, [f32; 2])>,
        normal: Option<[f32; 3]>,
    ) -> Result<(Option<Self>, ()), Fault> {
        self.faces.require_active(corner / 3)?;
        let mut next = self.clone();
        let mut changed = false;
        if let Some((set, xy)) = uv {
            if !xy.into_iter().all(f32::is_finite) {
                return Err(Fault::InvalidField);
            }
            if self.corner_uv(set, corner)? != xy {
                next.set_corner_uv(set, corner, xy)?;
                changed = true;
            }
        }
        if let Some(n) = normal {
            next.set_corner_normal(corner, n)?;
            changed |= next.corner_normal(corner)? != self.corner_normal(corner)?;
        }
        Ok((changed.then_some(next), ()))
    }
}

// Only the bundle codec may separate the material data for the bare OBJ
// writer. Keep the other guards (nodes and explicit seams) intact.
impl Mesh {
    pub(crate) fn obj_geometry(&self) -> Self {
        let mut geometry = self.clone();
        geometry.materials = None;
        geometry.columns.face_materials = None;
        geometry
    }

    pub(crate) fn material_table(&self) -> Option<&Arc<MaterialLibrary>> {
        self.materials.as_ref()
    }
}
