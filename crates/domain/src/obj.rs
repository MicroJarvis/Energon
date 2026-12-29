//! Static triangle OBJ in a caller-specified source frame. Only the explicit
//! bundle API opens material and texture files. Numeric source tables and corner references
//! travel with Mesh through snapshots, edits and tombstone deletion.
pub(crate) mod bundle;
pub use bundle::{ObjBundle, read_obj_bundle, read_obj_bundle_with_files};
mod decimal;
mod geometry;
mod read;
mod write;

// Physical bytes including the terminator, if present.
const MAX_LINE: usize = 1024 * 1024;

pub use read::{read_mesh_obj_bytes, read_mesh_obj_reader};
pub use write::{write_mesh_obj_bytes, write_mesh_obj_writer};

use crate::{ContractError, Mesh};
use energon_core::{Column, PageId, StorageError};
use std::{fmt, io, sync::Arc};

/// Input line numbers are one-based. Face, corner and attribute rows are
/// zero-based. Index errors retain the signed OBJ index and that table's
/// length at the face, even for relative references.
#[derive(Debug, PartialEq)]
pub enum ObjProblem {
    Contract(ContractError),
    Index {
        table: &'static str,
        corner: usize,
        error: ContractError,
    },
    MalformedCorner {
        corner: usize,
        token: String,
    },
    InconsistentAttributes {
        corner: usize,
    },
    Material {
        directive: &'static str,
        reference: String,
    },
    UnsupportedDirective(String),
    InvalidRecord(&'static str),
    Missing(&'static str),
    Precision(&'static str),
}

#[derive(Debug)]
pub enum MeshObjError {
    Storage(energon_core::StorageError),
    Input {
        line: usize,
        problem: ObjProblem,
    },
    Io(io::Error),
    Export {
        field: &'static str,
        row: usize,
        detail: &'static str,
    },
    Unsupported(&'static str),
}

impl From<io::Error> for MeshObjError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl fmt::Display for MeshObjError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input { line, problem } => write!(f, "OBJ line {line}: {problem:?}"),
            Self::Storage(e) => write!(f, "storage: {e:?}"),
            Self::Io(e) => e.fmt(f),
            Self::Export { field, row, detail } => write!(f, "OBJ {field} row {row}: {detail}"),
            Self::Unsupported(detail) => write!(f, "unsupported OBJ: {detail}"),
        }
    }
}

impl std::error::Error for MeshObjError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Input {
                problem: ObjProblem::Contract(e) | ObjProblem::Index { error: e, .. },
                ..
            } => Some(e),
            _ => None,
        }
    }
}

type Result<T> = std::result::Result<T, MeshObjError>;

pub(crate) fn value_key<const N: usize>(value: [f32; N]) -> [u32; N] {
    value.map(|v| if v == 0. { 0 } else { v.to_bits() })
}

/// Active names at a face. Empty groups means no group. Multiple group
/// names share a declaration and can be enumerated with split_whitespace.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct ObjNames {
    pub object: Option<Arc<str>>,
    pub groups: Arc<str>,
    pub smoothing: Option<Arc<str>>,
}

impl Mesh {
    /// Resolve the face_groups ID to its OBJ object, groups and smoothing state.
    pub fn obj_names(&self, face: u32) -> std::result::Result<Option<&ObjNames>, StorageError> {
        self.faces().require_active(face)?;
        let Some(obj) = &self.source.obj else {
            return Ok(None);
        };
        let id = self
            .columns()
            .face_groups
            .as_ref()
            .expect("OBJ name IDs")
            .get(face as usize)?;
        Ok(Some(&obj.names[id as usize].state))
    }

    pub fn corner_normal(
        &self,
        corner: u32,
    ) -> std::result::Result<Option<[f32; 3]>, StorageError> {
        self.faces().require_active(corner / 3)?;
        let Some([x, y, z]) = &self.columns().corner_normals else {
            return Ok(None);
        };
        let i = corner as usize;
        Ok(Some([x.get(i)?, y.get(i)?, z.get(i)?]))
    }

    /// Original zero-based (vt, vn) IDs in canonical corner order. Equal
    /// values can still denote separate islands. Edits leave this source
    /// mapping intact and may split shared vt and vn rows on export.
    pub fn obj_corner_indices(
        &self,
        corner: u32,
    ) -> std::result::Result<(Option<u32>, Option<u32>), StorageError> {
        self.faces().require_active(corner / 3)?;
        let Some(obj) = &self.source.obj else {
            return Ok((None, None));
        };
        obj.corner(corner as usize)
    }
}

// Keep original binary64 rows in pairs of B1 32-bit columns. This preserves
// decimal OBJ precision without bypassing the transaction data-page budget.
#[derive(Clone)]
struct Exact<const N: usize> {
    axes: [[Column<u32>; 2]; N],
}

impl<const N: usize> Default for Exact<N> {
    fn default() -> Self {
        Self {
            axes: std::array::from_fn(|_| Default::default()),
        }
    }
}

