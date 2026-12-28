//! Geometry tests on consistently oriented, canonically ordered triangles.
use super::{Component, Verdict, containment};
use crate::coord::{cross3, dot3, norm3};
use crate::selection::geometry::{
    cross, dot,
    integer::{Int, Unit},
    sub as difference,
};
use std::{cmp::Ordering, f64::consts::TAU};

pub(super) type Point = [f64; 3];
pub(super) type Triangle = [Point; 3];

fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}

fn normal([a, b, c]: Triangle) -> Point {
    cross3(sub(b, a), sub(c, a))
}

// Both sides are homogeneous of degree four in the same binary unit.
// Compare the exact decimal threshold, including equality, before taking
// any rounded differences. Open shells use their entire bounding diagonal.
fn above_area(tri: Triangle, bounds: Option<[Point; 2]>) -> bool {
    let unit = Unit::common(tri.iter().chain(bounds.iter().flatten()).flatten().copied());
    let point = |p: Point| p.map(|x| unit.length(x));
    let [a, b, c] = tri.map(point);
    let u = difference(&b, &a);
    let v = difference(&c, &a);
    let n = cross(&u, &v);
    let scale2 = if let Some([lo, hi]) = bounds {
        let d = difference(&point(hi), &point(lo));
        dot(&d, &d)
    } else {
        let w = difference(&c, &b);
        dot(&u, &u).max(dot(&v, &v)).max(dot(&w, &w))
    };
    &dot(&n, &n) * &Int::Small(10_i128.pow(24)) > &Int::Small(4) * &(&scale2 * &scale2)
}

pub(super) fn compare<const N: usize>(a: &[Point; N], b: &[Point; N]) -> Ordering {
    a.as_flattened()
        .iter()
        .zip(b.as_flattened())
        .map(|(x, y)| x.total_cmp(y))
        .find(|o| !o.is_eq())
        .unwrap_or(Ordering::Equal)
}

// The graph chooses a consistent orientation up to one global reversal.
// Choose the lexicographically smaller geometric sequence of the two so
// neither the reduction order nor the subset of open samples depends on IDs.
fn canonicalize(triangles: &mut [Triangle]) -> bool {
    for t in triangles.iter_mut() {
        if t[1] < t[0] && t[1] < t[2] {
            t.rotate_left(1);
        } else if t[2] < t[0] {
            t.rotate_left(2);
        }
    }
    let opposite = |&[a, b, c]: &Triangle| [a, c, b];
    let forward = triangles.iter().min_by(|a, b| compare(a, b));
    let backward = triangles.iter().map(opposite).min_by(compare);
    let reverse = match forward.zip(backward).map(|(a, b)| compare(a, &b)) {
        Some(Ordering::Greater) => true,
        Some(Ordering::Equal) => {
            // Coincident opposite faces can tie at the minimum.
            let mut other: Vec<_> = triangles.iter().map(opposite).collect();
            other.sort_unstable_by(compare);
            triangles.sort_unstable_by(compare);
            if other.as_slice() < triangles {
                triangles.copy_from_slice(&other);
                return true;
            }
            return false;
        }
        _ => false,
    };
    if reverse {
        for t in triangles.iter_mut() {
            t.swap(1, 2);
        }
    }
    triangles.sort_unstable_by(compare);
    reverse
}

fn sum(values: impl Iterator<Item = f64>) -> f64 {
    let mut total = 0_f64;
    // Neumaier compensation also retains a small term between two
    // opposite, much larger coordinates.
    let mut error = 0.;
    for value in values {
        let next = total + value;
        error += if total.abs() >= value.abs() {
            (total - next) + value
        } else {
            (value - next) + total
        };
        total = next;
    }
    total + error
}

fn longest_edge([a, b, c]: Triangle) -> f64 {
    norm3(sub(a, b)).max(norm3(sub(a, c))).max(norm3(sub(b, c)))
}

// Work in the translated frame for the common case. A small result is
// a reason to recompute the determinant sign, not proof of zero volume.
fn inward(triangles: &[Triangle], scale: f64) -> Option<bool> {
    let count = 3. * triangles.len() as f64;
    let center: Point =
        std::array::from_fn(|i| sum(triangles.iter().flatten().map(|p| p[i])) / count);
    let volume6 = sum(triangles.iter().map(|tri| {
        let [a, b, c] = tri.map(|p| sub(p, center));
        dot3(a, cross3(b, c))
    }));
    let margin = 6e-12 + 32. * f64::EPSILON * triangles.len() as f64;
    if volume6.abs() > margin * scale.powi(3) {
        return Some(volume6 < 0.);
    }
    // Closed, consistently oriented shells are translation invariant.
    let unit = Unit::common(triangles.iter().flatten().flatten().copied());
    let exact = triangles.iter().fold(Int::Small(0), |acc, tri| {
        let [a, b, c] = tri.map(|p| p.map(|x| unit.length(x)));
        &acc + &dot(&a, &cross(&b, &c))
    });
    (!exact.zero()).then(|| exact.negative())
}

