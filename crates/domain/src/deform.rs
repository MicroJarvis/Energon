//! First-order spatial deformation in the weight field's local metre frame.
//! Supply a lattice, RBF centres or affine map in that same frame. A chart
//! selects the N1 geodesic branch, including at off-surface Gaussian centres.
//! Orientation describes just the evaluated point. Gaussian geometry edits return
//! a private draft. SH edits return a new asset.
pub mod ffd;
pub mod gaussian_pose;
pub mod sh_rotation;

use crate::{
    Gaussians, Mat3,
    expansion::wide::Number as N,
    rbf::CompactRbf,
    weight_field::{self, Point, Position, Sample, WeightField},
};
pub use ffd::Sample as Displacement;
use std::{array::from_fn, cmp::Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Weight(weight_field::Error),
    InvalidWeight,
    InvalidRotation,
    NonFinite,
}

impl From<weight_field::Error> for Error {
    fn from(error: weight_field::Error) -> Self {
        match error {
            weight_field::Error::NonFinite => Self::NonFinite,
            other => Self::Weight(other),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Positive,
    Singular,
    Folded,
}

impl Orientation {
    pub(crate) fn from_sign(sign: Ordering) -> Self {
        match sign {
            Ordering::Greater => Self::Positive,
            Ordering::Equal => Self::Singular,
            Ordering::Less => Self::Folded,
        }
    }
}

/// v = w u, F = I + w Ju + u (grad w)^T. Column j contains derivatives along axis j.
/// Use orientation for the sign, never a determinant recomputed from rounded F.
/// A positive sign alone does not guarantee that rounded F is well-conditioned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Differential {
    pub v: Point,
    pub f: Mat3,
    /// Rounded once. Can underflow to zero. None means magnitude overflow.
    pub determinant: Option<f64>,
    /// Exact sign before rounding F. Only Positive permits further processing.
    pub orientation: Orientation,
}

impl Differential {
    pub const IDENTITY: Self = Self {
        v: [0.; 3],
        f: Mat3::IDENTITY,
        determinant: Some(1.),
        orientation: Orientation::Positive,
    };
}

fn finite(x: Point) -> bool {
    x.into_iter().all(f64::is_finite)
}

/// A map x -> A x + t. The displacement derivative is A - I.
#[derive(Clone, Copy, Debug)]
pub struct Affine {
    linear: Mat3,
    translation: Point,
}

impl Affine {
    pub fn new(linear: Mat3, translation: Point) -> Result<Self, Error> {
        if !linear.is_finite() || !finite(translation) {
            return Err(Error::NonFinite);
        }
        Ok(Self {
            linear,
            translation,
        })
    }

    /// Require a proper rotation with max |R^T R - I| <= 1e-12.
    pub fn rigid(rotation: Mat3, translation: Point) -> Result<Self, Error> {
        let map = Self::new(rotation, translation)?;
        if !rotation.is_orthogonal(1e-12) || rotation.determinant() <= 0. {
            return Err(Error::InvalidRotation);
        }
        Ok(map)
    }

