//! Open uniform tensor cubic displacement splines. All coordinates and
//! displacements are in canonical metres. No object or row handles are cached.
use crate::{
    Mat3,
    expansion::wide::Number as N,
    weight_field::{self, Point},
};
use std::array::from_fn;
mod orientation;
pub use orientation::{Deformation, FaceChange};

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
        if !finite(self.u) || !self.ju.is_finite() {
            return Err(Error::NonFinite);
        }
        if w.weight == 1. && w.gradient == [0.; 3] {
            return Ok(self);
        }
        Jet {
            u: self.u.map(N::new),
            cols: self.ju.cols.map(|c| c.map(N::new)),
            den: N::new(1.),
        }
        .weighted(w)
        .sample()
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
    varying: [bool; 3],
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
        // A constant direction contracts to one control and zero derivative.
        let [nx, ny, _] = resolution;
        let varying = from_fn(|axis| {
            let stride = [1, nx, nx * ny][axis];
            (stride..count)
                .any(|i| (i / stride) % resolution[axis] != 0 && offsets[i] != offsets[i - stride])
        });
        Ok(Self {
            varying,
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
    /// Retain the exact sum through the closed-box test and spline evaluation.
    /// Only the returned displacement and Jacobian round to binary64.
    pub fn eval_local(&self, p: Point, origin: Point) -> Result<Sample, Error> {
        self.evaluate(p, origin)?.sample()
    }

    /// Preserve the unrounded tensor result through the weight product and
    /// addition of I. Use this path for decisions about orientation or volume.
    pub fn deformation(
        &self,
        p: Point,
        origin: Point,
        w: weight_field::Sample,
    ) -> Result<Deformation, Error> {
        if !finite(p) || !finite(origin) || !w.weight.is_finite() || !finite(w.gradient) {
            return Err(Error::NonFinite);
        }
        if w.weight == 0. {
            return Ok(Deformation::identity());
        }
        self.evaluate(p, origin)?.weighted(w).deformation()
    }

    fn evaluate(&self, p: Point, origin: Point) -> Result<Jet, Error> {
        if !finite(p) || !finite(origin) {
            return Err(Error::NonFinite);
        }
        let mut axes = from_fn::<_, 3, _>(|_| Basis::constant());
        for i in 0..3 {
            let world = N::new(origin[i]).add(&N::new(p[i]));
            let lo = N::new(self.min[i]);
            let hi = N::new(self.max[i]);
            let distance = world.clone().sub(&lo);
            if distance.sign().is_lt() || world.sub(&hi).sign().is_gt() {
                return Ok(Jet::constant([0.; 3]));
            }
            if self.varying[i] {
                axes[i] = Basis::new(self.resolution[i] - 3, distance, hi.sub(&lo));
            }
        }
        if self.varying == [false; 3] {
            return Ok(Jet::constant(self.offsets[0]));
        }
        let [x, y, z] = &axes;
        let [nx, ny, _] = self.resolution;
        let at = |i: usize, j: usize, k: usize| {
            self.offsets[((z.first + k) * ny + y.first + j) * nx + x.first + i].map(N::new)
        };
        // Start each derivative with raw adjacent control differences. All
        // contractions share the product of the three positive denominators.
        let u = z.blend(|k| y.blend(|j| x.blend(|i| at(i, j, k))));
        let mut cols = from_fn(|_| zero());
        if self.varying[0] {
            cols[0] = z.blend(|k| y.blend(|j| x.derivative(|i| at(i, j, k))));
        }
        if self.varying[1] {
            cols[1] = z.blend(|k| x.blend(|i| y.derivative(|j| at(i, j, k))));
        }
        if self.varying[2] {
            cols[2] = y.blend(|j| x.blend(|i| z.derivative(|k| at(i, j, k))));
        }
        Ok(Jet {
            u,
            cols,
            den: x.den.mul(&y.den).mul(&z.den),
        })
    }
}

type Vector = [N; 3];

fn zero() -> Vector {
    [0.; 3].map(N::new)
}

struct Basis {
    first: usize,
    b: [N; 4],
    differences: Vector,
    den: N,
}

impl Basis {
    fn constant() -> Self {
        Self {
            first: 0,
            b: [1., 0., 0., 0.].map(N::new),
            differences: zero(),
            den: N::new(1.),
        }
    }

    fn new(spans: usize, distance: N, width: N) -> Self {
        // Clamped knots in span units. Locate the piece using exact comparisons
        // so a rounded quotient at an interior knot cannot extrapolate a piece.
        let n = N::new(spans as f64);
        let u = distance.mul(&n);
        let knot = |i: usize| i.saturating_sub(3).min(spans);
        let position = |k: usize| width.mul(&N::new(k as f64));
        let (mut first, mut end) = (0, spans);
        while end - first > 1 {
            let mid = first + (end - first) / 2;
            if u.clone().sub(&position(mid)).sign().is_lt() {
                end = mid;
            } else {
                first = mid;
            }
        }
        let mut basis = Self::constant();
        basis.first = first;
        // At degree d, nonzero knot gaps are integers 1..=d. Multiply
        // through by their LCM times width instead of dividing. At degree
        // three, dB/dx thus has the same denominator (12 * width^3) as B.
        for (degree, lcm) in [(1, 1), (2, 2), (3, 6)] {
            basis.den = basis.den.mul(&width).mul(&N::new(lcm as f64));
            let mut saved = N::new(0.);
            for j in 0..degree {
                let right = knot(first + 4 + j);
                let left = knot(first + 4 + j - degree);
                let q = basis.b[j].mul(&N::new((lcm / (right - left)) as f64));
                if degree == 3 {
                    basis.differences[j] = q.mul(&n).mul(&N::new(3.));
                }
                basis.b[j] = saved.add(&position(right).sub(&u).mul(&q));
                saved = u.clone().sub(&position(left)).mul(&q);
            }
            basis.b[degree] = saved;
        }
        basis
    }

    fn blend(&self, at: impl Fn(usize) -> Vector) -> Vector {
        if self.differences.iter().all(|v| v.sign().is_eq()) {
            return at(0);
        }
        contract(&self.b, at)
    }

    fn derivative(&self, at: impl Fn(usize) -> Vector) -> Vector {
        contract(&self.differences, |j| {
            let left = at(j);
            let right = at(j + 1);
            from_fn(|i| right[i].clone().sub(&left[i]))
        })
    }
}

fn contract(weights: &[N], at: impl Fn(usize) -> Vector) -> Vector {
    let mut sum = zero();
    for (i, w) in weights.iter().enumerate() {
        if !w.sign().is_eq() {
            let v = at(i);
            for (total, component) in sum.iter_mut().zip(v) {
                *total = w.mul(&component).add(total);
            }
        }
    }
    sum
}

// Value and first spatial derivatives with one common denominator.
struct Jet {
    u: Vector,
    cols: [Vector; 3],
    den: N,
}

impl Jet {
    fn constant(u: Point) -> Self {
        Self {
            u: u.map(N::new),
            cols: from_fn(|_| zero()),
            den: N::new(1.),
        }
    }

    fn sample(&self) -> Result<Sample, Error> {
        let round = |v: &Vector| from_fn(|i| v[i].ratio(&self.den));
        Sample::checked(round(&self.u), from_fn(|j| round(&self.cols[j])))
    }

    fn weighted(self, w: weight_field::Sample) -> Self {
        if w.weight == 1. && w.gradient == [0.; 3] {
            return self;
        }
        let weight = N::new(w.weight);
        let cols = from_fn(|j| {
            from_fn(|i| {
                self.cols[j][i]
                    .mul(&weight)
                    .add(&self.u[i].mul(&N::new(w.gradient[j])))
            })
        });
        Self {
            u: self.u.map(|v| v.mul(&weight)),
            cols,
            den: self.den,
        }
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
                let axis = Basis::new(s, N::new(j as f64), N::new((s * 37) as f64));
                assert!(axis.b.iter().all(|v| !v.sign().is_lt()));
                let sum = axis.b.iter().fold(N::new(0.), |sum, v| sum.add(v));
                assert!(sum.sub(&axis.den).sign().is_eq());
                worst =
                    worst.max((axis.b.iter().map(|v| v.ratio(&axis.den)).sum::<f64>() - 1.).abs());
            }
        }
        eprintln!("partition max={worst:e}");
        assert!(worst <= 1e-15);
    }
}