pub(super) struct Shell {
    triangles: Vec<Triangle>,
    min: Point,
    max: Point,
    open: bool,
    reliable: bool,
    reversed: bool,
}

type Decision = Option<(bool, Verdict)>;

pub(super) fn directions(shells: &[Shell]) -> Vec<Decision> {
    let mut results: Vec<_> = shells.iter().map(|s| s.decide(shells)).collect();
    // If the *depth* of an otherwise valid outer shell was ambiguous, its
    // descendants must also abstain. Box containment is transitive.
    for (i, outer) in shells.iter().enumerate() {
        if outer.reliable && !outer.open && results[i].is_none() {
            for (inner, result) in shells.iter().zip(&mut results) {
                if !inner.open && outer.could_enclose(inner) {
                    *result = None;
                }
            }
        }
    }
    results
}

impl Shell {
    pub(super) fn new(mut triangles: Vec<Triangle>, part: &Component) -> Self {
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        let mut reliable = !part.conflict && !part.blocked;
        for p in triangles.iter().flatten() {
            for i in 0..3 {
                if !p[i].is_finite() {
                    reliable = false;
                    min[i] = f64::NEG_INFINITY;
                    max[i] = f64::INFINITY;
                } else {
                    min[i] = min[i].min(p[i]);
                    max[i] = max[i].max(p[i]);
                }
            }
        }
        let bounds = part.open.then_some([min, max]);
        reliable = reliable && triangles.iter().all(|&tri| above_area(tri, bounds));
        let reversed = reliable && canonicalize(&mut triangles);
        Self {
            triangles,
            min,
            max,
            open: part.open && !part.blocked,
            reliable,
            reversed,
        }
    }

    // Capture before combining bounds across blocked edges. Outer boxes
    // precede nested boxes even if their lower corners coincide.
    pub(super) fn order_key(&self) -> [Point; 2] {
        [self.min, self.max.map(|x| -x)]
    }

    pub(super) fn include_bounds(&mut self, other: &Self) {
        for k in 0..3 {
            self.min[k] = self.min[k].min(other.min[k]);
            self.max[k] = self.max[k].max(other.max[k]);
        }
    }

    fn could_enclose(&self, inner: &Self) -> bool {
        (0..3).all(|k| self.min[k] <= inner.min[k] && inner.max[k] <= self.max[k])
    }

    fn decide(&self, shells: &[Self]) -> Decision {
        if !self.reliable {
            return None;
        }
        if self.open {
            return Some((self.reversed ^ self.open_direction()?, Verdict::Open));
        }
        let reverse = inward(&self.triangles, norm3(sub(self.max, self.min)))?;
        let mut depth = 0;
        for outer in shells {
            if outer.open || std::ptr::eq(self, outer) || !outer.could_enclose(self) {
                continue;
            }
            if !outer.reliable {
                return None;
            }
            if containment::contains(&outer.triangles, &self.triangles)? {
                depth += 1;
            }
        }
        Some((
            self.reversed ^ reverse ^ (depth % 2 == 1),
            Verdict::Closed { depth },
        ))
    }

    // Van Oosterom–Strackee solid angles divided by 4π. Scale cancels
    // after normalizing each ray. A point on an edge or face is ambiguous.
    fn winding(&self, point: Point) -> Option<f64> {
        let w = sum(self.triangles.iter().map(|triangle| {
            let [a, b, c] = triangle.map(|p| {
                let ray = sub(p, point);
                let length = norm3(ray);
                ray.map(|x| x / length)
            });
            let det = dot3(a, cross3(b, c));
            let denominator = 1. + dot3(a, b) + dot3(b, c) + dot3(c, a);
            if det.abs() < 1e-14 && denominator <= 1e-14 {
                return f64::NAN;
            }
            det.atan2(denominator)
        })) / TAU;
        w.is_finite().then_some(w)
    }

    fn open_direction(&self) -> Option<bool> {
        // The signed jump across *any* sheet is about one, even on a
        // perfectly flat patch. Only the difference in magnitudes conveys
        // evidence of enclosure. Require agreement over the surface.
        let samples = self.triangles.len().min(16);
        let mut votes = 0;
        let mut direction = None;
        for i in 0..samples {
            let tri = self.triangles[i * self.triangles.len() / samples];
            let center: Point = std::array::from_fn(|k| sum(tri.iter().map(|p| p[k])) / 3.);
            let n = normal(tri);
            let longest = longest_edge(tri);
            // Offset by 0.1% of the shortest altitude, not a fixed world unit.
            let offset = n.map(|x| x * 1e-3 / longest);
            let minus = self.winding(sub(center, offset))?;
            let plus = self.winding(sub(center, offset.map(|x| -x)))?;
            if (minus - plus - 1.).abs() > 0.05 {
                return None;
            }
            let contrast = minus.abs() - plus.abs();
            if contrast.abs() < 0.12 {
                continue;
            }
            let reverse = contrast < 0.;
            if direction.is_some_and(|d| d != reverse) {
                return None;
            }
            direction = Some(reverse);
            votes += 1;
        }
        if votes * 5 < samples * 4 {
            return None;
        }
        direction
    }
}
