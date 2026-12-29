//! Rank-revealing right orthogonal change of basis before Jacobi SVD.
//! Keep cancellation-prone products exact until each column has its own scale.
use super::{Axis, Error, Mat3, Pose};
use crate::deform::{N, Vector};
use std::array::from_fn;

fn dot(a: &Vector, b: &Vector) -> N {
    (0..3).fold(N::new(0.), |sum, i| sum.add(&a[i].mul(&b[i])))
}

fn cross(a: &Vector, b: &Vector) -> Vector {
    from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        a[j].mul(&b[k]).sub(&a[k].mul(&b[j]))
    })
}

/// The exact P1 orientation gates the field. Its rounded matrix must still
/// support a positive volume for the SVD, even if det is outside f64 range.
pub(super) fn log_det(f: Mat3) -> Result<f64, Error> {
    let [a, b, c] = f.cols.map(|v| v.map(N::new));
    let det = dot(&a, &cross(&b, &c));
    if !det.sign().is_gt() {
        return Err(Error::IllConditioned);
    }
    Ok(det.ln_ratio(&N::new(1.)))
}

// Rows of F R, multiplied by the common squared quaternion norm.
// Rotate each row by the conjugate, retaining all terms of the quadratic.
fn rows(pose: Pose, f: Mat3) -> ([Vector; 3], N) {
    // Keep all input bits through F R_num. Even one ulp of independent
    // normalization error can dominate a column under oblique stretch.
    let [w, x, y, z] = pose.rotation.homogeneous().map(N::new);
    let u = [x, y, z];
    let ww = w.mul(&w);
    let uu = dot(&u, &u);
    let diag = ww.clone().sub(&uu);
    let m = from_fn(|i| {
        let v = f.row(i).map(N::new);
        let uv = dot(&u, &v);
        let vu = cross(&v, &u);
        from_fn(|j| {
            let t = uv.mul(&u[j]).add(&w.mul(&vu[j]));
            diag.mul(&v[j]).add(&t).add(&t)
        })
    });
    (m, ww.add(&uu))
}

// Similarities need no pivoting. Keep the original column order, rounding
// each entry of F R / factor once, even when the dot product cancels.
pub(super) fn unpivoted(pose: Pose, f: Mat3, factor: f64) -> Mat3 {
    let (rows, norm_sq) = rows(pose, f);
    let denom = norm_sq.mul(&N::new(factor));
    Mat3::from_rows(rows.map(|row| row.map(|x| x.ratio(&denom))))
}

fn longest(vectors: &[Vector; 3]) -> usize {
    let mut best = 0;
    let lengths = vectors.each_ref().map(|v| dot(v, v));
    for i in 1..3 {
        if lengths[i].clone().sub(&lengths[best]).sign().is_gt() {
            best = i;
        }
    }
    best
}

// Pivoted QR of M^T. Choose the longest row a, then the row with the
// largest area against a. The normal c and b=c×a complete a right-handed
// frame. In pivot order M Q is triangular and each pivot bounds its column.
// M Q has exactly the same left singular vectors and singular values as M.
pub(super) fn axes(pose: Pose, f: Mat3) -> Result<[Axis; 3], Error> {
    let (rows, norm_sq) = rows(pose, f);
    let scale = pose.scale.as_log_array().map(|l| {
        // Split the exponent so even subnormal s retains full precision.
        let root = N::new((0.5 * l).exp());
        root.mul(&root)
    });
    let m = rows.map(|row| from_fn(|j| row[j].mul(&scale[j])));
    let i = longest(&m);
    let a = &m[i];
    let normals = m.each_ref().map(|v| cross(a, v));
    let j = longest(&normals);
    if i == j {
        return Err(Error::IllConditioned);
    }
    let c = &normals[j];
    let b = cross(c, a);
    let project = |v: &Vector| {
        let col = m.each_ref().map(|r| dot(r, v));
        let square = dot(&col, &col);
        // The column norm is squared, so remove the common ||q||^4
        // inside ln_ratio, before either operand is converted to f64.
        let denom = dot(v, v).mul(&norm_sq.mul(&norm_sq));
        if !square.sign().is_gt() || !denom.sign().is_gt() {
            return Err(Error::IllConditioned);
        }
        // Dividing by the largest component precedes conversion to f64.
        let mut max = N::new(0.);
        for x in &col {
            let magnitude = if x.sign().is_lt() {
                N::new(0.).sub(x)
            } else {
                x.clone()
            };
            if magnitude.clone().sub(&max).sign().is_gt() {
                max = magnitude;
            }
        }
        let mut axis = Axis::new(col.map(|x| x.ratio(&max)), 0.)?;
        axis.log_gain = 0.5 * square.ln_ratio(&denom);
        Ok(axis)
    };
    // Return each column to its pivot coordinate. An odd permutation
    // also reverses the last normal. This keeps the basis right-handed
    // and represents tiny tilts near a coordinate frame as small quaternion
    // components instead of differences of nearly equal large components.
    let mut last = project(c)?;
    if j != (i + 1) % 3 {
        last.direction = last.direction.map(|x| -x);
    }
    let mut axes = [last; 3];
    axes[i] = project(a)?;
    axes[j] = project(&b)?;
    Ok(axes)
}
