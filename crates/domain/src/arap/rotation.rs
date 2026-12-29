//! Proper polar factor of sum(w * deformed * reference^T).
use super::*;

pub(super) type Matrix = [Point; 3];

pub(super) fn apply(m: Matrix, p: Point) -> Point {
    m.map(|row| dot(row, p))
}

pub(super) fn accumulate(c: &mut Matrix, q: Point, p: Point, w: f64) {
    for (row, x) in c.iter_mut().zip(q) {
        *row = add(*row, scale(p, w * x));
    }
}

fn rotate(m: &mut Matrix, i: usize, j: usize, c: f64, s: f64) {
    for row in m {
        (row[i], row[j]) = (c * row[i] - s * row[j], s * row[i] + c * row[j]);
    }
}

fn frame(a: Point, b: Point) -> Matrix {
    let x = scale(a, norm(a).recip());
    let z = cross(x, b);
    let z = scale(z, norm(z).recip());
    [x, cross(z, x), z]
}

pub(super) fn polar(mut m: Matrix) -> Result<Matrix> {
    // Normalize before forming dot products, including subnormal-scale
    // reference coordinates and large, finite trial displacements.
    let max = m.iter().flatten().map(|x| x.abs()).fold(0., f64::max);
    if max == 0. || !max.is_finite() {
        return Err(Error::IllConditioned);
    }
    m = m.map(|row| row.map(|x| x / max));
    let mut v = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    // One-sided Jacobi SVD. Orthogonalize columns of M V without
    // squaring the covariance's condition number in an eigensolve.
    for _ in 0..16 {
        let mut done = true;
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            let a = m.map(|r| r[i]);
            let b = m.map(|r| r[j]);
            let (aa, bb, ab) = (dot(a, a), dot(b, b), dot(a, b));
            if ab.abs() <= 1e-14 * aa.sqrt() * bb.sqrt() {
                continue;
            }
            done = false;
            let tau = (bb - aa) / (2. * ab);
            let t = tau.signum() / (tau.abs() + tau.hypot(1.));
            let c = (1. + t * t).sqrt().recip();
            rotate(&mut m, i, j, c, t * c);
            rotate(&mut v, i, j, c, t * c);
        }
        if done {
            let lengths = [0, 1, 2].map(|i| norm(m.map(|r| r[i])));
            let mut order = [0, 1, 2];
            order.sort_unstable_by(|&i, &j| lengths[j].total_cmp(&lengths[i]));
            let [i, j, _] = order;
            if !lengths[i].is_finite() || lengths[j] <= 1e-12 * lengths[i] {
                return Err(Error::IllConditioned);
            }
            // Reconstruct the least singular direction with right-handed
            // cross products on BOTH sides. Also works on planar patches.
            let axes = |a: Matrix| frame(a.map(|r| r[i]), a.map(|r| r[j]));
            let (u, v) = (axes(m), axes(v));
            let r: Matrix = from_fn(|k| from_fn(|l| dot(u.map(|a| a[k]), v.map(|a| a[l]))));
            if (dot(r[0], cross(r[1], r[2])) - 1.).abs() <= 1e-12 {
                return Ok(r);
            }
            break;
        }
    }
    Err(Error::IllConditioned)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proper_even_for_reflections_and_planar_stars() {
        for z in [-0.5, 0., 0.5] {
            let r = polar([[0., -2., 0.], [3., 0., 0.], [0., 0., z]]).unwrap();
            assert_eq!(r, [[0., -1., 0.], [1., 0., 0.], [0., 0., 1.]]);
        }
        assert_eq!(
            polar([[1., 0., 0.], [0.; 3], [0.; 3]]),
            Err(Error::IllConditioned)
        );
    }
}
