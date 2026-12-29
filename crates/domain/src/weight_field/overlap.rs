//! Euclidean odds and their signed derivatives. A rounded distance loses
//! both the side of a bisector and the residual of nearly opposite slopes.
use super::{bounds::Bounds, *};

struct Term<'a> {
    offset: Offset,
    length: f64,
    ball: &'a Ball,
}

impl Term<'_> {
    // With q=R-d, write K=V/R^5 and 1-K=C/R^5. Then
    // S_i=V/C and ∇S_i=−20 (x−centre) q³ R^5 / C².
    // Keep the known squares even for irrational clipped radii.
    fn contribution(&self, steps: usize) -> (Bounds, Bounds) {
        let d = Bounds::root(&self.offset.square, self.length, steps);
        let r = match &self.ball.fixed_square {
            Some(square) => Bounds::root(square, self.ball.radius, steps),
            None => Bounds::exact(N::new(self.ball.radius)),
        };
        let q = r.gap(&d);
        let r2 = r.mul(&r);
        let r3 = r2.mul(&r);
        let q3 = q.mul(&q).mul(&q);
        let v = q3.mul(&q).mul(&r.add(&d.scale(4.)));
        let c = r3
            .add(&q.mul(&r2.scale(2.).add(&q.mul(&r.scale(3.).add(&q.scale(4.))))))
            .signed(&self.offset.square);
        let factor = q3.mul(&r3).mul(&r2).scale(20.).div(&c.mul(&c), steps);
        (v.div(&c, steps), factor)
    }
}

pub(super) fn evaluate(x: &Position, balls: &[Ball]) -> Result<Sample> {
    let point = x.coordinates();
    let mut nearest: Option<(N, Distance, Point)> = None;
    let mut terms = Vec::new();
    for ball in balls {
        let offset = Offset::new(&point, ball.centre);
        if offset.square.sign().is_eq() {
            return Sample::checked(
                Some(Distance {
                    metres: 0.,
                    gradient: [0.; 3],
                }),
                1.,
                [0.; 3],
            );
        }
        let length = offset.length();
        if !length.is_finite() {
            return Err(Error::NonFinite);
        }
        if nearest
            .as_ref()
            .is_none_or(|(old, ..)| old.clone().sub(&offset.square).sign().is_gt())
        {
            nearest = Some((
                offset.square.clone(),
                Distance {
                    metres: length,
                    gradient: offset.direction().0,
                },
                ball.centre,
            ));
        }
        if ball.square().sub(&offset.square).sign().is_gt() {
            terms.push(Term {
                offset,
                length,
                ball,
            });
        }
    }

    // An inactive control must not change the evaluation of a lone
    // kernel. A nearer, clipped ball may still own the distance report.
    if let [term] = terms.as_slice() {
        let mut sample = term.ball.sample(x)?;
        if let Some((_, distance, centre)) = nearest
            && centre != term.ball.centre
        {
            sample.distance = Some(distance);
        }
        return Ok(sample);
    }

    // Equal squared lengths and support bounds share the entire factor.
    // Combine their exact offsets first, so a symmetric set costs no extra
    // precision even when the common radius is irrational.
    let compare = |a: &Term<'_>, b: &Term<'_>| {
        a.offset
            .square
            .clone()
            .sub(&b.offset.square)
            .sign()
            .then_with(|| a.ball.square().sub(&b.ball.square()).sign())
    };
    terms.sort_unstable_by(compare);
    let mut steps = 2;
    loop {
        let mut odds = Bounds::zero();
        let mut gradient: [Bounds; 3] = from_fn(|_| Bounds::zero());
        for group in terms.chunk_by(|a, b| compare(a, b).is_eq()) {
            let (s, factor) = group[0].contribution(steps);
            odds = odds.add(&s.scale(group.len() as f64));
            for (i, g) in gradient.iter_mut().enumerate() {
                let delta = group
                    .iter()
                    .fold(N::new(0.), |sum, t| sum.add(&t.offset.delta[i]));
                *g = g.add(&factor.signed(&delta));
            }
        }
        let den = odds.add(&Bounds::exact(N::new(1.)));
        let den2 = den.mul(&den);
        if let Some(w) = odds.rounded_ratio(&den, steps)
            && let [Some(gx), Some(gy), Some(gz)] = gradient.map(|g| g.rounded_ratio(&den2, steps))
        {
            return Sample::checked(nearest.map(|(_, d, _)| d), w, [-gx, -gy, -gz]);
        }
        steps *= 2;
    }
}
