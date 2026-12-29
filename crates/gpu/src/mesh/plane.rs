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

    fn magnitude(&self) -> f64 {
        self.tail
            .iter()
            .fold(self.head.abs(), |s, x| (s + x.abs()).next_up())
    }

    fn split(&mut self, scale: f64) -> Option<(f32, f32)> {
        let high = (self.value() / scale) as f32;
        // Subtract from the expansion, not its rounded f64 approximation.
        self.add(-f64::from(high) * scale);
        let low = (self.value() / scale) as f32;
        self.add(-f64::from(low) * scale);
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

#[derive(Debug, PartialEq)]
pub(super) struct Plane {
    pub high: [f32; 4],
    pub low: [f32; 4],
    pub origin: [f32; 2],
    error: [f64; 2],
}

pub(super) struct Rays {
    linear: Mat3,
    neg_translation: Vector,
    cofactors: [Vector; 3],
    step: f64,
    step_error: f64,
    trusted: bool,
    center: [f64; 2],
    clip: [f64; 2],
    pub(super) perspective: bool,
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
        let h = f64::from(camera.height);
        let step = 2. / (h * projection.cols[1][1]);
        let loss = step.mul_add(h, -super::exact::span(camera)).abs();
        let step_error = if loss == 0. {
            0.
        } else {
            (loss.next_up() / h).next_up()
        };
        // Below these bounds the products of two view coefficients, two
        // f32 coordinates and a transformed point have no bit below
        // 2^(-4*142-298). Outside them use arbitrary exponent arithmetic.
        let trusted = linear
            .cols
            .iter()
            .flatten()
            .chain(&t)
            .chain(&shift)
            .all(|v| *v == 0. || (2_f64.powi(-90)..=2_f64.powi(150)).contains(&v.abs()));
        Ok(Self {
            linear,
            neg_translation,
            cofactors,
            step,
            step_error,
            trusted,
            center: [camera.width as f64 * 0.5, camera.height as f64 * 0.5],
            clip: [camera.near_m, camera.far_m].map(|d| f64::from(d as f32)),
            perspective: matches!(camera.projection, Projection::Perspective { .. }),
        })
    }

    // Clip in view space before dividing by w. This polygon is used only
    // to condition the plane; coverage and clipping remain GPU decisions.
    fn visible_bounds(&self, mut view: [[f64; 3]; 3]) -> Option<[[f64; 2]; 2]> {
        let [cx, cy] = self.center;
        let [near, far] = self.clip;
        let w = |p: [f64; 3]| if self.perspective { -p[2] } else { 1. };
        // Canonical clipping order even at a shared edge or an exact tie.
        view.sort_unstable_by(|a, b| {
            a[0].total_cmp(&b[0])
                .then(a[1].total_cmp(&b[1]))
                .then(a[2].total_cmp(&b[2]))
        });
        // A half-space can add at most one vertex to a convex polygon.
        let mut polygon = [[0.; 3]; 9];
        polygon[..3].copy_from_slice(&view);
        let mut count = 3;
        for side in 0..6 {
            let distance = |p: [f64; 3]| match side {
                0 => -p[2] - near,
                1 => far + p[2],
                2 => cx * self.step * w(p) + p[0],
                3 => cx * self.step * w(p) - p[0],
                4 => cy * self.step * w(p) + p[1],
                _ => cy * self.step * w(p) - p[1],
            };
            if polygon[..count].iter().all(|&p| distance(p) >= 0.) {
                continue;
            }
            let input = polygon;
            let mut a = input[count - 1];
            let mut da = distance(a);
            let mut end = 0;
            for &b in &input[..count] {
                let db = distance(b);
                if (da < 0. && db > 0.) || (da > 0. && db < 0.) {
                    // Interpolate from the closer endpoint to avoid 1-t
                    // cancelling on a long edge crossing a short frustum.
                    let (l, r, t) = if da.abs() < db.abs() {
                        (a, b, da / (da - db))
                    } else {
                        (b, a, db / (db - da))
                    };
                    let hit = polygon.get_mut(end)?;
                    *hit = std::array::from_fn(|i| (r[i] - l[i]).mul_add(t, l[i]));
                    // A crossing of the eye can lose the entire near
                    // distance in interpolation. Its depth is known.
                    if side == 0 {
                        hit[2] = -near;
                    } else if side == 1 {
                        hit[2] = -far;
                    }
                    end += 1;
                }
                if db >= 0. {
                    *polygon.get_mut(end)? = b;
                    end += 1;
                }
                a = b;
                da = db;
            }
            if end == 0 {
                return None;
            }
            count = end;
        }
        let mut lo = [2. * cx, 2. * cy];
        let mut hi = [0_f64; 2];
        for &p in &polygon[..count] {
            for (i, x) in [p[0], -p[1]].into_iter().enumerate() {
                let x = self.center[i] + x / (self.step * w(p));
                lo[i] = lo[i].min(x);
                hi[i] = hi[i].max(x);
            }
        }
        Some([lo, hi])
    }

    fn origin(&self, view: [[f64; 3]; 3], gradient: [f64; 3]) -> [f32; 2] {
        let Some([lo, hi]) = self.visible_bounds(view) else {
            // No visible interior. Keep integer offsets for any covered
            // sample on a quantized edge. Do not cull from these bounds.
            return self.center.map(|c| (c.floor() + 0.5) as f32);
        };
        let mid: [f64; 2] = std::array::from_fn(|i| (lo[i] + hi[i]) * 0.5);
        let sample = |i: usize, v: f64| v.floor().clamp(0., 2. * self.center[i] - 1.) + 0.5;
        let mut best = [sample(0, mid[0]), sample(1, mid[1])];
        // On a grazing plane rounding both coordinates independently can
        // put the origin many depth intervals off the visible strip. Walk
        // the shorter dimension and solve for the closest lattice point
        // on the mid-depth contour. Prefer short offsets on equal errors.
        let i = usize::from(hi[1] - lo[1] < hi[0] - lo[0]);
        let j = 1 - i;
        let unit = if self.perspective { 1. } else { self.clip[0] };
        if gradient[j] != 0. && gradient[0].abs().max(gradient[1].abs()) > gradient[2].abs() * unit
        {
            let ratio = gradient[i] / gradient[j];
            let mut cost = (f64::INFINITY, f64::INFINITY);
            for x in sample(i, lo[i]) as u32..=sample(i, hi[i]) as u32 {
                let u = f64::from(x) + 0.5;
                let y = (mid[i] - u).mul_add(ratio, mid[j]);
                let v = sample(j, y);
                if v < sample(j, lo[j]) || v > sample(j, hi[j]) {
                    continue;
                }
                let score = ((v - y).abs(), (u - mid[i]).abs() + (v - mid[j]).abs());
                if score < cost {
                    cost = score;
                    best[i] = u;
                    best[j] = v;
                }
            }
        }
        best.map(|x| x as f32)
    }

    pub(super) fn plane(
        &self,
        area: &Vector,
        points: [[f32; 3]; 3],
        view: [[f64; 3]; 3],
    ) -> Option<Plane> {
        if !self.trusted {
            return Some(Plane::uncertain());
        }
        let mut n = Vector::default();
        for (i, ni) in n.iter_mut().enumerate() {
            for (col, a) in self.cofactors.iter().zip(area) {
                ni.add_mul(a, &col[i]);
            }
        }
        let mut dx = Expansion::default();
        let mut dy = Expansion::default();
        dx.add_scaled(&n[0], self.step);
        dy.add_scaled(&n[1], -self.step);
        let gradient = [dx.value(), dy.value(), n[2].value()];
        let origin = self.origin(view, gradient);
        let [u, v] = std::array::from_fn(|i| f64::from(origin[i]) - self.center[i]);
        let eye = if self.perspective {
            [0.; 3]
        } else {
            [u * self.step, -v * self.step, 0.]
        };
        // Evaluate the constant independently near the ray origin.
        let cost = view.map(|p| {
            let [x, y, z] = super::sub(p, eye);
            x.abs() + y.abs() + z.abs()
        });
        let mut near = 0;
        for i in 1..3 {
            if cost[i] < cost[near] || (cost[i] == cost[near] && points[i] < points[near]) {
                near = i;
            }
        }

        // In view coordinates n·(x,y,-d) = -k. Evaluate -n·P on the
        // original vertex, including all residuals of the view transform.
        let mut k = Expansion::default();
        for (i, ni) in n.iter().enumerate() {
            let mut neg_p = self.neg_translation[i].clone();
            for (col, x) in self.linear.cols.iter().zip(points[near]) {
                neg_p.add_product(-col[i], f64::from(x));
            }
            k.add_mul(ni, &neg_p);
        }
        let nz = gradient[2].abs();
        let slope = [n[0].magnitude(), n[1].magnitude()];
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
            error: [0.; 2],
        };
        let mut residual = [0.; 4];
        for (i, mut t) in [dx, dy, den, k].into_iter().enumerate() {
            (plane.high[i], plane.low[i]) = t.split(scale)?;
            residual[i] = upper(t.magnitude(), scale);
            if [plane.high[i], plane.low[i]]
                .iter()
                .any(|x| x.is_subnormal())
            {
                residual[i] = f64::INFINITY;
            }
        }
        // The entire viewport bounds hardware coverage even when a
        // clipped or subpixel edge lies outside the f64 polygon. Split
        // errors use local offsets. The ray step error uses the distance
        // to the optical axis (translation and gradient combined).
        let mut spread = 0.;
        for i in 0..2 {
            let half = self.center[i];
            let max_offset = (half - 0.5) + (f64::from(origin[i]) - half).abs();
            let projection = upper(product(slope[i], self.step_error), scale);
            spread = plus(
                spread,
                plus(product(residual[i], max_offset), product(projection, half)),
            );
        }
        plane.error = [residual[3], residual[2]];
        let side = usize::from(self.perspective);
        plane.error[side] = plus(plane.error[side], spread);
        Some(plane)
    }
}

