//! Exact containment for two connected, consistently oriented closed shells.
//! A connected surface disjoint from the boundary has constant winding.
//! Certify separation first, then one ray suffices even for very thin shells.
use super::evidence::{Point, Triangle};
use crate::selection::geometry::{
    Vector, cross, dot,
    integer::{Int, Unit},
    sub,
};

fn exact(t: Triangle, unit: &Unit) -> [Vector; 3] {
    t.map(|p| p.map(|v| unit.length(v)))
}

fn edges([a, b, c]: &[Vector; 3]) -> [Vector; 3] {
    [sub(b, a), sub(c, b), sub(a, c)]
}

// Separating axis test with strict gaps. Include the in-plane edge normals
// for coplanar triangles. Touching even at one point makes depth ambiguous.
fn contact(a: Triangle, b: Triangle) -> bool {
    let unit = Unit::common(a.iter().chain(&b).flatten().copied());
    let a = exact(a, &unit);
    let b = exact(b, &unit);
    let separates = |axis: &Vector| {
        let x = a.each_ref().map(|p| dot(p, axis));
        let y = b.each_ref().map(|p| dot(p, axis));
        x.iter().max() < y.iter().min() || y.iter().max() < x.iter().min()
    };
    let e = edges(&a);
    let f = edges(&b);
    let n = cross(&e[0], &e[1]);
    let m = cross(&f[0], &f[1]);
    !separates(&n)
        && !separates(&m)
        && !e.iter().any(|u| f.iter().any(|v| separates(&cross(u, v))))
        && !e.iter().any(|u| separates(&cross(u, &n)))
        && !f.iter().any(|v| separates(&cross(v, &m)))
}

fn bounds(tris: &[&Triangle]) -> (Point, Point) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in tris.iter().flat_map(|t| t.iter()) {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (lo, hi)
}

// Partition scratch references only. Never reorder the canonical reduction.
fn touches(a: &mut [&Triangle], b: &mut [&Triangle]) -> bool {
    if a.len() < b.len() {
        return touches(b, a);
    }
    let (lo, hi) = bounds(a);
    let (min, max) = bounds(b);
    if (0..3).any(|k| hi[k] < min[k] || max[k] < lo[k]) {
        return false;
    }
    if a.len() == 1 {
        return contact(*a[0], *b[0]);
    }
    let mut axis = 0;
    for k in 1..3 {
        if hi[k] - lo[k] > hi[axis] - lo[axis] {
            axis = k;
        }
    }
    let key = |t: &Triangle| t[0][axis].min(t[1][axis]).min(t[2][axis]);
    let mid = a.len() / 2;
    a.select_nth_unstable_by(mid, |x, y| key(x).total_cmp(&key(y)));
    let (left, right) = a.split_at_mut(mid);
    touches(left, b) || touches(right, b)
}

// Sign of v · (1, ε, ε²) for symbolic ε → 0+. This ray misses all edges
// and vertices, including when its unperturbed projection hits a seam.
fn negative(v: &Vector) -> Option<bool> {
    v.iter().find(|x| !x.zero()).map(Int::negative)
}

fn inside(tris: &[Triangle], point: Point) -> Option<bool> {
    let mut winding = 0_i64;
    for tri in tris {
        if (0..3).any(|k| tri.iter().all(|p| p[k] < point[k]))
            || (1..3).any(|k| tri.iter().all(|p| p[k] > point[k]))
        {
            continue;
        }
        let unit = Unit::common(tri.iter().flatten().copied().chain(point));
        let origin = point.map(|x| unit.length(x));
        let [a, b, c] = exact(*tri, &unit).map(|v| sub(&v, &origin));
        let n = cross(&sub(&b, &a), &sub(&c, &a));
        let sign = negative(&n)?;
        let plane = dot(&n, &a);
        if plane.zero() || plane.negative() != sign {
            continue;
        }
        if [cross(&a, &b), cross(&b, &c), cross(&c, &a)]
            .iter()
            .all(|s| negative(s) == Some(sign))
        {
            winding += if sign { -1 } else { 1 };
        }
    }
    match winding {
        0 => Some(false),
        -1 | 1 => Some(true),
        _ => None,
    }
}

pub(super) fn contains(outer: &[Triangle], inner: &[Triangle]) -> Option<bool> {
    let point = inner.first()?[0];
    if outer.is_empty()
        || touches(
            &mut outer.iter().collect::<Vec<_>>(),
            &mut inner.iter().collect::<Vec<_>>(),
        )
    {
        return None;
    }
    inside(outer, point)
}
