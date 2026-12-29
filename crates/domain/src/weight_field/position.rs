//! A registered centre may have no binary64 representation in the proxy frame.
//! Keep that coordinate exact until subtraction of a control, graph predecessor
//! or cage bound, or application of an affine map. A representable position
//! can still have a non-representable distance to a support boundary.
use super::{
    Distance, Error, Kernel, Point, Result, Sample, Scaled, bounds::Bounds, direction_scale,
    near_cutoff, radial,
};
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
            let (gradient, segment) = offset.direction();
            Ok((
                Distance { metres, gradient },
                segment,
                Some((offset, metres)),
            ))
        };
        let (mut distance, segment, exact_offset) = match self {
            Self::Registered(p) => exact(p)?,
            Self::Local(p) => {
                let (d, segment) = radial(*p, centre)?;
                let total = prefix.map_or(0., Exact::rounded) + d.metres;
                // A component can still be nonzero before final rounding.
                let mixed =
                    (0..3).any(|i| p[i] != centre[i] && d.gradient[i].abs() <= f64::MIN_POSITIVE);
                if mixed || near_cutoff(total / radius) {
                    exact(&p.map(N::new))?
                } else {
                    (d, segment, None)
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
            segment,
            exact_offset,
            prefix,
            centre,
        })
    }
}

// Retain the unrounded squared length for support tests. The geodesic
// prefix is independent of the position on the selected last edge.
pub(super) struct RadialDistance<'a> {
    pub distance: Distance,
    segment: Scaled,
    exact_offset: Option<(Offset, f64)>,
    pub(super) prefix: Option<&'a Exact>,
    pub(super) centre: Point,
}

impl RadialDistance<'_> {
    pub(super) fn magnitude(&self) -> Scaled {
        // Any nonzero graph prefix spans distinct f32 vertices and is at
        // least 2^-149 m. A subnormal total therefore has no prefix.
        if self.distance.metres.is_subnormal() {
            self.segment
        } else {
            Scaled::new(self.distance.metres)
        }
    }

    pub(super) fn mixed_offset(&self) -> Option<&(Offset, f64)> {
        self.exact_offset.as_ref().filter(|(offset, _)| {
            (0..3).any(|i| {
                self.distance.gradient[i].abs() <= f64::MIN_POSITIVE
                    && !offset.delta[i].sign().is_eq()
            })
        })
    }

    pub(super) fn sample(
        &self,
        x: &Position,
        k: Kernel,
        radius: f64,
        fixed_square: Option<&N>,
    ) -> Result<Sample> {
        let slope = k.slope / Scaled::new(radius);
        let products = self.distance.gradient.map(|v| Scaled::new(v) * slope);
        // Even a normal direction can yield a subnormal derivative. Test
        // the exponent before conversion, including results below half an
        // ulp of zero. Recover the original offset only on this cold path.
        let gradient = if products.into_iter().any(Scaled::near_underflow)
            || (self.mixed_offset().is_some() && !k.radial.wide().sign().is_eq())
        {
            let recovered;
            let (offset, length) = if let Some(pair) = &self.exact_offset {
                pair
            } else {
                let offset = Offset::new(&x.coordinates(), self.centre);
                let length = offset.length();
                recovered = (offset, length);
                &recovered
            };
            // Differentiate from the offset itself: for last length L and
            // total d, grad K = -20 (R-d)^3 d delta / (R^5 L).
            let mut steps = 1;
            loop {
                let r = match fixed_square {
                    Some(square) => Bounds::root(square, radius, steps),
                    None => Bounds::exact(N::new(radius)),
                };
                let l = Bounds::root(&offset.square, *length, steps);
                let d = l.add(&Bounds::exact(
                    self.prefix.cloned().map_or_else(|| N::new(0.), N::Normal),
                ));
                let q = r.gap(&d);
                let q3 = q.mul(&q).mul(&q);
                let r2 = r.mul(&r);
                let den = r2.mul(&r2).mul(&r).mul(&l);
                let factor = q3.mul(&d).scale(-20.);
                let g = offset
                    .delta
                    .each_ref()
                    .map(|v| factor.signed(v).rounded_ratio(&den, steps));
                if let [Some(x), Some(y), Some(z)] = g {
                    break [x, y, z];
                }
                steps *= 2;
            }
        } else {
            products.map(Scaled::rounded)
        };
        Sample::checked(Some(self.distance), k.value.rounded(), gradient)
    }

    pub(super) fn kernel(&self, radius: f64, fixed_square: Option<&N>) -> Kernel {
        let ratio = self.magnitude() / Scaled::new(radius);
        let t = ratio.rounded();
        let gap = if let Some((offset, length)) = &self.exact_offset
            && near_cutoff(t)
        {
            support_gap(&offset.square, *length, radius, self.prefix, fixed_square)
        } else {
            1. - t
        };
        if gap <= 0. {
            Kernel::OUTSIDE
        } else {
            Kernel::new(ratio, Scaled::new(gap))
        }
    }
}

pub(crate) struct Offset {
    pub(super) delta: [N; 3],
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

    pub(super) fn direction(&self) -> (Point, Scaled) {
        if self.square.sign().is_eq() {
            return ([0.; 3], Scaled::default());
        }
        // Match the local scaled hypot. Only the norm calculation uses
        // rounded components. Divide the original exact differences by
        // the restored denominator, retaining even a subnormal exponent.
        let scale = direction_scale(|bound| {
            let [a, b, c] = self.delta.each_ref().map(|v| {
                if v.sign().is_lt() {
                    v.clone().add(&N::new(bound)).sign().reverse()
                } else {
                    v.clone().sub(&N::new(bound)).sign()
                }
            });
            a.max(b).max(c)
        });
        let [x, y, z] = self.scaled(1. / scale);
        let segment = Scaled::new(x.hypot(y).hypot(z)) / Scaled::new(scale);
        let length = segment.wide();
        let gradient = self.delta.each_ref().map(|v| {
            let q = v.ratio(&length);
            if q.abs() <= f64::MIN_POSITIVE && !v.sign().is_eq() {
                // Even a correctly rounded norm can put a quotient exactly
                // on a midpoint. Test |v|² / |delta|² before rounding it.
                rounded_root(&v.mul(v), &self.square, q.abs()).copysign(q)
            } else {
                q
            }
        });
        (gradient, segment)
    }

    pub(super) fn length(&self) -> f64 {
        let [x, y, z] = self.scaled(1.);
        rounded_root(&self.square, &N::new(1.), x.hypot(y).hypot(z).min(f64::MAX))
    }

    pub(crate) fn support_gap(&self, radius: f64) -> f64 {
        support_gap(&self.square, self.length(), radius, None, None)
    }
}

// Round sqrt(n/d) using exact squared midpoints, including at zero
// and at the overflow boundary. The floating-point seed is only a hint.
fn rounded_root(n: &N, d: &N, mut r: f64) -> f64 {
    loop {
        let a = N::new(r);
        let side = n.clone().sub(&a.mul(&a).mul(d)).sign();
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
        let cmp = n.mul(&N::new(4.)).sub(&mid.mul(&mid).mul(d)).sign();
        if cmp != side && !(cmp.is_eq() && r.to_bits() & 1 != 0) {
            return r;
        }
        if !next.is_finite() {
            return next;
        }
        r = next;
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
