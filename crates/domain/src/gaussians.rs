use crate::Field;
use crate::{LayoutError, row_count, set_components, validate_lengths, xyz};
use energon_core::{
    ActiveRows, Column, PageId, StorageError,
    coord::SourceTransform,
    transaction::{Asset, PagePatch, SplatAsset},
};
use std::{collections::HashSet, sync::Arc};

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

/// The shifted f32 edit columns alone cannot distinguish a point on a box
/// face from a nearby point outside it. Keep the original f32 PLY samples
/// for transformed imports, sharing the immutable pages across snapshots.
pub(crate) struct ImportedCenters {
    pub source: [Column<f32>; 3],
    pub transform: SourceTransform,
}

impl ImportedCenters {
    fn source_point(&self, row: usize) -> Result<[f64; 3], StorageError> {
        let [x, y, z] = &self.source;
        Ok([x.get(row)?, y.get(row)?, z.get(row)?].map(f64::from))
    }

    // Compare each component to its import-time rounding. This also handles
    // single-axis edits made through transaction page patches.
    fn resolve(&self, source: [f64; 3], local: [f32; 3]) -> ([f64; 3], [f64; 3], bool) {
        let mut point = self.transform.source_to_canonical().mul_point3(source);
        let origin = self.transform.origin_shift();
        let mut shift = [0.; 3];
        let mut edited = false;
        for i in 0..3 {
            if (point[i] - origin[i]) as f32 != local[i] {
                point[i] = f64::from(local[i]);
                shift[i] = origin[i];
                edited = true;
            }
        }
        (point, shift, edited)
    }

    pub fn export_point(&self, row: usize, local: [f32; 3]) -> Result<[f64; 3], StorageError> {
        let source = self.source_point(row)?;
        let (point, shift, edited) = self.resolve(source, local);
        if !edited {
            return Ok(source);
        }
        Ok(self
            .transform
            .canonical_to_source()
            .mul_point3(std::array::from_fn(|i| point[i] + shift[i])))
    }
}

