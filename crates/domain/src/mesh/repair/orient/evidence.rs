//! Geometry tests on consistently oriented, canonically ordered triangles.
use super::Verdict;
use crate::coord::{cross3, dot3, norm3};
use std::f64::consts::TAU;

type Point = [f64; 3];
type Triangle = [Point; 3];

fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}

fn normal([a, b, c]: Triangle) -> Point {
    cross3(sub(b, a), sub(c, a))
}

fn sum(values: impl Iterator<Item = f64>) -> f64 {
    let mut total = 0.;
    let mut error = 0.;
    for value in values {
        let term = value - error;
        let next = total + term;
        error = (next - total) - term;
        total = next;
    }
    total
}

pub(super) struct Shell {
    triangles: Vec<Triangle>,
    min: Point,
    max: Point,
    // Signed sixfold volume for a closed shell, absent for a design opening.
    volume6: Option<f64>,
}

impl Shell {
    pub(super) fn new(triangles: Vec<Triangle>, open: bool) -> Option<Self> {
        let mut min = triangles.first()?[0];
        let mut max = min;
        for &p in triangles.iter().flatten() {
            for i in 0..3 {
                if !p[i].is_finite() {
                    return None;
                }
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        let scale = norm3(sub(max, min));
        if triangles
            .iter()
            .any(|&tri| norm3(normal(tri)) <= 2e-12 * scale * scale)
        {
            return None;
        }
        let volume6 = if open {
            None
        } else {
            let count = 3. * triangles.len() as f64;
            let center: Point = std::array::from_fn(|i| {
                min[i] + sum(triangles.iter().flatten().map(|p| p[i] - min[i])) / count
            });
            let volume = sum(triangles.iter().map(|tri| {
                let [a, b, c] = tri.map(|p| sub(p, center));
                dot3(a, cross3(b, c))
            }));
            // Reject both vanishing volume and unresolved cancellation.
            let margin = 6e-12 + 32. * f64::EPSILON * triangles.len() as f64;
            if volume.abs() <= margin * scale.powi(3) {
                return None;
            }
            Some(volume)
        };
        Some(Self {
            triangles,
            min,
            max,
            volume6,
        })
    }

    pub(super) fn decide<'a>(
        &self,
        shells: impl Iterator<Item = &'a Self>,
    ) -> Option<(bool, Verdict)> {
        let Some(volume) = self.volume6 else {
            return Some((self.open_direction()?, Verdict::Open));
        };
        let mut depth = 0;
        for outer in shells {
            if outer.volume6.is_none() || std::ptr::eq(self, outer) {
                continue;
            }
            if !(0..3).all(|k| outer.min[k] <= self.min[k] && self.max[k] <= outer.max[k]) {
                continue;
            }
            // Bounds only cull candidates. Check actual enclosure at the six
            // extrema, independent of the enclosing shell's current sign.
            let mut inside = 0;
            for k in 0..3 {
                for bound in [self.min[k], self.max[k]] {
                    let &p = self.triangles.iter().flatten().find(|p| p[k] == bound)?;
                    let w = outer.winding(p)?.abs();
                    if (w - 1.).abs() <= 1e-6 {
                        inside += 1
                    } else if w > 1e-6 {
                        return None;
                    }
                }
            }
            match inside {
                0 => (),
                6 => depth += 1,
                _ => return None,
            }
        }
        Some(((volume < 0.) ^ (depth % 2 == 1), Verdict::Closed { depth }))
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
            let [a, b, c] = tri;
            let center: Point = std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.);
            let n = normal(tri);
            let longest = norm3(sub(a, b)).max(norm3(sub(a, c))).max(norm3(sub(b, c)));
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
