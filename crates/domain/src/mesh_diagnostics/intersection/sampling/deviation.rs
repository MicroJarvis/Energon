//! Continuous symmetric Hausdorff bounds. Only the input validation and live
//! triangles are shared with the sampler. No query result enters a proof.
use super::{Bounds, Face, Surface};
use crate::{ContractError, Mesh};

#[derive(Debug, PartialEq)]
pub enum Deviation {
    Bounded {
        lower_m: f64,
        upper_m: f64,
        corresponding_faces: bool,
    },
    Undefined,
    MissingBaseline,
    Overflow,
}

// FastTwoSum: with |x| >= |y| the discarded part y - (s - x) is exact.
// Step outward only on the side that rounded inward. In particular, exact
// binary translations and equality at a hard threshold remain decidable.
fn sum(mut x: f64, mut y: f64, upper: bool) -> Option<f64> {
    if x.abs() < y.abs() {
        std::mem::swap(&mut x, &mut y);
    }
    let s = x + y;
    if !s.is_finite() {
        return None;
    }
    let residual = y - (s - x);
    let bound = if upper && residual > 0. {
        s.next_up()
    } else if !upper && residual < 0. {
        s.next_down()
    } else {
        s
    };
    bound.is_finite().then_some(bound)
}

#[derive(Clone, Copy)]
struct Offset {
    lo: f64,
    hi: f64,
}

impl Offset {
    fn difference(a: f64, b: f64) -> Option<Self> {
        Some(Self {
            lo: sum(a, -b, false)?,
            hi: sum(a, -b, true)?,
        })
    }

    // Subtract the two origins separately so a large common shift cancels
    // before the small local coordinates are introduced.
    fn magnitude(self, a: f32, b: f32) -> Option<(f64, f64)> {
        let local = Self::difference(f64::from(a), f64::from(b))?;
        let lo = sum(self.lo, local.lo, false)?;
        let hi = sum(self.hi, local.hi, true)?;
        Some((lo.max(-hi).max(0.), lo.abs().max(hi.abs())))
    }
}

fn prepare(faces: &mut [Face]) -> Bounds {
    let mut bounds = faces[0].bounds;
    for face in faces {
        bounds.include(face.bounds);
        // Sort the three corners together. Geometric order may change after
        // editing even if the original vertex IDs have not changed.
        for (i, j) in [(0, 1), (1, 2), (0, 1)] {
            if face.ids[i] > face.ids[j] {
                face.ids.swap(i, j);
                face.points.swap(i, j);
            }
        }
    }
    bounds
}

fn certificate(a: &mut Surface, b: &mut Surface) -> Option<Deviation> {
    let x = prepare(&mut a.faces);
    let y = prepare(&mut b.faces);
    let mut offsets = [Offset { lo: 0., hi: 0. }; 3];
    let mut lower_m = 0_f64;
    for (i, offset) in offsets.iter_mut().enumerate() {
        *offset = Offset::difference(a.origin[i], b.origin[i])?;
        // Each coordinate projection is 1-Lipschitz. Its extrema on a
        // triangle are attained at corners (never at an unused vertex).
        for (u, v) in [(x.lo[i], y.lo[i]), (x.hi[i], y.hi[i])] {
            lower_m = lower_m.max(offset.magnitude(u, v)?.0);
        }
    }
    let same = |a: &Surface, b: &Surface| {
        a.faces.len() == b.faces.len() && a.faces.iter().zip(&b.faces).all(|(f, g)| f.ids == g.ids)
    };
    if a.live == b.live && !same(a, b) {
        for s in [&mut *a, &mut *b] {
            s.faces.sort_unstable_by_key(|f| f.ids);
        }
    }
    let corresponding_faces = same(a, b);
    let mut upper_m = 0_f64;
    if corresponding_faces {
        // Corresponding barycentric coordinates give a point in the other
        // surface in BOTH directions. Convexity bounds displacement by the
        // largest corner displacement. L1 majorizes Euclidean distance.
        for (f, g) in a.faces.iter().zip(&b.faces) {
            for (p, q) in f.points.iter().zip(g.points) {
                let mut length = 0.;
                for (i, offset) in offsets.iter().enumerate() {
                    length = sum(length, offset.magnitude(p[i], q[i])?.1, true)?;
                }
                upper_m = upper_m.max(length);
            }
        }
    } else {
        // Different connectivity: bound every pair in the two nonempty
        // boxes. This deliberately loose bound makes no vertex pairing.
        for (i, offset) in offsets.iter().enumerate() {
            let d = offset
                .magnitude(x.lo[i], y.hi[i])?
                .1
                .max(offset.magnitude(x.hi[i], y.lo[i])?.1);
            upper_m = sum(upper_m, d, true)?;
        }
    }
    Some(Deviation::Bounded {
        lower_m,
        upper_m,
        corresponding_faces,
    })
}

