//! Headless GPU probe, mesh and Gaussian diagnostics.
//! Every frame borrows exactly one CPU snapshot and owns its GPU resources.
mod camera;
pub mod four_view;
pub mod gaussian;
pub mod importance;
mod mesh;
pub mod pruning;
mod target;
pub use camera::{Camera, Projection};
pub use gaussian::{
    GaussianFrame, GaussianMode, GaussianRequest, HybridFrame, HybridRequest, HybridUploadBreakdown,
};
pub use importance::{
    GaussianImportance, IMPORTANCE_REDUCTION, ImportanceCameraSet, ImportanceError,
    ImportanceReport, ImportanceSet, ImportanceView, SpzPsnrReport, SpzPsnrView,
    compute_importance, compute_multiview_importance, verify_spz_psnr, verify_spz_psnr_14_view,
    verify_spz_psnr_14_view_with_frames,
};
pub use mesh::{DepthStats, MeshFrame, MeshMode, MeshRequest};
pub use target::Readback;

use energon_core::{Column, transaction::Root};
use energon_domain::{Gaussians, Mesh, Object, Scene, SceneSnapshot};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, OnceLock, mpsc},
    time::Duration,
};
use wgpu::*;

pub const SIDE: u32 = 64;
const ROW: u32 = SIDE * 4;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Storage(energon_core::StorageError),
    InvalidMode(String),
    ModeMismatch {
        requested: MeshMode,
        actual: MeshMode,
    },
    InvalidCamera(&'static str),
    InvalidMesh(String),
    InvalidGaussian(String),
    InvalidHeatmap,
    Selection(energon_domain::selection::SelectionError),
    StaleRev,
    NoAdapter(String),
    NoDevice(String),
    DeviceLost(String),
    ResourceLimit,
    Driver(String),
    Timeout,
    Readback,
}

impl Failure {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidMode(_) => "invalid_mode",
            Self::InvalidCamera(_) => "invalid_camera",
            Self::InvalidMesh(_) => "invalid_mesh",
            Self::InvalidGaussian(_) => "invalid_gaussian",
            Self::InvalidHeatmap => "invalid_heatmap",
            Self::Selection(e) => match e {
                energon_domain::selection::SelectionError::Storage(e) => e.code(),
                energon_domain::selection::SelectionError::StaleView => "stale_view",
                energon_domain::selection::SelectionError::StaleRev => "stale_rev",
                energon_domain::selection::SelectionError::StaleSelection
                | energon_domain::selection::SelectionError::StaleTopology => "stale_selection",
                _ => "invalid_selection",
            },
            Self::Storage(e) => e.code(),
            Self::StaleRev => "stale_rev",
            Self::ResourceLimit => "resource_limit",
            Self::ModeMismatch { .. }
            | Self::NoAdapter(_)
            | Self::NoDevice(_)
            | Self::DeviceLost(_)
            | Self::Driver(_)
            | Self::Timeout
            | Self::Readback => "render_failed",
        }
    }
}

#[derive(Debug)]
pub struct Frame {
    pub revision: u64,
    pub backend: Backend,
    pub upload_bytes: u64,
    pub rgba: Vec<u8>,
}

pub struct Headless {
    device: Device,
    queue: Queue,
    pipeline: RenderPipeline,
    mesh_pipelines: mesh::Pipelines,
    gaussian_pipelines: OnceLock<gaussian::Pipelines>,
    backend: Backend,
    adapter_name: String,
    fault: Arc<OnceLock<Failure>>,
}

struct Points<'a> {
    xyz: &'a [Column<f32>; 3],
    mask: &'a Column<u32>,
    kind: u32,
}

fn columns(scene: &Scene) -> impl Iterator<Item = Points<'_>> {
    scene
        .iter()
        .map(|(_, obj)| match obj {
            Object::Mesh(m) => Points {
                xyz: &m.columns().positions,
                mask: m.vertices().words(),
                kind: 0,
            },
            Object::Gaussians(g) => Points {
                xyz: &g.columns().centers,
                mask: g.active().words(),
                kind: 1,
            },
        })
        .filter(|p| !p.xyz[0].is_empty())
}

// Reject the entire upload before allocating the first buffer.
fn preflight(scene: &Scene, max_column: u64, budget: u64) -> Result<u64, Failure> {
    let mut total = 0u64;
    for points in columns(scene) {
        let bytes = points.xyz[0].len() as u64 * 4;
        let mask = points.mask.len() as u64 * 4;
        if bytes > max_column || mask > max_column {
            return Err(Failure::ResourceLimit);
        }
        total = total
            .checked_add(3 * bytes + mask)
            .filter(|&n| n <= budget)
            .ok_or(Failure::ResourceLimit)?;
    }
    Ok(total)
}

