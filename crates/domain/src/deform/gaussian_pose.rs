//! Direct left singular vectors and log singular values of F R diag(s).
//! These axes describe shape only. They are not the polar rotation of F.
mod precise;

use super::{Differential, LocalField, Orientation, finite};
use crate::{
    ContractError, Gaussians, LogScale, Mat3, QuaternionWxyz, StorageError,
    coord::dot3,
    weight_field::{self, Point},
};
use energon_core::{Column, PAGE_LEN};
use std::array::from_fn;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    /// Active right-handed unit quaternion, wxyz. Both signs describe the same axes.
    pub rotation: QuaternionWxyz,
    /// Natural logs of standard deviations in the same frame as the gradient.
    pub scale: LogScale,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    Field(super::Error),
    Orientation(Orientation),
    NonFinite,
    /// The stored quaternion is outside the rounding envelope of a unit vector.
    NonUnitRotation,
    /// Rounded F lost rank or the singular directions could not be resolved.
    IllConditioned,
    Attribute(ContractError),
    Storage(StorageError),
}

impl From<ContractError> for Error {
    fn from(value: ContractError) -> Self {
        Self::Attribute(value)
    }
}

impl From<StorageError> for Error {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

// A column of M V, represented as s_i * exp(log_gain) * direction. Keep exponents
// separate even within one pair: exp(700) and exp(-700) may coexist.
#[derive(Clone, Copy)]
struct Axis {
    direction: Point,
    log_gain: f64,
}

impl Axis {
    fn new(v: Point, log_factor: f64) -> Result<Self, Error> {
        // Normalized F bounds v above. A tiny individual column can still
        // have a squared norm below the binary64 subnormal range.
        let square = dot3(v, v);
        if square < f64::MIN_POSITIVE {
            let max = v.into_iter().map(f64::abs).fold(0., f64::max);
            if max == 0. {
                return Err(Error::IllConditioned);
            }
            return Self::new(v.map(|x| x / max), log_factor + max.ln());
        }
        let length = square.sqrt();
        if length == 0. || !length.is_finite() {
            return Err(Error::IllConditioned);
        }
        Ok(Self {
            direction: v.map(|x| x / length),
            log_gain: log_factor + length.ln(),
        })
    }
}

// One-sided Jacobi. Rotate the longer column a and shorter b to
// c(a + t b), c(b - t a). For r = |b|/|a| solve directly for k = t/r.
// Even when r underflows, the correction k to the small direction survives.
fn orthogonalize(
    axes: &mut [Axis; 3],
    log: Point,
    mut i: usize,
    mut j: usize,
) -> Result<bool, Error> {
    // Accumulate small changes separately from potentially large input logs.
    let delta = (log[j] - log[i]) + (axes[j].log_gain - axes[i].log_gain);
    if delta > 0. {
        std::mem::swap(&mut i, &mut j);
    }
    let (a, b) = (axes[i], axes[j]);
    let rho = dot3(a.direction, b.direction);
    if rho.abs() <= 8. * f64::EPSILON {
        return Ok(false);
    }
    let r = (-delta.abs()).exp();
    let gap = (1. - r) * (1. + r);
    let k = (2. * rho) / (gap + gap.hypot(2. * rho * r));
    let t = k * r;
    let log_c = -0.5 * (t * t).ln_1p();
    axes[i] = Axis::new(
        from_fn(|l| (t * r).mul_add(b.direction[l], a.direction[l])),
        a.log_gain + log_c,
    )?;
    axes[j] = Axis::new(
        from_fn(|l| (-k).mul_add(a.direction[l], b.direction[l])),
        b.log_gain + log_c,
    )?;
    Ok(true)
}

impl Pose {
    /// Consume a complete P1 differential. Its exact orientation precedes
    /// rounding of F. A rounded determinant of zero or None is not a sign.
    /// Keep the input axis order for rigid motions and skip negligible
    /// correlations in repeated singular subspaces instead of sorting axes.
    pub fn transformed(self, d: Differential) -> Result<Self, Error> {
        if d.orientation != Orientation::Positive {
            return Err(Error::Orientation(d.orientation));
        }
        if !d.f.is_finite() || !finite(d.v) || d.determinant.is_some_and(|v| !v.is_finite()) {
            return Err(Error::NonFinite);
        }
        if d.f == Mat3::IDENTITY {
            return Ok(self);
        }
        let log = self.scale.as_log_array();
        let volume = precise::log_det(d.f)?;
        let factor = d.f.max_abs();
        let offset = factor.ln();
        // A signed axis permutation followed by positive diagonal stretch
        // is already an SVD. Preserve the frame even for tied singular values.
        let q = self.rotation.homogeneous();
        let diagonal = [0, 1, 2].map(|i| d.f.at(i, i));
        if d.f == Mat3::from_diagonal(diagonal)
            && diagonal.iter().all(|&x| x > 0.)
            && is_axis_permutation(q)
        {
            let r = self.rotation.to_rotation_matrix();
            let scale = LogScale::new(from_fn(|i| {
                let col = r.col(i);
                let j = if col[0] != 0. {
                    0
                } else if col[1] != 0. {
                    1
                } else {
                    2
                };
                log[i] + diagonal[j].ln()
            }))?;
            return Ok(Self {
                rotation: self.rotation.canonicalize(),
                scale,
            });
        }
        // Use the ordinary product only when det(F / max_abs(F)) has at
        // most eight leading zero bits. Otherwise even a unit-length input
        // column can lose decisive bits in F R. This only selects precision.
        let norm_sq = q.iter().map(|x| x * x).sum::<f64>();
        if volume - 3. * offset > -8. * std::f64::consts::LN_2 && norm_sq < f64::MAX / 8. {
            // Multiply before dividing by the common norm, just as in the
            // Wide path. A small determinant or an unresolved column goes
            // straight to the original coefficients, never a rounded R.
            let f = Mat3::from_cols(d.f.cols.map(|v| v.map(|x| x / factor)));
            let r = QuaternionWxyz::rotation_numerator(q);
            let product = f.mul_mat(&r);
            // Even well-conditioned stretches can nearly cancel individual
            // dot products. Recompute when at least 22 leading bits may
            // be lost, including one-ulp f32 neighbours. This selects the
            // solver only. Similarities preserve the input principal axes.
            let cancellation = (0..3).any(|i| {
                (0..3).any(|j| {
                    let bound = dot3(f.row(i).map(f64::abs), r.col(j).map(f64::abs));
                    product.at(i, j).abs() < bound * 2. * f64::from(f32::EPSILON)
                })
            });
            let m = if !cancellation {
                Some(product.scale(norm_sq.recip()))
            } else {
                f.extract_similarity(32. * f64::EPSILON)
                    .map(|_| precise::unpivoted(self, d.f, factor))
            };
            if let Some(m) = m
                && let [Ok(a), Ok(b), Ok(c)] = m.cols.map(|v| Axis::new(v, 0.))
                && let Ok(pose) = solve([a, b, c], log, offset, volume)
            {
                return Ok(pose);
            }
        }
        // The precise columns already include the scales and F's magnitude.
        solve(
            precise::axes(self, d.f)?,
            [0.; 3],
            0.,
            volume + log.iter().sum::<f64>(),
        )
    }
}

// The signed coordinate permutations in SO(3) have one, two or four
// equal-magnitude nonzero quaternion components. Test those bits directly:
// a zero in a rounded rotation matrix is not evidence of an exact zero.
fn is_axis_permutation(q: [f64; 4]) -> bool {
    let max = q.into_iter().map(f64::abs).fold(0., f64::max);
    q.iter().all(|&x| x == 0. || x.abs() == max)
        && matches!(q.iter().filter(|&&x| x != 0.).count(), 1 | 2 | 4)
}

fn solve(mut axes: [Axis; 3], log: Point, offset: f64, expected_gain: f64) -> Result<Pose, Error> {
    for _ in 0..16 {
        let mut changed = false;
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            changed |= orthogonalize(&mut axes, log, i, j)?;
        }
        if !changed {
            // All pair rotations have determinant +1. Reject any loss of
            // handedness rather than turning a failed solve into a reflection.
            // Product of singular values must be det(F) times the input
            // scale product. Compare log gains to avoid overflow and
            // cancellation of large input logs on the common path.
            let gain = axes.map(|a| a.log_gain + offset);
            let budget = 64. * f64::EPSILON * (1. + gain.iter().map(|x| x.abs()).sum::<f64>());
            if (gain.iter().sum::<f64>() - expected_gain).abs() > budget {
                return Err(Error::IllConditioned);
            }
            let u = Mat3::from_cols(axes.map(|a| a.direction));
            let rotation = QuaternionWxyz::from_rotation_matrix(u)?;
            let scale = LogScale::new(from_fn(|i| log[i] + gain[i]))?;
            return Ok(Pose { rotation, scale });
        }
    }
    Err(Error::IllConditioned)
}

