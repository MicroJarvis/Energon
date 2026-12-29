//! Direct left singular vectors and log singular values of F R diag(s).
//! These axes describe shape only. They are not the polar rotation of F.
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
    /// Leaving this row untouched would preserve a non-unit storage quaternion.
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
        let factor = d.f.max_abs();
        if factor == 0. {
            return Err(Error::IllConditioned);
        }
        // Divide componentwise, since the reciprocal may overflow for a tiny F.
        let f = Mat3::from_cols(d.f.cols.map(|v| v.map(|x| x / factor)));
        let m = f.mul_mat(&self.rotation.to_rotation_matrix());
        let log = self.scale.as_log_array();
        let axis = |i| Axis::new(m.col(i), 0.);
        let mut axes = [axis(0)?, axis(1)?, axis(2)?];
        // P1-positive jets can still lose rank in storage. A small relative
        // volume after R alone is inconclusive for a strong axial stretch,
        // so check the column directions before rotation as well.
        if Mat3::from_cols(axes.map(|a| a.direction))
            .determinant()
            .abs()
            <= 8. * f64::EPSILON
        {
            let mut basis = f;
            for v in &mut basis.cols {
                *v = Axis::new(*v, 0.)?.direction;
            }
            if basis.determinant().abs() <= 8. * f64::EPSILON {
                return Err(Error::IllConditioned);
            }
        }
        for _ in 0..16 {
            let mut changed = false;
            for (i, j) in [(0, 1), (0, 2), (1, 2)] {
                changed |= orthogonalize(&mut axes, log, i, j)?;
            }
            if !changed {
                // All pair rotations have determinant +1. Reject any loss of
                // handedness rather than turning a failed solve into a reflection.
                let u = Mat3::from_cols(axes.map(|a| a.direction));
                let rotation = QuaternionWxyz::from_rotation_matrix(u)?;
                let scale = LogScale::new(from_fn(|i| log[i] + (axes[i].log_gain + factor.ln())))?;
                return Ok(Self { rotation, scale });
            }
        }
        Err(Error::IllConditioned)
    }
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
        sample: impl FnOnce(Point) -> Result<Differential, super::Error>,
    ) -> Result<(), Error> {
        let p = from_fn(|i| f64::from(self.centers[i][k]));
        if !finite(p) {
            return Err(Error::NonFinite);
        }
        let raw = from_fn(|i| f64::from(self.rotations[i][k]));
        let pose = Pose {
            rotation: QuaternionWxyz::from_raw(raw)?,
            scale: LogScale::new(from_fn(|i| f64::from(self.scales[i][k])))?,
        };
        let d = sample(p).map_err(Error::Field)?;
        let next = pose.transformed(d)?;
        for (i, col) in self.centers.iter_mut().enumerate() {
            let value = (p[i] + d.v[i]) as f32;
            if !value.is_finite() {
                return Err(Error::NonFinite);
            }
            if value != col[k] {
                col[k] = value;
                self.moved = true;
            }
        }
        if d.f == Mat3::IDENTITY {
            // Preserve every original bit, including the quaternion sign. Allow
            // for rounding the four components of a unit quaternion to f32.
            if (raw.iter().map(|x| x * x).sum::<f64>() - 1.).abs() > 2. * f64::from(f32::EPSILON) {
                return Err(Error::NonUnitRotation);
            }
            return Ok(());
        }
        let stored = next.scale.as_log_array().map(|x| x as f32);
        // Rounding a valid log to storage precision can cross an exponential
        // range boundary. Check before publication.
        LogScale::new(stored.map(f64::from))?;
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
