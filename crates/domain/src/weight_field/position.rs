//! A registered centre may have no binary64 representation in the proxy frame.
//! Keep that coordinate exact until subtraction of a control, graph predecessor
//! or cage bound, or application of an affine map. Same-frame queries take the
//! original binary64 path, including its distance and interpolation conventions.
use super::{Distance, Error, Point, Result, kernel, radial};
use crate::expansion::{Exact, wide::Number as N};
use std::array::from_fn;

pub(crate) enum Position {
    Local(Point),
    Registered([N; 3]),
}

impl Position {
    pub(super) fn registered(p: Point, source: Point, target: Point) -> Self {
        if source == target {
            return Self::Local(p);
        }
        let exact = from_fn(|i| N::new(source[i]).sub(&N::new(target[i])).add(&N::new(p[i])));
        // Preserve the same binary64 evaluation as a direct local query
        // only when the expansion proves the conversion is lossless.
        let candidate = from_fn(|i| exact[i].ratio(&N::new(1.)));
        let position = Self::Registered(exact);
        if candidate.iter().all(|x| x.is_finite()) && position.at(candidate) {
            Self::Local(candidate)
        } else {
            position
        }
    }

    pub(crate) fn coordinates(&self) -> [N; 3] {
        match self {
            Self::Local(p) => p.map(N::new),
            Self::Registered(p) => p.clone(),
        }
    }

    pub(super) fn at(&self, vertex: Point) -> bool {
        match self {
            Self::Local(x) => *x == vertex,
            Self::Registered(x) => x
                .iter()
                .zip(vertex)
                .all(|(a, b)| a.clone().sub(&N::new(b)).sign().is_eq()),
        }
    }

    pub(super) fn distance<'a>(
        &self,
        centre: Point,
        prefix: Option<&'a Exact>,
    ) -> Result<RadialDistance<'a>> {
        let (mut distance, square) = match self {
            Self::Local(p) => (radial(*p, centre)?, None),
            Self::Registered(p) => {
                let offset = Offset::new(p, centre);
                let metres = offset.length();
                if !metres.is_finite() {
                    return Err(Error::NonFinite);
                }
                let gradient = if metres == 0. {
                    [0.; 3]
                } else {
                    offset.scaled(metres)
                };
                (Distance { metres, gradient }, Some((offset.square, metres)))
            }
        };
        if let Some(prefix) = prefix {
            distance.metres = prefix.clone().add(&Exact::new(distance.metres)).rounded();
            if !distance.metres.is_finite() {
                return Err(Error::NonFinite);
            }
        }
        Ok(RadialDistance {
            distance,
            square,
            prefix,
        })
    }
}

// Retain the unrounded squared length for support tests. The geodesic
// prefix is independent of the position on the selected last edge.
pub(super) struct RadialDistance<'a> {
    pub distance: Distance,
    square: Option<(N, f64)>,
    prefix: Option<&'a Exact>,
}

impl RadialDistance<'_> {
    pub(super) fn vertex(distance: Distance) -> Self {
        Self {
            distance,
            square: None,
            prefix: None,
        }
    }

    pub(super) fn kernel(&self, radius: f64) -> (f64, f64) {
        let t = self.distance.metres / radius;
        if let Some((square, length)) = &self.square
            && (1. - t).abs() <= 8. * f64::EPSILON
        {
            let gap = support_gap(square, *length, radius, self.prefix);
            return (gap.powi(4) * (1. + 4. * t), -20. * t * gap.powi(3));
        }
        kernel(t)
    }
}

pub(crate) struct Offset {
    delta: [N; 3],
    square: N,
}

impl Offset {
    pub(crate) fn new(x: &[N; 3], centre: Point) -> Self {
        let delta = from_fn(|i| x[i].clone().sub(&N::new(centre[i])));
        let square = delta.iter().fold(N::new(0.), |sum, v| sum.add(&v.mul(v)));
        Self { delta, square }
    }

    pub(crate) fn scaled(&self, divisor: f64) -> Point {
        let d = N::new(divisor);
        from_fn(|i| self.delta[i].ratio(&d))
    }

    /// Hypot supplies a seed. Compare the exact squared length against
    /// squared midpoints, including subnormals and the overflow midpoint.
    fn length(&self) -> f64 {
        let [x, y, z] = self.scaled(1.);
        let mut r = x.hypot(y).hypot(z).min(f64::MAX);
        loop {
            let a = N::new(r);
            let side = self.square.clone().sub(&a.mul(&a)).sign();
            if side.is_eq() {
                return r;
            }
            let next = if side.is_lt() {
                r.next_down()
            } else {
                r.next_up()
            };
            let gap = if next.is_finite() {
                next - r
            } else {
                r - r.next_down()
            };
            let mid = a.clone().add(&a).add(&N::new(gap));
            let cmp = self.square.mul(&N::new(4.)).sub(&mid.mul(&mid)).sign();
            if cmp != side && !(cmp.is_eq() && r.to_bits() & 1 != 0) {
                return r;
            }
            if !next.is_finite() {
                return next;
            }
            r = next;
        }
    }

    pub(crate) fn support_gap(&self, radius: f64) -> f64 {
        support_gap(&self.square, self.length(), radius, None)
    }
}

// Rationalize (R - prefix - length) / R. Near the boundary the rounded
// length alone can put either side exactly on it. Compare before dividing.
fn support_gap(square: &N, length: f64, radius: f64, prefix: Option<&Exact>) -> f64 {
    let r = N::new(radius);
    let remaining = match prefix {
        Some(p) => r.clone().sub(&N::Normal(p.clone())),
        None => r.clone(),
    };
    if !remaining.sign().is_gt() {
        return 0.;
    }
    let residual = remaining.mul(&remaining).sub(square);
    if !residual.sign().is_gt() {
        return 0.;
    }
    residual.ratio(&r.mul(&remaining.add(&N::new(length))))
}