/// On failure no draft escapes. For page errors row is the first physical
/// row of that page. Attribute and field errors identify the exact row.
#[derive(Debug, PartialEq)]
pub struct BatchError {
    pub row: u32,
    pub cause: Error,
}

fn read<const N: usize>(
    cols: &[Column<f32>; N],
    start: usize,
    len: usize,
) -> Result<[Vec<f32>; N], Error> {
    let mut page = from_fn(|_| vec![0.; len]);
    for (col, values) in cols.iter().zip(&mut page) {
        col.read(start, values)?;
    }
    Ok(page)
}

struct Page {
    centers: [Vec<f32>; 3],
    scales: [Vec<f32>; 3],
    rotations: [Vec<f32>; 4],
    moved: bool,
    shaped: bool,
}

impl Page {
    fn load(gs: &Gaussians, start: usize, len: usize) -> Result<Self, Error> {
        let c = gs.columns();
        Ok(Self {
            centers: read(&c.centers, start, len)?,
            scales: read(&c.log_scales, start, len)?,
            rotations: read(&c.rotations_wxyz, start, len)?,
            moved: false,
            shaped: false,
        })
    }

    fn update(
        &mut self,
        k: usize,
        sample: impl FnOnce(Point) -> Result<(Differential, Point), super::Error>,
    ) -> Result<(), Error> {
        let p = from_fn(|i| f64::from(self.centers[i][k]));
        if !finite(p) {
            return Err(Error::NonFinite);
        }
        let raw: [f64; 4] = from_fn(|i| f64::from(self.rotations[i][k]));
        if !raw.iter().all(|x| x.is_finite()) {
            return Err(ContractError::NonFiniteValue {
                field: "rot",
                index: None,
            }
            .into());
        }
        // Reject all finite non-unit storage, including zero, before any
        // normalization. The same f32 rounding allowance applies to every F.
        if (raw.iter().map(|x| x * x).sum::<f64>() - 1.).abs() > 2. * f64::from(f32::EPSILON) {
            return Err(Error::NonUnitRotation);
        }
        let pose = Pose {
            rotation: QuaternionWxyz::from_raw_preserve_sign(raw)?,
            scale: LogScale::new(from_fn(|i| f64::from(self.scales[i][k])))?,
        };
        let (d, target) = sample(p).map_err(Error::Field)?;
        let next = pose.transformed(d)?;
        for (i, col) in self.centers.iter_mut().enumerate() {
            let value = target[i] as f32;
            if !value.is_finite() {
                return Err(Error::NonFinite);
            }
            if value != col[k] {
                col[k] = value;
                self.moved = true;
            }
        }
        let stored = next.scale.as_log_array().map(|x| x as f32);
        // The f64 Pose has a wider domain than a renderable f32 draft.
        // Test the actual activation after rounding, including unchanged rows.
        for x in stored {
            let sigma = x.exp();
            if !sigma.is_finite() || sigma <= 0. {
                return Err(ContractError::InvalidScale {
                    value: x.into(),
                    detail: "f32 exp(log_scale) must be finite and strictly positive",
                    index: None,
                }
                .into());
            }
        }
        if d.f == Mat3::IDENTITY {
            return Ok(());
        }
        for (col, x) in self.scales.iter_mut().zip(stored) {
            col[k] = x;
        }
        for (col, x) in self.rotations.iter_mut().zip(next.rotation.as_array()) {
            col[k] = x as f32;
        }
        self.shaped = true;
        Ok(())
    }
}

