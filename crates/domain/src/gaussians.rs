use crate::Field;
use crate::{LayoutError, row_count, set_components, validate_lengths, xyz};
use energon_core::{
    ActiveRows, Column, PageId, StorageError,
    transaction::{Asset, PagePatch, SplatAsset},
};
use std::collections::HashSet;

/// Raw Gaussian parameters. No normalization, sigmoid or SH conversion occurs
/// in storage. DC is RGB. Rest columns are channel-major, then basis order.
#[derive(Clone, Default)]
pub struct GaussianColumns {
    pub centers: [Column<f32>; 3],
    pub log_scales: [Column<f32>; 3],
    pub rotations_wxyz: [Column<f32>; 4],
    pub opacity_logits: Column<f32>,
    pub sh_dc: [Column<f32>; 3],
    pub sh_rest: Vec<Column<f32>>,
}

#[derive(Clone)]
pub struct Gaussians {
    pub(crate) stamp: crate::selection::Stamp,
    columns: GaussianColumns,
    sh_degree: u8,
    active: ActiveRows,
}

impl Asset for Gaussians {
    type Field = Field;

    fn collect_pages<'a>(&'a self, pages: &mut HashSet<PageId<'a>>) {
        let c = &self.columns;
        for col in c
            .centers
            .iter()
            .chain(&c.log_scales)
            .chain(&c.rotations_wxyz)
            .chain(&c.sh_dc)
            .chain(&c.sh_rest)
            .chain([&c.opacity_logits])
        {
            pages.extend(col.page_ids());
        }
        pages.extend(self.active.words().page_ids());
    }

    fn active_rows(&self) -> &ActiveRows {
        self.active()
    }

    fn column(&self, field: Field) -> Option<&Column<f32>> {
        Some(match field {
            Field::Position(axis) => &self.columns.centers[axis as usize],
            Field::OpacityLogit => &self.columns.opacity_logits,
        })
    }

    fn apply(&mut self, field: Field, patch: PagePatch<f32>) {
        patch.apply(match field {
            Field::Position(axis) => &mut self.columns.centers[axis as usize],
            Field::OpacityLogit => &mut self.columns.opacity_logits,
        });
        self.stamp.edit();
    }
}

impl SplatAsset for Gaussians {
    fn apply_deletions(&mut self, patch: PagePatch<u32>) {
        self.active.apply_deletions(patch);
        self.stamp.topology_changed();
    }
}

impl Gaussians {
    pub fn new(sh_degree: u8, columns: GaussianColumns) -> Result<Self, LayoutError> {
        if sh_degree > 3 {
            return Err(LayoutError::InvalidShDegree);
        }
        let rest = 3 * ((usize::from(sh_degree) + 1).pow(2) - 1);
        if columns.sh_rest.len() != rest {
            return Err(LayoutError::InvalidShCount);
        }
        let n = columns.opacity_logits.len();
        validate_lengths(
            columns
                .centers
                .iter()
                .chain(&columns.log_scales)
                .chain(&columns.rotations_wxyz)
                .chain(&columns.sh_dc)
                .chain(&columns.sh_rest),
            n,
        )?;
        Ok(Self {
            stamp: crate::selection::Stamp::new(),
            columns,
            sh_degree,
            active: ActiveRows::new(row_count(n)?),
        })
    }

    /// Physical rows, including tombstones. Upload with active().words().
    pub fn columns(&self) -> &GaussianColumns {
        &self.columns
    }
    pub fn sh_degree(&self) -> u8 {
        self.sh_degree
    }
    pub fn active(&self) -> &ActiveRows {
        &self.active
    }

    pub fn active_count(&self) -> usize {
        self.active
            .words()
            .chunks()
            .flatten()
            .map(|&w| w.count_ones() as usize)
            .sum()
    }

    pub fn center(&self, row: u32) -> Result<[f32; 3], StorageError> {
        xyz(&self.active, &self.columns.centers, row)
    }

    pub fn log_scale(&self, row: u32) -> Result<[f32; 3], StorageError> {
        xyz(&self.active, &self.columns.log_scales, row)
    }

    pub fn rotation_wxyz(&self, row: u32) -> Result<[f32; 4], StorageError> {
        self.active.require_active(row)?;
        let row = row as usize;
        Ok([
            self.columns.rotations_wxyz[0].get(row)?,
            self.columns.rotations_wxyz[1].get(row)?,
            self.columns.rotations_wxyz[2].get(row)?,
            self.columns.rotations_wxyz[3].get(row)?,
        ])
    }

    pub fn opacity_logit(&self, row: u32) -> Result<f32, StorageError> {
        self.active.require_active(row)?;
        self.columns.opacity_logits.get(row as usize)
    }

    pub fn sh_dc(&self, row: u32) -> Result<[f32; 3], StorageError> {
        xyz(&self.active, &self.columns.sh_dc, row)
    }

    pub fn sh_rest(&self, row: u32, component: usize) -> Result<f32, StorageError> {
        self.active.require_active(row)?;
        self.columns
            .sh_rest
            .get(component)
            .ok_or(StorageError::OutOfBounds)?
            .get(row as usize)
    }

    pub fn set_center(&mut self, row: u32, center: [f32; 3]) -> Result<(), StorageError> {
        set_components(&self.active, &mut self.columns.centers, row, center)?;
        self.stamp.edit();
        Ok(())
    }

    pub fn set_log_scale(&mut self, row: u32, scale: [f32; 3]) -> Result<(), StorageError> {
        set_components(&self.active, &mut self.columns.log_scales, row, scale)?;
        self.stamp.edit();
        Ok(())
    }

    pub fn set_rotation_wxyz(&mut self, row: u32, rotation: [f32; 4]) -> Result<(), StorageError> {
        set_components(
            &self.active,
            &mut self.columns.rotations_wxyz,
            row,
            rotation,
        )?;
        self.stamp.edit();
        Ok(())
    }

    pub fn set_opacity_logit(&mut self, row: u32, logit: f32) -> Result<(), StorageError> {
        self.active.require_active(row)?;
        self.columns.opacity_logits.set(row as usize, logit)?;
        self.stamp.edit();
        Ok(())
    }

    pub fn set_sh_dc(&mut self, row: u32, dc: [f32; 3]) -> Result<(), StorageError> {
        set_components(&self.active, &mut self.columns.sh_dc, row, dc)?;
        self.stamp.edit();
        Ok(())
    }

    pub fn set_sh_rest(
        &mut self,
        row: u32,
        component: usize,
        value: f32,
    ) -> Result<(), StorageError> {
        self.active.require_active(row)?;
        self.columns
            .sh_rest
            .get_mut(component)
            .ok_or(StorageError::OutOfBounds)?
            .set(row as usize, value)?;
        self.stamp.edit();
        Ok(())
    }

    pub fn delete(&mut self, row: u32) -> Result<bool, StorageError> {
        let changed = self.active.delete(row)?;
        if changed {
            self.stamp.topology_changed();
        }
        Ok(changed)
    }
}
