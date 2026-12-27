//! Deterministic G01 Gaussian floater detection and transactional deletion.
//!
//! The detector uses only active Gaussian attributes and an optional frozen
//! protection selection.  A spatial hash provides a bounded-neighborhood
//! density estimate, so the scan stays linear in the number of active rows.
//! Preview results retain the exact ordered member set and object binding.

use crate::selection::{FrozenSelection, SelectionError, SelectionError::*, SelectionIndex};
use crate::{Gaussians, QUATERNION_MIN_NORM, SceneStore, sigmoid};
use energon_core::transaction::{Failure, Fault, Options, Outcome, Step};
use energon_core::{Handle, Object, selection::Domain};
use std::collections::{HashMap, HashSet};

const SAMPLE_LIMIT: usize = 8192;
const DEFAULT_ALPHA_CUTOFF: f64 = 0.005;
const DEFAULT_SOR_LAMBDA: f64 = 2.5;
const DEFAULT_MIN_NEIGHBORS: usize = 2;
const DEFAULT_RADIUS_SCALE: f64 = 2.0;

/// Configuration for deterministic G01 cleanup.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloaterCleanupConfig {
    /// Maximum fraction of active rows that one cleanup may delete.
    pub max_delete_ratio: f64,
    /// Stage-A actual-alpha cutoff.
    pub alpha_cutoff: f64,
    /// SOR multiplier applied to the sampled nearest-neighbor distribution.
    pub sor_lambda: f64,
    /// Minimum number of neighbors in the local density radius.
    pub min_neighbors: usize,
    /// Local density radius as a multiple of the derived voxel edge.
    pub radius_scale: f64,
}

impl Default for FloaterCleanupConfig {
    fn default() -> Self {
        Self {
            max_delete_ratio: 0.05,
            alpha_cutoff: DEFAULT_ALPHA_CUTOFF,
            sor_lambda: DEFAULT_SOR_LAMBDA,
            min_neighbors: DEFAULT_MIN_NEIGHBORS,
            radius_scale: DEFAULT_RADIUS_SCALE,
        }
    }
}

impl FloaterCleanupConfig {
    fn validate(self) -> Result<Self, FloaterError> {
        if !self.max_delete_ratio.is_finite()
            || !(0.0..=1.0).contains(&self.max_delete_ratio)
            || !self.alpha_cutoff.is_finite()
            || !(0.0..=1.0).contains(&self.alpha_cutoff)
            || !self.sor_lambda.is_finite()
            || self.sor_lambda < 0.0
            || self.min_neighbors == 0
            || !self.radius_scale.is_finite()
            || self.radius_scale <= 0.0
        {
            return Err(FloaterError::InvalidConfig);
        }
        Ok(self)
    }
}

/// Classification used by the preview diagnostics.  `DimCanopy` is dense,
/// low-alpha material and is intentionally retained by the spatial stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloaterRowClass {
    Dense,
    DimCanopy,
    SpatialOutlier,
    HardAnomaly,
    Protected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FloaterStatistics {
    pub active_rows: usize,
    pub hard_anomalies: usize,
    pub spatial_outliers: usize,
    pub dim_canopy_retained: usize,
    pub protected_rows: usize,
    pub candidates: usize,
}

/// A read-only, frozen cleanup result.  The embedded selection is the only
/// deletion source used by [`commit_floating_cleanup`].
#[derive(Debug, Clone)]
pub struct FloaterPreview {
    selection: FrozenSelection,
    source_scene_rev: u64,
    config: FloaterCleanupConfig,
    stats: FloaterStatistics,
}

impl FloaterPreview {
    pub fn selection(&self) -> &FrozenSelection {
        &self.selection
    }

