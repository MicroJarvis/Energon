//! Transport radiance by the right polar rotation of the full P1 gradient,
//! independently of the Gaussian's ellipsoid eigenframe.
use super::{Differential, LocalField, Orientation};
use crate::{Gaussians, Mat3, ShRotation, StorageError};
use energon_core::PAGE_LEN;
use std::array::from_fn;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolarError {
    NonFinite,
    Folded,
    Singular,
    IllConditioned,
    Unresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Storage(StorageError),
    Field(u32, super::Error),
    Polar(u32, PolarError),
    InvalidSh(u32),
}

impl From<StorageError> for Error {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn divide(a: Mat3, scale: f64) -> Mat3 {
    Mat3::from_cols(a.cols.map(|col| col.map(|x| x / scale)))
}

// One-sided Jacobi. Maintain A = F V, orthogonalizing column pairs of A
// directly to avoid squaring the condition number in a normal matrix.
fn rotation(mut a: Mat3) -> Result<Mat3, PolarError> {
    let mut v = Mat3::IDENTITY;
    for _ in 0..16 {
        let mut converged = true;
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            let (x, y) = (a.col(i), a.col(j));
            let (xx, yy, xy) = (dot(x, x), dot(y, y), dot(x, y));
            if xy.abs() <= 4. * f64::EPSILON * xx.sqrt() * yy.sqrt() {
                continue;
            }
            converged = false;
            // Smaller root of xy*t² + (yy-xx)*t - xy = 0, |t| <= 1.
            let h = (yy - xx) * 0.5;
            let t = xy / (h + h.hypot(xy).copysign(h));
            let c = (1. + t * t).sqrt().recip();
            for m in [&mut a, &mut v] {
                let (p, q) = (m.col(i), m.col(j));
                m.cols[i] = from_fn(|k| c * (p[k] - t * q[k]));
                m.cols[j] = from_fn(|k| c * (q[k] + t * p[k]));
            }
        }
        if converged {
            let sigma = a.cols.map(|p| dot(p, p).sqrt());
            let largest = sigma.into_iter().fold(0., f64::max);
            for (col, s) in a.cols.iter_mut().zip(sigma) {
                if s == 0. {
                    return Err(PolarError::Singular);
                }
                if s <= 1e-12 * largest {
                    return Err(PolarError::IllConditioned);
                }
                *col = col.map(|x| x / s);
            }
            return Ok(a.mul_mat(&v.transpose()));
        }
    }
    Err(PolarError::Unresolved)
}

// Cholesky pivots on the returned stretch after scaling back to O(1).
fn positive(s: Mat3) -> bool {
    let [[a, b, c], [_, d, e], [_, _, f]] = s.cols;
    if a <= 0. {
        return false;
    }
    let d = d - b * b / a;
    let e = e - b * c / a;
    d > 0. && f - c * c / a - e * e / d > 0.
}

/// Return (R, S) with F = R S, det R = +1 and S symmetric positive definite.
/// Positive P1 orientation is necessary even when rounding changes the sign.
/// Reject condition numbers >= 1e12 and unverifiable binary64 factors.
pub fn right_polar(d: &Differential) -> Result<(Mat3, Mat3), PolarError> {
    if !d.f.is_finite() || !super::finite(d.v) || d.determinant.is_some_and(|x| !x.is_finite()) {
        return Err(PolarError::NonFinite);
    }
    match d.orientation {
        Orientation::Singular => return Err(PolarError::Singular),
        Orientation::Folded => return Err(PolarError::Folded),
        Orientation::Positive => {}
    }
    if d.f == Mat3::IDENTITY {
        return Ok((d.f, d.f));
    }
    let scale = d.f.max_abs();
    if scale == 0. {
        return Err(PolarError::Singular);
    }
    let f = divide(d.f, scale);
    let r = rotation(f)?;
    if r.determinant() < 0. {
        return Err(PolarError::Folded);
    }
    let b = r.transpose().mul_mat(&f);
    let s = Mat3::from_cols(from_fn(|j| from_fn(|i| (b.at(i, j) + b.at(j, i)) * 0.5))).scale(scale);
    let normalized = divide(s, scale);
    const TOL: f64 = 1e-13;
    if !r.is_finite()
        || !r.is_orthogonal(TOL)
        || (r.determinant() - 1.).abs() > TOL
        || !s.is_finite()
        || !positive(normalized)
        || r.mul_mat(&normalized).max_abs_diff(&f) > TOL
    {
        return Err(PolarError::Unresolved);
    }
    Ok((r, s))
}