// Outward bounds on nonnegative quantities, preserving exact zeros.
fn product(a: f64, b: f64) -> f64 {
    if a == 0. || b == 0. {
        0.
    } else {
        (a * b).next_up()
    }
}
fn plus(a: f64, b: f64) -> f64 {
    if a == 0. && b == 0. {
        0.
    } else {
        (a + b).next_up()
    }
}
fn upper(x: f64, scale: f64) -> f64 {
    if x == 0. { 0. } else { (x / scale).next_up() }
}

impl Plane {
    pub(super) fn uncertain() -> Self {
        Self {
            high: [0.; 4],
            low: [0.; 4],
            origin: [0.5; 2],
            error: [f64::INFINITY; 2],
        }
    }

    pub(super) fn needs_check(&self, perspective: bool) -> bool {
        if self.error == [0.; 2] {
            return false;
        }
        // A nonpositive constant divisor (or perspective numerator)
        // cannot contribute. Account for both the pack and the residual.
        let fixed = usize::from(!perspective);
        let constant = |i: usize| f64::from(self.high[i]) + f64::from(self.low[i]);
        if (constant(3 - fixed).next_up() + self.error[fixed]).next_up() <= 0.
            || (self.error[fixed] == 0. && self.high[3 - fixed] == 0. && self.low[3 - fixed] == 0.)
        {
            return false;
        }
        // When both packed gradients vanish, this single interval already
        // encloses every ray. A rounded estimate only proposes the bin.
        if self.high[..2] == [0.; 2] && self.low[..2] == [0.; 2] {
            let bits = ((constant(3) / constant(2)) as f32).to_bits();
            if self.certified(0, 0, perspective, bits) {
                return false;
            }
        }
        true
    }

