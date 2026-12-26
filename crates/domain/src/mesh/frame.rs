//! Shared compensated frame arithmetic for Mesh PLY and OBJ.
use super::MeshSource;
use crate::{Mat3, SourceTransform};

// A * (p - q) + t - shift. Keep the low parts of both products and sums:
// cancellation can expose them even for two non-anchor vertices. Each row
// has at most 6 products (two terms each) and 2 translations.
pub(crate) fn affine_difference(
    linear: Mat3,
    p: [f64; 3],
    q: [f64; 3],
    t: [f64; 3],
    shift: [f64; 3],
) -> [f64; 3] {
    std::array::from_fn(|i| {
        let mut parts = [0_f64; 14];
        let mut len = 0;
        let mut add = |mut x: f64| {
            if x == 0. {
                return;
            }
            let mut kept = 0;
            for j in 0..len {
                let mut y = parts[j];
                // FastTwoSum requires the larger magnitude first. Keep
                // nonzero residuals in order of increasing magnitude.
                if x.abs() < y.abs() {
                    std::mem::swap(&mut x, &mut y);
                }
                let sum = x + y;
                let low = y - (sum - x);
                if low != 0. {
                    parts[kept] = low;
                    kept += 1;
                }
                x = sum;
            }
            parts[kept] = x;
            len = kept + 1;
        };
        add(t[i]);
        add(-shift[i]);
        for (j, a) in linear.row(i).into_iter().enumerate() {
            if a != 0. && p[j] != q[j] {
                for value in [p[j], -q[j]] {
                    let product = a * value;
                    add(product);
                    add(a.mul_add(value, -product));
                }
            }
        }
        parts[..len].iter().sum()
    })
}

pub(crate) fn shifted_anchor(tx: &SourceTransform, p: [f64; 3]) -> [f64; 3] {
    affine_difference(
        tx.linear(),
        p,
        [0.; 3],
        tx.source_to_canonical().translation(),
        tx.origin_shift(),
    )
}

pub(crate) fn relative(source: &MeshSource, xyz: [f64; 3]) -> [f64; 3] {
    affine_difference(
        source.transform.linear(),
        xyz,
        source.anchor_source,
        [0.; 3],
        [0.; 3],
    )
}

pub(crate) fn project(point: [f64; 3], offset: [f64; 3]) -> [f32; 3] {
    std::array::from_fn(|i| (point[i] + offset[i]) as f32)
}

// Bound the error of the actual editable positions, not just the lossless
// source copies. Measure the box before translation so a bad shift cannot
// collapse both the mesh and the reference extent.
pub(crate) struct Precision {
    low: [f64; 3],
    high: [f64; 3],
    max_error: f64,
}

pub(crate) fn length([x, y, z]: [f64; 3]) -> f64 {
    x.hypot(y).hypot(z)
}

impl Precision {
    pub(crate) fn new() -> Self {
        Self {
            low: [f64::INFINITY; 3],
            high: [f64::NEG_INFINITY; 3],
            max_error: 0.,
        }
    }

    pub(crate) fn observe(&mut self, point: [f64; 3], offset: [f64; 3], stored: [f32; 3]) {
        self.observe_with_error(point, offset, stored, [0.; 3]);
    }

    // The true extrema can each be closer to the center than the parsed
    // coordinates. Bound the diagonal from below and the point error from
    // above so rounding cannot inflate its own tolerance.
    pub(crate) fn observe_with_error(
        &mut self,
        point: [f64; 3],
        offset: [f64; 3],
        stored: [f32; 3],
        uncertainty: [f64; 3],
    ) -> bool {
        let error = std::array::from_fn(|i| {
            self.low[i] = self.low[i].min(point[i] + uncertainty[i]);
            self.high[i] = self.high[i].max(point[i] - uncertainty[i]);
            ((f64::from(stored[i]) - offset[i]) - point[i]).abs() + uncertainty[i]
        });
        let distance = length(error);
        if !distance.is_finite() || distance > self.max_error {
            self.max_error = if distance.is_finite() {
                distance
            } else {
                f64::INFINITY
            };
            true
        } else {
            false
        }
    }

    pub(crate) fn checked_diagonal(&self) -> Option<f64> {
        let diagonal = length(std::array::from_fn(|i| {
            (self.high[i] - self.low[i]).max(0.)
        }));
        (diagonal.is_finite() && self.max_error <= 1e-6 * diagonal).then_some(diagonal)
    }
}
