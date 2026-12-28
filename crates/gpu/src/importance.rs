//! Deterministic multi-view Gaussian contribution statistics and SPZ verification.
//!
//! The evaluator uses the same camera convention and front-to-back alpha compositing as
//! [`crate::gaussian`]. Statistical cameras are reduced in the explicit order stored in the
//! manifest. Holdout cameras are validated and rendered only by the PSNR verifier. They never
//! enter the importance reduction.

use crate::{Camera, Failure, Projection};
use energon_domain::{
    Gaussians, Mat3, Mat4, QuaternionWxyz, linear_base_color_from_dc, read_spz_bytes, sigmoid,
    write_spz_bytes,
};
use std::fmt::Write as _;

const MANIFEST_VERSION: u32 = 1;
const TILE_SIGMA: f64 = 3.0;
const STOP_TRANSMITTANCE: f64 = 1.0 / 255.0;
const MAX_PIXELS: u64 = 16_777_216;

#[derive(Clone, Debug, PartialEq)]
pub struct ImportanceView {
    pub id: String,
    pub camera: Camera,
}

impl ImportanceView {
    pub fn new(id: impl Into<String>, camera: Camera) -> Result<Self, ImportanceError> {
        let view = Self {
            id: id.into(),
            camera,
        };
        validate_view_id(&view.id)?;
        validate_camera(&view.camera, ImportanceSet::Statistical, 0)?;
        Ok(view)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportanceSet {
    Statistical,
    Holdout,
}

impl ImportanceSet {
    const fn name(self) -> &'static str {
        match self {
            Self::Statistical => "statistical",
            Self::Holdout => "holdout",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportanceCameraSet {
    /// Evaluation/train cameras. This list is the only input to importance accumulation.
    pub statistical: Vec<ImportanceView>,
    /// Reference cameras. They are validated and kept separate from the reduction input.
    pub holdout: Vec<ImportanceView>,
}

impl ImportanceCameraSet {
    pub fn new(
        statistical: Vec<ImportanceView>,
        holdout: Vec<ImportanceView>,
    ) -> Result<Self, ImportanceError> {
        let set = Self {
            statistical,
            holdout,
        };
        set.validate()?;
        Ok(set)
    }

    pub fn evaluation(&self) -> &[ImportanceView] {
        &self.statistical
    }

    pub fn train(&self) -> &[ImportanceView] {
        &self.statistical
    }

    pub fn holdout_views(&self) -> &[ImportanceView] {
        &self.holdout
    }

    pub fn validate(&self) -> Result<(), ImportanceError> {
        if self.statistical.is_empty() {
            return Err(ImportanceError::EmptyStatisticalSet);
        }
        let mut ids = Vec::with_capacity(self.statistical.len() + self.holdout.len());
        for (index, view) in self.statistical.iter().enumerate() {
            validate_view_id(&view.id)?;
            validate_camera(&view.camera, ImportanceSet::Statistical, index)?;
            if ids.iter().any(|id: &String| id == &view.id) {
                return Err(ImportanceError::DuplicateViewId(view.id.clone()));
            }
            ids.push(view.id.clone());
        }
        for (index, view) in self.holdout.iter().enumerate() {
            validate_view_id(&view.id)?;
            validate_camera(&view.camera, ImportanceSet::Holdout, index)?;
            if ids.iter().any(|id: &String| id == &view.id) {
                return Err(ImportanceError::DuplicateViewId(view.id.clone()));
            }
            ids.push(view.id.clone());
        }
        Ok(())
    }

    /// Canonical, dependency-free JSON suitable for replay manifests.
    pub fn to_json(&self) -> Result<String, ImportanceError> {
        self.validate()?;
        let mut out = String::new();
        write!(out, "{{\"version\":{MANIFEST_VERSION},\"statistical\":[").unwrap();
        for (index, view) in self.statistical.iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            write_view(&mut out, view)?;
        }
        out.push_str("],\"holdout\":[");
        for (index, view) in self.holdout.iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            write_view(&mut out, view)?;
        }
        out.push_str("]}");
        Ok(out)
    }

    /// Parse and validate only the canonical JSON emitted by [`Self::to_json`].
    pub fn from_json(input: &str) -> Result<Self, ImportanceError> {
        let mut parser = JsonCursor::new(input);
        parser.expect('{')?;
        parser.key("version")?;
        if parser.u64()? != u64::from(MANIFEST_VERSION) {
            return Err(ImportanceError::Serialization(
                "unsupported manifest version",
            ));
        }
        parser.comma()?;
        parser.key("statistical")?;
        let statistical = parser.views()?;
        parser.comma()?;
        parser.key("holdout")?;
        let holdout = parser.views()?;
        parser.expect('}')?;
        parser.finish()?;
        let set = Self {
            statistical,
            holdout,
        };
        set.validate()?;
        if set.to_json()? != input {
            return Err(ImportanceError::Serialization(
                "non-canonical camera manifest",
            ));
        }
        Ok(set)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GaussianImportance {
    /// Physical row ID. Tombstoned rows are absent and active IDs remain stable.
    pub row: u32,
    /// Sum of transmittance-weighted alpha over all statistical pixels and cameras.
    pub score: f64,
    /// Per-statistical-camera contribution in manifest order.
    pub per_view: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportanceReport {
    pub camera_set: ImportanceCameraSet,
    /// Active rows in ascending physical row order.
    pub gaussians: Vec<GaussianImportance>,
    /// Reduction contract used for reproducible replay.
    pub reduction: &'static str,
}

pub const IMPORTANCE_REDUCTION: &str = "camera order, pixel rows, pixel columns, then front-to-back depth and physical row ID; f64 sum per row";

#[derive(Clone, Debug, PartialEq)]
pub struct SpzPsnrView {
    pub id: String,
    pub holdout: bool,
    pub psnr_db: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpzPsnrReport {
    pub encoded_bytes: usize,
    pub views: Vec<SpzPsnrView>,
    pub mean_psnr_db: f64,
    pub min_psnr_db: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImportanceError {
    EmptyStatisticalSet,
    EmptyGaussianInput,
    InvalidViewId(String),
    DuplicateViewId(String),
    InvalidCamera {
        set: ImportanceSet,
        index: usize,
        detail: String,
    },
    NonFiniteGaussian {
        row: u32,
        field: &'static str,
    },
    InvalidGaussian {
        row: u32,
        detail: String,
    },
    ResourceLimit(&'static str),
    Serialization(&'static str),
    Spz(String),
}

impl std::fmt::Display for ImportanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyStatisticalSet => write!(f, "statistical camera set is empty"),
            Self::EmptyGaussianInput => write!(f, "Gaussian input has no active rows"),
            Self::InvalidViewId(id) => write!(f, "invalid camera view ID {id:?}"),
            Self::DuplicateViewId(id) => write!(f, "duplicate camera view ID {id:?}"),
            Self::InvalidCamera { set, index, detail } => {
                write!(f, "invalid {} camera {index}: {detail}", set.name())
            }
            Self::NonFiniteGaussian { row, field } => {
                write!(f, "Gaussian row {row} has non-finite {field}")
            }
            Self::InvalidGaussian { row, detail } => {
                write!(f, "invalid Gaussian row {row}: {detail}")
            }
            Self::ResourceLimit(detail) => write!(f, "importance resource limit: {detail}"),
            Self::Serialization(detail) => write!(f, "camera manifest serialization: {detail}"),
            Self::Spz(detail) => write!(f, "SPZ verification: {detail}"),
        }
    }
}

impl std::error::Error for ImportanceError {}

/// Accumulate deterministic transmittance-weighted contribution over statistical cameras.
pub fn compute_multiview_importance(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
) -> Result<ImportanceReport, ImportanceError> {
    compute_importance(gaussians, camera_set)
}

pub fn compute_importance(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
) -> Result<ImportanceReport, ImportanceError> {
    camera_set.validate()?;
    validate_gaussians(gaussians)?;
    let rows: Vec<u32> = gaussians.active().iter().collect();
    let mut values = rows
        .iter()
        .map(|&row| GaussianImportance {
            row,
            score: 0.,
            per_view: vec![0.; camera_set.statistical.len()],
        })
        .collect::<Vec<_>>();

    for (view_index, view) in camera_set.statistical.iter().enumerate() {
        let projected = project(gaussians, view.camera)?;
        let pixels = rasterize(&projected, view.camera)?;
        let mut per_row = vec![0.; rows.len()];
        for (pixel_index, refs) in pixels.into_iter().enumerate() {
            let x = pixel_index % camera_set.statistical[view_index].camera.width as usize;
            let y = pixel_index / camera_set.statistical[view_index].camera.width as usize;
            let point = [x as f64 + 0.5, y as f64 + 0.5];
            let mut transmittance = 1.;
            for index in refs {
                let p = &projected[index];
                let alpha = pixel_alpha(p, point);
                if alpha <= 0. {
                    continue;
                }
                let contribution = transmittance * alpha;
                per_row[p.active_index] += contribution;
                transmittance *= 1. - alpha;
                if transmittance < STOP_TRANSMITTANCE {
                    break;
                }
            }
        }
        for (value, contribution) in values.iter_mut().zip(per_row) {
            value.per_view[view_index] = contribution;
            value.score += contribution;
        }
    }

    Ok(ImportanceReport {
        camera_set: camera_set.clone(),
        gaussians: values,
        reduction: IMPORTANCE_REDUCTION,
    })
}

/// Encode and decode pure SPZ v2, then compare deterministic CPU renders per view.
pub fn verify_spz_psnr(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
) -> Result<SpzPsnrReport, ImportanceError> {
    camera_set.validate()?;
    validate_gaussians(gaussians)?;
    let encoded =
        write_spz_bytes(gaussians).map_err(|error| ImportanceError::Spz(error.to_string()))?;
    let decoded =
        read_spz_bytes(&encoded).map_err(|error| ImportanceError::Spz(error.to_string()))?;
    let mut views = Vec::with_capacity(camera_set.statistical.len() + camera_set.holdout.len());
    let mut sum = 0.;
    let mut min = f64::INFINITY;
    for view in &camera_set.statistical {
        let psnr = compare_view(gaussians, &decoded, view.camera)?;
        sum += psnr;
        min = min.min(psnr);
        views.push(SpzPsnrView {
            id: view.id.clone(),
            holdout: false,
            psnr_db: psnr,
        });
    }
    for view in &camera_set.holdout {
        let psnr = compare_view(gaussians, &decoded, view.camera)?;
        sum += psnr;
        min = min.min(psnr);
        views.push(SpzPsnrView {
            id: view.id.clone(),
            holdout: true,
            psnr_db: psnr,
        });
    }
    let mean = sum / views.len() as f64;
    Ok(SpzPsnrReport {
        encoded_bytes: encoded.len(),
        views,
        mean_psnr_db: mean,
        min_psnr_db: min,
    })
}

/// Required 14-view verification entry point. It rejects any fixture that is not exactly
/// six statistical plus eight holdout views, preserving the frozen evaluation contract.
pub fn verify_spz_psnr_14_view(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
) -> Result<SpzPsnrReport, ImportanceError> {
    if camera_set.statistical.len() != 6 || camera_set.holdout.len() != 8 {
        return Err(ImportanceError::Serialization(
            "14-view verification requires 6 statistical and 8 holdout cameras",
        ));
    }
    verify_spz_psnr(gaussians, camera_set)
}

#[derive(Clone, Debug)]
struct ProjectedGaussian {
    active_index: usize,
    row: u32,
    center: [f64; 2],
    depth: f64,
    alpha: f64,
    inverse: [f64; 3],
    bbox: [usize; 4],
    color: [f64; 3],
}

fn project(
    gaussians: &Gaussians,
    camera: Camera,
) -> Result<Vec<ProjectedGaussian>, ImportanceError> {
    let projection = camera
        .view_to_clip()
        .map_err(|error| invalid_camera_from_failure(ImportanceSet::Statistical, 0, error))?;
    let view = camera.world_to_view.linear();
    let factors = [projection.cols[0][0], projection.cols[1][1]];
    let perspective = matches!(camera.projection, Projection::Perspective { .. });
    let pixel_count = u64::from(camera.width)
        .checked_mul(u64::from(camera.height))
        .ok_or(ImportanceError::ResourceLimit(
            "camera pixel count overflow",
        ))?;
    if pixel_count > MAX_PIXELS {
        return Err(ImportanceError::ResourceLimit(
            "camera pixel count exceeds evaluator limit",
        ));
    }
    let mut result = Vec::with_capacity(gaussians.active_count());
    for (active_index, row) in gaussians.active().iter().enumerate() {
        let (point, shift) = gaussians
            .world_parts(row)
            .map_err(|error| invalid_row(row, format!("center: {error:?}")))?;
        let center3 = view_center(&camera.world_to_view, point, shift);
        if !center3.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "center",
            });
        }
        let depth = -center3[2];
        let w = if perspective { depth } else { 1. };
        let clip = projection.mul_point3(center3);
        if !clip.iter().all(|value| value.is_finite()) || !w.is_finite() || w <= 0. {
            return Err(invalid_row(row, "projection is non-finite"));
        }
        if !(camera.near_m..camera.far_m).contains(&depth) {
            continue;
        }
        let ndc = [clip[0] / w, clip[1] / w];
        let center = [
            (1. + ndc[0]) * f64::from(camera.width) * 0.5,
            (1. - ndc[1]) * f64::from(camera.height) * 0.5,
        ];
        if !center.iter().all(|value| value.is_finite()) {
            return Err(invalid_row(row, "projected center is non-finite"));
        }
        let logs = gaussians
            .log_scale(row)
            .map_err(|error| invalid_row(row, format!("log_scale: {error:?}")))?;
        let scale = logs.map(f64::from).map(f64::exp);
        if !scale.iter().all(|value| value.is_finite() && *value > 0.) {
            return Err(ImportanceError::InvalidGaussian {
                row,
                detail: "log_scale must exponentiate to finite positive values".into(),
            });
        }
        let q = QuaternionWxyz::from_raw(
            gaussians
                .rotation_wxyz(row)
                .map_err(|error| invalid_row(row, format!("rotation: {error:?}")))?
                .map(f64::from),
        )
        .map_err(|error| invalid_row(row, format!("rotation: {error:?}")))?;
        let ray = if perspective {
            [center3[0] / depth, center3[1] / depth]
        } else {
            [0.; 2]
        };
        let [basis_x, basis_y] = axes(&view, factors, ray, q, scale);
        let a = basis_x.map(|value| value * 0.5 * f64::from(camera.width) / w);
        let b = basis_y.map(|value| -value * 0.5 * f64::from(camera.height) / w);
        let sigma = [length(a), length(b)];
        if !sigma
            .iter()
            .all(|value| value.is_finite() && *value > 1e-12)
        {
            continue;
        }
        let axis = a.map(|value| value / sigma[0]);
        let parallel = dot(axis, b);
        let normal = length(cross(axis, b));
        if !normal.is_finite() || normal <= 1e-6 * sigma[1] {
            continue;
        }
        let inverse = [1. / sigma[0], -parallel / sigma[0] / normal, 1. / normal];
        let lo = [
            (center[0] - TILE_SIGMA * sigma[0]).floor().max(0.) as usize,
            (center[1] - TILE_SIGMA * sigma[1]).floor().max(0.) as usize,
        ];
        let hi = [
            (center[0] + TILE_SIGMA * sigma[0])
                .ceil()
                .min(f64::from(camera.width)) as usize,
            (center[1] + TILE_SIGMA * sigma[1])
                .ceil()
                .min(f64::from(camera.height)) as usize,
        ];
        if lo[0] >= hi[0] || lo[1] >= hi[1] {
            continue;
        }
        let alpha =
            sigmoid(f64::from(gaussians.opacity_logit(row).map_err(
                |error| invalid_row(row, format!("opacity: {error:?}")),
            )?))
            .map_err(|error| invalid_row(row, format!("opacity: {error:?}")))?;
        let color = linear_base_color_from_dc(
            gaussians
                .sh_dc(row)
                .map_err(|error| invalid_row(row, format!("sh_dc: {error:?}")))?
                .map(f64::from),
        )
        .map_err(|error| invalid_row(row, format!("sh_dc: {error:?}")))?;
        result.push(ProjectedGaussian {
            active_index,
            row,
            center,
            depth,
            alpha,
            inverse,
            bbox: [lo[0], lo[1], hi[0], hi[1]],
            color,
        });
    }
    Ok(result)
}

fn rasterize(
    projected: &[ProjectedGaussian],
    camera: Camera,
) -> Result<Vec<Vec<usize>>, ImportanceError> {
    let pixel_count = u64::from(camera.width) * u64::from(camera.height);
    let pixel_count = usize::try_from(pixel_count)
        .map_err(|_| ImportanceError::ResourceLimit("camera pixel count does not fit usize"))?;
    let mut pixels = vec![Vec::new(); pixel_count];
    let mut order: Vec<usize> = (0..projected.len()).collect();
    order.sort_by(|&a, &b| {
        projected[a]
            .depth
            .total_cmp(&projected[b].depth)
            .then_with(|| projected[a].row.cmp(&projected[b].row))
    });
    for index in order {
        let p = &projected[index];
        for y in p.bbox[1]..p.bbox[3] {
            for x in p.bbox[0]..p.bbox[2] {
                pixels[y * camera.width as usize + x].push(index);
            }
        }
    }
    Ok(pixels)
}

fn compare_view(
    original: &Gaussians,
    decoded: &Gaussians,
    camera: Camera,
) -> Result<f64, ImportanceError> {
    let left = render(original, camera)?;
    let right = render(decoded, camera)?;
    if left.len() != right.len() || left.is_empty() {
        return Err(ImportanceError::ResourceLimit("empty PSNR image"));
    }
    let mut mse = 0.;
    for (a, b) in left.iter().zip(right.iter()) {
        for channel in 0..3 {
            let delta = a[channel] - b[channel];
            mse += delta * delta;
        }
    }
    mse /= (left.len() * 3) as f64;
    if mse == 0. {
        Ok(f64::INFINITY)
    } else {
        Ok(10. * (1. / mse).log10())
    }
}

fn pixel_alpha(projected: &ProjectedGaussian, point: [f64; 2]) -> f64 {
    let offset = [
        point[0] - projected.center[0],
        point[1] - projected.center[1],
    ];
    let uv = [
        offset[0] * projected.inverse[0],
        offset[0] * projected.inverse[1] + offset[1] * projected.inverse[2],
    ];
    let r2 = uv[0].mul_add(uv[0], uv[1] * uv[1]);
    if r2 > 9. {
        0.
    } else {
        projected.alpha * (-0.5 * r2).exp()
    }
}

fn render(gaussians: &Gaussians, camera: Camera) -> Result<Vec<[f64; 3]>, ImportanceError> {
    let projected = project(gaussians, camera)?;
    let mut pixels = rasterize(&projected, camera)?;
    let mut image = vec![[0.125; 3]; pixels.len()];
    for (pixel_index, refs) in pixels.iter_mut().enumerate() {
        let x = pixel_index % camera.width as usize;
        let y = pixel_index / camera.width as usize;
        let point = [x as f64 + 0.5, y as f64 + 0.5];
        let mut transmittance = 1.;
        let mut color = [0.; 3];
        for &index in refs.iter() {
            let p = &projected[index];
            let offset = [point[0] - p.center[0], point[1] - p.center[1]];
            let uv = [
                offset[0] * p.inverse[0],
                offset[0] * p.inverse[1] + offset[1] * p.inverse[2],
            ];
            let r2 = uv[0].mul_add(uv[0], uv[1] * uv[1]);
            if r2 > 9. {
                continue;
            }
            let alpha = p.alpha * (-0.5 * r2).exp();
            if alpha <= 0. {
                continue;
            }
            let contribution = transmittance * alpha;
            for (channel, value) in color.iter_mut().enumerate() {
                *value += contribution * p.color[channel];
            }
            transmittance *= 1. - alpha;
            if transmittance < STOP_TRANSMITTANCE {
                break;
            }
        }
        for channel in 0..3 {
            image[pixel_index][channel] = color[channel] + transmittance * 0.125;
        }
    }
    Ok(image)
}

fn validate_gaussians(gaussians: &Gaussians) -> Result<(), ImportanceError> {
    if gaussians.active_count() == 0 {
        return Err(ImportanceError::EmptyGaussianInput);
    }
    for row in gaussians.active().iter() {
        let (point, shift) = gaussians
            .world_parts(row)
            .map_err(|error| invalid_row(row, format!("center: {error:?}")))?;
        if !point
            .iter()
            .chain(shift.iter())
            .all(|value| value.is_finite())
        {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "center",
            });
        }
        let center = gaussians
            .center(row)
            .map_err(|error| invalid_row(row, format!("center: {error:?}")))?;
        if !center.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "center",
            });
        }
        let scales = gaussians
            .log_scale(row)
            .map_err(|error| invalid_row(row, format!("log_scale: {error:?}")))?;
        if !scales.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "log_scale",
            });
        }
        let rotation = gaussians
            .rotation_wxyz(row)
            .map_err(|error| invalid_row(row, format!("rotation: {error:?}")))?;
        if !rotation.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "rotation",
            });
        }
        let logit = gaussians
            .opacity_logit(row)
            .map_err(|error| invalid_row(row, format!("opacity: {error:?}")))?;
        if !logit.is_finite() {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "opacity",
            });
        }
        let dc = gaussians
            .sh_dc(row)
            .map_err(|error| invalid_row(row, format!("sh_dc: {error:?}")))?;
        if !dc.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "sh_dc",
            });
        }
        let rest = 3 * ((usize::from(gaussians.sh_degree()) + 1).pow(2) - 1);
        for component in 0..rest {
            let value = gaussians
                .sh_rest(row, component)
                .map_err(|error| invalid_row(row, format!("sh_rest: {error:?}")))?;
            if !value.is_finite() {
                return Err(ImportanceError::NonFiniteGaussian {
                    row,
                    field: "sh_rest",
                });
            }
        }
    }
    Ok(())
}

