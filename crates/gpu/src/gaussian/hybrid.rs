//! One pinned scene and camera. The opaque texture stays on the GPU.
//! Uncertain planes can request sparse coverage records before selection.
use super::{compute::Plan, prepare, shade};
use crate::{
    Camera, Failure, GaussianMode, GaussianRequest, Headless, MeshMode, MeshRequest, Readback,
};
use energon_domain::{Gaussians, Mesh, Object, Root};

/// Exact upload allocation accounting for one mixed frame.
///
/// The dynamic reference stream is required by the tile binning contract and
/// therefore varies with the visible Gaussian footprint. The total is the
/// sum of every field and is intentionally exposed for hardware evidence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HybridUploadBreakdown {
    pub mesh_vertex_bytes: u64,
    pub mesh_uniform_bytes: u64,
    pub mesh_patch_bytes: u64,
    pub gaussian_input_bytes: u64,
    pub gaussian_parameters_bytes: u64,
    pub gaussian_directory_bytes: u64,
    pub gaussian_reference_bytes: u64,
}

impl HybridUploadBreakdown {
    pub fn total(self) -> u64 {
        self.mesh_vertex_bytes
            + self.mesh_uniform_bytes
            + self.mesh_patch_bytes
            + self.gaussian_input_bytes
            + self.gaussian_parameters_bytes
            + self.gaussian_directory_bytes
            + self.gaussian_reference_bytes
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HybridRequest<'a> {
    pub revision: u64,
    pub mesh: &'a str,
    pub gaussian: &'a str,
    pub camera: Camera,
    /// Total across both passes, including the tile directory and references.
    pub upload_budget: u64,
    pub max_tile_references: u32,
}

#[derive(Debug)]
pub struct HybridFrame {
    pub revision: u64,
    pub camera: Camera,
    pub backend: wgpu::Backend,
    /// Opaque sRGB8 and nearest NDC depth (1 for background).
    pub pixels: Readback,
    /// Positive linear view distance of the same contributor, or zero.
    pub depth_m: Vec<f32>,
    /// 0 background, 1 opaque surface, 2 first positive Gaussian contribution.
    pub owner: Vec<u8>,
    pub active_rows: u32,
    pub projected_rows: u32,
    pub tile_references: u32,
    pub upload_bytes: u64,
    pub upload_breakdown: HybridUploadBreakdown,
    pub depth_stats: crate::DepthStats,
}

impl Headless {
    pub fn render_hybrid_root(
        &mut self,
        root: &Root<Mesh, Gaussians>,
        request: HybridRequest<'_>,
    ) -> Result<HybridFrame, Failure> {
        if root.state().rev() != request.revision {
            return Err(Failure::StaleRev);
        }
        self.check()?;
        let camera = request.camera;
        camera.view_to_clip()?;
        let uniform = camera.projection_uniform()?;
        let scene = root.state().objects();
        let Ok(Object::Gaussians(g)) = scene.get(request.gaussian) else {
            return Err(Failure::InvalidGaussian("expected Gaussian object".into()));
        };
        if g.origin_shift().is_none() {
            return Err(Failure::InvalidGaussian("unresolved frame".into()));
        }
        let count = g.active_count()?;
        if count == 0 {
            return Err(Failure::InvalidGaussian("no active rows".into()));
        }
        let mut gaussian = GaussianRequest {
            revision: request.revision,
            object: request.gaussian,
            camera,
            mode: GaussianMode::Color,
            selection: None,
            heatmap: None,
            upload_budget: request.upload_budget,
            max_tile_references: request.max_tile_references,
        };
        // Reject a viewport that cannot be read back before allocating attachments.
        let limits = self.device.limits();
        Plan::new(gaussian, count, &limits)?;
        let (surface, mesh_bytes, depth_stats) = self.opaque(
            scene,
            MeshRequest {
                revision: request.revision,
                object: request.mesh,
                mode: MeshMode::Flat,
                camera,
                upload_budget: request.upload_budget,
            },
        )?;
        gaussian.upload_budget = request
            .upload_budget
            .checked_sub(mesh_bytes)
            .ok_or(Failure::ResourceLimit)?;
        let plan = Plan::new(gaussian, count, &limits)?;
        let mut rows = prepare(g, count, camera, &uniform, None, None)?;
        if g.sh_degree() > 0 {
            shade(g, camera, &mut rows)?;
        }
        let mut frame = plan.hybrid(self, gaussian, uniform, rows, &surface)?;
        frame.upload_bytes += mesh_bytes;
        frame.upload_breakdown.mesh_vertex_bytes = depth_stats.vertex_bytes;
        frame.upload_breakdown.mesh_uniform_bytes = depth_stats.uniform_bytes;
        frame.upload_breakdown.mesh_patch_bytes = depth_stats.patch_bytes;
        debug_assert_eq!(frame.upload_bytes, frame.upload_breakdown.total());
        frame.depth_stats = depth_stats;
        Ok(frame)
    }
}