#[derive(Clone)]
pub struct Gaussians {
    pub(crate) family: u64,
    pub(crate) stamp: crate::selection::Stamp,
    // Unlike selection stamps, this identity survives edits and tombstones.
    pub(crate) import: Option<Arc<crate::gaussian_ply::GaussianImport>>,
    // Keep the spatial frame when a PLY document enters a scene or snapshot.
    pub(crate) origin_shift: Option<[f64; 3]>,
    pub(crate) imported_centers: Option<Arc<ImportedCenters>>,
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
        if let Some(imported) = &self.imported_centers {
            for axis in &imported.source {
                pages.extend(axis.page_ids());
            }
        }
        pages.extend(self.active.words().page_ids());
    }

    fn active_rows(&self) -> &ActiveRows {
        self.active()
    }

    fn column(&self, field: Field) -> Option<&Column<f32>> {
        Some(match field {
            Field::Position(axis) => &self.columns.centers[axis as usize],
            Field::LogScale(axis) => &self.columns.log_scales[axis as usize],
            Field::ShDc(axis) => &self.columns.sh_dc[axis as usize],
            Field::OpacityLogit => &self.columns.opacity_logits,
        })
    }

    fn apply(&mut self, field: Field, patch: PagePatch<f32>) {
        patch.apply(match field {
            Field::Position(axis) => &mut self.columns.centers[axis as usize],
            Field::LogScale(axis) => &mut self.columns.log_scales[axis as usize],
            Field::ShDc(axis) => &mut self.columns.sh_dc[axis as usize],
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
    /// Construct canonical, unshifted data in world metres.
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
        let stamp = crate::selection::Stamp::new();
        Ok(Self {
            family: stamp.revisions().0,
            stamp,
            import: None,
            origin_shift: Some([0.; 3]),
            imported_centers: None,
            columns,
            sh_degree,
            active: ActiveRows::new(row_count(n)?),
        })
    }

    /// Physical rows, including tombstones. Upload with active().words().
    pub fn columns(&self) -> &GaussianColumns {
        &self.columns
    }

    /// Detached deformation drafts only. Empty groups retain their shared pages.
    pub(crate) fn write_geometry_page(
        &mut self,
        start: usize,
        centers: &[Vec<f32>],
        scales: &[Vec<f32>],
        rotations: &[Vec<f32>],
    ) -> Result<(), StorageError> {
        let c = &mut self.columns;
        for (column, values) in c
            .centers
            .iter_mut()
            .zip(centers)
            .chain(c.log_scales.iter_mut().zip(scales))
            .chain(c.rotations_wxyz.iter_mut().zip(rotations))
        {
            column.write(start, values)?;
        }
        self.stamp.edit();
        Ok(())
    }
    pub fn sh_degree(&self) -> u8 {
        self.sh_degree
    }
    pub fn active(&self) -> &ActiveRows {
        &self.active
    }

    /// Offset for the local f32 edit columns in world metres. Unresolved
    /// source coordinates from an import-only load have no world origin.
    pub fn origin_shift(&self) -> Option<[f64; 3]> {
        self.origin_shift
    }

    /// Return (point, offset) for an active row. Require [`Self::origin_shift`]
    /// to be present before interpreting their sum as world metres. Unresolved
    /// imports return raw coordinates and a zero offset.
    ///
    /// Unedited axes retain their source transform before local f32 rounding.
    /// Edited axes keep the local component separate from its origin so a
    /// camera or predicate can cancel the offset before adding small values.
    pub fn world_parts(&self, row: u32) -> Result<([f64; 3], [f64; 3]), StorageError> {
        let local = self.center(row)?;
        if let Some(imported) = &self.imported_centers {
            let source = imported.source_point(row as usize)?;
            let (point, shift, _) = imported.resolve(source, local);
            Ok((point, shift))
        } else {
            Ok((local.map(f64::from), self.origin_shift.unwrap_or_default()))
        }
    }

    /// Retain live centres in the closed world-space box in metres. Gaussian
    /// extent does not affect membership. Only the active mask changes, once
    /// the entire input is valid. A no-op preserves frozen selections.
    /// Returns the number removed.
    pub fn crop_world_box(
        &mut self,
        min_m: [f64; 3],
        max_m: [f64; 3],
    ) -> Result<usize, crate::selection::SelectionError> {
        use crate::selection::{SelectionError, closed_box};

        self.origin_shift.ok_or(SelectionError::MissingAttribute)?;
        let contains = closed_box(min_m, max_m)?;
        let mut active = self.active.clone();
        let mut removed = 0;
        for row in self.active.iter()? {
            let (p, shift) = self.world_parts(row)?;
            if !p.into_iter().all(f64::is_finite) {
                return Err(SelectionError::InvalidValue);
            }
            if !contains(p, shift) {
                active.delete(row)?;
                removed += 1;
            }
        }
        if removed != 0 {
            self.active = active;
            self.stamp.topology_changed();
        }
        Ok(removed)
    }

    /// Explicit opt-in 3σ soft clipping. The default G02 behavior remains
    /// [`Self::crop_world_box`]. This helper performs a read-only preview and
    /// atomically applies the validated plan.
    pub fn soft_clip_world_box(
        &mut self,
        params: crate::soft_clip::SoftClipParams,
    ) -> Result<crate::soft_clip::SoftClipReport, crate::soft_clip::SoftClipError> {
        let plan = crate::soft_clip::SoftClipPlan::preview(self, params)?;
        plan.apply(self)
    }

    /// Build an explicit soft-clip plan without changing this asset.
    pub fn soft_clip_preview(
        &self,
        params: crate::soft_clip::SoftClipParams,
    ) -> Result<crate::soft_clip::SoftClipPlan, crate::soft_clip::SoftClipError> {
        crate::soft_clip::SoftClipPlan::preview(self, params)
    }

    pub fn active_count(&self) -> Result<usize, StorageError> {
        self.active.count()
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

    /// For private COW drafts only. Discard the draft on any write error.
    pub(crate) fn write_sh_page(
        &mut self,
        start: usize,
        planes: &[Vec<f32>],
    ) -> Result<(), StorageError> {
        if planes.len() != self.columns.sh_rest.len() {
            return Err(StorageError::OutOfBounds);
        }
        for (column, values) in self.columns.sh_rest.iter_mut().zip(planes) {
            column.write(start, values)?;
        }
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
