//! A registered centre may have no binary64 representation in the proxy frame.
//! Keep that coordinate exact until subtraction of a control, graph predecessor
//! or cage bound, or application of an affine map. A representable position
//! can still have a non-representable distance to a support boundary.
use super::{Distance, Error, Kernel, Point, Result, Scaled, near_cutoff, radial};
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
        radius: f64,
    ) -> Result<RadialDistance<'a>> {
        let exact = |p: &[N; 3]| -> Result<_> {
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
            Ok((Distance { metres, gradient }, Some((offset.square, metres))))
        };
        let (mut distance, square) = match self {
            Self::Registered(p) => exact(p)?,
            Self::Local(p) => {
                let d = radial(*p, centre)?;
                let total = prefix.map_or(0., Exact::rounded) + d.metres;
                if near_cutoff(total / radius) {
                    exact(&p.map(N::new))?
                } else {
                    (d, None)
                }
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
            centre,
        })
    }
}

// Retain the unrounded squared length for support tests. The geodesic
// prefix is independent of the position on the selected last edge.
pub(super) struct RadialDistance<'a> {
    pub distance: Distance,
    square: Option<(N, f64)>,
    prefix: Option<&'a Exact>,
    centre: Point,
}

impl RadialDistance<'_> {
    pub(super) fn kernel(&self, radius: f64, fixed_square: Option<&N>) -> Kernel {
        let t = self.distance.metres / radius;
        let gap = if let Some((square, length)) = &self.square
            && near_cutoff(t)
        {
            support_gap(square, *length, radius, self.prefix, fixed_square)
        } else {
            1. - t
        };
        if gap <= 0. {
            Kernel::OUTSIDE
        } else {
            Kernel::new(
                Scaled::new(self.distance.metres) / Scaled::new(radius),
                Scaled::new(gap),
            )
        }
    }
}

pub(crate) struct Offset {
    delta: [N; 3],
    pub(super) square: N,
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
    pub(super) fn length(&self) -> f64 {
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
        support_gap(&self.square, self.length(), radius, None, None)
    }
}

// Rationalize (R - prefix - length) / R. Near the boundary the rounded
// length alone can put either side exactly on it. Compare before dividing.
fn support_gap(
    square: &N,
    length: f64,
    radius: f64,
    prefix: Option<&Exact>,
    fixed_square: Option<&N>,
) -> f64 {
    let r = N::new(radius);
    let remaining = match prefix {
        Some(p) => r.clone().sub(&N::Normal(p.clone())),
        None => r.clone(),
    };
    if !remaining.sign().is_gt() {
        return 0.;
    }
    // Only Euclidean balls have a fixed cutoff. Use its exact square
    // in the numerator and the rounded length only in the positive sum.
    let bound = fixed_square
        .cloned()
        .unwrap_or_else(|| remaining.mul(&remaining));
    let residual = bound.sub(square);
    if !residual.sign().is_gt() {
        return 0.;
    }
    residual.ratio(&r.mul(&remaining.add(&N::new(length))))
}

// Let a,b be the last offsets, A=a·a, B=b·b and p,q the fixed prefixes.
// After multiplying f∇d-d∇f by sqrt(A B), one component is
//   B a_i - A b_i + q a_i sqrt(B) - p b_i sqrt(A).
// In particular, with zero prefixes this is a polynomial in the original
// coordinates even when both reported lengths and directions coincide.
impl RadialDistance<'_> {
    pub(super) fn ratio_gradient(
        &self,
        fixed: &Self,
        x: &Position,
        m: f64,
        sum: f64,
    ) -> [Scaled; 3] {
        let d = self.distance;
        let f = fixed.distance;
        let scale = Scaled::new(m) * Scaled::new(sum);
        let mut segments = None;
        from_fn(|i| {
            // Rounded products only screen for cancellation. If the terms
            // agree to three bits, rebuild from the unrounded segments.
            let left = (f.metres / m) * d.gradient[i];
            let right = (d.metres / m) * f.gradient[i];
            if left == 0.
                || right == 0.
                || (left - right).abs() > 0.125 * left.abs().max(right.abs())
            {
                let numerator = Scaled::new(f.metres) * Scaled::new(d.gradient[i])
                    + Scaled::new(d.metres) * Scaled::new(-f.gradient[i]);
                return numerator / (scale * scale);
            }
            let (a, b, la, lb, den) = segments.get_or_insert_with(|| {
                let point = x.coordinates();
                let a = Offset::new(&point, self.centre);
                let b = Offset::new(&point, fixed.centre);
                let s = N::new(m).mul(&N::new(sum));
                let la = N::new(a.length());
                let lb = N::new(b.length());
                let den = s.mul(&s).mul(&la).mul(&lb);
                (a, b, la, lb, den)
            });
            // Orient the two like-signed components positively.
            let sign = N::new(left.signum());
            let u = a.delta[i].mul(&sign);
            let v = b.delta[i].mul(&sign);
            let c = u.mul(&b.square).sub(&v.mul(&a.square));
            let prefix = |p: Option<&Exact>| p.cloned().map_or_else(|| N::new(0.), N::Normal);
            let plus = Radical::new(u.mul(&prefix(fixed.prefix)), lb, &b.square);
            let minus = Radical::new(v.mul(&prefix(self.prefix)), la, &a.square);
            let value = if c.sign().is_lt() {
                -difference(N::new(0.).sub(&c), minus, plus, den)
            } else {
                difference(c, plus, minus, den)
            };
            Scaled::new(value * left.signum())
        })
    }
}

// A nonnegative radical needs its exact square for subtraction, but only
// a rounded length for addition in a cancellation-free denominator.
struct Radical {
    value: N,
    square: N,
}

impl Radical {
    fn new(coefficient: N, length: &N, square: &N) -> Self {
        Self {
            value: coefficient.mul(length),
            square: coefficient.mul(&coefficient).mul(square),
        }
    }
}

// (c + u - v) / den for c,u,v >= 0. Rationalize once to get
// r + 2cu, r = c²+u²-v². If r < 0 rationalize that difference as well.
fn difference(c: N, u: Radical, v: Radical, den: &N) -> f64 {
    if u.square.sign().is_eq() && v.square.sign().is_eq() {
        return c.ratio(den);
    }
    let denominator = den.mul(&c.clone().add(&u.value).add(&v.value));
    let c2 = c.mul(&c);
    let r = c2.clone().add(&u.square).sub(&v.square);
    let cross = N::new(2.).mul(&c).mul(&u.value);
    if r.sign().is_lt() {
        let numerator = N::new(4.).mul(&c2).mul(&u.square).sub(&r.mul(&r));
        numerator.ratio(&denominator.mul(&cross.sub(&r)))
    } else {
        r.add(&cross).ratio(&denominator)
    }
}
