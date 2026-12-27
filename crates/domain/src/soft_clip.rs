//! Explicit 3σ Gaussian soft clipping against a closed world-space AABB.
//!
//! The default G02 operation remains `Gaussians::crop_world_box`, which only
//! changes the active mask. This module is opt-in. It uses the actual rotated
//! covariance to classify each active Gaussian, then applies a conservative
//! uniform contraction to the log standard deviations of an inside Gaussian
//! whose 3σ ellipsoid crosses a box face. A uniform contraction preserves the
//! stored rotation, keeps the covariance positive definite, and makes the
//! support-domain bound easy to verify after f32 storage rounding.

use crate::{Gaussians, QUATERNION_MIN_NORM, QuaternionWxyz};
use energon_core::{Mat3, StorageError};

const LOG_SCALE_MIN: f64 = -80.0;
const LOG_SCALE_MAX: f64 = 80.0;
const MAX_SIGMA: f64 = 1.0e6;
const MAX_TOLERANCE: f64 = 1.0;
const F32_ROUNDING_GUARD: f64 = 16.0 * 1.192_092_895_507_812_5e-7;

/// Classification recorded for every active row in a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoftClipClass {
    /// The center is inside and the complete 3σ ellipsoid is inside the box.
    Unchanged,
    /// The center is inside and at least one support direction crosses a face.
    CrossBoundary,
    /// The center is outside the closed box. Explicit soft clipping never
    /// changes or retains this row, because G02 membership is center-based.
    External,
}

/// Parameters for an explicit soft-clip operation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftClipParams {
    pub min: [f64; 3],
    pub max: [f64; 3],
    /// Number of standard deviations defining the support ellipsoid.
    pub sigma: f64,
    /// Absolute world-space allowance for final support-domain checks.
    pub tolerance: f64,
}

impl SoftClipParams {
    pub const fn new(min: [f64; 3], max: [f64; 3]) -> Self {
        Self {
            min,
            max,
            sigma: 3.0,
            tolerance: 1.0e-6,
        }
    }

    fn validate(self) -> Result<Self, SoftClipError> {
        if !self
            .min
            .iter()
            .chain(self.max.iter())
            .all(|v| v.is_finite())
            || self.min.iter().zip(self.max).any(|(lo, hi)| lo >= &hi)
        {
            return Err(SoftClipError::InvalidBox);
        }
        if !self.sigma.is_finite() || self.sigma <= 0.0 || self.sigma > MAX_SIGMA {
            return Err(SoftClipError::InvalidSigma);
        }
        if !self.tolerance.is_finite() || self.tolerance < 0.0 || self.tolerance > MAX_TOLERANCE {
            return Err(SoftClipError::InvalidTolerance);
        }
        Ok(self)
    }
}

/// A row-level read-only preview. The center, opacity, SH and rotation are
/// included so callers can compare the planned write with the committed one.
#[derive(Debug, Clone, PartialEq)]
pub struct SoftClipRow {
    pub id: u32,
    pub class: SoftClipClass,
    pub center: [f64; 3],
    pub before_log_scale: [f32; 3],
    pub after_log_scale: [f32; 3],
    pub rotation_wxyz: [f32; 4],
    pub opacity_logit: f32,
    pub sh_dc: [f32; 3],
    /// Exact f32 fingerprint of center, rotation, opacity and all SH columns.
    /// It is a compact proof that soft clipping only changed log scales.
    pub preserved_attributes_fingerprint: u64,
    pub support_before: f64,
    pub support_after: f64,
    pub max_half_axis_before: f64,
    pub max_half_axis_after: f64,
    pub changed: bool,
}

/// Aggregate preview and commit measurements.
#[derive(Debug, Clone, PartialEq)]
pub struct SoftClipReport {
    pub rows: Vec<SoftClipRow>,
    pub active: usize,
    pub unchanged: usize,
    pub cross_boundary: usize,
    pub external: usize,
    pub changed: usize,
    pub tolerance: f64,
    pub max_shape_change: f64,
    pub max_support_change: f64,
    pub max_half_axis_before: f64,
    pub max_half_axis_after: f64,
}

impl SoftClipReport {
    pub fn changed_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.rows.iter().filter(|r| r.changed).map(|r| r.id)
    }
}

/// A validated, read-only plan bound to the source Gaussian contents.
#[derive(Debug, Clone)]
pub struct SoftClipPlan {
    params: SoftClipParams,
    rows: Vec<SoftClipRow>,
    fingerprint: u64,
}