fn validate_view_id(id: &str) -> Result<(), ImportanceError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(ImportanceError::InvalidViewId(id.to_owned()));
    }
    Ok(())
}

fn validate_camera(
    camera: &Camera,
    set: ImportanceSet,
    index: usize,
) -> Result<(), ImportanceError> {
    camera
        .view_to_clip()
        .map(|_| ())
        .map_err(|error| invalid_camera_from_failure(set, index, error))?;
    Ok(())
}

fn invalid_camera_from_failure(
    set: ImportanceSet,
    index: usize,
    error: Failure,
) -> ImportanceError {
    ImportanceError::InvalidCamera {
        set,
        index,
        detail: error.code().to_owned(),
    }
}

fn invalid_row(row: u32, detail: impl Into<String>) -> ImportanceError {
    ImportanceError::InvalidGaussian {
        row,
        detail: detail.into(),
    }
}

fn view_center(view: &Mat4, point: [f64; 3], shift: [f64; 3]) -> [f64; 3] {
    if shift == [0.; 3] {
        return view.mul_point3(point);
    }
    let mut base = point;
    let mut local = [0.; 3];
    for i in 0..3 {
        if shift[i] != 0. {
            base[i] = shift[i];
            local[i] = point[i];
        }
    }
    let base = view.mul_point3(base);
    let delta = view.mul_vec3(local);
    std::array::from_fn(|i| base[i] + delta[i])
}

