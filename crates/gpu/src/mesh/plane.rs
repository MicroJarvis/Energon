//! Form the pixel-center plane before rounding any cancelling determinant.
//! A large triangle may have two normal components W+4 and W-4 that are
//! identical as f64, while their difference decides the visible surface.
use crate::{Camera, Failure, Projection};
use energon_domain::Mat3;

// Nonoverlapping terms, smallest first. A single exact term needs no heap
// allocation. Grow the expansion with TwoSum; never cap its length or drop
// a small nonzero component on the basis of its magnitude.
#[derive(Clone, Default)]
pub(super) struct Expansion {
    tail: Vec<f64>,
    head: f64,
}

fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let sum = a + b;
    let x = sum - b;
    (sum, (a - x) + (b - (sum - x)))
}

impl Expansion {
    fn add(&mut self, mut x: f64) {
        if x == 0. {
            return;
        }
        let mut len = 0;
        for i in 0..self.tail.len() {
            let (sum, low) = two_sum(x, self.tail[i]);
            if low != 0. {
                self.tail[len] = low;
                len += 1;
            }
            x = sum;
        }
        self.tail.truncate(len);
        let (sum, low) = two_sum(x, self.head);
        if low != 0. {
            self.tail.push(low);
        }
        self.head = sum;
        if sum == 0.
            && let Some(next) = self.tail.pop()
        {
            self.head = next;
        }
    }

    fn add_product(&mut self, x: f64, y: f64) {
        if x == 0. || y == 0. {
            return;
        }
        let high = x * y;
        // TwoProd: the fused subtraction recovers the rounding residual.
        self.add(x.mul_add(y, -high));
        self.add(high);
    }

    fn add_scaled(&mut self, a: &Self, b: f64) {
        if b == 0. {
            return;
        }
        for &x in &a.tail {
            self.add_product(x, b);
        }
        self.add_product(a.head, b);
    }

    fn add_mul(&mut self, a: &Self, b: &Self) {
        for &y in &b.tail {
            self.add_scaled(a, y);
        }
        self.add_scaled(a, b.head);
    }

    pub(super) fn value(&self) -> f64 {
        self.tail.iter().sum::<f64>() + self.head
    }

    fn split(mut self, scale: f64) -> Option<(f32, f32)> {
        let high = (self.value() / scale) as f32;
        // Subtract from the expansion, not its rounded f64 approximation.
        self.add(-f64::from(high) * scale);
        let low = (self.value() / scale) as f32;
        (high.is_finite() && low.is_finite()).then_some((high, low))
    }
}

type Vector = [Expansion; 3];

pub(super) fn area_vector(points: [[f32; 3]; 3]) -> Vector {
    // Expand (B-A) x (C-A) first. Products of two f32 values need at
    // most 48 bits in f64, even when the differences aren't representable.
    let [a, b, c] = points.map(|p| p.map(f64::from));
    std::array::from_fn(|axis| {
        let i = (axis + 1) % 3;
        let j = (axis + 2) % 3;
        let mut result = Expansion::default();
        for (u, v) in [(a, b), (b, c), (c, a)] {
            result.add(u[i] * v[j]);
            result.add(-u[j] * v[i]);
        }
        result
    })
}

pub(super) struct Plane {
    pub high: [f32; 4],
    pub low: [f32; 4],
    pub origin: [f32; 2],
}

pub(super) struct Rays {
    linear: Mat3,
    neg_translation: Vector,
    cofactors: [Vector; 3],
    step: f64,
    center: [f64; 2],
    perspective: bool,
}

impl Rays {
    pub(super) fn new(camera: Camera, shift: [f64; 3]) -> Result<Self, Failure> {
        let projection = camera.view_to_clip()?;
        let linear = camera.world_to_view.linear();
        let t = camera.world_to_view.translation();
        let neg_translation = std::array::from_fn(|i| {
            let mut s = Expansion::default();
            s.add(-t[i]);
            for (col, a) in linear.cols.iter().zip(shift) {
                s.add_product(-col[i], a);
            }
            s
        });
        // For a validated right-handed view this is det(M) M^(-T).
        // The positive common factor cancels; no rounded inverse is needed.
        let cofactors = std::array::from_fn(|j| {
            let u = linear.cols[(j + 1) % 3];
            let v = linear.cols[(j + 2) % 3];
            std::array::from_fn(|axis| {
                let a = (axis + 1) % 3;
                let b = (axis + 2) % 3;
                let mut c = Expansion::default();
                c.add_product(u[a], v[b]);
                c.add_product(-u[b], v[a]);
                c
            })
        });
        Ok(Self {
            linear,
            neg_translation,
            cofactors,
            step: 2. / (camera.height as f64 * projection.cols[1][1]),
            center: [camera.width as f64 * 0.5, camera.height as f64 * 0.5],
            perspective: matches!(camera.projection, Projection::Perspective { .. }),
        })
    }