impl SoftClipPlan {
    /// Build a plan without mutating the source. All active rows are validated
    /// before the plan is returned, so invalid data cannot cause partial writes.
    pub fn preview(source: &Gaussians, params: SoftClipParams) -> Result<Self, SoftClipError> {
        let params = params.validate()?;
        if source.origin_shift().is_none() {
            return Err(SoftClipError::MissingWorldFrame);
        }
        let fingerprint = fingerprint(source)?;
        let mut rows = Vec::with_capacity(source.active_count());
        for id in source.active().iter() {
            rows.push(classify_row(source, id, params)?);
        }
        Ok(Self {
            params,
            rows,
            fingerprint,
        })
    }

    pub fn params(&self) -> SoftClipParams {
        self.params
    }

    pub fn report(&self) -> SoftClipReport {
        report(&self.rows, self.params.tolerance)
    }

    pub fn rows(&self) -> &[SoftClipRow] {
        &self.rows
    }

    /// Apply exactly the previewed rows. A stale source is rejected before any
    /// assignment. The staged clone is committed in one assignment, which
    /// provides complete rollback on validation or storage failure.
    pub fn apply(&self, target: &mut Gaussians) -> Result<SoftClipReport, SoftClipError> {
        if fingerprint(target)? != self.fingerprint {
            return Err(SoftClipError::StalePlan);
        }
        let mut staged = target.clone();
        for row in &self.rows {
            if row.changed {
                staged.set_log_scale(row.id, row.after_log_scale)?;
            }
        }
        validate_final(&staged, self)?;
        let report = self.report();
        if report.changed != 0 {
            *target = staged;
        }
        Ok(report)
    }
}

/// A small in-memory transaction envelope for callers that own a Gaussian
/// object outside `SceneStore`. It supports guarded commit, undo and redo.
#[derive(Clone)]
pub struct SoftClipHistory {
    before: Gaussians,
    after: Gaussians,
    committed: bool,
}

impl SoftClipHistory {
    pub fn commit(
        target: &mut Gaussians,
        plan: &SoftClipPlan,
    ) -> Result<(Self, SoftClipReport), SoftClipError> {
        let before = target.clone();
        let report = plan.apply(target)?;
        let after = target.clone();
        Ok((
            Self {
                before,
                after,
                committed: true,
            },
            report,
        ))
    }

    pub fn undo(&mut self, target: &mut Gaussians) -> Result<(), SoftClipError> {
        if !self.committed || fingerprint(target)? != fingerprint(&self.after)? {
            return Err(SoftClipError::StaleHistory);
        }
        *target = self.before.clone();
        self.committed = false;
        Ok(())
    }