impl Headless {
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn open() -> Result<Self, Failure> {
        let backends = if cfg!(target_vendor = "apple") {
            Backends::METAL
        } else {
            Backends::VULKAN
        };
        let instance = Instance::new(InstanceDescriptor {
            backends,
            ..InstanceDescriptor::new_without_display_handle()
        });
        let adapter =
            pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
                .map_err(|e| Failure::NoAdapter(e.to_string()))?;
        let info = adapter.get_info();
        if info.device_type == DeviceType::Cpu {
            return Err(Failure::NoAdapter("software adapter".into()));
        }
        let (device, queue) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))
                .map_err(|e| Failure::NoDevice(e.to_string()))?;
        let fault = Arc::new(OnceLock::new());
        let lost = fault.clone();
        device.set_device_lost_callback(move |reason, message| {
            let _ = lost.set(Failure::DeviceLost(format!("{reason:?} {message}")));
        });
        let errors = fault.clone();
        device.on_uncaptured_error(Arc::new(move |e: Error| {
            let _ = errors.set(match e {
                Error::OutOfMemory { .. } => Failure::ResourceLimit,
                _ => Failure::Driver(e.to_string()),
            });
        }));
        let shader = device.create_shader_module(include_wgsl!("../shaders/probe.wgsl"));
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("G1 points"),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: PrimitiveState {
                topology: PrimitiveTopology::PointList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let gpu = Self {
            device,
            queue,
            pipeline,
            mesh_pipelines: Default::default(),
            gaussian_pipelines: OnceLock::new(),
            backend: info.backend,
            adapter_name: info.name,
            fault,
        };
        gpu.check()?;
        Ok(gpu)
    }

    fn check(&self) -> Result<(), Failure> {
        self.fault.get().map_or(Ok(()), |e| Err(e.clone()))
    }

    fn upload<T: bytemuck::Pod>(
        &self,
        len: usize,
        chunks: impl Iterator<Item = impl AsRef<[T]>>,
    ) -> Result<Buffer, Failure> {
        self.upload_buffer(len, chunks, BufferUsages::STORAGE)
    }

    fn upload_buffer<T: bytemuck::Pod>(
        &self,
        len: usize,
        chunks: impl Iterator<Item = impl AsRef<[T]>>,
        usage: BufferUsages,
    ) -> Result<Buffer, Failure> {
        self.upload_checked(len, chunks.map(Ok), usage)
    }

    fn upload_checked<T: bytemuck::Pod>(
        &self,
        len: usize,
        chunks: impl Iterator<Item = Result<impl AsRef<[T]>, energon_core::StorageError>>,
        usage: BufferUsages,
    ) -> Result<Buffer, Failure> {
        let buffer = self.device.create_buffer(&BufferDescriptor {
            label: Some("read-only CPU data"),
            size: (len * size_of::<T>()) as u64,
            usage,
            mapped_at_creation: true,
        });
        self.check()?;
        {
            let mut view = buffer
                .slice(..)
                .get_mapped_range_mut()
                .map_err(|_| Failure::ResourceLimit)?;
            let mut offset = 0;
            for chunk in chunks {
                let chunk = chunk?;
                let bytes = bytemuck::cast_slice(chunk.as_ref());
                view.slice(offset..offset + bytes.len())
                    .copy_from_slice(bytes);
                offset += bytes.len();
            }
            debug_assert_eq!(offset, view.len());
        }
        buffer.unmap();
        Ok(buffer)
    }

    pub fn render(
        &mut self,
        snapshot: &SceneSnapshot,
        revision: u64,
        budget: u64,
    ) -> Result<Frame, Failure> {
        let scene = snapshot.read_at(revision).ok_or(Failure::StaleRev)?;
        self.render_scene(scene, revision, budget, Device::poll)
    }

    /// Borrow a pinned transaction root directly. Never reacquire the live
    /// writer or pair an earlier object table with a newer revision.
    pub fn render_root(
        &mut self,
        root: &Root<Mesh, Gaussians>,
        revision: u64,
        budget: u64,
    ) -> Result<Frame, Failure> {
        if root.state().rev() != revision {
            return Err(Failure::StaleRev);
        }
        self.render_scene(root.state().objects(), revision, budget, Device::poll)
    }

    fn render_scene(
        &mut self,
        scene: &Scene,
        revision: u64,
        budget: u64,
        poll: impl FnOnce(&Device, PollType) -> Result<PollStatus, PollError>,
    ) -> Result<Frame, Failure> {
        self.check()?;
        let limits = self.device.limits();
        let max_column = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        let upload_bytes = preflight(scene, max_column, budget)?;
        let layout = self.pipeline.get_bind_group_layout(0);
        let mut draws = Vec::new();
        for p in columns(scene) {
            let [x, y, z] = p.xyz;
            let buffers = [
                self.upload_checked(x.len(), x.chunks(), BufferUsages::STORAGE)?,
                self.upload_checked(y.len(), y.chunks(), BufferUsages::STORAGE)?,
                self.upload_checked(z.len(), z.chunks(), BufferUsages::STORAGE)?,
                self.upload_checked(p.mask.len(), p.mask.chunks(), BufferUsages::STORAGE)?,
            ];
            let entries = [0, 1, 2, 3].map(|binding| BindGroupEntry {
                binding,
                resource: buffers[binding as usize].as_entire_binding(),
            });
            let group = self.device.create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: &layout,
                entries: &entries,
            });
            self.check()?;
            draws.push((group, x.len() as u32, p.kind));
        }
        let size = Extent3d {
            width: SIDE,
            height: SIDE,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: FORMAT,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let readback = self.device.create_buffer(&BufferDescriptor {
            label: None,
            size: u64::from(ROW * SIDE),
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        self.check()?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let view = texture.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::BLACK),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            for (group, count, kind) in &draws {
                pass.set_bind_group(0, group, &[]);
                pass.draw(0..*count, *kind..*kind + 1);
            }
        }
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &readback,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(ROW),
                    rows_per_image: None,
                },
            },
            size,
        );
        let rgba = self.submit_and_read(encoder, readback, poll, |bytes| Ok(bytes.to_vec()))?;
        Ok(Frame {
            revision,
            backend: self.backend,
            upload_bytes,
            rgba,
        })
    }

    fn submit_and_read<T>(
        &self,
        encoder: CommandEncoder,
        readback: Buffer,
        poll: impl FnOnce(&Device, PollType) -> Result<PollStatus, PollError>,
        unpack: impl FnOnce(&[u8]) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let submission = self.queue.submit([encoder.finish()]);
        self.check()?;
        let (sender, receiver) = mpsc::channel();
        let slice = readback.slice(..);
        slice.map_async(MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        let wait = PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(WAIT),
        };
        // Native wgpu 30 can unwind on a failed fence instead of returning
        // PollError. Only the poll call crosses this boundary. Never touch a
        // mapped range or reuse this device after an unwind.
        let result = catch_unwind(AssertUnwindSafe(|| poll(&self.device, wait)));
        check_wait(&self.fault, result)?;
        receiver
            .try_recv()
            .map_err(|_| Failure::Readback)?
            .map_err(|_| Failure::Readback)?;
        let frame = unpack(&slice.get_mapped_range().map_err(|_| Failure::Readback)?);
        readback.unmap();
        self.check()?;
        frame
    }
}

