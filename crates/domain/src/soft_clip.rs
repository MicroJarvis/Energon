//! Explicit 3σ Gaussian soft clipping against a closed world-space AABB.
//!
//! The default G02 operation remains `Gaussians::crop_world_box`, which only
//! changes the active mask. This module is opt-in. It uses the actual rotated
//! covariance to classify each active Gaussian, then applies a conservative
//! uniform contraction to the log standard deviations of an inside Gaussian
//! whose 3σ ellipsoid crosses a box face. A uniform contraction preserves the
//! stored rotation, keeps the covariance positive definite, and makes the
//! support-domain bound easy to verify after f32 storage rounding.
//!
//! External centers are removed even when the closed ellipsoid touches or
//! intersects the box. The tolerance only permits residual overflow on kept
//! rows. No live input is an error, but removing all live rows is valid.
//! Reject the entire plan if fitting would require stored log scales outside
//! [-80, 80], including a center on a face with zero allowance.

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

/// Geometric relation of an externally centered support ellipsoid to the box.
/// The row is hard-removed in both cases, but the distinction is retained in
/// the preview for diagnostics and for avoiding an AABB false positive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoftClipExternalRelation {
    Intersects,
    Disjoint,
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
    pub external_relation: Option<SoftClipExternalRelation>,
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
    pub removed: bool,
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
    pub removed: usize,
    pub active_after: usize,
    pub external_intersects: usize,
    pub external_disjoint: usize,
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

    pub fn modified_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.changed_ids()
    }

    pub fn removed_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.rows.iter().filter(|r| r.removed).map(|r| r.id)
    }
}

/// A validated, read-only plan bound to the source Gaussian contents.
#[derive(Debug, Clone)]
pub struct SoftClipPlan {
    params: SoftClipParams,
    rows: Vec<SoftClipRow>,
    fingerprint: u64,
    revisions: (u64, u64),
}

