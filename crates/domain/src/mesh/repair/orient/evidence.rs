//! Geometry tests on consistently oriented, canonically ordered triangles.
use super::{Component, Verdict, containment};
use crate::coord::{cross3, dot3, norm3};
use crate::selection::geometry::{
    cross, dot,
    integer::{Int, Unit},
};
use std::f64::consts::TAU;

pub(super) type Point = [f64; 3];
pub(super) type Triangle = [Point; 3];

fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}

fn normal([a, b, c]: Triangle) -> Point {
    cross3(sub(b, a), sub(c, a))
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
    pub(super) fn new(triangles: Vec<Triangle>, part: &Component) -> Self {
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
        // A tiny, well-shaped subdivision is not a degenerate triangle.
        // Keep the existing opening test, but scale closed faces locally.
        let diagonal = norm3(sub(max, min));
        reliable &= triangles.iter().all(|&tri| {
            let scale = if part.open {
                diagonal
            } else {
                longest_edge(tri)
            };
            norm3(normal(tri)) > 2e-12 * scale * scale
        });
        Self {
            triangles,
            min,
            max,
            open: part.open && !part.blocked,
            reliable,
        }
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
            return Some((self.open_direction()?, Verdict::Open));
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
        Some((reverse ^ (depth % 2 == 1), Verdict::Closed { depth }))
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
