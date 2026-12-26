//! Exact, single-view DC diagnostics over one pinned CPU revision.
//! See GAUSSIAN.md for the pixel, budget and replay contracts.
mod compute;
#[cfg(test)]
mod tests;
mod tiles;

use crate::{Camera, Failure, Headless, Readback, camera::CameraUniform};
use energon_core::{selection::Members, transaction::Root};
use energon_domain::{
    Gaussians, Mat3, Mesh, Object, QuaternionWxyz, Scene, SceneSnapshot, linear_base_color_from_dc,
    selection::{Binding, Domain, FrozenSelection, SelectionError, SelectionIndex},
    sigmoid,
};
use std::{
    str::FromStr,
    time::{Duration, Instant},
};

pub(crate) use compute::Pipelines;

pub const SELECTED_LINEAR: [f32; 3] = [1., 0., 0.];
pub const UNSELECTED_LINEAR: [f32; 3] = [0.25; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GaussianMode {
    Color,
    Selection,
    Heatmap,
}

impl FromStr for GaussianMode {
    type Err = Failure;
    fn from_str(value: &str) -> Result<Self, Failure> {
        match value {
            "color" => Ok(Self::Color),
            "selection" => Ok(Self::Selection),
            "heatmap" => Ok(Self::Heatmap),
            _ => Err(Failure::InvalidMode(value.into())),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Property {
    Opacity,
    ScaleMaxM,
    Anisotropy,
}

/// Linear normalization, clamped to the endpoints. Never fit to the viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Heatmap {
    pub property: Property,
    pub range: [f32; 2],
}

impl Heatmap {
    /// Five linear RGB stops at 0, 0.25, 0.5, 0.75 and 1.
    pub const PALETTE: [[f32; 3]; 5] = [
        [0.06, 0., 0.09],
        [0.04, 0.08, 0.26],
        [0.015, 0.28, 0.26],
        [0.12, 0.6, 0.13],
        [0.985, 0.8, 0.02],
    ];

    fn color(self, opacity: f64, scale: [f32; 3]) -> [f32; 3] {
        let max = scale.into_iter().fold(0., f32::max) as f64;
        let value = match self.property {
            Property::Opacity => opacity,
            Property::ScaleMaxM => max,
            Property::Anisotropy => {
                max / f64::from(scale.into_iter().fold(f32::INFINITY, f32::min))
            }
        };
        let [lo, hi] = self.range.map(f64::from);
        let t = (4. * (value - lo) / (hi - lo)).clamp(0., 4.) as f32;
        let i = (t as usize).min(3);
        let f = t - i as f32;
        std::array::from_fn(|k| Self::PALETTE[i][k] * (1. - f) + Self::PALETTE[i + 1][k] * f)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GaussianRequest<'a> {
    pub revision: u64,
    pub object: &'a str,
    /// World-space camera. The bound Gaussians supply the local-to-world offset.
    /// Imports with an unresolved source frame fail with InvalidGaussian.
    pub camera: Camera,
    pub mode: GaussianMode,
    /// Required only in selection mode. World-space, bound to this object.
    pub selection: Option<&'a FrozenSelection>,
    /// Required only in heatmap mode.
    pub heatmap: Option<Heatmap>,
    /// Bytes sent to the device, including uniforms, tile directory and references.
    pub upload_budget: u64,
    pub max_tile_references: u32,
}

#[derive(Debug)]
pub struct GaussianFrame {
    pub revision: u64,
    pub binding: Binding,
    /// World-space offset read from the object at this revision.
    pub origin_m: [f64; 3],
    pub camera: Camera,
    pub mode: GaussianMode,
    pub heatmap: Option<Heatmap>,
    pub source_sh_degree: u8,
    pub rendered_sh_degree: Option<u8>,
    pub exposure_ev: f32,
    pub backend: wgpu::Backend,
    pub active_rows: u32,
    pub projected_rows: u32,
    pub tile_references: u32,
    pub upload_bytes: u64,
    pub elapsed: Duration,
    pub pixels: Readback,
    /// Opacity-weighted expected positive view distance. Zero for uncovered pixels.
    pub expected_depth_m: Vec<f32>,
    /// In selection mode only, the independent A3 mask (one byte per pixel).
    pub selection_mask: Option<Vec<u8>>,
}

impl Headless {
    pub fn render_gaussians(
        &mut self,
        snapshot: &SceneSnapshot,
        request: GaussianRequest<'_>,
    ) -> Result<GaussianFrame, Failure> {
        let scene = snapshot
            .read_at(request.revision)
            .ok_or(Failure::StaleRev)?;
        self.gaussian_scene(scene, None, request)
    }

    pub fn render_gaussians_root(
        &mut self,
        root: &Root<Mesh, Gaussians>,
        request: GaussianRequest<'_>,
    ) -> Result<GaussianFrame, Failure> {
        if root.state().rev() != request.revision {
            return Err(Failure::StaleRev);
        }
        self.gaussian_scene(root.state().objects(), Some(root), request)
    }

    fn gaussian_scene(
        &self,
        scene: &Scene,
        root: Option<&Root<Mesh, Gaussians>>,
        request: GaussianRequest<'_>,
    ) -> Result<GaussianFrame, Failure> {
        let start = Instant::now();
        self.check()?;
        let id = scene
            .resolve(request.object)
            .map_err(|_| Failure::InvalidGaussian("unknown object".into()))?;
        let Ok(Object::Gaussians(g)) = scene.get(id) else {
            return Err(Failure::InvalidGaussian(
                "expected a Gaussian object".into(),
            ));
        };
        let origin_m = g
            .origin_shift()
            .ok_or_else(|| Failure::InvalidGaussian("unresolved Gaussian source frame".into()))?;
        let index = match root {
            Some(root) => SelectionIndex::at(root, id, Domain::Gaussian),
            None => SelectionIndex::new(scene, id, Domain::Gaussian),
        }
        .map_err(Failure::Selection)?;
        let members = request.validate(&index)?;
        let uniform = request.camera.uniform(origin_m)?;
        let count = g.active_count();
        if count == 0 {
            return Err(Failure::InvalidGaussian("no active rows".into()));
        }
        let plan = compute::Plan::new(request, count, &self.device.limits())?;
        let rows = prepare(g, count, request.camera, &uniform, members, request.heatmap)?;
        let result = plan.run(self, request, uniform, rows)?;
        self.check()?;
        Ok(GaussianFrame {
            revision: request.revision,
            binding: index.binding(),
            origin_m,
            camera: request.camera,
            mode: request.mode,
            heatmap: request.heatmap,
            source_sh_degree: g.sh_degree(),
            rendered_sh_degree: (request.mode == GaussianMode::Color).then_some(0),
            exposure_ev: 0.,
            backend: self.backend,
            active_rows: count as u32,
            projected_rows: result.projected,
            tile_references: result.references,
            upload_bytes: result.upload_bytes,
            elapsed: start.elapsed(),
            pixels: result.pixels,
            expected_depth_m: result.expected,
            selection_mask: result.mask,
        })
    }
}

impl<'a> GaussianRequest<'a> {
    fn validate(self, index: &SelectionIndex<'_>) -> Result<Option<&'a Members>, Failure> {
        if (self.mode == GaussianMode::Heatmap) != self.heatmap.is_some() {
            return Err(Failure::InvalidHeatmap);
        }
        if let Some(Heatmap {
            range: [lo, hi], ..
        }) = self.heatmap
            && !(lo.is_finite() && hi.is_finite() && lo < hi)
        {
            return Err(Failure::InvalidHeatmap);
        }
        match (self.mode, self.selection) {
            (GaussianMode::Selection, Some(selection)) => {
                let members = index.validate(selection).map_err(Failure::Selection)?;
                if members.is_empty() {
                    return Err(Failure::Selection(SelectionError::EmptySelection));
                }
                Ok(Some(members))
            }
            (GaussianMode::Selection, None) | (_, Some(_)) => Err(Failure::InvalidMode(
                "selection requires exactly one frozen Gaussian selection".into(),
            )),
            (_, None) => Ok(None),
        }
    }
}

fn reserve<T>(n: usize) -> Result<Vec<T>, Failure> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(n)
        .map_err(|_| Failure::ResourceLimit)?;
    Ok(values)
}

type Splat = [[f32; 4]; 4];

// Evaluate the three linear rows of (clip X, clip Y, distance) * R * S
// before narrowing to f32. For an axis swap, 1 - 2*y*y can leave a small
// residue even in f64. Differences of equal squares give exact zeros.
fn axes(view: &Mat3, projection: [f64; 3], q: QuaternionWxyz, scale: [f32; 3]) -> [[f32; 3]; 3] {
    let [w, x, y, z] = q.as_array().map(|v| v * v);
    let mut rotation = q.to_rotation_matrix();
    rotation.cols[0][0] = (w - y) + (x - z);
    rotation.cols[1][1] = (w - x) + (y - z);
    rotation.cols[2][2] = (w - x) + (z - y);
    let basis = view.mul_mat(&rotation);
    std::array::from_fn(|i| {
        std::array::from_fn(|j| (basis.cols[j][i] * projection[i] * f64::from(scale[j])) as f32)
    })
}

fn prepare(
    g: &Gaussians,
    count: usize,
    camera: Camera,
    uniform: &CameraUniform,
    members: Option<&Members>,
    heat: Option<Heatmap>,
) -> Result<Vec<Splat>, Failure> {
    let view = camera.world_to_view.linear();
    let projection = camera.view_to_clip()?;
    let factors = [projection.cols[0][0], projection.cols[1][1], -1.];
    let scale_limit = max_safe_scale(uniform);
    if scale_limit <= 1. {
        return Err(Failure::InvalidGaussian(
            "projection exceeds safe f32 range".into(),
        ));
    }
    let mut selected = reserve(if members.is_some() {
        g.columns().opacity_logits.len().div_ceil(32)
    } else {
        0
    })?;
    if let Some(ids) = members {
        selected.resize(g.columns().opacity_logits.len().div_ceil(32), 0u32);
        for row in ids.iter() {
            selected[row as usize / 32] |= 1 << (row % 32);
        }
    }
    let mut rows = reserve(count)?;
    for row in g.active().iter() {
        let invalid = |field: &str| Failure::InvalidGaussian(format!("row {row}: invalid {field}"));
        let p = g.center(row).map_err(|_| invalid("center"))?;
        let scale = g
            .log_scale(row)
            .map_err(|_| invalid("scale"))?
            .map(|x| f64::from(x).exp() as f32);
        if !scale.iter().all(|s| s.is_normal() && *s > 0.) {
            return Err(invalid("scale"));
        }
        let q = g.rotation_wxyz(row).map_err(|_| invalid("rotation"))?;
        let rotation =
            QuaternionWxyz::from_raw(q.map(f64::from)).map_err(|_| invalid("rotation"))?;
        let logit = g.opacity_logit(row).map_err(|_| invalid("opacity"))?;
        let alpha = sigmoid(logit.into()).map_err(|_| invalid("opacity"))?;
        let dc = g.sh_dc(row).map_err(|_| invalid("DC"))?;
        let base = linear_base_color_from_dc(dc.map(f64::from)).map_err(|_| invalid("DC"))?;
        if !safe_center(uniform, p) || scale.into_iter().any(|s| f64::from(s) >= scale_limit) {
            return Err(invalid("projection"));
        }
        let is_selected = members.is_some() && selected[row as usize / 32] & (1 << (row % 32)) != 0;
        let rgb = if members.is_some() {
            if is_selected {
                SELECTED_LINEAR
            } else {
                UNSELECTED_LINEAR
            }
        } else if let Some(map) = heat {
            map.color(alpha, scale)
        } else {
            base.map(|c| c.clamp(0., 1.) as f32)
        };
        let [x, y, d] = axes(&view, factors, rotation, scale);
        // Alpha is nonnegative. Its sign bit carries membership without
        // reducing color precision or increasing the 64-byte row budget.
        let alpha = if is_selected { -alpha } else { alpha } as f32;
        rows.push([
            [p[0], p[1], p[2], alpha],
            [x[0], x[1], x[2], rgb[0]],
            [y[0], y[1], y[2], rgb[1]],
            [d[0], d[1], d[2], rgb[2]],
        ]);
    }
    Ok(rows)
}

fn safe_center(camera: &CameraUniform, p: [f32; 3]) -> bool {
    let dot_bound =
        |[x, y, z, w]: [f32; 4]| w.abs() + (x * p[0]).abs() + (y * p[1]).abs() + (z * p[2]).abs();
    camera[..3]
        .iter()
        .copied()
        .all(|v| dot_bound(v) < f32::MAX / 2.)
}

// Bound both the uploaded basis and its products before and after
// perspective division. WGSL checks |NDC| <= 1e12 before forming J.
fn max_safe_scale(camera: &CameraUniform) -> f64 {
    let [near, _, _, perspective] = camera[3];
    let w_min = if perspective == 0. { 1. } else { near as f64 };
    let gradient = camera[..2]
        .iter()
        .flat_map(|v| &v[..3])
        .map(|x| f64::from(x.abs()))
        .fold(1., f64::max)
        + 1e12 * perspective as f64;
    // Device dimensions are at most 16 bits. Reserve headroom for rotation.
    f64::from(f32::MAX) / (gradient * 16.) * (w_min / 65536.).min(1.)
}
