//! Exact, single-view DC diagnostics over one pinned CPU revision.
//! See GAUSSIAN.md for the pixel, budget and replay contracts.
mod compute;
mod hybrid;
#[cfg(all(test, target_vendor = "apple"))]
mod sh_rotation;
pub use hybrid::{HybridFrame, HybridRequest, HybridUploadBreakdown};
#[cfg(test)]
mod tests;
mod tiles;

use crate::{
    Camera, Failure, Headless, Readback,
    camera::{CameraUniform, view_center},
};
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

pub(crate) struct Composite {
    pub rgba: Vec<u8>,
    /// One-based active-row indices. Zero means no visible selection.
    pub hits: Vec<u32>,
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
        self.gaussian_scene(scene, None, request, None, false)
            .map(|v| v.0)
    }

    pub fn render_gaussians_root(
        &mut self,
        root: &Root<Mesh, Gaussians>,
        request: GaussianRequest<'_>,
    ) -> Result<GaussianFrame, Failure> {
        if root.state().rev() != request.revision {
            return Err(Failure::StaleRev);
        }
        self.gaussian_scene(root.state().objects(), Some(root), request, None, false)
            .map(|v| v.0)
    }

    pub(crate) fn layered(
        &self,
        root: &Root<Mesh, Gaussians>,
        mut request: GaussianRequest<'_>,
        mesh: &crate::MeshFrame,
    ) -> Result<(GaussianFrame, Composite), Failure> {
        if root.state().rev() != request.revision || mesh.revision != request.revision {
            return Err(Failure::StaleRev);
        }
        if mesh.camera != request.camera {
            return Err(Failure::InvalidCamera("layers must share a camera"));
        }
        // Reserve the G2 color/depth transfer before counting tile references.
        request.upload_budget = request
            .upload_budget
            .checked_sub(12 * mesh.pixels.depth.len() as u64)
            .ok_or(Failure::ResourceLimit)?;
        let (layer, mixed) = self.gaussian_scene(
            root.state().objects(),
            Some(root),
            request,
            Some(&mesh.pixels),
            false,
        )?;
        Ok((layer, mixed.ok_or(Failure::Readback)?))
    }

    /// G04 uses the same G3 projection, sort and blend as the preview, with
    /// directional SH radiance in place of the preview's DC approximation.
    pub(crate) fn render_quality(
        &self,
        scene: &Scene,
        camera: Camera,
    ) -> Result<GaussianFrame, Failure> {
        let request = GaussianRequest {
            revision: 1,
            object: "g1",
            camera,
            mode: GaussianMode::Color,
            selection: None,
            heatmap: None,
            upload_budget: 256 * 1024 * 1024,
            max_tile_references: 32_000_000,
        };
        self.gaussian_scene(scene, None, request, None, true)
            .map(|v| v.0)
    }

    fn gaussian_scene(
        &self,
        scene: &Scene,
        root: Option<&Root<Mesh, Gaussians>>,
        request: GaussianRequest<'_>,
        mesh: Option<&Readback>,
        full_sh: bool,
    ) -> Result<(GaussianFrame, Option<Composite>), Failure> {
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
        // The input rows are already camera-relative. Only the projection
        // belongs in the f32 uniform, never the world translation or anchor.
        let uniform = request.camera.projection_uniform()?;
        let count = g.active_count()?;
        if count == 0 {
            return Err(Failure::InvalidGaussian("no active rows".into()));
        }
        let plan = compute::Plan::new(request, count, &self.device.limits())?;
        let mut rows = prepare(g, count, request.camera, &uniform, members, request.heatmap)?;
        if full_sh {
            if !matches!(
                request.camera.projection,
                crate::Projection::Orthographic { .. }
            ) {
                return Err(Failure::InvalidCamera("G04 requires orthographic rays"));
            }
            shade(g, request.camera, &mut rows)?;
        }
        let result = plan.run(self, request, uniform, rows, mesh)?;
        self.check()?;
        Ok((
            GaussianFrame {
                revision: request.revision,
                binding: index.binding(),
                origin_m,
                camera: request.camera,
                mode: request.mode,
                heatmap: request.heatmap,
                source_sh_degree: g.sh_degree(),
                rendered_sh_degree: (request.mode == GaussianMode::Color).then_some(if full_sh {
                    g.sh_degree()
                } else {
                    0
                }),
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
            },
            result.composite,
        ))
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

// Rows of the screen Jacobian before the final viewport and 1/w factors.
// In perspective, d = -z, so the numerator for x is dx + (x/d) dz.
// Complete that cancellation before multiplying by a potentially long axis.
fn axes(
    view: &Mat3,
    factors: [f64; 2],
    ray: [f64; 2],
    q: QuaternionWxyz,
    scale: [f32; 3],
) -> [[f32; 3]; 2] {
    // Differences of equal squares give exact zeros for axis swaps.
    let [w, x, y, z] = q.as_array().map(|v| v * v);
    let mut rotation = q.to_rotation_matrix();
    rotation.cols[0][0] = (w - y) + (x - z);
    rotation.cols[1][1] = (w - x) + (y - z);
    rotation.cols[2][2] = (w - x) + (z - y);
    let basis = view.mul_mat(&rotation);
    std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            let v = basis.cols[j];
            ((v[i] + ray[i] * v[2]) * factors[i] * f64::from(scale[j])) as f32
        })
    })
}

