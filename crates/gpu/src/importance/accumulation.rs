//! Replay the G3 projected splats in a deterministic CPU reduction.
//! Visit splats in depth order, keeping one opacity accumulator per pixel.
//! This avoids allocating a reference for every splat/pixel overlap.
use super::{Camera, GaussianImportance, ImportanceError, invalid_row};
use crate::gaussian;
use energon_domain::Gaussians;

#[derive(Clone, Copy, Default)]
struct Opacity {
    high: f32,
    carry: f32,
}

impl Opacity {
    fn transmittance(self) -> f32 {
        ((1. - self.high) - self.carry).max(0.)
    }

    // Same rounding boundary as add_term in gaussian.wgsl, including tiny alphas.
    fn add(&mut self, weight: f32) {
        let step = weight + self.carry;
        let rounded = f32::from_bits((self.high + step).to_bits() & !1);
        self.carry = step - (rounded - self.high).max(0.);
        self.high = self.high.max(rounded);
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn length(a: [f32; 3]) -> f32 {
    dot(a, a).sqrt()
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(super) fn accumulate(
    g: &Gaussians,
    camera: Camera,
    view: usize,
    values: &mut [GaussianImportance],
) -> Result<(), ImportanceError> {
    let uniform = camera
        .projection_uniform()
        .map_err(ImportanceError::Renderer)?;
    let splats = gaussian::prepare(g, values.len(), camera, &uniform, None, None)
        .map_err(ImportanceError::Renderer)?;
    let [near, far, _, perspective] = uniform[3];
    let mut order: Vec<_> = (0..splats.len())
        .filter(|&i| (near..far).contains(&-splats[i][0][2]))
        .collect();
    order.sort_unstable_by_key(|&i| ((-splats[i][0][2]).to_bits(), values[i].row));
    let width = camera.width as usize;
    let mut opacity = vec![Opacity::default(); width * camera.height as usize];
    let size = [camera.width as f32, camera.height as f32];
    for i in order {
        let [p, bx, by, _] = splats[i];
        let w = if perspective != 0. { -p[2] } else { 1. };
        let clip = [uniform[0][0] * p[0], uniform[1][1] * p[1]];
        let a = std::array::from_fn(|k| bx[k] * (0.5 * size[0] / w));
        let b = std::array::from_fn(|k| by[k] * (-0.5 * size[1] / w));
        if clip.iter().any(|c| c.abs() > 1e12 * w.min(1.))
            || a.iter().chain(&b).any(|v| v.abs() > 1e8)
        {
            return Err(invalid_row(values[i].row, "projection out of range"));
        }
        let center = [
            (1. + clip[0] / w) * (size[0] * 0.5),
            (1. - clip[1] / w) * (size[1] * 0.5),
        ];
        let sigma = [length(a), length(b)];
        let [x, y] = [0, 1].map(|k| {
            let lo = (center[k] - 3. * sigma[k]).max(0.);
            let hi = (center[k] + 3. * sigma[k]).min(size[k]);
            (hi - lo > 1e-3).then(|| lo.floor() as usize..hi.ceil() as usize)
        });
        let (Some(x), Some(y)) = (x, y) else { continue };
        let axis = a.map(|v| v / sigma[0]);
        let normal = length(cross(axis, b));
        if normal <= 1e-6 * sigma[1] {
            return Err(invalid_row(
                values[i].row,
                "degenerate projected covariance",
            ));
        }
        let inverse = [
            1. / sigma[0],
            -dot(axis, b) / sigma[0] / normal,
            1. / normal,
        ];
        let mut sum = 0.;
        for py in y {
            let dy = py as f32 + 0.5 - center[1];
            for px in x.clone() {
                let pixel = &mut opacity[py * width + px];
                let t = pixel.transmittance();
                if t < 1. / 255. {
                    continue;
                }
                let dx = px as f32 + 0.5 - center[0];
                let u = dx * inverse[0];
                let v = dx * inverse[1] + dy * inverse[2];
                let r2 = u * u + v * v;
                if r2 <= 9. {
                    let alpha = p[3] * (-0.5 * r2).exp();
                    let weight = t * alpha;
                    if weight > 0. {
                        pixel.add(weight);
                        sum += f64::from(weight);
                    }
                }
            }
        }
        values[i].per_view[view] = sum;
        values[i].score += sum;
    }
    Ok(())
}