impl<const N: usize> Exact<N> {
    fn len(&self) -> usize {
        self.axes[0][0].len()
    }
    fn push(&mut self, values: [f64; N]) -> std::result::Result<(), StorageError> {
        for ([lo, hi], v) in self.axes.iter_mut().zip(values) {
            let bits = v.to_bits();
            lo.extend_from_slice(&[bits as u32])?;
            hi.extend_from_slice(&[(bits >> 32) as u32])?;
        }
        Ok(())
    }
    fn get(&self, row: usize) -> std::result::Result<[f64; N], StorageError> {
        let mut values = [0.; N];
        for (value, [lo, hi]) in values.iter_mut().zip(&self.axes) {
            *value = f64::from_bits(u64::from(lo.get(row)?) | (u64::from(hi.get(row)?) << 32));
        }
        Ok(values)
    }
}

// Remember which declaration started each scope, even if a new
// object has the same name or a group is explicitly reset.
#[derive(Clone, Default)]
struct Scope {
    declaration: Option<(&'static str, Arc<str>)>,
    state: ObjNames,
}

#[derive(Clone, Default)]
pub(crate) struct Source {
    // A zero shift lets each new import choose its own live anchor.
    automatic_shift: bool,
    positions: Exact<3>,
    // Mask of axes whose original spelling was not certified exact. A
    // rounded value may itself have an exact shortest spelling on export.
    inexact: Option<Column<u32>>,
    uv: Exact<2>,
    normals: Exact<3>,
    vt: Option<Column<u32>>,
    vn: Option<Column<u32>>,
    names: Vec<Scope>,
}

impl Source {
    pub(crate) fn collect_pages<'a>(&'a self, pages: &mut impl Extend<PageId<'a>>) {
        for column in self
            .positions
            .axes
            .iter()
            .chain(&self.uv.axes)
            .chain(&self.normals.axes)
            .flatten()
            .chain(&self.inexact)
            .chain(&self.vt)
            .chain(&self.vn)
        {
            pages.extend(column.page_ids());
        }
    }
}

// Topology edits retain original decimal tables and name declarations.
// Only the live corner references are rebuilt in the new face order.
impl Source {
    pub(crate) fn corner_columns_mut(&mut self) -> impl Iterator<Item = &mut Column<u32>> {
        self.vt.iter_mut().chain(&mut self.vn)
    }

    pub(crate) fn corner(
        &self,
        row: usize,
    ) -> std::result::Result<(Option<u32>, Option<u32>), StorageError> {
        let read = |c: &Column<u32>| c.get(row);
        Ok((
            self.vt.as_ref().map(read).transpose()?,
            self.vn.as_ref().map(read).transpose()?,
        ))
    }

    // A collapsed smooth fan uses one surviving pair of source IDs.
    pub(crate) fn set_corner_refs(
        &mut self,
        corner: usize,
        (uv, normal): (Option<u32>, Option<u32>),
    ) -> std::result::Result<(), StorageError> {
        for (ids, value) in [(&mut self.vt, uv), (&mut self.vn, normal)] {
            if let Some(ids) = ids {
                ids.set(corner, value.ok_or(StorageError::OutOfBounds)?)?;
            }
        }
        Ok(())
    }

    pub(crate) fn reset_corners(&mut self) {
        for ids in self.corner_columns_mut() {
            *ids = Column::default();
        }
    }

    pub(crate) fn append_position(
        &mut self,
        point: [f64; 3],
    ) -> std::result::Result<(), StorageError> {
        self.positions.push(point)?;
        if let Some(bits) = &mut self.inexact {
            bits.extend_from_slice(&[0])?;
        }
        Ok(())
    }

    pub(crate) fn append_uv(&mut self, value: [f32; 2]) -> std::result::Result<u32, crate::Fault> {
        let id = crate::row_count(self.uv.len() + 1).map_err(|_| crate::Fault::ResourceLimit)? - 1;
        self.uv.push(value.map(f64::from))?;
        Ok(id)
    }

    pub(crate) fn append_normal(
        &mut self,
        value: [f64; 3],
    ) -> std::result::Result<u32, crate::Fault> {
        let id =
            crate::row_count(self.normals.len() + 1).map_err(|_| crate::Fault::ResourceLimit)? - 1;
        self.normals.push(value)?;
        Ok(id)
    }

    pub(crate) fn append_corner(
        &mut self,
        refs: (Option<u32>, Option<u32>),
    ) -> std::result::Result<(), StorageError> {
        for (col, id) in [(&mut self.vt, refs.0), (&mut self.vn, refs.1)] {
            if let Some(col) = col {
                col.extend_from_slice(&[id.ok_or(StorageError::OutOfBounds)?])?;
            }
        }
        Ok(())
    }
}

impl From<energon_core::StorageError> for MeshObjError {
    fn from(error: energon_core::StorageError) -> Self {
        Self::Storage(error)
    }
}