// Resolve the column pages once per page, not once per active scalar.
// Gaussians validates equal column lengths at construction.
fn next_page<const N: usize, I: Iterator<Item = Result<Vec<f32>, energon_core::StorageError>>>(
    columns: &mut [I; N],
    len: usize,
) -> Result<[Vec<f32>; N], Failure> {
    let mut page = std::array::from_fn(|_| Vec::new());
    for (out, c) in page.iter_mut().zip(columns) {
        *out = c.next().ok_or(energon_core::StorageError::OutOfBounds)??;
    }
    if page.iter().any(|c| c.len() != len) {
        return Err(Failure::InvalidGaussian(
            "unaligned attribute columns".into(),
        ));
    }
    Ok(page)
}

pub(crate) fn prepare(
    g: &Gaussians,
    count: usize,
    camera: Camera,
    uniform: &CameraUniform,
    members: Option<&Members>,
    heat: Option<Heatmap>,
) -> Result<Vec<Splat>, Failure> {
    let view = camera.world_to_view.linear();
    let projection = camera.view_to_clip()?;
    let factors = [projection.cols[0][0], projection.cols[1][1]];
    let [near, far, _, perspective] = uniform[3];
    let perspective = perspective != 0.;
    // Bound the final GPU multiply by half the viewport divided by w.
    // A device dimension fits in 16 bits.
    let min_w = if perspective { near } else { 1. };
    let basis_limit = f32::MAX * (min_w / 65536.).min(1.);
    if basis_limit <= 1. {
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
    let mut rows = reserve::<Splat>(count)?;
    let columns = g.columns();
    let mut previous = None;
    let mut logs = columns.log_scales.each_ref().map(|c| c.chunks());
    let mut rotations = columns.rotations_wxyz.each_ref().map(|c| c.chunks());
    let mut colors = columns.sh_dc.each_ref().map(|c| c.chunks());
    for (page, logits) in columns.opacity_logits.chunks().enumerate() {
        let logits = logits?;
        let logs = next_page(&mut logs, logits.len())?;
        let rotations = next_page(&mut rotations, logits.len())?;
        let colors = next_page(&mut colors, logits.len())?;
        for row in g.active().iter_page(page)? {
            let invalid =
                |field: &str| Failure::InvalidGaussian(format!("row {row}: invalid {field}"));
            let (point, shift) = g.world_parts(row)?;
            let center = view_center(&camera.world_to_view, point, shift);
            let p = center.map(|v| v as f32);
            if !p.into_iter().all(f32::is_finite)
                || !(p[0] * uniform[0][0]).is_finite()
                || !(p[1] * uniform[1][1]).is_finite()
            {
                return Err(invalid("center"));
            }
            let i = row as usize % energon_core::PAGE_LEN;
            let logs = std::array::from_fn(|axis| logs[axis][i]);
            let q = std::array::from_fn(|axis| rotations[axis][i]);
            let logit = logits[i];
            let dc = std::array::from_fn(|axis| colors[axis][i]);
            let is_selected =
                members.is_some() && selected[row as usize / 32] & (1 << (row % 32)) != 0;

            // In orthographic views the basis is independent of the center.
            // Reuse only consecutive, fully validated, identical attributes.
            if !perspective {
                let key = (logs, q, logit, dc, is_selected);
                if previous == Some(key) {
                    let mut splat = rows[rows.len() - 1];
                    splat[0][..3].copy_from_slice(&p);
                    rows.push(splat);
                    continue;
                }
                previous = Some(key);
            }
            let scale = logs.map(|x| f64::from(x).exp() as f32);
            if !scale.iter().all(|s| s.is_normal() && *s > 0.) {
                return Err(invalid("scale"));
            }
            let rotation =
                QuaternionWxyz::from_raw(q.map(f64::from)).map_err(|_| invalid("rotation"))?;
            let alpha = sigmoid(logit.into()).map_err(|_| invalid("opacity"))?;
            let base = linear_base_color_from_dc(dc.map(f64::from)).map_err(|_| invalid("DC"))?;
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
            // Project clips to [near, far) before using the basis. Avoid dividing
            // by zero for clipped rows while still validating all their attributes.
            let ray = if perspective && (near..far).contains(&-p[2]) {
                [center[0] / -center[2], center[1] / -center[2]]
            } else {
                [0.; 2]
            };
            let [x, y] = axes(&view, factors, ray, rotation, scale);
            if !x.into_iter().chain(y).all(|v| v.abs() < basis_limit) {
                return Err(invalid("projection"));
            }
            rows.push([
                [p[0], p[1], p[2], alpha as f32],
                [x[0], x[1], x[2], 0.],
                [y[0], y[1], y[2], 0.],
                [rgb[0], rgb[1], rgb[2], u8::from(is_selected) as f32],
            ]);
        }
    }
    Ok(rows)
}

// Orthographic rays have a single world-space camera-to-center direction.
// Re-read unclamped DC and all planar coefficients, including higher bands
// that differ between otherwise identical consecutive preparation keys.
fn shade(g: &Gaussians, camera: Camera, rows: &mut [Splat]) -> Result<(), Failure> {
    let direction = camera.world_to_view.linear().cols.map(|c| -c[2]);
    let parallel = energon_domain::eval_sh_basis(direction)
        .map_err(|_| Failure::InvalidCamera("invalid viewing direction"))?;
    let columns = g.columns();
    let stride = columns.sh_rest.len() / 3;
    let mut output = rows.iter_mut();
    let mut planes = columns
        .sh_dc
        .iter()
        .chain(&columns.sh_rest)
        .map(|c| c.chunks())
        .collect::<Vec<_>>();
    for page in 0..columns.opacity_logits.chunks().len() {
        let data = planes
            .iter_mut()
            .map(|c| c.next().ok_or(energon_core::StorageError::OutOfBounds)?)
            .collect::<Result<Vec<_>, _>>()?;
        for row in g.active().iter_page(page)? {
            let i = row as usize % energon_core::PAGE_LEN;
            let splat = output.next().ok_or(Failure::Readback)?;
            let basis = if matches!(camera.projection, crate::Projection::Perspective { .. }) {
                let [x, y, z, _] = splat[0].map(f64::from);
                if !((camera.near_m as f32)..(camera.far_m as f32)).contains(&(-splat[0][2])) {
                    continue;
                }
                let inv = 1. / x.hypot(y).hypot(z);
                let ray = camera
                    .world_to_view
                    .linear()
                    .cols
                    .map(|c| (c[0] * x + c[1] * y + c[2] * z) * inv);
                energon_domain::eval_sh_basis(ray)
                    .map_err(|_| Failure::InvalidCamera("invalid viewing ray"))?
            } else {
                parallel
            };
            for channel in 0..3 {
                let mut raw = f64::from(data[channel][i]) * basis[0];
                let start = 3 + channel * stride;
                for (coeff, weight) in data[start..start + stride].iter().zip(&basis[1..]) {
                    raw += f64::from(coeff[i]) * weight;
                }
                if !raw.is_finite() {
                    return Err(Failure::InvalidGaussian(format!("row {row}: invalid SH")));
                }
                splat[3][channel] = (0.5 + raw).clamp(0., 1.) as f32;
            }
        }
    }
    if output.next().is_some() {
        return Err(Failure::Readback);
    }
    Ok(())
}
