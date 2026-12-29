//! Exact spectral condition test for the binary64 entries of F.
use super::{Mat3, PolarError};
use crate::expansion::wide::Number as N;
use std::array::from_fn;

type Vector = [N; 3];

fn cross(a: &Vector, b: &Vector) -> Vector {
    from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        a[j].mul(&b[k]).sub(&a[k].mul(&b[j]))
    })
}

fn dot(a: &Vector, b: &Vector) -> N {
    (0..3).fold(N::new(0.), |s, i| s.add(&a[i].mul(&b[i])))
}

pub(super) fn check(f: Mat3, normalized: Mat3) -> Result<(), PolarError> {
    // B = F / max|Fij| has ||B||₂ <= 3. Hence κ₂ <= 27 / |det B|.
    // Nine divisions and six signed triple products on entries <= 1
    // give absolute determinant error < 64 EPSILON (including subnormals).
    // This shortcut only certifies well-conditioned cases. All ambiguous
    // cases go through the exact test on the original, unscaled input.
    if normalized.determinant() > 27. / 1e12 + 64. * f64::EPSILON {
        return Ok(());
    }
    let cols = f.cols.map(|v| v.map(N::new));
    let cof: [Vector; 3] = from_fn(|i| cross(&cols[(i + 1) % 3], &cols[(i + 2) % 3]));
    match dot(&cols[0], &cof[0]).sign() {
        std::cmp::Ordering::Less => return Err(PolarError::Folded),
        std::cmp::Ordering::Equal => return Err(PolarError::Singular),
        std::cmp::Ordering::Greater => {}
    }
    // A = FᵀF has positive eigenvalues a,b,c. In the a eigendirection,
    // adj(A) = cof(F)ᵀcof(F) acts by bc, and D = tr(A)I - A by b+c.
    // Thus H = (K+1)² adj(A) - K D² acts by (Kb-c)(Kc-b).
    // H is positive definite iff every eigenvalue ratio is strictly < K.
    // Form K from two exact 10¹² factors, since 10²⁴ is not a binary64.
    let limit = N::new(1e12);
    let k = limit.mul(&limit);
    let plus = k.clone().add(&N::new(1.));
    let factor = plus.mul(&plus);
    let trace = cols.iter().fold(N::new(0.), |s, x| s.add(&dot(x, x)));
    let d: [Vector; 3] = from_fn(|i| {
        from_fn(|j| {
            let t = if i == j { trace.clone() } else { N::new(0.) };
            t.sub(&dot(&cols[i], &cols[j]))
        })
    });
    let h: [Vector; 3] = from_fn(|i| {
        from_fn(|j| {
            factor
                .mul(&dot(&cof[i], &cof[j]))
                .sub(&k.mul(&dot(&d[i], &d[j])))
        })
    });
    // Sylvester's strict inequalities include equality in the rejection set.
    let minors = cross(&h[0], &h[1]);
    if h[0][0].sign().is_gt() && minors[2].sign().is_gt() && dot(&minors, &h[2]).sign().is_gt() {
        Ok(())
    } else {
        Err(PolarError::IllConditioned)
    }
}
