//! Typed CPU storage. Renderers borrow a SceneSnapshot at the requested
//! revision and upload Column::chunks together with the domain's active mask.

mod gaussians;
mod mesh;

use energon_core::{ActiveRows, Column, ObjectTable, Snapshot, StorageError};

pub use energon_core::Object;
pub use gaussians::{GaussianColumns, Gaussians};
pub use mesh::{Mesh, MeshColumns};

pub type Scene = ObjectTable<Mesh, Gaussians>;
pub type SceneSnapshot = Snapshot<Scene>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutError {
    TooManyRows,
    LengthMismatch,
    InvalidTriangle,
    InvalidShDegree,
    InvalidShCount,
}

fn row_count(len: usize) -> Result<u32, LayoutError> {
    len.try_into().map_err(|_| LayoutError::TooManyRows)
}

fn validate_lengths<'a>(
    columns: impl IntoIterator<Item = &'a Column<f32>>,
    len: usize,
) -> Result<(), LayoutError> {
    if columns.into_iter().any(|c| c.len() != len) {
        return Err(LayoutError::LengthMismatch);
    }
    Ok(())
}

// Constructors check that every component covers exactly the same rows.
fn set_components<const N: usize>(
    active: &ActiveRows,
    columns: &mut [Column<f32>; N],
    row: u32,
    values: [f32; N],
) -> Result<(), StorageError> {
    active.require_active(row)?;
    for (column, value) in columns.iter_mut().zip(values) {
        column.set(row as usize, value)?;
    }
    Ok(())
}

fn xyz(
    active: &ActiveRows,
    columns: &[Column<f32>; 3],
    row: u32,
) -> Result<[f32; 3], StorageError> {
    active.require_active(row)?;
    let row = row as usize;
    Ok([
        columns[0].get(row)?,
        columns[1].get(row)?,
        columns[2].get(row)?,
    ])
}

/// Compact interleaved input used by the standalone startup probes.
pub type DisplaySnapshot<'a> = Snapshot<DisplayColumns<'a>>;

#[derive(Default)]
pub struct DisplayColumns<'a> {
    pub mesh_positions: &'a [[f32; 3]],
    pub gs_centers: &'a [[f32; 3]],
}

impl DisplayColumns<'_> {
    pub fn counts(&self) -> (usize, usize) {
        (self.mesh_positions.len(), self.gs_centers.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_mesh_and_gaussians_separately() {
        let columns = DisplayColumns {
            mesh_positions: &[[0.0; 3]; 3],
            gs_centers: &[[1.0; 3]],
        };
        assert_eq!(columns.counts(), (3, 1));
    }
}