    pub fn redo(&mut self, target: &mut Gaussians) -> Result<(), SoftClipError> {
        if self.committed || fingerprint(target)? != fingerprint(&self.before)? {
            return Err(SoftClipError::StaleHistory);
        }
        *target = self.after.clone();
        self.committed = true;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SoftClipError {
    InvalidBox,
    InvalidSigma,
    InvalidTolerance,
    MissingWorldFrame,
    InvalidGaussian { row: u32 },
    Storage(StorageError),
    StalePlan,
    StaleHistory,
}

impl From<StorageError> for SoftClipError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

fn classify_row(
    source: &Gaussians,
    id: u32,
    params: SoftClipParams,
) -> Result<SoftClipRow, SoftClipError> {
    let (center, _) = source.world_parts(id)?;
    if !center.iter().all(|v| v.is_finite()) {
        return Err(SoftClipError::InvalidGaussian { row: id });
    }
    let logs = source.log_scale(id)?;
    let qraw = source.rotation_wxyz(id)?;
    let q = QuaternionWxyz::from_raw(qraw.map(f64::from))
        .map_err(|_| SoftClipError::InvalidGaussian { row: id })?;
    let linear = valid_scales(logs, id)?;
    let cov = covariance(q, linear);
    if !cov.is_finite() {
        return Err(SoftClipError::InvalidGaussian { row: id });
    }
    let support = support_radius(cov, params.sigma);
    let max_half_axis = linear.iter().copied().fold(0.0, f64::max) * params.sigma;
    let inside = center
        .iter()
        .zip(params.min)
        .zip(params.max)
        .all(|((p, lo), hi)| *p >= lo && *p <= hi);
    let class = if !inside {
        SoftClipClass::External
    } else if max_face_overflow(center, cov, params) > 0.0 {
        SoftClipClass::CrossBoundary
    } else {
        SoftClipClass::Unchanged
    };
    let factor = if class == SoftClipClass::CrossBoundary {
        contraction_factor(center, cov, params)
    } else {
        1.0
    };
    let after = if factor < 1.0 {
        rounded_logs(logs, factor)
    } else {
        logs
    };
    let after_linear = valid_scales(after, id)?;
    let after_covariance = covariance(q, after_linear);
    let support_after = support_radius(after_covariance, params.sigma);
    let max_half_axis_after = after_linear.iter().copied().fold(0.0, f64::max) * params.sigma;
    let changed = after != logs;
    let opacity_logit = source.opacity_logit(id)?;
    let sh_dc = source.sh_dc(id)?;
    let preserved_attributes_fingerprint = preserved_attributes_fingerprint(source, id)?;
    Ok(SoftClipRow {
        id,
        class,
        center,
        before_log_scale: logs,
        after_log_scale: after,
        rotation_wxyz: qraw,
        opacity_logit,
        sh_dc,
        preserved_attributes_fingerprint,
        support_before: support,
        support_after,
        max_half_axis_before: max_half_axis,
        max_half_axis_after,
        changed,
    })
}

fn valid_scales(logs: [f32; 3], row: u32) -> Result<[f64; 3], SoftClipError> {
    let mut out = [0.0; 3];
    for (i, v) in logs.map(f64::from).into_iter().enumerate() {
        if !v.is_finite() || !(LOG_SCALE_MIN..=LOG_SCALE_MAX).contains(&v) {
            return Err(SoftClipError::InvalidGaussian { row });
        }
        out[i] = v.exp();
        if !out[i].is_finite() || out[i] <= 0.0 {
            return Err(SoftClipError::InvalidGaussian { row });
        }
    }
    Ok(out)
}

fn covariance(q: QuaternionWxyz, scale: [f64; 3]) -> Mat3 {
    let r = q.to_rotation_matrix();
    let rs = r.mul_mat(&Mat3::from_diagonal(scale));
    rs.mul_mat(&rs.transpose())
}

fn support_radius(covariance: Mat3, sigma: f64) -> f64 {
    let mut max = 0.0_f64;
    for axis in 0..3 {
        let n = std::array::from_fn::<_, 3, _>(|i| if i == axis { 1.0 } else { 0.0 });
        max = max.max(variance(covariance, n).sqrt() * sigma);
    }
    max
}

fn variance(covariance: Mat3, n: [f64; 3]) -> f64 {
    let v = covariance.mul_vec3(n);
    n[0] * v[0] + n[1] * v[1] + n[2] * v[2]
}

fn max_face_overflow(center: [f64; 3], covariance: Mat3, params: SoftClipParams) -> f64 {
    let mut overflow: f64 = 0.0;
    for (axis, &point) in center.iter().enumerate() {
        let radius = variance(covariance, unit(axis)).sqrt() * params.sigma;
        overflow = overflow.max(radius - (point - params.min[axis]) - params.tolerance);
        overflow = overflow.max(radius - (params.max[axis] - point) - params.tolerance);
    }
    overflow
}

fn contraction_factor(center: [f64; 3], covariance: Mat3, params: SoftClipParams) -> f64 {
    let mut factor: f64 = 1.0;
    for (axis, &point) in center.iter().enumerate() {
        let radius = variance(covariance, unit(axis)).sqrt() * params.sigma;
        let lower = (point - params.min[axis] + params.tolerance) / radius;
        let upper = (params.max[axis] - point + params.tolerance) / radius;
        factor = factor.min(lower).min(upper);
    }
    factor.clamp(f64::MIN_POSITIVE, 1.0) * (1.0 - F32_ROUNDING_GUARD)
}

fn rounded_logs(logs: [f32; 3], factor: f64) -> [f32; 3] {
    std::array::from_fn(|i| {
        let target = f64::from(logs[i]) + factor.ln();
        let rounded = target as f32;
        rounded.min(logs[i])
    })
}

fn unit(axis: usize) -> [f64; 3] {
    std::array::from_fn(|i| if i == axis { 1.0 } else { 0.0 })
}

fn fingerprint(source: &Gaussians) -> Result<u64, SoftClipError> {
    let mut hash = 0xcbf29ce484222325_u64;
    for id in source.active().iter() {
        hash_u32(&mut hash, id);
        for value in source.center(id)? {
            hash_u32(&mut hash, value.to_bits());
        }
        for value in source.log_scale(id)? {
            hash_u32(&mut hash, value.to_bits());
        }
        for value in source.rotation_wxyz(id)? {
            hash_u32(&mut hash, value.to_bits());
        }
        hash_u32(&mut hash, source.opacity_logit(id)?.to_bits());
        for value in source.sh_dc(id)? {
            hash_u32(&mut hash, value.to_bits());
        }
        let rest = 3 * ((usize::from(source.sh_degree()) + 1).pow(2) - 1);
        for component in 0..rest {
            hash_u32(&mut hash, source.sh_rest(id, component)?.to_bits());
        }
    }
    Ok(hash)
}

fn preserved_attributes_fingerprint(source: &Gaussians, id: u32) -> Result<u64, SoftClipError> {
    let mut hash = 0xcbf29ce484222325_u64;
    for value in source.center(id)? {
        hash_u32(&mut hash, value.to_bits());
    }
    for value in source.rotation_wxyz(id)? {
        hash_u32(&mut hash, value.to_bits());
    }
    hash_u32(&mut hash, source.opacity_logit(id)?.to_bits());
    for value in source.sh_dc(id)? {
        hash_u32(&mut hash, value.to_bits());
    }
    let rest = 3 * ((usize::from(source.sh_degree()) + 1).pow(2) - 1);
    for component in 0..rest {
        hash_u32(&mut hash, source.sh_rest(id, component)?.to_bits());
    }
    Ok(hash)
}

fn hash_u32(hash: &mut u64, value: u32) {
    for byte in value.to_le_bytes() {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(0x100000001b3);
    }
}

fn report(rows: &[SoftClipRow], tolerance: f64) -> SoftClipReport {
    let mut out = SoftClipReport {
        rows: rows.to_vec(),
        active: rows.len(),
        unchanged: 0,
        cross_boundary: 0,
        external: 0,
        changed: 0,
        tolerance,
        max_shape_change: 0.0,
        max_support_change: 0.0,
        max_half_axis_before: 0.0,
        max_half_axis_after: 0.0,
    };
    for row in rows {
        match row.class {
            SoftClipClass::Unchanged => out.unchanged += 1,
            SoftClipClass::CrossBoundary => out.cross_boundary += 1,
            SoftClipClass::External => out.external += 1,
        }
        out.changed += usize::from(row.changed);
        out.max_shape_change = out
            .max_shape_change
            .max(row.max_half_axis_before - row.max_half_axis_after);
        out.max_support_change = out
            .max_support_change
            .max(row.support_before - row.support_after);
        out.max_half_axis_before = out.max_half_axis_before.max(row.max_half_axis_before);
        out.max_half_axis_after = out.max_half_axis_after.max(row.max_half_axis_after);
    }
    out
}

fn validate_final(target: &Gaussians, plan: &SoftClipPlan) -> Result<(), SoftClipError> {
    for row in &plan.rows {
        if !row.changed {
            continue;
        }
        let (center, _) = target.world_parts(row.id)?;
        let logs = target.log_scale(row.id)?;
        let q = QuaternionWxyz::from_raw(target.rotation_wxyz(row.id)?.map(f64::from))
            .map_err(|_| SoftClipError::InvalidGaussian { row: row.id })?;
        let cov = covariance(q, valid_scales(logs, row.id)?);
        for (axis, &point) in center.iter().enumerate() {
            let radius = variance(cov, unit(axis)).sqrt() * plan.params.sigma;
            if radius > point - plan.params.min[axis] + plan.params.tolerance
                || radius > plan.params.max[axis] - point + plan.params.tolerance
            {
                return Err(SoftClipError::InvalidGaussian { row: row.id });
            }
        }
        let qnorm = target
            .rotation_wxyz(row.id)?
            .map(f64::from)
            .iter()
            .map(|v| v * v)
            .sum::<f64>()
            .sqrt();
        if !qnorm.is_finite() || qnorm < QUATERNION_MIN_NORM {
            return Err(SoftClipError::InvalidGaussian { row: row.id });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_core::Column;

    fn gaussian(centers: &[[f32; 3]], logs: [f32; 3], q: [f32; 4]) -> Gaussians {
        Gaussians::new(
            0,
            crate::GaussianColumns {
                centers: std::array::from_fn(|axis| {
                    Column::from_slice(&centers.iter().map(|p| p[axis]).collect::<Vec<_>>())
                }),
                log_scales: std::array::from_fn(|_| Column::filled(centers.len(), logs[0])),
                rotations_wxyz: std::array::from_fn(|axis| Column::filled(centers.len(), q[axis])),
                opacity_logits: Column::filled(centers.len(), -1.0),
                sh_dc: std::array::from_fn(|_| Column::filled(centers.len(), 0.0)),
                sh_rest: Vec::new(),
            },
        )
        .unwrap()
    }

    #[test]
    fn rotated_cross_boundary_contracts_and_keeps_rotation() {
        let mut source = gaussian(
            &[[0.9, 0.0, 0.0]],
            [-2.0; 3],
            [0.9238795, 0., 0., 0.3826834],
        );
        let original = source.rotation_wxyz(0).unwrap();
        let plan = SoftClipPlan::preview(&source, SoftClipParams::new([-1.; 3], [1.; 3])).unwrap();
        assert_eq!(plan.rows()[0].class, SoftClipClass::CrossBoundary);
        assert!(plan.rows()[0].changed);
        let report = plan.apply(&mut source).unwrap();
        assert_eq!(report.changed, 1);
        assert_eq!(source.rotation_wxyz(0).unwrap(), original);
        assert!(source.log_scale(0).unwrap()[0] < -2.0);
    }

    #[test]
    fn external_and_untouched_rows_are_bitwise_unchanged() {
        let mut source = gaussian(&[[-2., 0., 0.], [0., 0., 0.]], [-4.; 3], [1., 0., 0., 0.]);
        let before = source.clone();
        let plan = SoftClipPlan::preview(&source, SoftClipParams::new([-1.; 3], [1.; 3])).unwrap();
        assert_eq!(plan.report().external, 1);
        assert_eq!(plan.report().unchanged, 1);
        plan.apply(&mut source).unwrap();
        assert_eq!(source.log_scale(0), before.log_scale(0));
        assert_eq!(source.log_scale(1), before.log_scale(1));
        assert_eq!(source.rotation_wxyz(0), before.rotation_wxyz(0));
    }

    #[test]
    fn stale_plan_and_rollback_are_safe() {
        let mut source = gaussian(&[[0.9, 0., 0.]], [-2.; 3], [1., 0., 0., 0.]);
        let plan = SoftClipPlan::preview(&source, SoftClipParams::new([-1.; 3], [1.; 3])).unwrap();
        source.set_center(0, [0.8, 0., 0.]).unwrap();
        assert_eq!(plan.apply(&mut source), Err(SoftClipError::StalePlan));
        let mut source = gaussian(&[[0.9, 0., 0.]], [-2.; 3], [1., 0., 0., 0.]);
        let plan = SoftClipPlan::preview(&source, SoftClipParams::new([-1.; 3], [1.; 3])).unwrap();
        let before = source.clone();
        let (mut history, _) = SoftClipHistory::commit(&mut source, &plan).unwrap();
        history.undo(&mut source).unwrap();
        assert_eq!(source.log_scale(0), before.log_scale(0));
        history.redo(&mut source).unwrap();
    }

    #[test]
    fn anisotropic_rotated_support_is_inside_after_storage_rounding() {
        let mut source = gaussian(
            &[[0.92, 0.91, 0.0]],
            [-1.0, -3.0, -5.0],
            [0.9238795, 0., 0., 0.3826834],
        );
        let plan = SoftClipPlan::preview(
            &source,
            SoftClipParams {
                min: [-1.; 3],
                max: [1.; 3],
                sigma: 3.0,
                tolerance: 1.0e-6,
            },
        )
        .unwrap();
        assert_eq!(plan.rows()[0].class, SoftClipClass::CrossBoundary);
        let before = plan.rows()[0].preserved_attributes_fingerprint;
        let report = plan.apply(&mut source).unwrap();
        assert_eq!(report.changed, 1);
        assert_eq!(
            preserved_attributes_fingerprint(&source, 0).unwrap(),
            before
        );
        let row = &report.rows[0];
        assert!(row.support_after <= row.support_before);
        assert!(row.max_half_axis_after < row.max_half_axis_before);
        let q = source.rotation_wxyz(0).unwrap();
        let norm = q.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>().sqrt();
        assert!((norm - 1.0).abs() < 2.0e-6);
    }

    #[test]
    fn invalid_parameters_are_rejected_before_writing() {
        let source = gaussian(&[[0.5, 0., 0.]], [-2.; 3], [1., 0., 0., 0.]);
        let before = source.log_scale(0).unwrap();
        for params in [
            SoftClipParams {
                min: [1., 0., 0.],
                max: [1., 1., 1.],
                sigma: 3.0,
                tolerance: 1.0e-6,
            },
            SoftClipParams {
                min: [-1.; 3],
                max: [1.; 3],
                sigma: 0.0,
                tolerance: 1.0e-6,
            },
            SoftClipParams {
                min: [-1.; 3],
                max: [1.; 3],
                sigma: 3.0,
                tolerance: f64::INFINITY,
            },
        ] {
            assert!(SoftClipPlan::preview(&source, params).is_err());
            assert_eq!(source.log_scale(0).unwrap(), before);
        }
    }
}