    pub fn members(&self) -> impl Iterator<Item = u32> + '_ {
        self.selection.members().iter()
    }

    pub fn count(&self) -> usize {
        self.selection.members().len()
    }

    pub fn source_scene_rev(&self) -> u64 {
        self.source_scene_rev
    }

    pub fn config(&self) -> FloaterCleanupConfig {
        self.config
    }

    pub fn statistics(&self) -> FloaterStatistics {
        self.stats
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct FloaterCommit {
    pub deleted: Vec<u32>,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloaterError {
    InvalidConfig,
    InvalidValue,
    DeleteLimitExceeded { candidates: usize, active: usize },
    EmptySelection,
    StalePreview,
    Selection(SelectionError),
    Transaction(Failure),
}

impl From<SelectionError> for FloaterError {
    fn from(error: SelectionError) -> Self {
        Self::Selection(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Cell([i64; 3]);

#[derive(Debug, Clone, Copy)]
struct Point {
    xyz: [f64; 3],
    cell: Cell,
}

/// Produce a frozen G01 candidate set.  The caller must pass the Gaussian
/// object from the same root used to construct `index`.  The index binding and
/// any protection selection are checked before the candidate set is frozen.
pub fn preview_floating_cleanup(
    index: &mut SelectionIndex<'_>,
    gaussians: &Gaussians,
    protected: Option<&FrozenSelection>,
    config: FloaterCleanupConfig,
) -> Result<FloaterPreview, FloaterError> {
    preview_floating_cleanup_at(index, gaussians, protected, 0, config)
}

/// Store-aware preview variant.  Pass the source root revision so commit can
/// fence the entire scene in addition to the Gaussian object revision.
pub fn preview_floating_cleanup_at(
    index: &mut SelectionIndex<'_>,
    gaussians: &Gaussians,
    protected: Option<&FrozenSelection>,
    source_scene_rev: u64,
    config: FloaterCleanupConfig,
) -> Result<FloaterPreview, FloaterError> {
    let config = config.validate()?;
    if index.binding().domain != Domain::Gaussian {
        return Err(FloaterError::Selection(InvalidDomain));
    }
    let protected_ids = if let Some(selection) = protected {
        index.validate(selection)?;
        selection.members().iter().collect::<HashSet<_>>()
    } else {
        HashSet::new()
    };

    let active_rows: Vec<u32> = gaussians.active().iter().collect();
    let active_count = active_rows.len();
    let voxel = derive_voxel_edge(gaussians, &active_rows)?;
    let radius = voxel * config.radius_scale;
    if !radius.is_finite() || radius <= 0.0 {
        return Err(FloaterError::InvalidValue);
    }

    let mut points = Vec::with_capacity(active_count);
    let mut alpha = Vec::with_capacity(active_count);
    let mut hard_by_active = Vec::with_capacity(active_count);
    let mut point_by_row = vec![None; gaussians.columns().opacity_logits.len()];
    for &row in &active_rows {
        let (xyz, invalid) = row_point(gaussians, row)?;
        let (a, opacity_invalid) = match gaussians.columns().opacity_logits.get(row as usize) {
            Ok(logit) => match sigmoid(f64::from(logit)) {
                Ok(value) => (value, false),
                Err(_) => (0.0, true),
            },
            Err(_) => return Err(FloaterError::InvalidValue),
        };
        // Strict mode validates every row before publication, including rows
        // in the protected range. A protected row is excluded from deletion,
        // but it must not hide a non-finite value from the pre-commit check.
        if protected_ids.contains(&row) && (invalid || opacity_invalid) {
            return Err(FloaterError::InvalidValue);
        }
        let is_hard = invalid || opacity_invalid || a < config.alpha_cutoff;
        alpha.push(a);
        hard_by_active.push(is_hard);
        if let Some(xyz) = xyz {
            point_by_row[row as usize] = Some(points.len());
            points.push(Point {
                xyz,
                cell: cell_for(xyz, voxel),
            });
        }
    }

    let mut cells: HashMap<Cell, Vec<usize>> = HashMap::new();
    for (index, point) in points.iter().enumerate() {
        cells.entry(point.cell).or_default().push(index);
    }

    let mut local = vec![(0usize, f64::INFINITY); points.len()];
    let mut sampled_distances = Vec::with_capacity(SAMPLE_LIMIT);
    let stride = points.len().div_ceil(SAMPLE_LIMIT).max(1);
    for (point_index, point) in points.iter().enumerate() {
        let (neighbors, nearest) = neighborhood(point_index, point, &points, &cells, radius);
        local[point_index] = (neighbors, nearest);
        if point_index.is_multiple_of(stride) && nearest.is_finite() {
            sampled_distances.push(nearest);
        }
    }
    let (median, sigma) = robust_threshold(&mut sampled_distances, config.sor_lambda);
    let spatial_threshold = median + config.sor_lambda * sigma;

    let mut candidate_rows = Vec::new();
    let mut stats = FloaterStatistics {
        active_rows: active_count,
        ..FloaterStatistics::default()
    };
    for (active_index, &row) in active_rows.iter().enumerate() {
        if protected_ids.contains(&row) {
            stats.protected_rows += 1;
            continue;
        }
        let is_hard = hard_by_active[active_index];
        let (neighbors, nearest) =
            point_by_row[row as usize].map_or((0, f64::INFINITY), |point_index| local[point_index]);
        let is_spatial = !is_hard
            && (neighbors < config.min_neighbors
                || !nearest.is_finite()
                || nearest > spatial_threshold);
        let a = alpha[active_index];
        if is_hard {
            stats.hard_anomalies += 1;
            candidate_rows.push(row);
        } else if is_spatial {
            stats.spatial_outliers += 1;
            candidate_rows.push(row);
        } else if a < 0.08 {
            stats.dim_canopy_retained += 1;
        }
    }
    stats.candidates = candidate_rows.len();
    if exceeds_limit(stats.candidates, active_count, config.max_delete_ratio) {
        return Err(FloaterError::DeleteLimitExceeded {
            candidates: stats.candidates,
            active: active_count,
        });
    }

    let selection = index.explicit(candidate_rows)?;
    Ok(FloaterPreview {
        selection,
        source_scene_rev,
        config,
        stats,
    })
}

/// Commit exactly the IDs in a preview through the existing atomic transaction
/// path.  No re-query occurs, and a stale preview is rejected before a write.
pub fn commit_floating_cleanup(
    store: &SceneStore,
    object: Handle,
    preview: &FloaterPreview,
) -> Result<FloaterCommit, FloaterError> {
    let root = store.snapshot();
    let index = SelectionIndex::at(&root, object, Domain::Gaussian)?;
    let members = match index.resolve(&preview.selection, crate::selection::Write::RequireNonEmpty)
    {
        Err(EmptySelection) => return Err(FloaterError::EmptySelection),
        Err(error) => return Err(FloaterError::Selection(error)),
        Ok(crate::selection::Target::Members(members)) => members,
        Ok(crate::selection::Target::Unchanged) => return Err(FloaterError::EmptySelection),
    };
    let Object::Gaussians(gaussians) = root.state().objects().get(object).map_err(|_| StaleRev)?
    else {
        return Err(FloaterError::Selection(InvalidDomain));
    };
    let active = gaussians.active_count();
    if exceeds_limit(members.len(), active, preview.config.max_delete_ratio) {
        return Err(FloaterError::DeleteLimitExceeded {
            candidates: members.len(),
            active,
        });
    }
    let rows: Vec<u32> = members.iter().collect();
    let rev = preview.selection.binding().rev;
    let mut tx = store
        .begin(
            Options {
                if_rev: (preview.source_scene_rev != 0).then_some(preview.source_scene_rev),
                reserve_bytes: 0,
                budget_bytes: usize::MAX,
            },
            &[Step::On(object, rev), Step::Action],
        )
        .map_err(FloaterError::Transaction)?;
    tx.step(|_| Ok(())).map_err(FloaterError::Transaction)?;
    tx.step(|editor| {
        for &row in &rows {
            if !editor.active(row)? || !editor.delete_splat(row)? {
                return Err(Fault::AssertFailed);
            }
        }
        Ok(())
    })
    .map_err(FloaterError::Transaction)?;
    let outcome = tx.commit().map_err(FloaterError::Transaction)?;
    Ok(FloaterCommit {
        deleted: rows,
        outcome,
    })
}

fn exceeds_limit(candidates: usize, active: usize, limit: f64) -> bool {
    active == 0 && candidates != 0 || active != 0 && (candidates as f64) > (active as f64) * limit
}

fn derive_voxel_edge(gaussians: &Gaussians, rows: &[u32]) -> Result<f64, FloaterError> {
    let stride = rows.len().div_ceil(SAMPLE_LIMIT).max(1);
    let mut mins = Vec::with_capacity(SAMPLE_LIMIT);
    for (i, &row) in rows.iter().enumerate() {
        if !i.is_multiple_of(stride) {
            continue;
        }
        let mut values = [0.0; 3];
        for (axis, value) in values.iter_mut().enumerate() {
            let log = f64::from(
                gaussians.columns().log_scales[axis]
                    .get(row as usize)
                    .map_err(|_| FloaterError::InvalidValue)?,
            );
            if log.is_finite() {
                *value = log.exp();
            }
        }
        let min = values.into_iter().fold(f64::INFINITY, f64::min);
        if min.is_finite() && min > 0.0 {
            mins.push(min);
        }
    }
    mins.sort_unstable_by(f64::total_cmp);
    let median = mins.get(mins.len() / 2).copied().unwrap_or(1e-3);
    let voxel = median * 8.0;
    if voxel.is_finite() && voxel > 0.0 {
        Ok(voxel)
    } else {
        Err(FloaterError::InvalidValue)
    }
}

fn row_point(gaussians: &Gaussians, row: u32) -> Result<(Option<[f64; 3]>, bool), FloaterError> {
    let mut xyz = [0.0; 3];
    let mut invalid = false;
    for (axis, value) in xyz.iter_mut().enumerate() {
        let x = f64::from(
            gaussians.columns().centers[axis]
                .get(row as usize)
                .map_err(|_| FloaterError::InvalidValue)?,
        );
        if !x.is_finite() {
            invalid = true;
        }
        *value = x;
    }
    for column in gaussians
        .columns()
        .log_scales
        .iter()
        .chain(gaussians.columns().rotations_wxyz.iter())
        .chain(std::iter::once(&gaussians.columns().opacity_logits))
        .chain(gaussians.columns().sh_dc.iter())
        .chain(gaussians.columns().sh_rest.iter())
    {
        if !column
            .get(row as usize)
            .map_err(|_| FloaterError::InvalidValue)?
            .is_finite()
        {
            invalid = true;
        }
    }
    for column in &gaussians.columns().log_scales {
        let log = f64::from(
            column
                .get(row as usize)
                .map_err(|_| FloaterError::InvalidValue)?,
        );
        let sigma = log.exp();
        if !sigma.is_finite() || sigma <= 0.0 {
            invalid = true;
        }
    }
    let q = gaussians
        .rotation_wxyz(row)
        .map_err(|_| FloaterError::InvalidValue)?;
    let norm = q
        .into_iter()
        .map(|x| f64::from(x).powi(2))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm < QUATERNION_MIN_NORM {
        invalid = true;
    }
    if xyz.into_iter().all(f64::is_finite) {
        Ok((Some(xyz), invalid))
    } else {
        Ok((None, true))
    }
}

fn cell_for(xyz: [f64; 3], edge: f64) -> Cell {
    Cell(xyz.map(|x| (x / edge).floor() as i64))
}

fn neighborhood(
    point_index: usize,
    point: &Point,
    points: &[Point],
    cells: &HashMap<Cell, Vec<usize>>,
    radius: f64,
) -> (usize, f64) {
    let mut count = 0;
    let mut nearest = f64::INFINITY;
    let radius_sq = radius * radius;
    for dx in -1..=1 {
        for dy in -1..=1 {
            for dz in -1..=1 {
                let cell = Cell([
                    point.cell.0[0] + dx,
                    point.cell.0[1] + dy,
                    point.cell.0[2] + dz,
                ]);
                let Some(indices) = cells.get(&cell) else {
                    continue;
                };
                for &other_index in indices {
                    if other_index == point_index {
                        continue;
                    }
                    let other = points[other_index];
                    let d2 = point
                        .xyz
                        .into_iter()
                        .zip(other.xyz)
                        .map(|(a, b)| (a - b).powi(2))
                        .sum::<f64>();
                    if d2 <= radius_sq {
                        count += 1;
                        nearest = nearest.min(d2.sqrt());
                    }
                }
            }
        }
    }
    (count, nearest)
}

fn robust_threshold(values: &mut [f64], lambda: f64) -> (f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0);
    }
    values.sort_unstable_by(f64::total_cmp);
    let median = values[values.len() / 2];
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let variance = values.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / values.len() as f64;
    (median, variance.sqrt() * lambda.min(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_is_inclusive_and_zero_active_is_safe() {
        assert!(!exceeds_limit(5, 100, 0.05));
        assert!(exceeds_limit(6, 100, 0.05));
        assert!(!exceeds_limit(0, 0, 0.05));
        assert!(exceeds_limit(1, 0, 0.05));
    }

    #[test]
    fn threshold_is_deterministic() {
        let mut a = [1.0, 2.0, 3.0, 4.0];
        let mut b = a;
        assert_eq!(robust_threshold(&mut a, 2.5), robust_threshold(&mut b, 2.5));
    }
}