fn axes(
    view: &Mat3,
    factors: [f64; 2],
    ray: [f64; 2],
    q: QuaternionWxyz,
    scale: [f64; 3],
) -> [[f64; 3]; 2] {
    let basis = view.mul_mat(&q.to_rotation_matrix());
    std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            let v = basis.cols[j];
            (v[i] + ray[i] * v[2]) * factors[i] * scale[j]
        })
    })
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0].mul_add(b[0], a[1].mul_add(b[1], a[2] * b[2]))
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1].mul_add(b[2], -a[2] * b[1]),
        a[2].mul_add(b[0], -a[0] * b[2]),
        a[0].mul_add(b[1], -a[1] * b[0]),
    ]
}

fn length(v: [f64; 3]) -> f64 {
    dot(v, v).sqrt()
}

fn write_view(out: &mut String, view: &ImportanceView) -> Result<(), ImportanceError> {
    validate_view_id(&view.id)?;
    write!(out, "{{\"id\":\"{}\",\"camera\":", view.id).unwrap();
    write_camera(out, view.camera)?;
    out.push('}');
    Ok(())
}

fn write_camera(out: &mut String, camera: Camera) -> Result<(), ImportanceError> {
    validate_camera(&camera, ImportanceSet::Statistical, 0)?;
    write!(out, "{{\"world_to_view\":[").unwrap();
    for (index, column) in camera.world_to_view.cols.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(
            out,
            "[{}, {}, {}, {}]",
            column[0], column[1], column[2], column[3]
        )
        .unwrap();
    }
    out.push_str("],\"projection\":{");
    match camera.projection {
        Projection::Orthographic { height_m } => {
            write!(out, "\"kind\":\"orthographic\",\"height_m\":{height_m}").unwrap();
        }
        Projection::Perspective { fov_y_radians } => {
            write!(
                out,
                "\"kind\":\"perspective\",\"fov_y_radians\":{fov_y_radians}"
            )
            .unwrap();
        }
    }
    write!(
        out,
        "}},\"near_m\":{},\"far_m\":{},\"width\":{},\"height\":{}}}",
        camera.near_m, camera.far_m, camera.width, camera.height
    )
    .unwrap();
    Ok(())
}