    fn jet(self, x: Vector) -> Jet {
        let mut jet = Jet::constant(self.translation);
        for (j, coordinate) in x.iter().enumerate() {
            let mut col = self.linear.col(j).map(N::new);
            // Preserve tiny diagonal entries through subtraction and addition of I.
            col[j] = col[j].clone().sub(&jet.den);
            jet.u = from_fn(|i| col[i].mul(coordinate).add(&jet.u[i]));
            jet.cols[j] = col;
        }
        jet
    }
}

/// Continuous displacement field before masking. The lattice uses its inward
/// derivative on the closed boundary and zero outside.
#[derive(Clone, Copy)]
pub enum Field<'a> {
    Affine(Affine),
    Lattice(&'a ffd::Lattice),
    Rbf(&'a CompactRbf),
}

impl Field<'_> {
    fn jet(&self, x: &Position) -> Result<Jet, Error> {
        match self {
            Self::Affine(map) => Ok(map.jet(x.coordinates())),
            Self::Lattice(cage) => Ok(cage.evaluate_exact(x.coordinates())),
            Self::Rbf(rbf) => {
                let raw = rbf.evaluate_position(x).map_err(|_| Error::NonFinite)?;
                Ok(Jet::from(Displacement {
                    u: raw.displacement,
                    ju: Mat3::from_rows(raw.jacobian),
                }))
            }
        }
    }

    /// Raw u and Ju rounded to binary64.
    pub fn evaluate(&self, x: Point) -> Result<Displacement, Error> {
        if !finite(x) {
            return Err(Error::NonFinite);
        }
        self.jet(&Position::Local(x))?
            .sample()
            .map_err(|_| Error::NonFinite)
    }

    /// Apply a previously evaluated N1 sample. Keep affine and lattice
    /// numerators unrounded. For RBF the input is N3's binary64 (u, Ju).
    pub fn weighted(&self, x: Point, w: Sample) -> Result<Differential, Error> {
        if !finite(x) {
            return Err(Error::NonFinite);
        }
        self.weighted_position(&Position::Local(x), w)
    }

    pub(crate) fn deformation(&self, x: &Position, w: Sample) -> Result<ffd::Deformation, Error> {
        if !w.weight.is_finite() || !finite(w.gradient) {
            return Err(Error::NonFinite);
        }
        // An unreachable mask cannot carry a slope. A reachable interior
        // sample may have rounded to zero while its derivative did not.
        let reachable = w
            .distance
            .is_some_and(|d| d.metres.is_finite() && d.metres > 0.);
        if !(0. ..=1.).contains(&w.weight)
            || ((w.weight == 1. || (w.weight == 0. && !reachable)) && w.gradient != [0.; 3])
        {
            return Err(Error::InvalidWeight);
        }
        if w.is_fixed() {
            return Ok(ffd::Deformation::identity());
        }
        self.jet(x)?
            .weighted(w)
            .deformation()
            .map_err(|_| Error::NonFinite)
    }

    fn weighted_position(&self, x: &Position, w: Sample) -> Result<Differential, Error> {
        let d = self.deformation(x, w)?;
        let f = d.gradient().map_err(|_| Error::NonFinite)?;
        let (sign, det) = d.determinant();
        Ok(Differential {
            v: d.u,
            f,
            determinant: det.is_finite().then_some(det),
            orientation: Orientation::from_sign(sign),
        })
    }
}

/// Borrow the current asset and its N1 selection for all queries.
pub struct LocalField<'a> {
    pub field: Field<'a>,
    pub weights: &'a WeightField<'a>,
}

impl LocalField<'_> {
    pub fn evaluate(&self, x: Point, chart: Option<u32>) -> Result<Differential, Error> {
        self.field.weighted(x, self.weights.evaluate(x, chart)?)
    }

    /// An active Mesh vertex or Gaussian centre in the weight source.
    pub fn sample(&self, row: u32) -> Result<Differential, Error> {
        self.evaluate(self.weights.position(row)?, Some(row))
    }

    /// Preserve the common denominator through the proxy volume test.
    pub(crate) fn deformation(&self, row: u32) -> Result<ffd::Deformation, Error> {
        let x = self.weights.position(row)?;
        self.field
            .deformation(&Position::Local(x), self.weights.evaluate(x, Some(row))?)
    }

    /// A registered Gaussian. Geodesic queries require an explicit proxy
    /// vertex. Align origins once for both the weights and the raw field.
    pub fn center(
        &self,
        gs: &Gaussians,
        row: u32,
        proxy: Option<u32>,
    ) -> Result<Differential, Error> {
        let x = self.weights.center_position(gs, row)?;
        let w = self.weights.evaluate_position(&x, proxy)?;
        self.field.weighted_position(&x, w)
    }
}

type Vector = [N; 3];

impl From<Displacement> for Jet {
    fn from(raw: Displacement) -> Self {
        Self {
            u: raw.u.map(N::new),
            cols: raw.ju.cols.map(|c| c.map(N::new)),
            den: N::new(1.),
        }
    }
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
            cols: from_fn(|_| [0.; 3].map(N::new)),
            den: N::new(1.),
        }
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
