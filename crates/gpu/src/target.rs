//! Single-sample render targets, copied together under one fence.
use crate::{Camera, Failure, Headless};
use wgpu::*;

pub(crate) const COLOR: TextureFormat = TextureFormat::Rgba8UnormSrgb;
pub(crate) const DEPTH: TextureFormat = TextureFormat::Depth32Float;
pub(crate) const BACKGROUND: Color = Color {
    r: 0.125,
    g: 0.125,
    b: 0.125,
    a: 1.,
};

/// Tightly packed top-left rows. RGB is sRGB8, alpha linear. Depth is NDC
/// [0,1], with 1 reserved for uncovered pixels, including the far plane.
#[derive(Debug, PartialEq)]
pub struct Readback {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub depth: Vec<f32>,
}

pub(crate) struct Target {
    pub color: Texture,
    pub depth: Texture,
    stride: u32,
    plane: u64,
}

impl Target {
    pub fn new(gpu: &Headless, camera: Camera, hybrid: bool) -> Result<Self, Failure> {
        let limits = gpu.device.limits();
        let size = Extent3d {
            width: camera.width,
            height: camera.height,
            depth_or_array_layers: 1,
        };
        if size.width.max(size.height) > limits.max_texture_dimension_2d {
            return Err(Failure::ResourceLimit);
        }
        let stride = (size.width * 4).next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT);
        let plane = u64::from(stride) * u64::from(size.height);
        if !hybrid && plane * 2 > limits.max_buffer_size {
            return Err(Failure::ResourceLimit);
        }
        let texture = |format| {
            gpu.device.create_texture(&TextureDescriptor {
                label: Some("diagnostic tile"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format,
                usage: TextureUsages::RENDER_ATTACHMENT
                    | if hybrid {
                        TextureUsages::TEXTURE_BINDING
                    } else {
                        TextureUsages::COPY_SRC
                    },
                view_formats: &[],
            })
        };
        let target = Self {
            color: texture(if hybrid {
                TextureFormat::Rgba32Uint
            } else {
                COLOR
            }),
            depth: texture(DEPTH),
            stride,
            plane,
        };
        gpu.check()?;
        Ok(target)
    }

    pub fn read(self, gpu: &Headless, mut encoder: CommandEncoder) -> Result<Readback, Failure> {
        let buffer = gpu.device.create_buffer(&BufferDescriptor {
            label: Some("color + depth"),
            size: self.plane * 2,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        gpu.check()?;
        let size = self.color.size();
        for (texture, offset) in [(&self.color, 0), (&self.depth, self.plane)] {
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: TexelCopyBufferLayout {
                        offset,
                        bytes_per_row: Some(self.stride),
                        rows_per_image: None,
                    },
                },
                size,
            );
        }
        gpu.submit_and_read(encoder, buffer, Device::poll, |bytes| self.unpack(bytes))
    }

    fn unpack(&self, bytes: &[u8]) -> Result<Readback, Failure> {
        let size = self.color.size();
        let (color, depth) = bytes.split_at(self.plane as usize);
        let stride = self.stride as usize;
        let mut rgba = Vec::with_capacity((size.width * size.height * 4) as usize);
        let mut values = Vec::with_capacity((size.width * size.height) as usize);
        let len = size.width as usize * 4;
        for (rgb, z) in color.chunks_exact(stride).zip(depth.chunks_exact(stride)) {
            rgba.extend_from_slice(&rgb[..len]);
            values.extend(
                z[..len]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes),
            );
        }
        if !values.iter().all(|v| (0.0..=1.0).contains(v)) {
            return Err(Failure::Readback);
        }
        Ok(Readback {
            width: size.width,
            height: size.height,
            rgba,
            depth: values,
        })
    }
}