impl SoftClipPlan {
    /// Build a plan without mutating the source. All active rows are validated
    /// before the plan is returned, so invalid data cannot cause partial writes.
    pub fn preview(source: &Gaussians, params: SoftClipParams) -> Result<Self, SoftClipError> {
        let params = params.validate()?;
        if source.origin_shift().is_none() {
            return Err(SoftClipError::MissingWorldFrame);
        }
        let count = source.active_count()?;
        if count == 0 {
            return Err(SoftClipError::EmptyInput);
        }
        let contains = crate::selection::closed_box(params.min, params.max)
            .map_err(|_| SoftClipError::InvalidBox)?;
        let fingerprint = fingerprint(source)?;
        let mut rows = Vec::with_capacity(count);
        for id in source.active().iter()? {
            rows.push(classify_row(source, id, params, &contains)?);
        }
        Ok(Self {
            params,
            rows,
            fingerprint,
            revisions: source.stamp.revisions(),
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
        if target.stamp.revisions() != self.revisions || fingerprint(target)? != self.fingerprint {
            return Err(SoftClipError::StalePlan);
        }
        let mut staged = target.clone();
        for row in &self.rows {
            if row.removed {
                staged.delete(row.id)?;
            }
        }
        for row in &self.rows {
            if row.changed {
                staged.set_log_scale(row.id, row.after_log_scale)?;
            }
        }
        validate_final(&staged, self)?;
        let report = self.report();
        if report.changed != 0 || report.removed != 0 {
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
        let committed = report.changed != 0 || report.removed != 0;
        Ok((
            Self {
                before,
                after,
                committed,
            },
            report,
        ))
    }

    pub fn undo(&mut self, target: &mut Gaussians) -> Result<(), SoftClipError> {
        if !self.committed || !same_state(target, &self.after)? {
            return Err(SoftClipError::StaleHistory);
        }
        *target = self.before.clone();
        target.stamp = crate::selection::Stamp::new();
        self.before.stamp = target.stamp;
        self.committed = false;
        Ok(())
    }

    pub fn redo(&mut self, target: &mut Gaussians) -> Result<(), SoftClipError> {
        if self.committed || !same_state(target, &self.before)? {
            return Err(SoftClipError::StaleHistory);
        }
        *target = self.after.clone();
        target.stamp = crate::selection::Stamp::new();
        self.after.stamp = target.stamp;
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
    /// No live input rows. A nonempty input may still yield an empty result.
    EmptyInput,
    InvalidGaussian {
        row: u32,
    },
    Storage(StorageError),
    StalePlan,
    StaleHistory,
}

impl From<StorageError> for SoftClipError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

// Keep the low part of the world sum for distances near a shifted face.
// Membership itself uses F5's exact closed-box predicate.
fn relative_bounds(
    point: [f64; 3],
    shift: [f64; 3],
    params: SoftClipParams,
) -> ([f64; 3], SoftClipParams) {
    let center = std::array::from_fn(|i| point[i] + shift[i]);
    let relative = |face: [f64; 3]| {
        std::array::from_fn(|i| {
            let high = center[i] - point[i];
            let low = (point[i] - (center[i] - high)) + (shift[i] - high);
            (face[i] - center[i]) - low
        })
    };
    (
        center,
        SoftClipParams {
            min: relative(params.min),
            max: relative(params.max),
            ..params
        },
    )
}

fn classify_row(
    source: &Gaussians,
    id: u32,
    params: SoftClipParams,
    contains: &impl Fn([f64; 3], [f64; 3]) -> bool,
) -> Result<SoftClipRow, SoftClipError> {
    let (point, shift) = source.world_parts(id)?;
    let (center, bounds) = relative_bounds(point, shift, params);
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
    let inside = contains(point, shift);
    let (class, external_relation) = if !inside {
        let relation = if ellipsoid_intersects_box(cov, q, linear, bounds) {
            SoftClipExternalRelation::Intersects
        } else {
            SoftClipExternalRelation::Disjoint
        };
        (SoftClipClass::External, Some(relation))
    } else if max_face_overflow(cov, bounds) > 0.0 {
        (SoftClipClass::CrossBoundary, None)
    } else {
        (SoftClipClass::Unchanged, None)
    };
    let factor = if class == SoftClipClass::CrossBoundary {
        contraction_factor(cov, bounds)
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
    if inside && max_face_overflow(after_covariance, bounds) > 0.0 {
        return Err(SoftClipError::InvalidGaussian { row: id });
    }
    let support_after = support_radius(after_covariance, params.sigma);
    let max_half_axis_after = after_linear.iter().copied().fold(0.0, f64::max) * params.sigma;
    let changed = after != logs;
    let removed = class == SoftClipClass::External;
    let opacity_logit = source.opacity_logit(id)?;
    let sh_dc = source.sh_dc(id)?;
    let preserved_attributes_fingerprint = preserved_attributes_fingerprint(source, id)?;
    Ok(SoftClipRow {
        id,
        class,
        external_relation,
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
        removed,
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

// Minimize ||diag(1/s) Rᵀ x||² on the box relative to the center.
// For an exterior center the minimum lies on a face, edge or vertex.
// The unconstrained minimum on x_i=d is d Σ[:,i]/Σ[i,i]. If outside
// that face, minimize on its edges, clamping to include their endpoints.
// Avoid inverting Σ: its condition number squares the axis ratio.
fn ellipsoid_intersects_box(
    cov: Mat3,
    q: QuaternionWxyz,
    scales: [f64; 3],
    bounds: SoftClipParams,
) -> bool {
    let limit = bounds.sigma.powi(2) * (1.0 + 16.0 * f64::EPSILON);
    let faces = |i: usize| [bounds.min[i], bounds.max[i]];
    let within = |i: usize, x: f64| bounds.min[i] <= x && x <= bounds.max[i];
    for i in 0..3 {
        let d = 0.0_f64.clamp(bounds.min[i], bounds.max[i]);
        if d * d > limit * cov.at(i, i) {
            return false;
        }
    }
    for i in 0..3 {
        for d in faces(i) {
            if d * d <= limit * cov.at(i, i)
                && (0..3).all(|j| j == i || within(j, d * cov.at(j, i) / cov.at(i, i)))
            {
                return true;
            }
        }
    }
    let inv =
        Mat3::from_diagonal(scales.map(f64::recip)).mul_mat(&q.to_rotation_matrix().transpose());
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    for i in 0..3 {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        let direction = inv.mul_vec3(unit(i));
        for y in faces(j) {
            for z in faces(k) {
                if !y.is_finite() || !z.is_finite() {
                    continue;
                }
                let mut x = [0.; 3];
                x[j] = y;
                x[k] = z;
                let offset = inv.mul_vec3(x);
                x[i] = (-dot(offset, direction) / dot(direction, direction))
                    .clamp(bounds.min[i], bounds.max[i]);
                let v = inv.mul_vec3(x);
                if dot(v, v) <= limit {
                    return true;
                }
            }
        }
    }
    false
}

fn support_radius(covariance: Mat3, sigma: f64) -> f64 {
    (0..3)
        .map(|axis| covariance.at(axis, axis).sqrt() * sigma)
        .fold(0., f64::max)
}

fn max_face_overflow(covariance: Mat3, bounds: SoftClipParams) -> f64 {
    let mut overflow: f64 = 0.0;
    for axis in 0..3 {
        let radius = covariance.at(axis, axis).sqrt() * bounds.sigma;
        let distance = (-bounds.min[axis]).min(bounds.max[axis]);
        overflow = overflow.max(radius - distance - bounds.tolerance);
    }
    overflow
}

fn contraction_factor(covariance: Mat3, bounds: SoftClipParams) -> f64 {
    let mut factor: f64 = 1.0;
    for axis in 0..3 {
        let radius = covariance.at(axis, axis).sqrt() * bounds.sigma;
        let distance = (-bounds.min[axis]).min(bounds.max[axis]);
        factor = factor.min((distance + bounds.tolerance) / radius);
    }
    factor.clamp(f64::MIN_POSITIVE, 1.0) * (1.0 - F32_ROUNDING_GUARD)
}

fn rounded_logs(logs: [f32; 3], factor: f64) -> [f32; 3] {
    std::array::from_fn(|i| {
        let target = f64::from(logs[i]) + factor.ln();
        let rounded = target as f32;
        // At large |log s| one f32 half-ulp exceeds the relative guard.
        if f64::from(rounded) > target {
            rounded.next_down()
        } else {
            rounded
        }
        .min(logs[i])
    })
}

fn unit(axis: usize) -> [f64; 3] {
    std::array::from_fn(|i| if i == axis { 1.0 } else { 0.0 })
}

fn fingerprint(source: &Gaussians) -> Result<u64, SoftClipError> {
    let mut hash = 0xcbf29ce484222325_u64;
    for id in source.active().iter()? {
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
        let mut add = |value: f32| {
            if !value.is_finite() {
                return Err(SoftClipError::InvalidGaussian { row: id });
            }
            hash_u32(&mut hash, value.to_bits());
            Ok(())
        };
        add(source.opacity_logit(id)?)?;
        for value in source.sh_dc(id)? {
            add(value)?;
        }
        for component in 0..source.columns().sh_rest.len() {
            add(source.sh_rest(id, component)?)?;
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
        removed: 0,
        active_after: rows.len(),
        external_intersects: 0,
        external_disjoint: 0,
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
        out.removed += usize::from(row.removed);
        if row.removed {
            out.active_after -= 1;
            match row.external_relation {
                Some(SoftClipExternalRelation::Intersects) => out.external_intersects += 1,
                Some(SoftClipExternalRelation::Disjoint) => out.external_disjoint += 1,
                None => {}
            }
        }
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
        if row.removed {
            if target.active().is_active(row.id)? {
                return Err(SoftClipError::InvalidGaussian { row: row.id });
            }
            continue;
        }
        if !row.changed {
            continue;
        }
        let (point, shift) = target.world_parts(row.id)?;
        let (_, bounds) = relative_bounds(point, shift, plan.params);
        let logs = target.log_scale(row.id)?;
        let q = QuaternionWxyz::from_raw(target.rotation_wxyz(row.id)?.map(f64::from))
            .map_err(|_| SoftClipError::InvalidGaussian { row: row.id })?;
        let cov = covariance(q, valid_scales(logs, row.id)?);
        if max_face_overflow(cov, bounds) > 0.0 {
            return Err(SoftClipError::InvalidGaussian { row: row.id });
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

fn same_state(left: &Gaussians, right: &Gaussians) -> Result<bool, SoftClipError> {
    Ok(left.stamp.revisions() == right.stamp.revisions()
        && fingerprint(left)? == fingerprint(right)?)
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
                log_scales: std::array::from_fn(|axis| Column::filled(centers.len(), logs[axis])),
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
        assert!(plan.rows()[0].changed);
        let report = plan.apply(&mut source).unwrap();
        assert_eq!(report.changed, 1);
        assert_eq!(source.rotation_wxyz(0).unwrap(), original);
        assert!(source.log_scale(0).unwrap()[0] < -2.0);
    }

    #[test]
    fn external_rows_are_removed_and_aabb_false_positive_is_disjoint() {
        let mut source = gaussian(
            &[[1.2, 0., 0.], [1.5, 1.5, 0.]],
            [-1.609_438; 3],
            [1., 0., 0., 0.],
        );
        let plan = SoftClipPlan::preview(&source, SoftClipParams::new([-1.; 3], [1.; 3])).unwrap();
        let preview = plan.report();
        assert_eq!(preview.external, 2);
        assert_eq!(preview.external_intersects, 1);
        assert_eq!(preview.external_disjoint, 1);
        assert_eq!(preview.removed_ids().collect::<Vec<_>>(), [0, 1]);
        assert_eq!(
            preview.rows[0].external_relation,
            Some(SoftClipExternalRelation::Intersects)
        );
        assert_eq!(
            preview.rows[1].external_relation,
            Some(SoftClipExternalRelation::Disjoint)
        );
        let committed = plan.apply(&mut source).unwrap();
        assert_eq!(preview, committed);
        assert_eq!(source.active_count().unwrap(), 0);
        assert_eq!(source.active().words().get(0), Ok(0));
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
        let mut source = gaussian(&[[0.9, 0., 0.], [2., 0., 0.]], [-2.; 3], [1., 0., 0., 0.]);
        let stamp = source.stamp;
        let p = SoftClipParams::new([-1.; 3], [1.; 3]);
        let plan = source.soft_clip_preview(p).unwrap();
        assert_eq!(source.stamp, stamp);
        for min in [[1., 0., 0.], [2.; 3], [f64::NAN; 3], [f64::NEG_INFINITY; 3]] {
            assert_eq!(
                source.soft_clip_world_box(SoftClipParams { min, ..p }),
                Err(SoftClipError::InvalidBox)
            );
        }
        for sigma in [0., -1., 1e6 + 1., f64::INFINITY, f64::NAN] {
            assert_eq!(
                source.soft_clip_world_box(SoftClipParams { sigma, ..p }),
                Err(SoftClipError::InvalidSigma)
            );
        }
        for tolerance in [-1., 1.01, f64::INFINITY, f64::NAN] {
            assert_eq!(
                source.soft_clip_world_box(SoftClipParams { tolerance, ..p }),
                Err(SoftClipError::InvalidTolerance)
            );
        }
        assert_eq!(source.stamp, stamp);
        assert_eq!(source.active_count().unwrap(), 2);
        assert_eq!(source.log_scale(0).unwrap(), [-2.; 3]);
        assert_eq!(plan.apply(&mut source).unwrap(), plan.report());
    }

    #[test]
    fn tangent_face_is_unchanged_and_anisotropic_axes_are_distinct() {
        let source = gaussian(
            &[[0.6666667, 0., 0.]],
            [-2.1972246, -3.0, -5.0],
            [1., 0., 0., 0.],
        );
        let plan = SoftClipPlan::preview(
            &source,
            SoftClipParams {
                min: [-1.; 3],
                max: [1.; 3],
                sigma: 3.0,
                tolerance: 1.0e-4,
            },
        )
        .unwrap();
        assert_eq!(plan.rows()[0].class, SoftClipClass::Unchanged);
        assert_eq!(plan.rows()[0].before_log_scale, [-2.1972246, -3.0, -5.0]);
        assert_eq!(
            plan.rows()[0].after_log_scale,
            plan.rows()[0].before_log_scale
        );
    }

    #[test]
    fn invalid_quaternion_and_nonfinite_log_scale_fail_without_writes() {
        for (logs, rotation) in [
            ([-2.0; 3], [0.0, 0.0, 0.0, 0.0]),
            ([-2.; 3], [1e-8, 0., 0., 0.]),
            ([-2.; 3], [1., f32::NAN, 0., 0.]),
            ([-2.; 3], [1., 0., f32::INFINITY, 0.]),
            ([0., 0., f32::NEG_INFINITY], [1., 0., 0., 0.]),
            ([f32::NAN, -2.0, -2.0], [1.0, 0.0, 0.0, 0.0]),
            ([f32::INFINITY, -2.0, -2.0], [1.0, 0.0, 0.0, 0.0]),
        ] {
            let mut source = gaussian(&[[0., 0., 0.]], logs, rotation);
            let stamp = source.stamp;
            assert!(matches!(
                source.soft_clip_world_box(SoftClipParams::new([-1.; 3], [1.; 3])),
                Err(SoftClipError::InvalidGaussian { row: 0 })
            ));
            assert_eq!(source.stamp, stamp);
            assert_eq!(
                source.log_scale(0).unwrap().map(f32::to_bits),
                logs.map(f32::to_bits)
            );
        }
    }
}