/// Both meshes store canonical metres relative to a validated origin shift.
/// Reject the entire proof for an empty or even partially degenerate surface.
pub fn bounds(reference: Option<&Mesh>, target: &Mesh) -> Result<Deviation, ContractError> {
    // Validate the target even when there is no baseline. Missing or corrupt
    // storage must not be downgraded to a missing proof.
    let target = Surface::read(target);
    let reference = reference.map(Surface::read).transpose();
    let (mut a, mut b) = match (reference, target) {
        (Err(e @ ContractError::Storage(_)), _) | (_, Err(e @ ContractError::Storage(_))) => {
            return Err(e);
        }
        (Err(e), _) | (_, Err(e)) => return Err(e),
        (Ok(None), Ok(_)) => return Ok(Deviation::MissingBaseline),
        (Ok(Some(a)), Ok(b)) => (a, b),
    };
    if [&a, &b]
        .iter()
        .any(|s| s.live == 0 || s.live != s.faces.len())
    {
        return Ok(Deviation::Undefined);
    }
    Ok(certificate(&mut a, &mut b).unwrap_or(Deviation::Overflow))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceTransform, read_mesh_obj_bytes};
    use std::sync::Arc;

    #[test]
    fn world_offsets_enclose_inexact_differences_and_reject_overflow() -> Result<(), String> {
        let triangle = |origin: f64| -> Result<Mesh, String> {
            let mut m = read_mesh_obj_bytes(
                b"v 0 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\n",
                &SourceTransform::identity(),
            )
            .map_err(|e| format!("{e:?}"))?;
            let source = Arc::make_mut(&mut m.source);
            source.transform = SourceTransform::identity()
                .with_origin_shift([origin, 0., 0.])
                .map_err(|e| format!("{e:?}"))?;
            Ok(m)
        };
        let expected = |lower_m, upper_m| Deviation::Bounded {
            lower_m,
            upper_m,
            corresponding_faces: true,
        };
        let distance =
            |a, b| bounds(Some(&triangle(a)?), &triangle(b)?).map_err(|e| format!("{e:?}"));
        let tiny = f64::from_bits(1);
        assert_eq!(distance(1., -tiny)?, expected(1., 1_f64.next_up()));
        assert_eq!(distance(tiny, 1.)?, expected(1_f64.next_down(), 1.));
        assert_eq!(distance(tiny, 0.)?, expected(tiny, tiny));
        assert_eq!(distance(f64::MAX, -f64::MAX)?, Deviation::Overflow);
        assert_eq!(distance(f64::MAX, -1.)?, Deviation::Overflow);
        let a = triangle(f64::MAX)?;
        let mut b = a.clone();
        for i in 0..3 {
            let mut p = b.position(i).map_err(|e| format!("{e:?}"))?;
            p[0] += 1.;
            b.set_position(i, p).map_err(|e| format!("{e:?}"))?;
        }
        assert_eq!(
            bounds(Some(&a), &b).map_err(|e| format!("{e:?}"))?,
            expected(1., 1.)
        );
        Ok(())
    }
}
