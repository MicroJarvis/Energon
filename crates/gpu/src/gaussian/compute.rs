//! Project and blend, then optionally reuse those same sorted ellipses
//! for the G4 mesh-aware pass. Each readback has its own fence.
use super::{
    GaussianMode, GaussianRequest, Splat, reserve,
    tiles::{self, Bounds, SIDE},
};
use crate::{Camera, Failure, Headless, Projection, Readback, camera::CameraUniform};
use wgpu::*;

type Parameters = [[f32; 4]; 5];
type Pixel = [u32; 3];

pub(crate) struct Pipelines {
    project: ComputePipeline,
    blend: ComputePipeline,
    composite: ComputePipeline,
}

impl Pipelines {
    fn new(device: &Device) -> Self {
        let module = device.create_shader_module(include_wgsl!("../../shaders/gaussian.wgsl"));
        let pipeline = |name| {
            device.create_compute_pipeline(&ComputePipelineDescriptor {
                label: Some(name),
                layout: None,
                module: &module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Self {
            project: pipeline("project"),
            blend: pipeline("blend"),
            composite: pipeline("composite"),
        }
    }
}

pub(super) struct Plan {
    grid: [u32; 2],
    pixel_bytes: u64,
    base_upload: u64,
    max_refs: u32,
}

pub(super) struct ResultFrame {
    pub composite: Option<super::Composite>,
    pub pixels: Readback,
    pub expected: Vec<f32>,
    pub mask: Option<Vec<u8>>,
    pub projected: u32,
    pub references: u32,
    pub upload_bytes: u64,
}

impl Plan {
    pub fn new(
        request: GaussianRequest<'_>,
        count: usize,
        limits: &Limits,
    ) -> Result<Self, Failure> {
        let max_buffer = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        let camera = request.camera;
        let side = camera.width.max(camera.height);
        let grid = [camera.width.div_ceil(SIDE), camera.height.div_ceil(SIDE)];
        let groups = limits.max_compute_workgroups_per_dimension;
        let input_bytes = count as u64 * size_of::<Splat>() as u64;
        if side > limits.max_texture_dimension_2d.min(65535)
            || grid[0].max(grid[1]) > groups
            || count.div_ceil(64) > groups as usize
            || input_bytes > max_buffer // ellipse and bounds are each smaller
            || limits.max_compute_workgroup_size_x < 64
            || limits.max_compute_workgroup_size_y < SIDE
            || limits.max_compute_invocations_per_workgroup < SIDE * SIDE
            || limits.max_storage_buffers_per_shader_stage < 3
            || limits.max_uniform_buffer_binding_size < size_of::<Parameters>() as u64
        {
            return Err(Failure::ResourceLimit);
        }
        let pixel_bytes =
            u64::from(camera.width) * u64::from(camera.height) * size_of::<Pixel>() as u64;
        let directory = 4 * (u64::from(grid[0]) * u64::from(grid[1]) + 1);
        let base_upload = input_bytes + size_of::<Parameters>() as u64 + directory;
        if pixel_bytes > max_buffer || directory > max_buffer || base_upload > request.upload_budget
        {
            return Err(Failure::ResourceLimit);
        }
        let remaining = (request.upload_budget - base_upload).min(max_buffer - directory);
        let max_refs = u64::from(request.max_tile_references).min(remaining / 4) as u32;
        Ok(Self {
            grid,
            pixel_bytes,
            base_upload,
            max_refs,
        })
    }

    pub fn run(
        &self,
        gpu: &Headless,
        request: GaussianRequest<'_>,
        camera: CameraUniform,
        rows: Vec<Splat>,
        mesh: Option<&Readback>,
    ) -> Result<ResultFrame, Failure> {
        let pipelines = gpu
            .gaussian_pipelines
            .get_or_init(|| Pipelines::new(&gpu.device));
        gpu.check()?;
        let selection = request.mode == GaussianMode::Selection;
        let viewport = [
            request.camera.width as f32,
            request.camera.height as f32,
            u8::from(selection) as f32,
            crate::target::BACKGROUND.r as f32,
        ];
        let params: Parameters = [camera[0], camera[1], camera[2], camera[3], viewport];
        let uniform = gpu.upload_buffer(
            params.len(),
            std::iter::once(params.as_slice()),
            BufferUsages::UNIFORM,
        )?;
        let count = rows.len();
        let ellipses = storage(gpu, count as u64 * 48)?;
        let tiles = {
            let input = gpu.upload(count, std::iter::once(rows.as_slice()))?;
            drop(rows);
            let bounds = storage(gpu, count as u64 * size_of::<Bounds>() as u64)?;
            dispatch(
                gpu,
                &pipelines.project,
                [(0, &uniform), (1, &input), (2, &ellipses), (3, &bounds)],
                [count.div_ceil(64) as u32, 1],
                &bounds,
                |bytes| tiles::bin(cast(bytes)?, self.grid, self.max_refs),
            )?
        };
        let indices = gpu.upload(tiles.words.len(), std::iter::once(tiles.words.as_slice()))?;
        drop(tiles.words);
        let output = storage(gpu, self.pixel_bytes)?;
        let mut result = dispatch(
            gpu,
            &pipelines.blend,
            [(0, &uniform), (2, &ellipses), (4, &indices), (5, &output)],
            self.grid,
            &output,
            |bytes| {
                let (pixels, expected, mask) = unpack(request.camera, selection, cast(bytes)?)?;
                Ok(ResultFrame {
                    composite: None,
                    pixels,
                    expected,
                    mask,
                    projected: tiles.visible,
                    references: tiles.references,
                    upload_bytes: self.base_upload + 4 * u64::from(tiles.references),
                })
            },
        )?;
        drop(output);
        if let Some(mesh) = mesh {
            let mut surface = reserve(mesh.depth.len())?;
            for (&rgba, &z) in mesh.rgba.as_chunks::<4>().0.iter().zip(&mesh.depth) {
                surface.push([u32::from_le_bytes(rgba), z.to_bits(), 0]);
            }
            let mixed = gpu.upload_buffer(
                surface.len(),
                std::iter::once(surface.as_slice()),
                BufferUsages::STORAGE | BufferUsages::COPY_SRC,
            )?;
            result.composite = Some(dispatch(
                gpu,
                &pipelines.composite,
                [(0, &uniform), (2, &ellipses), (4, &indices), (5, &mixed)],
                self.grid,
                &mixed,
                |bytes| {
                    let mut rgba = reserve(surface.len() * 4)?;
                    let mut hits = reserve(surface.len())?;
                    for &[color, _, hit] in cast::<Pixel>(bytes)? {
                        if color >> 24 != 255 || hit as usize > count {
                            return Err(Failure::Readback);
                        }
                        rgba.extend(color.to_le_bytes());
                        hits.push(hit);
                    }
                    Ok(super::Composite { rgba, hits })
                },
            )?);
            result.upload_bytes += self.pixel_bytes;
        }
        Ok(result)
    }
}

fn storage(gpu: &Headless, size: u64) -> Result<Buffer, Failure> {
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("Gaussian storage"),
        size,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    gpu.check()?;
    Ok(buffer)
}

fn dispatch<T>(
    gpu: &Headless,
    pipeline: &ComputePipeline,
    buffers: [(u32, &Buffer); 4],
    grid: [u32; 2],
    output: &Buffer,
    unpack: impl FnOnce(&[u8]) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let group = gpu.device.create_bind_group(&BindGroupDescriptor {
        label: Some("Gaussian compute"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &buffers.map(|(binding, buffer)| BindGroupEntry {
            binding,
            resource: buffer.as_entire_binding(),
        }),
    });
    gpu.check()?;
    let readback = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("Gaussian readback"),
        size: output.size(),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    gpu.check()?;
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(grid[0], grid[1], 1);
    }
    encoder.copy_buffer_to_buffer(output, 0, &readback, 0, output.size());
    gpu.check()?;
    gpu.submit_and_read(encoder, readback, Device::poll, unpack)
}

fn cast<T: bytemuck::Pod>(bytes: &[u8]) -> Result<&[T], Failure> {
    bytemuck::try_cast_slice(bytes).map_err(|_| Failure::Readback)
}

type Planes = (Readback, Vec<f32>, Option<Vec<u8>>);

fn unpack(camera: Camera, selection: bool, values: &[Pixel]) -> Result<Planes, Failure> {
    let n = values.len();
    let mut rgba = reserve(4 * n)?;
    let mut depth = reserve(n)?;
    let mut expected = reserve(n)?;
    let mut mask = selection.then(|| reserve(n)).transpose()?;
    let near = f64::from(camera.near_m as f32);
    let far = f64::from(camera.far_m as f32);
    for &[color, bits, selected] in values {
        let d = f32::from_bits(bits);
        let z = if d == 0. {
            1.
        } else {
            let d = f64::from(d);
            if !(near..far).contains(&d) {
                return Err(Failure::Readback);
            }
            let factor = match camera.projection {
                Projection::Orthographic { .. } => 1.,
                Projection::Perspective { .. } => far / d,
            };
            (((d - near) / (far - near) * factor) as f32).min(1f32.next_down())
        };
        let pixel = color.to_le_bytes();
        if pixel[3] != 255 || selected > u32::from(selection) {
            return Err(Failure::Readback);
        }
        rgba.extend_from_slice(&pixel);
        depth.push(z);
        expected.push(d);
        if let Some(m) = mask.as_mut() {
            m.push(selected as u8);
        }
    }
    Ok((
        Readback {
            width: camera.width,
            height: camera.height,
            rgba,
            depth,
        },
        expected,
        mask,
    ))
}
