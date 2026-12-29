//! Open uniform tensor cubic displacement splines. All coordinates and
//! displacements are in canonical metres. No object or row handles are cached.
use crate::{
    Mat3,
    weight_field::{self, Point},
};
use std::array::from_fn;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Resolution,
    ControlCount,
    Bounds,
    NonFinite,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub u: Point,
    /// Displacement derivative, NOT the deformation gradient. Column j is du/dx_j.
    pub ju: Mat3,
}

impl Sample {
    pub const ZERO: Self = Self {
        u: [0.; 3],
        ju: Mat3::from_cols([[0.; 3]; 3]),
    };

    fn checked(u: Point, cols: [Point; 3]) -> Result<Self, Error> {
        let ju = Mat3::from_cols(cols.map(canonical));
        if !ju.is_finite() || !finite(u) {
            return Err(Error::NonFinite);
        }
        Ok(Self {
            u: canonical(u),
            ju,
        })
    }

    /// Differentiate the weighted displacement in the same spatial frame.
    pub fn weighted(self, w: weight_field::Sample) -> Result<Self, Error> {
        if !w.weight.is_finite() || !finite(w.gradient) {
            return Err(Error::NonFinite);
        }
        if w.weight == 0. {
            return Ok(Self::ZERO);
        }
        Self::checked(
            self.u.map(|d| d * w.weight),
            from_fn(|j| from_fn(|i| w.weight * self.ju.at(i, j) + self.u[i] * w.gradient[j])),
        )
    }
}

fn finite(v: Point) -> bool {
    v.into_iter().all(f64::is_finite)
}
fn canonical(v: Point) -> Point {
    v.map(|x| if x == 0. { 0. } else { x })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lattice {
    resolution: [usize; 3],
    min: Point,
    max: Point,
    offsets: Vec<Point>,
}

impl Lattice {
    /// Dense offsets with x varying fastest, then y, then z. To reproduce an
    /// affine displacement exactly, sample it at the Greville abscissae
    /// (mean of knots i+1..=i+3), not at uniformly spaced control indices.
    pub fn new(
        resolution: [usize; 3],
        min: Point,
        max: Point,
        mut offsets: Vec<Point>,
    ) -> Result<Self, Error> {
        if resolution.iter().any(|&n| n < 4) {
            return Err(Error::Resolution);
        }
        let count = resolution
            .into_iter()
            .try_fold(1usize, usize::checked_mul)
            .ok_or(Error::Resolution)?;
        if offsets.len() != count {
            return Err(Error::ControlCount);
        }
        if !finite(min) || !finite(max) {
            return Err(Error::NonFinite);
        }
        for i in 0..3 {
            let width = max[i] - min[i];
            if width <= 0.
                || !width.is_finite()
                || !((resolution[i] - 3) as f64 / width).is_finite()
            {
                return Err(Error::Bounds);
            }
        }
        for p in &mut offsets {
            if !finite(*p) {
                return Err(Error::NonFinite);
            }
            *p = canonical(*p);
        }
        Ok(Self {
            resolution,
            min: canonical(min),
            max: canonical(max),
            offsets,
        })
    }

    /// Evaluate in the cage frame. The boundary belongs to the last/first
    /// polynomial piece (inward derivative). Outside, both results are zero.
    pub fn eval_and_jacobian(&self, p: Point) -> Result<Sample, Error> {
        self.eval_local(p, [0.; 3])
    }

    /// Evaluate a local point relative to an origin in the cage frame.
    /// Subtract the world origin from the bounds first so small local
    /// coordinates survive large shifts. Displacements need no translation.
    pub fn eval_local(&self, p: Point, origin: Point) -> Result<Sample, Error> {
        if !finite(p) || !finite(origin) {
            return Err(Error::NonFinite);
        }
        let min: Point = from_fn(|i| self.min[i] - origin[i]);
        let max: Point = from_fn(|i| self.max[i] - origin[i]);
        if (0..3).any(|i| p[i] < min[i] || p[i] > max[i]) {
            return Ok(Sample::ZERO);
        }
        if (0..3).any(|i| min[i] >= max[i]) {
            return Err(Error::Bounds);
        }
        let [x, y, z] = from_fn(|i| {
            let width = self.max[i] - self.min[i];
            let t = if p[i] == max[i] {
                1.
            } else {
                ((p[i] - min[i]) / width).clamp(0., 1.)
            };
            Basis::new(self.resolution[i] - 3, t, width)
        });
        let [nx, ny, _] = self.resolution;
        // Contract one axis at a time. The stencil contains exactly 4³
        // controls regardless of lattice size. No work buffers on the heap.
        let mut planes = [[0.; 3]; 4];
        let mut dx = planes;
        let mut dy = planes;
        for k in 0..4 {
            let mut lines = [[0.; 3]; 4];
            let mut slopes = lines;
            for j in 0..4 {
                let start = ((z.first + k) * ny + y.first + j) * nx + x.first;
                let points = from_fn(|i| self.offsets[start + i]);
                lines[j] = x.blend(points);
                slopes[j] = x.derivative(points);
            }
            planes[k] = y.blend(lines);
            dx[k] = y.blend(slopes);
            dy[k] = y.derivative(lines);
        }
        Sample::checked(
            z.blend(planes),
            [z.blend(dx), z.blend(dy), z.derivative(planes)],
        )
    }
}

struct Basis {
    first: usize,
    b: [f64; 4],
    differences: [f64; 3],
    scale: f64,
}

impl Basis {
    fn new(spans: usize, t: f64, width: f64) -> Self {
        // Knot vector 0,0,0,0,1,...,s-1,s,s,s,s in span units.
        let knot = |i: usize| i.saturating_sub(3).min(spans) as f64;
        let u = t * spans as f64;
        let first = (u as usize).min(spans - 1);
        let mut b = [1., 0., 0., 0.];
        let mut differences = [0.; 3];
        for degree in 1..=3 {
            let mut saved = 0.;
            for j in 0..degree {
                let right = knot(first + 4 + j);
                let left = knot(first + 4 + j - degree);
                let q = b[j] / (right - left);
                // The quadratic terms in the last Cox-de Boor step
                // multiply consecutive control differences in the derivative.
                if degree == 3 {
                    differences[j] = 3. * q;
                }
                b[j] = saved + (right - u) * q;
                saved = (u - left) * q;
            }
            b[degree] = saved;
        }
        Self {
            first,
            b,
            differences,
            scale: spans as f64 / width,
        }
    }

    fn blend(&self, p: [Point; 4]) -> Point {
        // Preserve even non-binary constant translations exactly.
        if p[1..].iter().all(|&v| v == p[0]) {
            return p[0];
        }
        from_fn(|i| (0..4).map(|j| self.b[j] * p[j][i]).sum())
    }

    fn derivative(&self, p: [Point; 4]) -> Point {
        from_fn(|i| {
            self.scale
                * (0..3)
                    .filter(|&j| self.differences[j] != 0.)
                    .map(|j| self.differences[j] * (p[j + 1][i] - p[j][i]))
                    .sum::<f64>()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_of_unity() {
        let mut worst = 0f64;
        for s in [1, 2, 3, 5, 11, 128] {
            for j in 0..=s * 37 {
                let axis = Basis::new(s, j as f64 / (s * 37) as f64, 1.);
                assert!(axis.b.iter().all(|&v| v >= 0.));
                worst = worst.max((axis.b.iter().sum::<f64>() - 1.).abs());
            }
        }
        eprintln!("partition max={worst:e}");
        assert!(worst <= 1e-15);
    }
}
