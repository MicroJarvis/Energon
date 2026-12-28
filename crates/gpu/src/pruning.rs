//! Quality-gated Gaussian pruning. Only the terminal six-view audit sees
//! holdout images. A failed audit never triggers another candidate search.
mod cameras;
mod metrics;
pub use cameras::reference_cameras;

use crate::{
    Failure, GaussianFrame, GaussianImportance, Headless, ImportanceCameraSet, ImportanceError,
    ImportanceView, Projection, compute_importance,
};
use energon_core::{Handle, transaction::Asset};
use energon_domain::{
    Fault, Gaussians, Object, Options, Outcome, Scene, SceneStore, SpzError, Step, StorageError,
    read_spz_bytes, write_spz_bytes,
};
use std::num::NonZeroUsize;

const SIDE: usize = 768;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quality {
    pub psnr_db: f64,
    pub ssim: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewLoss {
    pub id: String,
    pub pruning: Quality,
    pub encoding: Quality,
    pub end_to_end: Quality,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatchCheck {
    pub removed: usize,
    pub statistical_view: String,
    pub pruning: Quality,
}

#[derive(Debug)]
pub struct PruneCommit {
    pub outcome: Outcome,
    pub original_count: usize,
    pub retained_count: usize,
    pub source_ply_bytes: u64,
    /// Exact bytes used by the terminal SPZ readback.
    pub spz: Vec<u8>,
    pub batches: Vec<BatchCheck>,
    pub holdouts: Vec<ViewLoss>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Constraint {
    Psnr,
    Ssim,
}

#[derive(Debug)]
pub enum PruneError {
    InvalidInput(&'static str),
    Storage(StorageError),
    Evaluation(ImportanceError),
    Codec(SpzError),
    Transaction(energon_domain::Failure),
    Count {
        original: usize,
        retained: usize,
    },
    Size {
        source: u64,
        encoded: usize,
    },
    Batch {
        constraint: Constraint,
        check: BatchCheck,
    },
    Holdout {
        constraint: Constraint,
        loss: ViewLoss,
    },
}

impl std::fmt::Display for PruneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "G04 pruning failed: {self:?}")
    }
}

impl std::error::Error for PruneError {}

impl From<StorageError> for PruneError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<ImportanceError> for PruneError {
    fn from(error: ImportanceError) -> Self {
        match error {
            ImportanceError::Storage(e)
            | ImportanceError::Renderer(
                Failure::Storage(e)
                | Failure::Selection(energon_domain::selection::SelectionError::Storage(e)),
            ) => Self::Storage(e),
            other => Self::Evaluation(other),
        }
    }
}

impl From<SpzError> for PruneError {
    fn from(error: SpzError) -> Self {
        match error {
            SpzError::Storage(e) => Self::Storage(e),
            other => Self::Codec(other),
        }
    }
}

impl From<energon_domain::Failure> for PruneError {
    fn from(error: energon_domain::Failure) -> Self {
        match error.fault {
            Fault::Storage(e) => Self::Storage(e),
            _ => Self::Transaction(error),
        }
    }
}

impl Quality {
    fn violation(self) -> Option<Constraint> {
        if self.psnr_db.is_nan() || self.psnr_db < 32. {
            Some(Constraint::Psnr)
        } else if !self.ssim.is_finite() || self.ssim < 0.97 {
            Some(Constraint::Ssim)
        } else {
            None
        }
    }
}

fn frame(
    gpu: &Headless,
    g: &Gaussians,
    view: &ImportanceView,
) -> Result<GaussianFrame, PruneError> {
    let mut scene = Scene::default();
    scene.insert(Object::Gaussians(g.clone()))?;
    let image = gpu
        .render_quality(&scene, view.camera)
        .map_err(ImportanceError::Renderer)?;
    if image.pixels.rgba.len() != SIDE * SIDE * 4
        || image.expected_depth_m.len() != SIDE * SIDE
        || !image.expected_depth_m.iter().any(|&d| d > 0.)
    {
        return Err(ImportanceError::InvalidImage(view.id.clone()).into());
    }
    Ok(image)
}

// total_cmp distinguishes the two signs of zero. Normalize only the sort
// key so numerically equal positions fall through to the physical row ID.
fn spatial_key(center: [f32; 3]) -> [f32; 3] {
    center.map(|x| if x == 0. { 0. } else { x })
}

// Avoid stripping a whole surface patch seen edge-on by the statistics
// cameras. Median splits keep nearby centers in blocks of ten. The last
// block can be shorter. Row IDs break all spatial and contribution ties.
fn partition(points: &mut [([f32; 3], usize)], axis: usize, scores: &[GaussianImportance]) {
    if points.len() <= 10 {
        return;
    }
    let middle = points.len().div_ceil(10) / 2 * 10;
    points.select_nth_unstable_by(middle, |a, b| {
        a.0[axis]
            .total_cmp(&b.0[axis])
            .then_with(|| scores[a.1].row.cmp(&scores[b.1].row))
    });
    let (left, right) = points.split_at_mut(middle);
    partition(left, (axis + 1) % 3, scores);
    partition(right, (axis + 1) % 3, scores);
}

fn shortlist(
    source: &Gaussians,
    scores: &[GaussianImportance],
) -> Result<Vec<usize>, StorageError> {
    let mut points = scores
        .iter()
        .enumerate()
        .map(|(i, v)| Ok((spatial_key(source.center(v.row)?), i)))
        .collect::<Result<Vec<_>, StorageError>>()?;
    partition(&mut points, 0, scores);
    let rank = |i: usize, j: usize| {
        scores[i]
            .score
            .total_cmp(&scores[j].score)
            .then(scores[i].row.cmp(&scores[j].row))
    };
    let mut chosen = Vec::with_capacity(scores.len().div_ceil(5));
    for group in points.chunks_mut(10) {
        group.sort_unstable_by(|a, b| rank(a.1, b.1));
        chosen.extend(group.iter().take(group.len().div_ceil(5)).map(|p| p.1));
    }
    chosen.sort_unstable_by(|&a, &b| rank(a, b));
    Ok(chosen)
}

fn batch_limit(original: usize) -> Result<NonZeroUsize, PruneError> {
    NonZeroUsize::new(original / 10).ok_or(PruneError::Count {
        original,
        retained: original,
    })
}

fn candidate(
    gpu: &Headless,
    source: &Gaussians,
    statistical: &[ImportanceView],
    limit: NonZeroUsize,
) -> Result<(Gaussians, Vec<u32>, Vec<BatchCheck>), PruneError> {
    // Keep holdout poses out of scoring, scheduling and batch acceptance.
    let train = ImportanceCameraSet::new(statistical.to_vec(), Vec::new())?;
    let ranked = compute_importance(source, &train)?.gaussians;
    let chosen = shortlist(source, &ranked)?;
    let mut g = source.clone();
    let mut removed = Vec::with_capacity(chosen.len());
    let mut batches = Vec::new();
    let mut lost = [0.; 8];
    for batch in chosen.chunks(limit.get()) {
        for &index in batch {
            let item = &ranked[index];
            if !g.delete(item.row)? {
                return Err(StorageError::InactiveRow.into());
            }
            removed.push(item.row);
            for (sum, term) in lost.iter_mut().zip(&item.per_view) {
                *sum += term;
            }
        }
        // Check the view losing the most cumulative screen contribution.
        // Strict greater-than resolves ties in manifest order.
        let worst = (1..lost.len()).fold(0, |i, j| if lost[j] > lost[i] { j } else { i });
        let view = &statistical[worst];
        let a = frame(gpu, source, view)?;
        let b = frame(gpu, &g, view)?;
        let check = BatchCheck {
            removed: removed.len(),
            statistical_view: view.id.clone(),
            pruning: metrics::compare(&a.pixels.rgba, &b.pixels.rgba),
        };
        if let Some(constraint) = check.pruning.violation() {
            return Err(PruneError::Batch { constraint, check });
        }
        batches.push(check);
    }
    Ok((g, removed, batches))
}

/// Remove the least important fifth per spatial block, or leave the store
/// untouched. Supply the original uncompressed binary PLY file length in bytes.
/// The store must contain the imported object at the revision being evaluated.
pub fn prune_g04(
    store: &SceneStore,
    object: Handle,
    source_ply_bytes: u64,
    cameras: &ImportanceCameraSet,
) -> Result<PruneCommit, PruneError> {
    prune_g04_with_frames(store, object, source_ply_bytes, cameras, |_, _, _, _| {})
}

/// Visit the three exact readbacks for each holdout in manifest order.
/// Observations are provisional until the transaction succeeds.
pub fn prune_g04_with_frames(
    store: &SceneStore,
    object: Handle,
    source_ply_bytes: u64,
    cameras: &ImportanceCameraSet,
    mut visit: impl FnMut(&ViewLoss, &GaussianFrame, &GaussianFrame, &GaussianFrame),
) -> Result<PruneCommit, PruneError> {
    cameras.validate()?;
    if cameras.statistical.len() != 8
        || cameras.holdout.len() != 6
        || cameras.statistical.iter().chain(&cameras.holdout).any(|v| {
            v.camera.width != SIDE as u32
                || v.camera.height != SIDE as u32
                || !matches!(v.camera.projection, Projection::Orthographic { .. })
        })
    {
        return Err(PruneError::InvalidInput(
            "expected 8 statistical and 6 holdout orthographic cameras at 768x768",
        ));
    }
    // A translated orthographic camera can have a distinct pose yet
    // expose exactly the same rays. Disallow such aliases across sets.
    let direction = |v: &ImportanceView| v.camera.world_to_view.linear().cols.map(|c| c[2]);
    for test in cameras.holdout_views() {
        if cameras
            .train()
            .iter()
            .any(|train| direction(train) == direction(test))
        {
            return Err(PruneError::InvalidInput(
                "shared statistical and holdout direction",
            ));
        }
    }
    let root = store.snapshot();
    let state = root.state();
    let Object::Gaussians(source) = state.objects().get(object)? else {
        return Err(PruneError::InvalidInput("expected Gaussian object"));
    };
    let revision = state.metadata(object).ok_or(StorageError::StaleHandle)?.rev;
    if source.sh_degree() != 3 || source_ply_bytes == 0 {
        return Err(PruneError::InvalidInput(
            "expected SH3 and a nonempty binary PLY",
        ));
    }
    source.verify_pages()?;
    let original_count = source.active_count()?;
    let limit = batch_limit(original_count)?;
    let gpu = Headless::open().map_err(ImportanceError::Renderer)?;
    let (pruned, rows, batches) = candidate(&gpu, source, cameras.train(), limit)?;
    let retained_count = pruned.active_count()?;
    if retained_count == 0
        || original_count.checked_sub(retained_count) != Some(rows.len())
        || rows.len() != original_count.div_ceil(5)
    {
        return Err(PruneError::Count {
            original: original_count,
            retained: retained_count,
        });
    }
    let spz = write_spz_bytes(&pruned)?;
    if spz.len() as u128 * 10 > u128::from(source_ply_bytes) * 3 {
        return Err(PruneError::Size {
            source: source_ply_bytes,
            encoded: spz.len(),
        });
    }
    let decoded = read_spz_bytes(&spz)?;
    if decoded.sh_degree() != source.sh_degree() || decoded.active_count()? != retained_count {
        return Err(PruneError::InvalidInput("SPZ changed count or degree"));
    }
    let mut holdouts = Vec::new();
    for view in cameras.holdout_views() {
        let a = frame(&gpu, source, view)?;
        let b = frame(&gpu, &pruned, view)?;
        let c = frame(&gpu, &decoded, view)?;
        let loss = ViewLoss {
            id: view.id.clone(),
            pruning: metrics::compare(&a.pixels.rgba, &b.pixels.rgba),
            encoding: metrics::compare(&b.pixels.rgba, &c.pixels.rgba),
            end_to_end: metrics::compare(&a.pixels.rgba, &c.pixels.rgba),
        };
        visit(&loss, &a, &b, &c);
        if let Some(constraint) = loss.end_to_end.violation() {
            return Err(PruneError::Holdout { constraint, loss });
        }
        holdouts.push(loss);
    }
    // No live writes or history reservations during scoring, encoding or audit.
    let mut tx = store.begin(
        Options {
            if_rev: Some(state.rev()),
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
        &[Step::On(object, revision)],
    )?;
    tx.step(|editor| {
        for row in rows {
            if !editor.delete_splat(row)? {
                return Err(Fault::AssertFailed);
            }
        }
        Ok(())
    })?;
    let outcome = tx.commit()?;
    Ok(PruneCommit {
        outcome,
        original_count,
        retained_count,
        source_ply_bytes,
        spz,
        batches,
        holdouts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_core::Column;
    use energon_domain::GaussianColumns;

    #[test]
    fn batch_capacity_rounds_down_from_original_count() -> Result<(), PruneError> {
        for n in 0..10 {
            assert!(
                matches!(batch_limit(n), Err(PruneError::Count { original, retained })
                if original == n && retained == n)
            );
        }
        for (n, limit) in [
            (10, 1),
            (11, 1),
            (19, 1),
            (20, 2),
            (21, 2),
            (99, 9),
            (100, 10),
        ] {
            assert_eq!(batch_limit(n)?.get(), limit);
        }
        Ok(())
    }

    #[test]
    fn spatial_keys_only_change_negative_zero_on_every_axis() {
        assert_eq!(spatial_key([-0., 0., -0.]).map(f32::to_bits), [0; 3]);
        assert_eq!(spatial_key([0., -0., 0.]).map(f32::to_bits), [0; 3]);
        let nonzero = [f32::MIN, -f32::from_bits(1), f32::MAX];
        assert_eq!(spatial_key(nonzero), nonzero);
    }

    #[test]
    fn both_thresholds_are_inclusive_and_checked_in_order() {
        let mut q = Quality {
            psnr_db: 32.,
            ssim: 0.97,
        };
        assert_eq!(q.violation(), None);
        q.ssim = 0.969;
        assert_eq!(q.violation(), Some(Constraint::Ssim));
        q.psnr_db = 31.99;
        assert_eq!(q.violation(), Some(Constraint::Psnr));
        q.psnr_db = f64::NAN;
        assert_eq!(q.violation(), Some(Constraint::Psnr));
    }

    #[test]
    fn physical_ties_tombstones_and_local_quotas() -> Result<(), String> {
        let col = |v| Column::filled(21, v);
        let mut g = Gaussians::new(
            0,
            GaussianColumns {
                centers: std::array::from_fn(|_| col(0.)),
                log_scales: std::array::from_fn(|_| col(-4.)),
                rotations_wxyz: [col(1.), col(0.), col(0.), col(0.)],
                opacity_logits: col(0.),
                sh_dc: std::array::from_fn(|_| col(0.)),
                ..Default::default()
            },
        )
        .map_err(|e| format!("{e:?}"))?;
        g.delete(0).map_err(|e| format!("{e:?}"))?;
        let mut scores: Vec<_> = (1..=20)
            .map(|row| GaussianImportance {
                row,
                score: f64::from(row / 10),
                per_view: vec![],
            })
            .collect();
        scores[19].score = 0.;
        // Spatial ties must use row IDs even if scores arrive out of order.
        scores.rotate_left(3);
        let chosen = shortlist(&g, &scores).map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            chosen.iter().map(|&i| scores[i].row).collect::<Vec<_>>(),
            [1, 2, 20, 11]
        );
        Ok(())
    }
}