    fn origin(&self, point: [f64; 3]) -> [f32; 2] {
        let w = if self.perspective { -point[2] } else { 1. };
        std::array::from_fn(|i| {
            let c = self.center[i];
            let axis = if i == 0 { point[0] } else { -point[1] };
            let delta = if w > 0. { axis / (self.step * w) } else { 0. };
            ((c + delta).floor().clamp(0., 2. * c - 1.) + 0.5) as f32
        })
    }

    pub(super) fn plane(
        &self,
        area: &Vector,
        points: [[f32; 3]; 3],
        view: [[f64; 3]; 3],
    ) -> Option<Plane> {
        // Keep the local pixel grid near a projectable vertex. Choose
        // the evaluation point independently, near the ray origin, with
        // deterministic tie breaks under cyclic permutations.
        let choose = |cost: [f64; 3]| {
            let mut best = 0;
            for i in 1..3 {
                if cost[i] < cost[best] || (cost[i] == cost[best] && points[i] < points[best]) {
                    best = i;
                }
            }
            best
        };
        let far = choose(view.map(|p| p[2]));
        let origin = self.origin(view[far]);
        let [u, v] = std::array::from_fn(|i| f64::from(origin[i]) - self.center[i]);
        let eye = if self.perspective {
            [0.; 3]
        } else {
            [u * self.step, -v * self.step, 0.]
        };
        let near = choose(view.map(|p| {
            let [x, y, z] = super::sub(p, eye);
            x.abs() + y.abs() + z.abs()
        }));

        // In view coordinates n·(x,y,-d) = -k. Evaluate -n·P on the
        // original vertex, including all residuals of the view transform.
        let mut n = Vector::default();
        let mut k = Expansion::default();
        for (i, ni) in n.iter_mut().enumerate() {
            for (col, a) in self.cofactors.iter().zip(area) {
                ni.add_mul(a, &col[i]);
            }
            let mut neg_p = self.neg_translation[i].clone();
            for (col, x) in self.linear.cols.iter().zip(points[near]) {
                neg_p.add_product(-col[i], f64::from(x));
            }
            k.add_mul(ni, &neg_p);
        }
        let mut dx = Expansion::default();
        let mut dy = Expansion::default();
        dx.add_scaled(&n[0], self.step);
        dy.add_scaled(&n[1], -self.step);
        let nz = n[2].value().abs();
        let [_, _, mut den] = n;
        // d*nz = k + w*(dx*u + dy*v), w=1 or d. Apply the local
        // translation in the expansion before splitting any coefficient.
        if self.perspective {
            den.add_scaled(&dx, -u);
            den.add_scaled(&dy, -v);
        } else {
            k.add_scaled(&dx, u);
            k.add_scaled(&dy, v);
        }
        let bound = dx.value().abs() * (2. * self.center[0])
            + dy.value().abs() * (2. * self.center[1])
            + den.value().abs().max(k.value().abs());
        if !bound.is_normal() {
            return None;
        }
        // A shared power of two preserves the binary expansion. Reserve
        // enough range for both pixel offsets even for an edge-on plane.
        let magnitude = if nz * f64::from(f32::MAX) > bound {
            nz
        } else {
            bound
        };
        let mut scale = f64::from_bits(magnitude.to_bits() & (0x7ff << 52));
        if bound > scale * f64::from(f32::MAX) {
            scale *= 2.;
        }
        if !scale.is_normal() {
            return None;
        }
        let mut plane = Plane {
            high: [0.; 4],
            low: [0.; 4],
            origin,
        };
        for (i, t) in [dx, dy, den, k].into_iter().enumerate() {
            (plane.high[i], plane.low[i]) = t.split(scale)?;
        }
        Some(plane)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn products_and_area_keep_terms_below_one_f64_ulp() {
        let u = 2f64.powi(-30);
        let mut x = Expansion::default();
        x.add_product(1. + u, 1. - u);
        x.add(-1.);
        assert_eq!(x.value(), -u * u);

        let w = 2f32.powi(56);
        let mut points = [[-2., -2., -4.], [w / 2., 0., -w], [-2., 2., -4.]];
        let w = f64::from(w);
        for _ in 0..3 {
            let [nx, _, nz] = area_vector(points);
            // -n·B must survive even if evaluated at the distant vertex.
            let mut k = Expansion::default();
            k.add_scaled(&nx, -w / 2.);
            k.add_scaled(&nz, w);
            assert_eq!(k.value(), 16. * w);
            assert_eq!(nx.split(4. * w), Some((1., (-4. / w) as f32)));
            assert_eq!(nz.split(2. * w), Some((1., (4. / w) as f32)));
            points.rotate_left(1);
        }
    }
}
