//! Orientation predicates on the same unrounded, weighted field as the edit.
use super::{Error, Jet, Mat3, N, Point, Vector, canonical, finite};
use std::{array::from_fn, cmp::Ordering};

fn cross(a: &Vector, b: &Vector) -> Vector {
    from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        a[j].mul(&b[k]).sub(&a[k].mul(&b[j]))
    })
}

fn dot(a: &Vector, b: &Vector) -> N {
    (0..3).fold(N::new(0.), |sum, i| sum.add(&a[i].mul(&b[i])))
}

/// Weighted displacement and deformation gradient F = I + d(wu)/dx.
/// Only divide for the stored displacement and SVD. The predicate columns
/// below retain the common positive denominator.
pub struct Deformation {
    pub u: Point,
    cols: [Vector; 3],
    den: N,
}

impl Jet {
    pub(in crate::deform) fn deformation(mut self) -> Result<Deformation, Error> {
        let u = canonical(self.u.map(|x| x.ratio(&self.den)));
        if !finite(u) {
            return Err(Error::NonFinite);
        }
        for (i, col) in self.cols.iter_mut().enumerate() {
            col[i] = col[i].clone().add(&self.den);
        }
        Ok(Deformation {
            u,
            cols: self.cols,
            den: self.den,
        })
    }
}

impl Deformation {
    pub fn identity() -> Self {
        Self {
            u: [0.; 3],
            cols: Mat3::IDENTITY.cols.map(|col| col.map(N::new)),
            den: N::new(1.),
        }
    }

    pub fn gradient(&self) -> Result<Mat3, Error> {
        let f = Mat3::from_cols(from_fn(|j| from_fn(|i| self.cols[j][i].ratio(&self.den))));
        if !f.is_finite() {
            return Err(Error::NonFinite);
        }
        Ok(f)
    }

    fn determinant_numerator(&self) -> N {
        let [a, b, c] = &self.cols;
        dot(a, &cross(b, c))
    }

    pub fn determinant_sign(&self) -> Ordering {
        self.determinant_numerator().sign()
    }

    pub(in crate::deform) fn determinant(&self) -> (Ordering, f64) {
        let n = self.determinant_numerator();
        let scale = self.den.mul(&self.den).mul(&self.den);
        (n.sign(), n.ratio(&scale))
    }

    /// Strict comparison against the protocol threshold 0.05 = 1/20.
    pub fn above_minimum_determinant(&self) -> bool {
        let scale = self.den.mul(&self.den).mul(&self.den);
        self.determinant_numerator()
            .mul(&N::new(20.))
            .sub(&scale)
            .sign()
            .is_gt()
    }
}

fn normal([a, b, c]: [[f32; 3]; 3]) -> Vector {
    let edge = |v: [f32; 3]| from_fn(|i| N::new(f64::from(v[i])).sub(&N::new(f64::from(a[i]))));
    cross(&edge(b), &edge(c))
}

/// Stored normals for checking a face with a nondegenerate original triangle.
/// Coordinates are the actual stored f32 values before and after the edit.
pub struct FaceChange {
    old: Vector,
    new: Vector,
}

impl FaceChange {
    /// Prepare a reversal check. Only a degenerate source lacks a reference
    /// normal. Even a positive raw dot product can hide a flip after rotation.
    pub fn reversed(before: [[f32; 3]; 3], after: [[f32; 3]; 3]) -> Result<Option<Self>, Error> {
        if !before.iter().chain(&after).flatten().all(|x| x.is_finite()) {
            return Err(Error::NonFinite);
        }
        let old = normal(before);
        if old.iter().all(|v| v.sign().is_eq()) {
            return Ok(None);
        }
        let new = normal(after);
        Ok(Some(Self { old, new }))
    }

    pub(crate) fn rotated_alignment(&self, rotation: Mat3) -> Ordering {
        let transport = Deformation {
            u: [0.; 3],
            cols: rotation.cols.map(|c| c.map(N::new)),
            den: N::new(1.),
        };
        self.transported_alignment(&transport)
    }

    /// (F u) × (F v) = cofactor(F) (u × v). The omitted squared
    /// denominator is positive, so the sign is unchanged.
    pub fn transported_alignment(&self, f: &Deformation) -> Ordering {
        let cols = &f.cols;
        (0..3)
            .fold(N::new(0.), |sum, i| {
                let cofactor = cross(&cols[(i + 1) % 3], &cols[(i + 2) % 3]);
                sum.add(&self.old[i].mul(&dot(&cofactor, &self.new)))
            })
            .sign()
    }
}