struct JsonCursor<'a> {
    input: &'a str,
    offset: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, offset: 0 }
    }

    fn byte(&self) -> Option<u8> {
        self.input.as_bytes().get(self.offset).copied()
    }

    fn whitespace(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.offset += 1;
        }
    }

    fn expect(&mut self, value: char) -> Result<(), ImportanceError> {
        self.whitespace();
        if self.byte() == Some(value as u8) {
            self.offset += 1;
            Ok(())
        } else {
            Err(ImportanceError::Serialization("unexpected JSON delimiter"))
        }
    }

    fn comma(&mut self) -> Result<(), ImportanceError> {
        self.expect(',')
    }

    fn key(&mut self, key: &str) -> Result<(), ImportanceError> {
        self.string().and_then(|actual| {
            if actual == key {
                self.expect(':')
            } else {
                Err(ImportanceError::Serialization("unexpected JSON key"))
            }
        })
    }

    fn string(&mut self) -> Result<String, ImportanceError> {
        self.whitespace();
        self.expect('"')?;
        let start = self.offset;
        while let Some(byte) = self.byte() {
            if byte == b'"' {
                let value = self.input[start..self.offset].to_owned();
                self.offset += 1;
                if value.contains('\\') {
                    return Err(ImportanceError::Serialization(
                        "escaped strings are not canonical",
                    ));
                }
                return Ok(value);
            }
            if byte < 0x20 {
                return Err(ImportanceError::Serialization(
                    "control character in string",
                ));
            }
            self.offset += 1;
        }
        Err(ImportanceError::Serialization("unterminated JSON string"))
    }

    fn number<T: std::str::FromStr>(&mut self) -> Result<T, ImportanceError> {
        self.whitespace();
        let start = self.offset;
        while matches!(
            self.byte(),
            Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
        ) {
            self.offset += 1;
        }
        self.input[start..self.offset]
            .parse()
            .map_err(|_| ImportanceError::Serialization("invalid JSON number"))
    }

    fn u64(&mut self) -> Result<u64, ImportanceError> {
        self.number()
    }

    fn views(&mut self) -> Result<Vec<ImportanceView>, ImportanceError> {
        self.expect('[')?;
        let mut views = Vec::new();
        self.whitespace();
        if self.byte() == Some(b']') {
            self.offset += 1;
            return Ok(views);
        }
        loop {
            self.expect('{')?;
            self.key("id")?;
            let id = self.string()?;
            self.comma()?;
            self.key("camera")?;
            let camera = self.camera()?;
            self.expect('}')?;
            views.push(ImportanceView { id, camera });
            self.whitespace();
            match self.byte() {
                Some(b',') => self.offset += 1,
                Some(b']') => {
                    self.offset += 1;
                    break;
                }
                _ => return Err(ImportanceError::Serialization("invalid camera list")),
            }
        }
        Ok(views)
    }

    fn camera(&mut self) -> Result<Camera, ImportanceError> {
        self.expect('{')?;
        self.key("world_to_view")?;
        let mut cols = [[0.; 4]; 4];
        self.expect('[')?;
        for (index, column) in cols.iter_mut().enumerate() {
            self.expect('[')?;
            for (component, value) in column.iter_mut().enumerate() {
                *value = self.number()?;
                if component != 3 {
                    self.comma()?;
                }
            }
            self.expect(']')?;
            if index != 3 {
                self.comma()?;
            }
        }
        self.expect(']')?;
        self.comma()?;
        self.key("projection")?;
        self.expect('{')?;
        self.key("kind")?;
        let kind = self.string()?;
        self.comma()?;
        let projection = match kind.as_str() {
            "orthographic" => {
                self.key("height_m")?;
                Projection::Orthographic {
                    height_m: self.number()?,
                }
            }
            "perspective" => {
                self.key("fov_y_radians")?;
                Projection::Perspective {
                    fov_y_radians: self.number()?,
                }
            }
            _ => return Err(ImportanceError::Serialization("unknown projection kind")),
        };
        self.expect('}')?;
        self.comma()?;
        self.key("near_m")?;
        let near_m = self.number()?;
        self.comma()?;
        self.key("far_m")?;
        let far_m = self.number()?;
        self.comma()?;
        self.key("width")?;
        let width = self
            .u64()?
            .try_into()
            .map_err(|_| ImportanceError::Serialization("camera width does not fit u32"))?;
        self.comma()?;
        self.key("height")?;
        let height = self
            .u64()?
            .try_into()
            .map_err(|_| ImportanceError::Serialization("camera height does not fit u32"))?;
        self.expect('}')?;
        Ok(Camera {
            world_to_view: Mat4::from_cols(cols),
            projection,
            near_m,
            far_m,
            width,
            height,
        })
    }

    fn finish(&mut self) -> Result<(), ImportanceError> {
        self.whitespace();
        if self.offset == self.input.len() {
            Ok(())
        } else {
            Err(ImportanceError::Serialization("trailing JSON"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_core::Column;
    use energon_domain::{GaussianColumns, Mat4};

    fn cloud(logits: &[f32], centers: &[[f32; 3]]) -> Gaussians {
        let count = logits.len();
        let col = |value| Column::filled(count, value);
        Gaussians::new(
            0,
            GaussianColumns {
                centers: std::array::from_fn(|axis| {
                    Column::from_slice(&centers.iter().map(|p| p[axis]).collect::<Vec<_>>())
                }),
                log_scales: std::array::from_fn(|_| col(-2.)),
                rotations_wxyz: [col(1.), col(0.), col(0.), col(0.)],
                opacity_logits: Column::from_slice(logits),
                sh_dc: std::array::from_fn(|_| col(0.)),
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn camera(id: &str, x: f64) -> ImportanceView {
        ImportanceView::new(
            id,
            Camera {
                world_to_view: Mat4::from_linear_translation(Mat3::IDENTITY, [x, 0., 0.]),
                projection: Projection::Orthographic { height_m: 2. },
                near_m: 1.,
                far_m: 8.,
                width: 1,
                height: 1,
            },
        )
        .unwrap()
    }

    #[test]
    fn manifest_is_canonical_and_replayable() {
        let set = ImportanceCameraSet::new(vec![camera("train-0", 0.)], vec![camera("test-0", 1.)])
            .unwrap();
        let json = set.to_json().unwrap();
        assert_eq!(ImportanceCameraSet::from_json(&json).unwrap(), set);
        assert!(ImportanceCameraSet::from_json(&(json + " ")).is_err());
    }

    #[test]
    fn transmittance_weighted_accumulation_is_exact_for_center_hits() {
        let mut g = cloud(&[0., 0.], &[[0., 0., -2.], [0., 0., -3.]]);
        g.set_log_scale(0, [0.; 3]).unwrap();
        g.set_log_scale(1, [0.; 3]).unwrap();
        let set = ImportanceCameraSet::new(vec![camera("train-0", 0.)], vec![]).unwrap();
        let report = compute_importance(&g, &set).unwrap();
        let alpha = sigmoid(0.).unwrap();
        let expected = alpha + (1. - alpha) * alpha;
        assert!(report.gaussians[0].score > report.gaussians[1].score);
        assert!(
            (report.gaussians[1].score - (1. - alpha) * report.gaussians[0].score).abs() < 1e-9
        );
        assert!(
            (report.gaussians[0].score + report.gaussians[1].score
                - expected * report.gaussians[0].score / alpha)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn holdout_changes_never_leak_into_scores() {
        let g = cloud(&[0.], &[[0., 0., -2.]]);
        let train = vec![camera("train-0", 0.)];
        let a = ImportanceCameraSet::new(train.clone(), vec![camera("holdout-a", 0.)]).unwrap();
        let b = ImportanceCameraSet::new(train, vec![camera("holdout-b", 4.)]).unwrap();
        assert_eq!(
            compute_importance(&g, &a).unwrap().gaussians,
            compute_importance(&g, &b).unwrap().gaussians
        );
    }

    #[test]
    fn camera_order_and_replay_are_deterministic() {
        let g = cloud(&[0., -1.], &[[0., 0., -2.], [0.2, 0., -2.]]);
        let a = ImportanceCameraSet::new(vec![camera("a", 0.), camera("b", 0.5)], vec![]).unwrap();
        let b =
            ImportanceCameraSet::new(vec![camera("b", 0.5), camera("a", 0.25)], vec![]).unwrap();
        let first = compute_importance(&g, &a).unwrap();
        let replay = compute_importance(&g, &a).unwrap();
        assert_eq!(first.gaussians, replay.gaussians);
        let changed = compute_importance(&g, &b).unwrap();
        assert_ne!(
            first
                .gaussians
                .iter()
                .map(|value| value.score)
                .collect::<Vec<_>>(),
            changed
                .gaussians
                .iter()
                .map(|value| value.score)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn psnr_path_reports_all_fourteen_views_without_threshold_fabrication() {
        let g = cloud(&[0.], &[[0., 0., -2.]]);
        let statistical = (0..6)
            .map(|index| camera(&format!("train-{index}"), 0.))
            .collect();
        let holdout = (0..8)
            .map(|index| camera(&format!("holdout-{index}"), 0.))
            .collect();
        let set = ImportanceCameraSet::new(statistical, holdout).unwrap();
        let report = verify_spz_psnr_14_view(&g, &set).unwrap();
        assert_eq!(report.views.len(), 14);
        assert_eq!(report.views.iter().filter(|view| view.holdout).count(), 8);
        assert!(
            report
                .views
                .iter()
                .all(|view| view.psnr_db.is_finite() || view.psnr_db.is_infinite())
        );
        assert!(report.encoded_bytes > 0);
    }

    #[test]
    fn structured_rejection_covers_empty_nonfinite_and_invalid_camera() {
        let empty = Gaussians::new(0, GaussianColumns::default()).unwrap();
        let set = ImportanceCameraSet::new(vec![camera("train-0", 0.)], vec![]).unwrap();
        assert_eq!(
            compute_importance(&empty, &set),
            Err(ImportanceError::EmptyGaussianInput)
        );
        let mut bad = cloud(&[0.], &[[0., 0., -2.]]);
        bad.set_opacity_logit(0, f32::NAN).unwrap();
        assert!(matches!(
            compute_importance(&bad, &set),
            Err(ImportanceError::NonFiniteGaussian {
                field: "opacity",
                ..
            })
        ));
        let bad_camera = ImportanceView {
            id: "train-bad".into(),
            camera: Camera {
                width: 0,
                ..camera("ok", 0.).camera
            },
        };
        assert!(matches!(
            ImportanceCameraSet::new(vec![bad_camera], vec![]),
            Err(ImportanceError::InvalidCamera { .. })
        ));
    }
}
