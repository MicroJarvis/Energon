//! Pure SPZ v2 verification through the production G3 renderer.
use super::{ImportanceCameraSet, ImportanceError, validate_gaussians};
use crate::{Camera, GaussianFrame, GaussianMode, GaussianRequest, Headless};
use energon_domain::{Gaussians, Object, Scene, SceneSnapshot, read_spz_bytes, write_spz_bytes};

#[derive(Clone, Debug, PartialEq)]
pub struct SpzPsnrView {
    pub id: String,
    pub holdout: bool,
    pub mse: f64,
    pub psnr_db: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpzPsnrReport {
    pub encoded_bytes: usize,
    pub views: Vec<SpzPsnrView>,
    pub mean_psnr_db: f64,
    pub min_psnr_db: f64,
}

/// Use the same hardware adapter for the unpruned source and its SPZ v2 round trip.
pub fn verify_spz_psnr(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
) -> Result<SpzPsnrReport, ImportanceError> {
    compare(gaussians, camera_set, |_, _, _| {})
}

/// L1 proposal with eight statistical views and six independent holdouts.
pub fn verify_spz_psnr_14_view(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
) -> Result<SpzPsnrReport, ImportanceError> {
    verify_spz_psnr_14_view_with_frames(gaussians, camera_set, |_, _, _| {})
}

/// Visit each source/decoded pair while it is resident, e.g. to archive the
/// exact readbacks used to calculate the metric without retaining 28 frames.
pub fn verify_spz_psnr_14_view_with_frames(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
    visit: impl FnMut(&SpzPsnrView, &GaussianFrame, &GaussianFrame),
) -> Result<SpzPsnrReport, ImportanceError> {
    if camera_set.statistical.len() != 8 || camera_set.holdout.len() != 6 {
        return Err(ImportanceError::Serialization(
            "14-view verification requires 8 statistical and 6 holdout cameras",
        ));
    }
    compare(gaussians, camera_set, visit)
}

fn snapshot(g: Gaussians) -> Result<SceneSnapshot, ImportanceError> {
    let mut scene = Scene::default();
    scene
        .insert(Object::Gaussians(g))
        .map_err(|e| ImportanceError::Spz(format!("{e:?}")))?;
    Ok(SceneSnapshot::new(1, scene))
}

fn render(
    gpu: &mut Headless,
    scene: &SceneSnapshot,
    camera: Camera,
) -> Result<GaussianFrame, ImportanceError> {
    gpu.render_gaussians(
        scene,
        GaussianRequest {
            revision: 1,
            object: "g1",
            camera,
            mode: GaussianMode::Color,
            selection: None,
            heatmap: None,
            upload_budget: 256 * 1024 * 1024,
            max_tile_references: 32_000_000,
        },
    )
    .map_err(ImportanceError::Renderer)
}

// G3 delivers opaque sRGB8. Invert its transfer function before differencing.
// The display quantization is part of the measurement on both sides.
fn linear(code: u8) -> f64 {
    let c = f64::from(code) / 255.;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn compare(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
    mut visit: impl FnMut(&SpzPsnrView, &GaussianFrame, &GaussianFrame),
) -> Result<SpzPsnrReport, ImportanceError> {
    camera_set.validate()?;
    validate_gaussians(gaussians)?;
    let encoded = write_spz_bytes(gaussians).map_err(|e| ImportanceError::Spz(e.to_string()))?;
    let encoded_bytes = encoded.len();
    let decoded = read_spz_bytes(&encoded).map_err(|e| ImportanceError::Spz(e.to_string()))?;
    drop(encoded);
    let decoded_count = decoded.active_count()?;
    let source_count = gaussians.active_count()?;
    if (decoded_count, decoded.sh_degree()) != (source_count, gaussians.sh_degree()) {
        return Err(ImportanceError::Spz("count or SH degree changed".into()));
    }
    let original = snapshot(gaussians.clone())?;
    let roundtrip = snapshot(decoded)?;
    let mut gpu = Headless::open().map_err(ImportanceError::Renderer)?;
    let lut: [f64; 256] = std::array::from_fn(|i| linear(i as u8));
    let mut views = Vec::new();
    for (holdout, group) in [
        (false, &camera_set.statistical),
        (true, &camera_set.holdout),
    ] {
        for view in group {
            let a = render(&mut gpu, &original, view.camera)?;
            let b = render(&mut gpu, &roundtrip, view.camera)?;
            let pixels = view.camera.width as usize * view.camera.height as usize;
            for frame in [&a, &b] {
                if frame.pixels.rgba.len() != 4 * pixels
                    || !frame.expected_depth_m.iter().any(|&d| d > 0.)
                {
                    return Err(ImportanceError::InvalidImage(view.id.clone()));
                }
            }
            let mut sse = 0.;
            for (left, right) in a
                .pixels
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(b.pixels.rgba.as_chunks::<4>().0)
            {
                for channel in 0..3 {
                    let delta = lut[left[channel] as usize] - lut[right[channel] as usize];
                    sse += delta * delta;
                }
            }
            let mse = sse / (pixels * 3) as f64;
            let result = SpzPsnrView {
                id: view.id.clone(),
                holdout,
                mse,
                psnr_db: if mse == 0. {
                    f64::INFINITY
                } else {
                    -10. * mse.log10()
                },
            };
            visit(&result, &a, &b);
            views.push(result);
        }
    }
    Ok(SpzPsnrReport {
        encoded_bytes,
        mean_psnr_db: views.iter().map(|v| v.psnr_db).sum::<f64>() / views.len() as f64,
        min_psnr_db: views
            .iter()
            .map(|v| v.psnr_db)
            .fold(f64::INFINITY, f64::min),
        views,
    })
}
