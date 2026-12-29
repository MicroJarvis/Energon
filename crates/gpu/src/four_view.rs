//! Fixed-grid, explicit diagnostics. Only the live view book can resolve a
//! screen query. Neither an old frame nor an imported camera grants access.
mod manifest;
pub(crate) mod png;
pub use manifest::{Manifest, Reference, x02_cameras};

use crate::{
    Camera, Failure, GaussianFrame, GaussianMode, GaussianRequest, Headless, MeshFrame, MeshMode,
    MeshRequest,
};
use energon_core::Handle;
use energon_domain::{
    Gaussians, Mesh, Object, Root, SceneStore,
    selection::{Domain, FrozenSelection, SelectionError, SelectionIndex, View},
};
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub const TILE: usize = 384;
pub const SIDE: usize = TILE * 2;
pub const PRESETS: [&str; 4] = ["front", "right", "back", "left"];

/// Encode and publish the fixed 768² four-view PNG used by the trusted GPU
/// sibling process. The adapter keeps the process boundary explicit and does
/// not link wgpu into its CPU protocol binary.
pub fn write_png(path: &Path, rgba: &[u8], manifest: &str) -> io::Result<Vec<u8>> {
    let bytes = png::encode(rgba, manifest)?;
    png::publish(path, &bytes)?;
    Ok(bytes)
}

/// Publish a diagnostic grid. Hybrid pixels carry one class byte followed
/// by a little-endian f32 view distance in a private ancillary PNG chunk.
pub fn write_grid(
    path: &Path,
    rgba: &[u8],
    manifest: &str,
    width: usize,
    height: usize,
    diagnostics: Option<&[u8]>,
) -> io::Result<Vec<u8>> {
    let bytes = png::encode_grid(rgba, manifest, width, height, diagnostics)?;
    png::publish(path, &bytes)?;
    Ok(bytes)
}

type SceneRoot = Root<Mesh, Gaussians>;
const STALE: Failure = Failure::Selection(SelectionError::StaleView);
const INVALID: Failure = Failure::Selection(SelectionError::InvalidValue);

#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub scene_rev: u64,
    pub mesh: Handle,
    pub mesh_rev: u64,
    /// World-space selection pins the Gaussian object and its revision.
    pub selection: &'a FrozenSelection,
    pub cameras: [Camera; 4],
}

#[derive(Clone, Copy)]
pub struct Limits {
    /// Both layers and the surface transfer, per camera.
    pub upload_bytes: u64,
    pub tile_references: u32,
}

pub struct Layers {
    pub mesh: MeshFrame,
    pub gaussians: GaussianFrame,
    /// Nearest significant selected Gaussian per pixel, after mesh clipping.
    hits: Vec<u32>,
}

pub struct Frame {
    pub manifest: Manifest,
    pub layers: [Layers; 4],
    /// Top-left, tightly packed, opaque sRGB8. Only tile placement is CPU-side.
    pub rgba: Vec<u8>,
}

impl Frame {
    /// Atomically publish a single PNG including the matching manifest.
    /// The destination must be new, under a trusted, stable directory.
    pub fn write_png(&self, path: &Path) -> io::Result<usize> {
        let bytes = png::encode(&self.rgba, &self.manifest.to_json())?;
        png::publish(path, &bytes)?;
        Ok(bytes.len())
    }
}

pub struct Views<'a> {
    store: &'a SceneStore,
    stream: u64,
    current: Option<Frame>,
}