/// One planar RGB band at one physical row. Accumulate in binary64 and
/// reject overflow on narrowing to the asset's binary32 columns.
fn band<const N: usize>(
    m: &[[f64; N]; N],
    planes: &mut [Vec<f32>],
    i: usize,
    row: u32,
) -> Result<(), Error> {
    let x: [f64; N] = from_fn(|k| f64::from(planes[k][i]));
    for (out, weights) in planes.iter_mut().zip(m) {
        let value = weights.iter().zip(x).map(|(a, b)| a * b).sum::<f64>() as f32;
        if !value.is_finite() {
            return Err(Error::InvalidSh(row));
        }
        out[i] = value;
    }
    Ok(())
}

/// Stage the SH edit on a COW copy. Evaluate each active physical row once,
/// including SH0. No draft escapes on a failed field, read, solve or write.
/// The caller can reuse a P1 differential across a rigid region.
pub fn rotate_sh(
    gs: &Gaussians,
    mut sample: impl FnMut(u32) -> Result<Differential, super::Error>,
) -> Result<Gaussians, Error> {
    let mut draft = gs.clone();
    let cols = gs.columns();
    let stride = cols.sh_rest.len() / 3;
    let mut pages = cols
        .sh_dc
        .iter()
        .chain(&cols.sh_rest)
        .map(|col| col.chunks())
        .collect::<Vec<_>>();
    for page in 0..cols.opacity_logits.chunks().len() {
        let mut data = pages
            .iter_mut()
            .map(|p| p.next().ok_or(StorageError::OutOfBounds)?)
            .collect::<Result<Vec<_>, _>>()?;
        let mut changed = false;
        for row in gs.active().iter_page(page)? {
            let i = row as usize % PAGE_LEN;
            if data.iter().any(|plane| !plane[i].is_finite()) {
                return Err(Error::InvalidSh(row));
            }
            let d = sample(row).map_err(|e| Error::Field(row, e))?;
            let (r, _) = right_polar(&d).map_err(|e| Error::Polar(row, e))?;
            // Bypass even an identity dot product to preserve signed zero.
            if stride == 0 || r == Mat3::IDENTITY {
                continue;
            }
            let sh = ShRotation::from_orthogonal(r)
                .map_err(|_| Error::Polar(row, PolarError::Unresolved))?;
            for channel in data[3..].chunks_exact_mut(stride) {
                band(sh.d1(), channel, i, row)?;
                if stride >= 8 {
                    band(sh.d2(), &mut channel[3..], i, row)?;
                }
                if stride == 15 {
                    band(sh.d3(), &mut channel[8..], i, row)?;
                }
            }
            changed = true;
        }
        if changed {
            draft.write_sh_page(page * PAGE_LEN, &data[3..])?;
        }
    }
    Ok(draft)
}

impl LocalField<'_> {
    /// Transport appearance at registered centres in the same frame and
    /// geodesic chart as P1. Supply None for Euclidean queries.
    pub fn rotate_sh(
        &self,
        gs: &Gaussians,
        proxy: impl Fn(u32) -> Option<u32>,
    ) -> Result<Gaussians, Error> {
        rotate_sh(gs, |row| self.center(gs, row, proxy(row)))
    }
}