/// Deform a private Gaussian draft from P1 samples (e.g. cached for a shared
/// binding). The callback receives the physical row and original local centre.
/// Only active centres, log scales and rotations can change. SH is separate.
pub fn deform(
    gs: &Gaussians,
    mut sample: impl FnMut(u32, Point) -> Result<Differential, super::Error>,
) -> Result<Gaussians, BatchError> {
    deform_to(gs, |row, p| {
        let d = sample(row, p)?;
        Ok((d, from_fn(|i| p[i] + d.v[i])))
    })
}

// Proxy transport already knows the absolute destination. Subtracting and
// re-adding a distant source could erase a small destination completely.
pub(crate) fn deform_to(
    gs: &Gaussians,
    mut sample: impl FnMut(u32, Point) -> Result<(Differential, Point), super::Error>,
) -> Result<Gaussians, BatchError> {
    let mut draft = gs.clone();
    let n = gs.columns().centers[0].len();
    for start in (0..n).step_by(PAGE_LEN) {
        let page_error = |cause| BatchError {
            row: start as u32,
            cause,
        };
        let rows = gs
            .active()
            .iter_page(start / PAGE_LEN)
            .map_err(|e| page_error(e.into()))?;
        let mut page = Page::load(gs, start, (n - start).min(PAGE_LEN)).map_err(page_error)?;
        for row in rows {
            page.update(row as usize - start, |p| sample(row, p))
                .map_err(|cause| BatchError { row, cause })?;
        }
        if page.moved || page.shaped {
            draft
                .write_geometry_page(
                    start,
                    if page.moved { &page.centers } else { &[] },
                    if page.shaped { &page.scales } else { &[] },
                    if page.shaped { &page.rotations } else { &[] },
                )
                .map_err(|e| page_error(e.into()))?;
        }
    }
    Ok(draft)
}

impl LocalField<'_> {
    /// Sample the same complete weighted field as the mesh at each registered
    /// centre. Geodesic weights require a bound proxy vertex per active row.
    pub fn deform_gaussians(
        &self,
        gs: &Gaussians,
        mut proxy: impl FnMut(u32) -> Option<u32>,
    ) -> Result<Gaussians, BatchError> {
        deform(gs, |row, p| {
            let origin = gs.origin_shift().ok_or(weight_field::Error::UnitUnknown)?;
            let x = self.weights.registered_position(p, origin)?;
            let w = self.weights.evaluate_position(&x, proxy(row))?;
            self.field.weighted_position(&x, w)
        })
    }
}