impl<'a> Views<'a> {
    pub fn new(store: &'a SceneStore) -> Result<Self, Failure> {
        // Separate camera IDs even for independent books on the same store.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stream = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
                (id < u64::MAX / 4).then_some(id + 1)
            })
            .map_err(|_| Failure::ResourceLimit)?;
        Ok(Self {
            store,
            stream,
            current: None,
        })
    }

    /// Every successful publication invalidates all four old references.
    /// Failure leaves the last successful generation intact.
    pub fn render(
        &mut self,
        gpu: &mut Headless,
        request: Request<'_>,
        limits: Limits,
    ) -> Result<&Frame, Failure> {
        self.render_mode(gpu, request, limits, MeshMode::Flat)
    }

    /// Use the same mesh pipeline for capture and subsequent manifest replay.
    pub fn render_mode(
        &mut self,
        gpu: &mut Headless,
        request: Request<'_>,
        limits: Limits,
        mode: MeshMode,
    ) -> Result<&Frame, Failure> {
        if mode == MeshMode::Wire {
            return Err(Failure::InvalidMode("wire".into()));
        }
        let root = self.store.snapshot();
        let rev = self
            .current
            .as_ref()
            .map_or(0, |f| f.manifest.view_rev)
            .checked_add(1)
            .ok_or(Failure::ResourceLimit)?;
        let mut manifest = Manifest::pin(&root, request, self.stream, rev, gpu.backend)?;
        manifest.mode = mode;
        let Object::Gaussians(g) = root
            .state()
            .objects()
            .get(request.selection.binding().object)
            .map_err(|_| Failure::StaleRev)?
        else {
            return Err(Failure::StaleRev);
        };
        let rows: Vec<u32> = g.active().iter()?.collect();
        let mut rgba = vec![0; SIDE * SIDE * 4];
        let mut layers = Vec::with_capacity(4);
        for (slot, camera) in request.cameras.into_iter().enumerate() {
            let mesh = gpu.mesh_scene(
                root.state().objects(),
                MeshRequest {
                    revision: request.scene_rev,
                    object: &manifest.mesh,
                    mode,
                    camera,
                    upload_budget: limits.upload_bytes,
                },
                true,
            )?;
            let (gaussians, mut mixed) = gpu.layered(
                &root,
                GaussianRequest {
                    revision: request.scene_rev,
                    object: &manifest.gaussian,
                    mode: GaussianMode::Selection,
                    camera,
                    selection: Some(request.selection),
                    heatmap: None,
                    upload_budget: limits
                        .upload_bytes
                        .checked_sub(mesh.upload_bytes)
                        .ok_or(Failure::ResourceLimit)?,
                    max_tile_references: limits.tile_references,
                },
                &mesh,
            )?;
            for hit in &mut mixed.hits {
                *hit = if *hit == 0 {
                    u32::MAX
                } else {
                    rows[(*hit - 1) as usize]
                };
            }
            let [x, y, _, _] = viewport(slot);
            for (line, pixels) in mixed.rgba.as_chunks::<{ 4 * TILE }>().0.iter().enumerate() {
                let start = ((y + line) * SIDE + x) * 4;
                rgba[start..start + pixels.len()].copy_from_slice(pixels);
            }
            layers.push(Layers {
                mesh,
                gaussians,
                hits: mixed.hits,
            });
        }
        manifest.check(&self.store.snapshot())?;
        Ok(self.current.insert(Frame {
            manifest,
            layers: layers.try_into().map_err(|_| Failure::Readback)?,
            rgba,
        }))
    }

    /// Replay a decoded manifest against its original store. Always issue a
    /// fresh generation, even for a numerically identical camera.
    pub fn replay(
        &mut self,
        gpu: &mut Headless,
        manifest: &Manifest,
        limits: Limits,
    ) -> Result<&Frame, Failure> {
        let root = self.store.snapshot();
        let [mesh, gaussian] = manifest.check(&root)?;
        if gpu.backend != manifest.backend {
            return Err(Failure::InvalidMode("backend mismatch".into()));
        }
        let Ok(Object::Gaussians(g)) = root.state().objects().get(gaussian) else {
            return Err(Failure::StaleRev);
        };
        if manifest
            .selected
            .iter()
            .any(|r| r[1] as usize > g.columns().opacity_logits.len())
        {
            return Err(Failure::StaleRev);
        }
        let index =
            SelectionIndex::at(&root, gaussian, Domain::Gaussian).map_err(Failure::Selection)?;
        let selection = index
            .explicit(manifest.selected.iter().flat_map(|&[lo, hi]| lo..hi))
            .map_err(Failure::Selection)?;
        self.render_mode(
            gpu,
            Request {
                scene_rev: manifest.scene_rev,
                mesh,
                mesh_rev: manifest.mesh_rev,
                selection: &selection,
                cameras: manifest.cameras,
            },
            limits,
            manifest.mode,
        )
    }

    /// Global half-open [left, top, right, bottom). A box cannot straddle
    /// cameras. Bind the result to the actual visibility inputs for C3.
    pub fn select(
        &self,
        reference: Reference,
        rect: [usize; 4],
    ) -> Result<FrozenSelection, Failure> {
        let frame = self.current.as_ref().ok_or(STALE)?;
        let slot = (0..4)
            .find(|&i| frame.manifest.reference(i) == Some(reference))
            .ok_or(STALE)?;
        let root = self.store.snapshot();
        let [mesh, gaussian] = frame.manifest.check(&root)?;
        let [x, y, _, _] = viewport(slot);
        let [l, t, r, b] = rect;
        if l >= r || t >= b || l < x || t < y || r > x + TILE || b > y + TILE {
            return Err(INVALID);
        }
        let mut ids = Vec::new();
        for row in t - y..b - y {
            let start = row * TILE + (l - x);
            ids.extend(
                frame.layers[slot].hits[start..start + (r - l)]
                    .iter()
                    .copied()
                    .filter(|&v| v != u32::MAX),
            );
        }
        ids.sort_unstable();
        ids.dedup();
        let view = View {
            camera: reference.camera,
            view_rev: reference.view_rev,
            layer: 1,
            depth_policy: 1,
        };
        let selection = SelectionIndex::at(&root, gaussian, Domain::Gaussian)
            .and_then(|i| i.with_view(view, &[mesh]))
            .and_then(|i| i.explicit(ids))
            .map_err(Failure::Selection)?;
        frame.manifest.check(&self.store.snapshot())?;
        Ok(selection)
    }

    pub fn pixel(&self, reference: Reference, [x, y]: [usize; 2]) -> Result<Option<u32>, Failure> {
        let selection = self.select(reference, [x, y, x.saturating_add(1), y.saturating_add(1)])?;
        Ok(selection.members().iter().next())
    }
}

fn viewport(slot: usize) -> [usize; 4] {
    [slot % 2 * TILE, slot / 2 * TILE, TILE, TILE]
}
