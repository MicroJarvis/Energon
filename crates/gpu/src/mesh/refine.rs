//! Hardware coverage queries for faces with a nonzero packing bound.
use super::{Pipeline, exact::Intersection, plane::Plane};
use crate::{Camera, Failure, Headless, Projection, target::Target};
use wgpu::*;

#[derive(Debug, PartialEq)]
pub(super) struct Pending {
    pub index: u32,
    pub points: [[f32; 3]; 3],
    pub plane: Plane,
}

/// Per-frame diagnostics. Counts are face/pixel pairs unless marked unique.
/// Mesh upload fields account for the ordinary vertex stream and uniform.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct DepthStats {
    /// Bytes allocated for the expanded mesh vertex stream.
    pub vertex_bytes: u64,
    /// Bytes allocated for the mesh camera uniform.
    pub uniform_bytes: u64,
    pub uncertain_faces: usize,
    pub covered: usize,
    pub exact: usize,
    pub unique_pixels: usize,
    pub corrected: usize,
    pub scratch_peak_bytes: u64,
    pub readback_bytes: u64,
    pub patch_bytes: u64,
}

pub(super) struct Query<'a> {
    pub gpu: &'a Headless,
    pub target: &'a Target,
    pub vertices: &'a Buffer,
    pub uniform: &'a Buffer,
    pub faces: &'a [Pending],
    pub camera: Camera,
    pub shift: [f64; 3],
}

type Sample = [u32; 3];

impl Query<'_> {
    // No depth winner is assumed. Count every coverage invocation, even
    // with a zero/invalid packed quotient. Overflow retries the whole
    // query, never a prefix of candidates.
    fn collect(&self, stats: &mut DepthStats) -> Result<Vec<Sample>, Failure> {
        let gpu = self.gpu;
        let device = &gpu.device;
        let pipeline = &gpu
            .mesh_pipelines
            .collect
            .get_or_init(|| Pipeline::hybrid(device, "collect"))
            .render;
        let limits = device.limits();
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        let mut capacity = 256u64;
        loop {
            let size = 8 + capacity * 12;
            if size > limit {
                return Err(Failure::ResourceLimit);
            }
            let buffer = |usage| {
                device.create_buffer(&BufferDescriptor {
                    label: Some("depth candidates"),
                    size,
                    usage,
                    mapped_at_creation: false,
                })
            };
            let queries =
                buffer(BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC);
            let readback = buffer(BufferUsages::COPY_DST | BufferUsages::MAP_READ);
            let group = device.create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: self.uniform.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: queries.as_entire_binding(),
                    },
                ],
            });
            gpu.check()?;
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.clear_buffer(&queries, 0, None);
            {
                let color = self.target.color.create_view(&Default::default());
                let depth = self.target.depth.create_view(&Default::default());
                let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: &color,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations {
                            load: LoadOp::Clear(Color::TRANSPARENT),
                            store: StoreOp::Discard,
                        },
                    })],
                    depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                        view: &depth,
                        depth_ops: Some(Operations {
                            load: LoadOp::Clear(1.),
                            store: StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                    ..Default::default()
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.set_vertex_buffer(0, self.vertices.slice(..));
                let mut faces = self.faces.iter().peekable();
                while let Some(face) = faces.next() {
                    let mut end = face.index + 1;
                    while faces.next_if(|f| f.index == end).is_some() {
                        end += 1;
                    }
                    pass.draw(0..3, face.index..end);
                }
            }
            encoder.copy_buffer_to_buffer(&queries, 0, &readback, 0, size);
            stats.scratch_peak_bytes = size * 2;
            stats.readback_bytes += size;
            let (count, rows) = gpu.submit_and_read(encoder, readback, Device::poll, |bytes| {
                let words: &[u32] =
                    bytemuck::try_cast_slice(bytes).map_err(|_| Failure::Readback)?;
                let count = u64::from(words[0]);
                let mut rows = Vec::new();
                if words[1] != 0 || count > capacity {
                    if count <= capacity {
                        return Err(Failure::ResourceLimit);
                    }
                } else {
                    rows.try_reserve_exact(count as usize)
                        .map_err(|_| Failure::ResourceLimit)?;
                    rows.extend_from_slice(&words[2..].as_chunks::<3>().0[..count as usize]);
                }
                Ok((count, rows))
            })?;
            if count <= capacity {
                return Ok(rows);
            }
            capacity = count;
        }
    }

    pub fn corrections(
        &self,
        budget: u64,
        stats: &mut DepthStats,
    ) -> Result<Option<Buffer>, Failure> {
        if self.faces.is_empty() {
            return Ok(None);
        }
        stats.uncertain_faces = self.faces.len();
        let mut rows = self.collect(stats)?;
        rows.sort_unstable();
        rows.dedup();
        stats.covered = rows.len();
        let perspective = matches!(self.camera.projection, Projection::Perspective { .. });
        let mut pixels = Vec::new();
        let mut count = 0;
        let mut faces = self.faces.iter().peekable();
        let mut exact = None;
        for i in 0..rows.len() {
            let [id, pixel, bits] = rows[i];
            while faces.next_if(|f| f.index < id).is_some() {
                exact = None;
            }
            let face = faces
                .peek()
                .filter(|f| f.index == id)
                .ok_or(Failure::Readback)?;
            let (x, y) = (pixel & 65535, pixel >> 16);
            if x >= self.camera.width || y >= self.camera.height {
                return Err(Failure::Readback);
            }
            if face.plane.certified(x, y, perspective, bits) {
                continue;
            }
            let plane = exact
                .get_or_insert_with(|| Intersection::new(face.points, self.camera, self.shift));
            let depth = plane.depth(x, y);
            pixels.try_reserve(1).map_err(|_| Failure::ResourceLimit)?;
            pixels.push(pixel);
            if depth != bits {
                rows[count] = [id, pixel, depth];
                count += 1;
            }
        }
        stats.exact = pixels.len();
        pixels.sort_unstable();
        pixels.dedup();
        stats.unique_pixels = pixels.len();
        stats.corrected = count;
        if count == 0 {
            return Ok(None);
        }
        stats.patch_bytes = count as u64 * 12;
        let limits = self.gpu.device.limits();
        if stats.patch_bytes
            > budget
                .min(limits.max_buffer_size)
                .min(limits.max_storage_buffer_binding_size)
        {
            return Err(Failure::ResourceLimit);
        }
        self.gpu
            .upload(count, std::iter::once(&rows[..count]))
            .map(Some)
    }
}