    pub(super) fn certified(&self, x: u32, y: u32, perspective: bool, bits: u32) -> bool {
        // Re-evaluate the packed terms in intervals, including the CPU
        // filter's own rounding. Division is monotone only on this branch.
        let mut lo = self.error.map(|e| -e);
        let mut hi = self.error;
        let offsets = [
            f64::from(x) + 0.5 - f64::from(self.origin[0]),
            f64::from(y) + 0.5 - f64::from(self.origin[1]),
        ];
        for t in [self.high, self.low] {
            for i in 0..2 {
                lo[i] = (lo[i] + f64::from(t[3 - i])).next_down();
                hi[i] = (hi[i] + f64::from(t[3 - i])).next_up();
            }
            let j = usize::from(perspective);
            for i in 0..2 {
                let k = if perspective { -offsets[i] } else { offsets[i] };
                lo[j] = f64::from(t[i]).mul_add(k, lo[j]).next_down();
                hi[j] = f64::from(t[i]).mul_add(k, hi[j]).next_up();
            }
        }
        if !(lo[0] > 0. && lo[1] > 0. && hi[0].is_finite() && hi[1].is_finite()) {
            return false;
        }
        let lower = (lo[0] / hi[1]).next_down();
        let upper = (hi[0] / lo[1]).next_up();
        // Test the actual rounding cell, including its parity at ties.
        (lower as f32).to_bits() == bits && (upper as f32).to_bits() == bits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_never_accepts_a_neighbor_or_an_unknown_divisor() -> Result<(), String> {
        use crate::mesh::exact::Intersection;
        let mut safe = 0;
        let mut uncertain = 0;
        for perspective in [false, true] {
            for shift in [[0.; 3], [0.125, 0., -0.25], [f64::from_bits(1), 0., 0.]] {
                let camera = Camera {
                    width: 129,
                    height: 97,
                    near_m: 1.,
                    far_m: 17.,
                    projection: if perspective {
                        Projection::Perspective {
                            fov_y_radians: 0.71,
                        }
                    } else {
                        Projection::Orthographic { height_m: 5.3 }
                    },
                    world_to_view: energon_domain::Mat4::from_linear_translation(
                        Mat3::IDENTITY,
                        [0., 0., -8.],
                    ),
                };
                let rays = Rays::new(camera, shift).map_err(|e| format!("{e:?}"))?;
                let a = 0.7301;
                for z in [-2_f32.powi(-50), 0., 2_f32.powi(-50), 0.13] {
                    let points = [
                        [-a, -0.45, z],
                        [a, -0.9, -2_f32.powi(-20)],
                        [a, 0.9, -2_f32.powi(-20)],
                    ];
                    let view = points.map(|p| {
                        crate::camera::view_center(&camera.world_to_view, p.map(f64::from), shift)
                    });
                    let packed = rays
                        .plane(&area_vector(points), points, view)
                        .ok_or("pack")?;
                    let exact = Intersection::new(points, camera, shift);
                    for x in [0, 1, 63, 64, 65, 127, 128] {
                        for y in [0, 48, 96] {
                            let bits = exact.depth(x, y);
                            assert!(bits > 0);
                            assert!(!packed.certified(x, y, perspective, bits - 1));
                            assert!(!packed.certified(x, y, perspective, bits + 1));
                            if packed.certified(x, y, perspective, bits) {
                                safe += 1;
                            } else {
                                assert!(packed.needs_check(perspective));
                                uncertain += 1;
                            }
                        }
                    }
                }
            }
        }
        assert!(safe > 0 && uncertain > 0);
        let p = Plane {
            high: [1., 0., 1., 8.],
            low: [0.; 4],
            origin: [0.5; 2],
            error: [0., f64::EPSILON],
        };
        assert!(!p.certified(1, 0, true, 0));
        Ok(())
    }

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
            let [mut nx, _, mut nz] = area_vector(points);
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
