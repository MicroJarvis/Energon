//! Non-overlapping binary64 expansions for signs on stored binary32 points.
//! All expressions are homogeneous, at most degree seven (comparing two
//! ray parameters). Even the smallest quantum 2^(-149*7) is representable;
//! products and determinant sums stay below 2^930. Thus TwoSum and the
//! fused product residual lose no bits. Never feed rounded centres, unit
//! vectors, world offsets or quotients back into these predicates.
pub(super) use crate::expansion::Exact;

pub(super) type Vector = [Exact; 3];

pub(super) fn diff(a: &Vector, b: &Vector) -> Vector {
    std::array::from_fn(|i| a[i].clone().sub(&b[i]))
}

pub(super) fn cross(a: &Vector, b: &Vector) -> Vector {
    std::array::from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        a[j].mul(&b[k]).sub(&a[k].mul(&b[j]))
    })
}

pub(super) fn dot(a: &Vector, b: &Vector) -> Exact {
    a[0].mul(&b[0]).add(&a[1].mul(&b[1])).add(&a[2].mul(&b[2]))
}