fn check_wait(
    fault: &OnceLock<Failure>,
    result: std::thread::Result<Result<PollStatus, PollError>>,
) -> Result<(), Failure> {
    // Preserve a typed callback failure if it arrived during the wait.
    if let Some(error) = fault.get() {
        return Err(error.clone());
    }
    match result {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(PollError::Timeout)) => Err(Failure::Timeout),
        Ok(Err(e)) => Err(Failure::Driver(e.to_string())),
        Err(_) => Err(fault
            .get_or_init(|| Failure::Driver("fatal error waiting for GPU submission".into()))
            .clone()),
    }
}

impl From<energon_core::StorageError> for Failure {
    fn from(error: energon_core::StorageError) -> Self {
        Self::Storage(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_core::PAGE_LEN;
    use energon_domain::{Mesh, MeshColumns};

    fn mesh_scene(rows: usize) -> Scene {
        let mut scene = Scene::default();
        let mut x = Column::filled(rows, 2.);
        if rows > 0 {
            x.set(rows - 1, 1. / SIDE as f32).unwrap();
        }
        let mesh = Mesh::new(MeshColumns {
            positions: [
                x,
                Column::filled(rows, 1. / SIDE as f32),
                Column::filled(rows, 0.5),
            ],
            ..Default::default()
        })
        .unwrap();
        scene.insert(Object::Mesh(mesh)).unwrap();
        scene
    }

    #[test]
    fn preflight_counts_mask_words_and_exact_limits() {
        assert_eq!(preflight(&mesh_scene(0), 0, 0), Ok(0));
        let scene = mesh_scene(33);
        assert_eq!(preflight(&scene, 132, 404), Ok(404));
        assert_eq!(preflight(&scene, 131, 404), Err(Failure::ResourceLimit));
        assert_eq!(preflight(&scene, 132, 403), Err(Failure::ResourceLimit));
    }

    #[test]
    fn wait_timeout_is_not_a_permanent_device_error() {
        let fault = OnceLock::new();
        assert_eq!(
            check_wait(&fault, Ok(Err(PollError::Timeout))),
            Err(Failure::Timeout)
        );
        assert!(fault.get().is_none());
    }

    #[test]
    #[ignore = "requires a hardware Metal or Vulkan adapter"]
    fn fatal_wait_discards_frame_and_preserves_cpu_pages() {
        let snapshot = SceneSnapshot::new(7, mesh_scene(1));
        let scene = snapshot.read_at(7).unwrap();
        let Object::Mesh(mesh) = scene.get("m1").unwrap() else {
            panic!()
        };
        let pages: Vec<_> = mesh.columns().positions[0].page_ids().collect();
        for callback in [
            Some(Failure::DeviceLost("injected loss".into())),
            Some(Failure::ResourceLimit),
            None,
        ] {
            let mut gpu = Headless::open().unwrap();
            let fault = gpu.fault.clone();
            let mut waited = false;
            // Submit and schedule mapping for real. Inject the fatal wgpu
            // path exactly where the backend would wait on its fence.
            let result = gpu.render_scene(scene, 7, 16, |_, wait| {
                waited = matches!(
                    wait,
                    PollType::Wait {
                        submission_index: Some(_),
                        ..
                    }
                );
                if let Some(error) = callback.clone() {
                    fault.set(error).unwrap();
                }
                panic!("injected fatal device poll")
            });
            assert!(waited);
            let error = result.unwrap_err();
            match callback {
                Some(expected) => assert_eq!(error, expected),
                None => assert!(matches!(error, Failure::Driver(_))),
            }
            assert_eq!(gpu.render(&snapshot, 7, 16).unwrap_err(), error);
            assert!(
                mesh.columns().positions[0]
                    .page_ids()
                    .eq(pages.iter().copied())
            );
            assert_eq!(mesh.position(0).unwrap(), [1. / 64., 1. / 64., 0.5]);
        }
    }

    #[test]
    #[ignore = "requires a hardware Metal or Vulkan adapter"]
    fn hardware_readback_and_device_loss_leave_cpu_snapshot_unchanged() {
        let snapshot = SceneSnapshot::new(42, mesh_scene(PAGE_LEN + 1));
        let scene = snapshot.read_at(42).unwrap();
        let Object::Mesh(mesh) = scene.get("m1").unwrap() else {
            panic!()
        };
        let pages: Vec<_> = mesh.columns().positions[0].page_ids().collect();
        let mut gpu = Headless::open().unwrap();
        assert_eq!(gpu.render(&snapshot, 41, 0).unwrap_err(), Failure::StaleRev);
        assert_eq!(
            gpu.render(&snapshot, 42, 0).unwrap_err(),
            Failure::ResourceLimit
        );
        let frame = gpu.render(&snapshot, 42, u64::MAX).unwrap();
        assert_eq!(frame.revision, 42);
        assert_eq!(frame.rgba.len(), 64 * 64 * 4);
        assert_eq!(
            frame
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .filter(|p| *p == [255, 0, 0, 255])
                .count(),
            1
        );
        assert_eq!(&frame.rgba[(31 * 64 + 32) * 4..][..4], &[255, 0, 0, 255]);
        let empty = SceneSnapshot::new(43, Scene::default());
        let blank = gpu.render(&empty, 43, 0).unwrap();
        assert!(
            blank
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .all(|p| p == [0, 0, 0, 255])
        );
        assert_eq!(
            gpu.render(&snapshot, 42, u64::MAX).unwrap().rgba,
            frame.rgba
        );
        gpu.device.destroy();
        let _ = gpu.device.poll(PollType::Poll);
        let error = gpu.render(&snapshot, 42, u64::MAX).unwrap_err();
        assert!(matches!(error, Failure::DeviceLost(_)), "{error:?}");
        assert!(mesh.columns().positions[0].page_ids().eq(pages));
        assert_eq!(
            mesh.position(PAGE_LEN as u32).unwrap(),
            [1. / 64., 1. / 64., 0.5]
        );
    }
}
