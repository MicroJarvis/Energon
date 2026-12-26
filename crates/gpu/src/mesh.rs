//! Mesh diagnostics over exactly one borrowed revision. See ../README.md for
//! the pixel contract. No material, vertex RGB or implicit normal generation.
use crate::{Camera, Failure, Headless, Readback, target};
use energon_core::{
    coord::{cross3, dot3, norm3},
    transaction::Root,
};
use energon_domain::{Gaussians, Mesh, Object, Scene, SceneSnapshot};
use std::{str::FromStr, sync::OnceLock};
use wgpu::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshMode {
    Shaded,
    Flat,
    Wire,
}

impl FromStr for MeshMode {
    type Err = Failure;
    fn from_str(value: &str) -> Result<Self, Failure> {
        match value {
            "shaded" => Ok(Self::Shaded),
            "flat" => Ok(Self::Flat),
            "wire" => Ok(Self::Wire),
            _ => Err(Failure::InvalidMode(value.into())),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MeshRequest<'a> {
    pub revision: u64,
    pub object: &'a str,
    pub camera: Camera,
    pub mode: MeshMode,
    /// Includes expanded live corners and the local-to-clip uniform.
    pub upload_budget: u64,
}

#[derive(Debug)]
pub struct MeshFrame {
    pub revision: u64,
    pub camera: Camera,
    pub mode: MeshMode,
    pub backend: Backend,
    pub upload_bytes: u64,
    pub pixels: Readback,
}

type Corner = [f32; 6];
type Matrix = [[f32; 4]; 4];

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

// A zero inside the normal triangle makes normalization undefined. Test for
// an open hemisphere on the unit sphere, retaining the original magnitudes
// for PV7 interpolation. The nearest point lies on an edge or in the plane.
fn check_normals(normals: [[f32; 3]; 3]) -> bool {
    let mut unit = [[0.; 3]; 3];
    for (dst, n) in unit.iter_mut().zip(normals) {
        let n = n.map(f64::from);
        let len = norm3(n);
        if !(1e-15..=1e15).contains(&len) {
            return false;
        }
        *dst = n.map(|x| x / len);
    }
    let [a, b, c] = unit;
    let separated = |axis| {
        let threshold = 1e-6 * norm3(axis);
        unit.iter().all(|&v| dot3(v, axis) > threshold)
    };
    for (p, q) in [(a, b), (b, c), (c, a)] {
        if separated(std::array::from_fn(|i| p[i] + q[i])) {
            return true;
        }
    }
    let plane = cross3(sub(b, a), sub(c, a));
    separated(plane) || separated(plane.map(|x| -x))
}

fn corners(
    mesh: &Mesh,
    mode: MeshMode,
    matrix: &Matrix,
    budget: u64,
    max_buffer: u64,
) -> Result<Vec<Corner>, Failure> {
    let count = mesh.faces().iter().count() * 3;
    if count == 0 {
        return Err(Failure::InvalidMesh("no active triangles".into()));
    }
    let size = count as u64 * size_of::<Corner>() as u64;
    if size > max_buffer || size + size_of::<Matrix>() as u64 > budget {
        return Err(Failure::ResourceLimit);
    }
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| Failure::ResourceLimit)?;
    for face in mesh.faces().iter() {
        let invalid = |reason: &str| Failure::InvalidMesh(format!("face {face}: {reason}"));
        let ids = mesh
            .triangle(face)
            .map_err(|_| invalid("invalid indices"))?;
        let mut points = [[0.; 3]; 3];
        let mut normals = [[0.; 3]; 3];
        for (i, id) in ids.into_iter().enumerate() {
            let p = mesh.position(id).map_err(|_| invalid("inactive vertex"))?;
            if !p.iter().all(|x| x.is_finite()) {
                return Err(invalid("non-finite position"));
            }
            for (r, offset) in matrix[3].iter().enumerate() {
                let bound = offset.abs()
                    + (matrix[0][r] * p[0]).abs()
                    + (matrix[1][r] * p[1]).abs()
                    + (matrix[2][r] * p[2]).abs();
                if !bound.is_finite() {
                    return Err(invalid("clip coordinates exceed f32 range"));
                }
            }
            points[i] = p;
            if mode == MeshMode::Shaded {
                normals[i] = mesh
                    .vertex_normal(id)
                    .ok()
                    .flatten()
                    .ok_or_else(|| invalid("shaded requires vertex normals"))?;
            }
        }
        let [a, b, c] = points.map(|p| p.map(f64::from));
        let n = cross3(sub(b, a), sub(c, a));
        let length = norm3(n);
        if length == 0. {
            return Err(invalid("degenerate triangle"));
        }
        match mode {
            MeshMode::Shaded if !check_normals(normals) => {
                return Err(invalid("invalid or cancelling vertex normals"));
            }
            MeshMode::Flat => normals = [n.map(|v| (v / length) as f32); 3],
            MeshMode::Wire | MeshMode::Shaded => {}
        }
        for ([x, y, z], [nx, ny, nz]) in points.into_iter().zip(normals) {
            out.push([x, y, z, nx, ny, nz]);
        }
    }
    Ok(out)
}

#[derive(Default)]
pub(crate) struct Pipelines {
    flat: OnceLock<Pipeline>,
    shaded: OnceLock<Pipeline>,
    wire: OnceLock<Pipeline>,
}

struct Pipeline {
    mode: MeshMode,
    render: RenderPipeline,
}

impl Pipelines {
    fn get(&self, device: &Device, requested: MeshMode) -> Result<&Pipeline, Failure> {
        let slot = match requested {
            MeshMode::Wire => &self.wire,
            MeshMode::Flat => &self.flat,
            MeshMode::Shaded => &self.shaded,
        };
        let pipeline = slot.get_or_init(|| Pipeline::new(device, requested));
        if pipeline.mode != requested {
            return Err(Failure::ModeMismatch {
                requested,
                actual: pipeline.mode,
            });
        }
        Ok(pipeline)
    }
}

impl Pipeline {
    fn new(device: &Device, mode: MeshMode) -> Self {
        let entry = match mode {
            MeshMode::Flat => "flat_face",
            MeshMode::Shaded => "shaded",
            MeshMode::Wire => "wire",
        };
        let shader = device.create_shader_module(include_wgsl!("../shaders/mesh.wgsl"));
        let render = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some(entry),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(VertexBufferLayout {
                    array_stride: size_of::<Corner>() as u64,
                    step_mode: VertexStepMode::Vertex,
                    attributes: &vertex_attr_array![0=>Float32x3, 1=>Float32x3],
                })],
            },
            primitive: PrimitiveState {
                front_face: FrontFace::Ccw,
                cull_mode: Some(Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(DepthStencilState {
                format: target::DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(target::COLOR.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { mode, render }
    }
}

impl Headless {
    pub fn render_mesh(
        &mut self,
        snapshot: &SceneSnapshot,
        request: MeshRequest<'_>,
    ) -> Result<MeshFrame, Failure> {
        let scene = snapshot
            .read_at(request.revision)
            .ok_or(Failure::StaleRev)?;
        self.mesh_scene(scene, request)
    }

    pub fn render_mesh_root(
        &mut self,
        root: &Root<Mesh, Gaussians>,
        request: MeshRequest<'_>,
    ) -> Result<MeshFrame, Failure> {
        if root.state().rev() != request.revision {
            return Err(Failure::StaleRev);
        }
        self.mesh_scene(root.state().objects(), request)
    }

    fn mesh_scene(&self, scene: &Scene, request: MeshRequest<'_>) -> Result<MeshFrame, Failure> {
        self.check()?;
        let Ok(Object::Mesh(mesh)) = scene.get(request.object) else {
            return Err(Failure::InvalidMesh(format!(
                "expected a mesh at {:?}",
                request.object
            )));
        };
        let camera = request.camera;
        let matrix = camera.local_to_clip(mesh.source_transform().origin_shift())?;
        let data = corners(
            mesh,
            request.mode,
            &matrix,
            request.upload_budget,
            self.device.limits().max_buffer_size,
        )?;
        let target = target::Target::new(self, camera)?;
        let pipeline = self.mesh_pipelines.get(&self.device, request.mode)?;
        self.check()?;
        let vertices = self.upload_buffer(
            data.len(),
            std::iter::once(data.as_slice()),
            BufferUsages::VERTEX,
        )?;
        let count = data.len() as u32;
        let upload_bytes = (size_of_val(data.as_slice()) + size_of::<Matrix>()) as u64;
        drop(data);
        let uniform = self.upload_buffer(
            matrix.len(),
            std::iter::once(matrix.as_slice()),
            BufferUsages::UNIFORM,
        )?;
        let group = self.device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.render.get_bind_group_layout(0),
            entries: &[BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        self.check()?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let color = target.color.create_view(&Default::default());
            let depth = target.depth.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &color,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(target::BACKGROUND),
                        store: StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &depth,
                    depth_ops: Some(Operations {
                        load: LoadOp::Clear(1.),
                        store: StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&pipeline.render);
            pass.set_bind_group(0, &group, &[]);
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.draw(0..count, 0..1);
        }
        let pixels = target.read(self, encoder)?;
        Ok(MeshFrame {
            revision: request.revision,
            camera,
            mode: pipeline.mode,
            backend: self.backend,
            upload_bytes,
            pixels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MeshMode::*;
    use energon_core::Column;
    use energon_domain::{Mat4, MeshColumns};

    fn triangle() -> MeshColumns {
        MeshColumns {
            positions: [[0., 1., 0.], [0., 0., 1.], [-2.; 3]].map(|v| Column::from_slice(&v)),
            corner_vertices: Column::from_slice(&[0, 1, 2]),
            ..Default::default()
        }
    }

    #[test]
    fn strict_mode_names() {
        for (name, mode) in [("flat", Flat), ("wire", Wire), ("shaded", Shaded)] {
            assert_eq!(name.parse(), Ok(mode));
        }
        for name in ["", "wireframe", "FLAT", "flat ", "section", "color"] {
            let error = name.parse::<MeshMode>().unwrap_err();
            assert_eq!(error.code(), "invalid_mode");
            assert_eq!(error, Failure::InvalidMode(name.into()));
        }
    }

    #[test]
    fn reject_invalid_active_geometry_and_missing_or_undefined_shading() {
        let matrix = Mat4::IDENTITY.cols.map(|c| c.map(|v| v as f32));
        let prepare = |mesh: &Mesh, mode| corners(mesh, mode, &matrix, 136, 72);
        let mut mesh = Mesh::new(triangle()).unwrap();
        assert!(prepare(&mesh, Flat).is_ok());
        assert_eq!(
            corners(&mesh, Flat, &matrix, 135, 72),
            Err(Failure::ResourceLimit)
        );
        assert_eq!(
            corners(&mesh, Flat, &matrix, 136, 71),
            Err(Failure::ResourceLimit)
        );
        assert!(matches!(
            prepare(&mesh, Shaded),
            Err(Failure::InvalidMesh(_))
        ));
        for p in [[0., 0., -2.], [f32::NAN, 1., 0.], [1., f32::INFINITY, 1.]] {
            mesh.set_position(1, p).unwrap();
            for mode in [Flat, Shaded, Wire] {
                assert_eq!(prepare(&mesh, mode).unwrap_err().code(), "invalid_mesh");
            }
        }
        mesh.delete_vertex(0).unwrap();
        assert!(matches!(prepare(&mesh, Wire), Err(Failure::InvalidMesh(_))));
        for n in [
            [0.; 3],
            [0., 0., -1.],
            [0., 0., f32::NAN],
            [0., f32::INFINITY, 1.],
        ] {
            let mut columns = triangle();
            columns.vertex_normals = Some(std::array::from_fn(|i| {
                let z = [0., 0., 1.][i];
                Column::from_slice(&[z, z, n[i]])
            }));
            let mesh = Mesh::new(columns).unwrap();
            assert!(matches!(
                prepare(&mesh, Shaded),
                Err(Failure::InvalidMesh(_))
            ));
        }
        assert!(!check_normals([[1., 0., 0.], [0., 1., 0.], [-1., -1., 0.]]));
    }

    #[test]
    #[ignore = "requires a hardware Metal or Vulkan adapter"]
    fn wrong_cached_pipeline_fails_before_drawing() {
        let mut gpu = Headless::open().unwrap();
        gpu.mesh_pipelines
            .flat
            .get_or_init(|| Pipeline::new(&gpu.device, Shaded));
        let mut scene = Scene::default();
        scene
            .insert(Object::Mesh(Mesh::new(triangle()).unwrap()))
            .unwrap();
        let snapshot = SceneSnapshot::new(4, scene);
        let camera = Camera {
            width: 16,
            height: 16,
            near_m: 1.,
            far_m: 5.,
            world_to_view: Mat4::IDENTITY,
            projection: crate::Projection::Orthographic { height_m: 2. },
        };
        let req = MeshRequest {
            revision: 4,
            object: "m1",
            camera,
            mode: Flat,
            upload_budget: 136,
        };
        let error = gpu.render_mesh(&snapshot, req).unwrap_err();
        assert_eq!(error.code(), "render_failed");
        assert_eq!(
            error,
            Failure::ModeMismatch {
                requested: Flat,
                actual: Shaded
            }
        );
    }
}
