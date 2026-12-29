//! Mesh diagnostics over exactly one borrowed revision. See ../README.md for
//! the pixel contract. No material, vertex RGB or implicit normal generation.
use crate::{Camera, Failure, Headless, Readback, camera::CameraUniform, target};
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

const CORNER_FLOATS: usize = 6;
const FACE_FLOATS: usize = 3 * 3 + 3 + 4 + 4 + 2;

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

// Expand (B-A) x (C-A) before subtracting. Each product of two finite
// f32 coordinates is exact in f64 (at most 48 significant bits). Grow a
// nonoverlapping expansion with TwoSum so even total cancellation of the
// leading terms preserves the exact zero test. No area cutoff is needed.
fn area_vector(points: [[f32; 3]; 3]) -> [f64; 3] {
    let [a, b, c] = points.map(|p| p.map(f64::from));
    std::array::from_fn(|axis| {
        let i = (axis + 1) % 3;
        let j = (axis + 2) % 3;
        let terms = [
            a[i] * b[j],
            -a[j] * b[i],
            b[i] * c[j],
            -b[j] * c[i],
            c[i] * a[j],
            -c[j] * a[i],
        ];
        let mut parts = [0.; 6];
        let mut len = 0;
        for mut high in terms {
            let mut next = 0;
            for k in 0..len {
                let x = parts[k];
                let sum = high + x;
                let large = sum - x;
                let low = (high - large) + (x - (sum - large));
                if low != 0. {
                    parts[next] = low;
                    next += 1;
                }
                high = sum;
            }
            parts[next] = high;
            len = next + 1;
        }
        parts[..len].iter().sum()
    })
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

// In view coordinates the undistorted plane is n·(x,y,-d) = -k.
// One pixel at w=1 spans s metres. Hence d*n.z = k + w*s*(n.x*u - n.y*v)
// for a sample (u,v) relative to the viewport centre, w = 1 or d.
struct Rays {
    normals: energon_domain::Mat3,
    step: f64,
    center: [f64; 2],
    perspective: bool,
}

impl Rays {
    fn new(camera: Camera) -> Result<Self, Failure> {
        let projection = camera.view_to_clip()?;
        let normals = camera
            .world_to_view
            .linear()
            .try_inverse()
            .map_err(|_| Failure::InvalidCamera("singular view"))?
            .transpose();
        Ok(Self {
            normals,
            step: 2. / (camera.height as f64 * projection.cols[1][1]),
            center: [camera.width as f64 * 0.5, camera.height as f64 * 0.5],
            perspective: matches!(camera.projection, crate::Projection::Perspective { .. }),
        })
    }

    fn plane(&self, normal: [f64; 3], point: [f64; 3]) -> ([f64; 4], [f32; 2]) {
        let n = self.normals.mul_vec3(normal);
        // Move the origin to a sample near a vertex. Only the coordinate
        // system moves: fragment offsets are exact integers on this grid.
        let w = if self.perspective { -point[2] } else { 1. };
        let origin = std::array::from_fn(|i| {
            let c = self.center[i];
            let axis = if i == 0 { point[0] } else { -point[1] };
            let delta = if w > 0. { axis / (self.step * w) } else { 0. };
            ((c + delta).floor().clamp(0., 2. * c - 1.) + 0.5) as f32
        });
        let x = (f64::from(origin[0]) - self.center[0]) * self.step;
        let y = (self.center[1] - f64::from(origin[1])) * self.step;
        // Translate before expanding the constant. For perspective the
        // shift instead belongs to the coefficient multiplying d.
        let (den, num) = if self.perspective {
            (n[2] - (n[0] * x + n[1] * y), -dot3(n, point))
        } else {
            (n[2], dot3(n, sub([x, y, 0.], point)))
        };
        let terms = [n[0] * self.step, -n[1] * self.step, den, num];
        // Preserve binary factors shared by the slopes and denominator.
        // Leave room for both products anywhere in the viewport, including
        // planes parallel to the optical axis.
        let bound = terms[0].abs() * (2. * self.center[0])
            + terms[1].abs() * (2. * self.center[1])
            + den.abs().max(num.abs());
        let magnitude = if n[2].abs() * f64::from(f32::MAX) > bound {
            n[2].abs()
        } else {
            bound
        };
        let mut scale = f64::from_bits(magnitude.to_bits() & (0x7ff << 52));
        if bound > scale * f64::from(f32::MAX) {
            scale *= 2.;
        }
        (terms.map(|v| v / scale), origin)
    }
}

fn corners(
    mesh: &Mesh,
    mode: MeshMode,
    camera: &CameraUniform,
    view: Option<&energon_domain::Mat4>,
    rays: Option<&Rays>,
    budget: u64,
    max_buffer: u64,
) -> Result<Vec<f32>, Failure> {
    let stride = if rays.is_some() {
        FACE_FLOATS
    } else {
        3 * CORNER_FLOATS
    };
    let count = mesh.faces().count()? * stride;
    if count == 0 {
        return Err(Failure::InvalidMesh("no active triangles".into()));
    }
    let size = count as u64 * size_of::<f32>() as u64;
    if size > max_buffer || size + size_of::<CameraUniform>() as u64 > budget {
        return Err(Failure::ResourceLimit);
    }
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| Failure::ResourceLimit)?;
    for face in mesh.faces().iter()? {
        let invalid = |reason: &str| Failure::InvalidMesh(format!("face {face}: {reason}"));
        let ids = mesh.triangle(face)?;
        let mut points = [[0.; 3]; 3];
        let mut normals = [[0.; 3]; 3];
        let mut positions = [[0.; 3]; 3];
        let mut anchor = [0.; 3];
        for (i, id) in ids.into_iter().enumerate() {
            let p = mesh.position(id)?;
            if !p.iter().all(|x| x.is_finite()) {
                return Err(invalid("non-finite position"));
            }
            // Preserve G2 world normals. In mixed frames perform the view
            // transform exactly as G3 does, including origin cancellation.
            points[i] = p;
            let p = view.map_or(p, |v| {
                let point = crate::camera::view_center(
                    v,
                    p.map(f64::from),
                    mesh.source_transform().origin_shift(),
                );
                // Prefer a vertex in front of the eye for the local ray origin.
                if i == 0 || point[2] < anchor[2] {
                    anchor = point;
                }
                point.map(|x| x as f32)
            });
            let bound = |[x, y, z, t]: [f32; 4]| {
                t.abs() + (x * p[0]).abs() + (y * p[1]).abs() + (z * p[2]).abs()
            };
            let [x, y, distance, planes] = *camera;
            if !bound(x).is_finite()
                || !bound(y).is_finite()
                || !((bound(distance) + planes[0]) * planes[2]).is_finite()
            {
                return Err(invalid("clip coordinates exceed f32 range"));
            }
            positions[i] = p;
            if mode == MeshMode::Shaded {
                normals[i] = mesh
                    .vertex_normal(id)?
                    .ok_or_else(|| invalid("shaded requires vertex normals"))?;
            }
        }
        let n = area_vector(points);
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
        if let Some(rays) = rays {
            // One instance per triangle. Preserve the residual of each
            // coefficient so an off-axis tie survives cancellation.
            let (plane, origin) = rays.plane(n, anchor);
            let high = plane.map(|v| v as f32);
            let low: [f32; 4] = std::array::from_fn(|i| (plane[i] - f64::from(high[i])) as f32);
            out.extend(positions.into_iter().flatten());
            out.extend(normals[0]);
            out.extend(high);
            out.extend(low);
            out.extend(origin);
            continue;
        }
        for ([x, y, z], [nx, ny, nz]) in positions.into_iter().zip(normals) {
            out.extend([x, y, z, nx, ny, nz]);
        }
    }
    Ok(out)
}

#[derive(Default)]
pub(crate) struct Pipelines {
    flat: OnceLock<Pipeline>,
    shaded: OnceLock<Pipeline>,
    wire: OnceLock<Pipeline>,
    hybrid: OnceLock<Pipeline>,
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
        Self::build(device, mode, false)
    }
    fn build(device: &Device, mode: MeshMode, hybrid: bool) -> Self {
        let entry = if hybrid {
            "opaque"
        } else {
            match mode {
                MeshMode::Flat => "flat_face",
                MeshMode::Shaded => "shaded",
                MeshMode::Wire => "wire",
            }
        };
        const CORNER: [VertexAttribute; 2] = vertex_attr_array![0 => Float32x3, 1 => Float32x3];
        const FACE: [VertexAttribute; 7] = vertex_attr_array![
            0 => Float32x3, 1 => Float32x3, 2 => Float32x3,
            3 => Float32x3, 4 => Float32x4, 5 => Float32x4, 6 => Float32x2
        ];
        let shader = device.create_shader_module(include_wgsl!("../shaders/mesh.wgsl"));
        let render = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some(entry),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some(if hybrid { "opaque_vs" } else { "vs" }),
                compilation_options: Default::default(),
                buffers: &[Some(if hybrid {
                    VertexBufferLayout {
                        array_stride: (FACE_FLOATS * size_of::<f32>()) as u64,
                        step_mode: VertexStepMode::Instance,
                        attributes: &FACE,
                    }
                } else {
                    VertexBufferLayout {
                        array_stride: (CORNER_FLOATS * size_of::<f32>()) as u64,
                        step_mode: VertexStepMode::Vertex,
                        attributes: &CORNER,
                    }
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
                targets: &[Some(
                    if hybrid {
                        TextureFormat::Rgba32Uint
                    } else {
                        target::COLOR
                    }
                    .into(),
                )],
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
        self.mesh_scene(scene, request, false)
    }

    pub fn render_mesh_root(
        &mut self,
        root: &Root<Mesh, Gaussians>,
        request: MeshRequest<'_>,
    ) -> Result<MeshFrame, Failure> {
        if root.state().rev() != request.revision {
            return Err(Failure::StaleRev);
        }
        self.mesh_scene(root.state().objects(), request, false)
    }

    pub(crate) fn mesh_scene(
        &self,
        scene: &Scene,
        request: MeshRequest<'_>,
        camera_relative: bool,
    ) -> Result<MeshFrame, Failure> {
        let (target, encoder, upload_bytes) =
            self.draw_mesh(scene, request, camera_relative, false)?;
        let pixels = target.read(self, encoder)?;
        Ok(MeshFrame {
            revision: request.revision,
            camera: request.camera,
            mode: request.mode,
            backend: self.backend,
            upload_bytes,
            pixels,
        })
    }

    pub(crate) fn opaque(
        &self,
        scene: &Scene,
        request: MeshRequest<'_>,
    ) -> Result<(TextureView, u64), Failure> {
        let (target, encoder, upload_bytes) = self.draw_mesh(scene, request, true, true)?;
        self.queue.submit([encoder.finish()]);
        self.check()?;
        Ok((target.color.create_view(&Default::default()), upload_bytes))
    }

    fn draw_mesh(
        &self,
        scene: &Scene,
        request: MeshRequest<'_>,
        camera_relative: bool,
        hybrid: bool,
    ) -> Result<(target::Target, CommandEncoder, u64), Failure> {
        self.check()?;
        let Ok(Object::Mesh(mesh)) = scene.get(request.object) else {
            return Err(Failure::InvalidMesh(format!(
                "expected a mesh at {:?}",
                request.object
            )));
        };
        let camera = request.camera;
        let parameters = if camera_relative {
            camera.projection_uniform()?
        } else {
            camera.uniform(mesh.source_transform().origin_shift())?
        };
        let data = corners(
            mesh,
            request.mode,
            &parameters,
            camera_relative.then_some(&camera.world_to_view),
            hybrid.then(|| Rays::new(camera)).transpose()?.as_ref(),
            request.upload_budget,
            self.device.limits().max_buffer_size,
        )?;
        let target = target::Target::new(self, camera, hybrid)?;
        let pipeline = if hybrid {
            self.mesh_pipelines
                .hybrid
                .get_or_init(|| Pipeline::build(&self.device, MeshMode::Flat, true))
        } else {
            self.mesh_pipelines.get(&self.device, request.mode)?
        };
        self.check()?;
        let vertices = self.upload_buffer(
            data.len(),
            std::iter::once(data.as_slice()),
            BufferUsages::VERTEX,
        )?;
        let count = (data.len() / if hybrid { FACE_FLOATS } else { CORNER_FLOATS }) as u32;
        let upload_bytes = (size_of_val(data.as_slice()) + size_of::<CameraUniform>()) as u64;
        drop(data);
        let uniform = self.upload_buffer(
            parameters.len(),
            std::iter::once(parameters.as_slice()),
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
        // Map positive f32 distance ranks to normal Depth32Float codes
        // below 1. A single band covers 126 binades. For exceptionally wide
        // frusta draw far to near, clearing only the key between bands.
        let bands = if hybrid {
            (parameters[3][1].to_bits() - parameters[3][0].to_bits()).div_ceil(0x3f00_0000)
        } else {
            1
        };
        for band in (0..bands).rev() {
            let color = target.color.create_view(&Default::default());
            let depth = target.depth.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &color,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: if band + 1 < bands {
                            LoadOp::Load
                        } else {
                            LoadOp::Clear(if hybrid {
                                Color::TRANSPARENT
                            } else {
                                target::BACKGROUND
                            })
                        },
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
            if hybrid {
                pass.draw(3 * band..3 * band + 3, 0..count);
            } else {
                pass.draw(0..count, 0..1);
            }
        }
        Ok((target, encoder, upload_bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MeshMode::*;
    use energon_core::Column;
    use energon_domain::{Mat4, MeshColumns};

    fn test_camera() -> Camera {
        Camera {
            width: 16,
            height: 16,
            near_m: 1.,
            far_m: 5.,
            world_to_view: Mat4::IDENTITY,
            projection: crate::Projection::Orthographic { height_m: 2. },
        }
    }

    fn triangle() -> MeshColumns {
        MeshColumns {
            positions: [[0., 1., 0.], [0., 0., 1.], [-2.; 3]].map(|v| Column::from_slice(&v)),
            corner_vertices: Column::from_slice(&[0, 1, 2]),
            ..Default::default()
        }
    }

    #[test]
    fn exact_area_survives_cancellation_on_every_axis() {
        let u = 2_f32.powi(-56);
        for (c, z) in [
            ([9. * u, 3. * u, -2.], 0.),
            ([u, 0., -2.], 2_f64.powi(-58)),
            ([f32::from_bits(1), 0., -2.], 2_f64.powi(-151)),
        ] {
            let mut points = [[0.75, 0.25, -2.], [0., 0., -2.], c];
            let mut expected = [0., 0., z];
            for _ in 0..3 {
                for _ in 0..3 {
                    assert_eq!(area_vector(points), expected);
                    let [a, b, c] = points;
                    assert_eq!(area_vector([b, a, c]), expected.map(|v| -v));
                    points.rotate_left(1);
                }
                for p in &mut points {
                    p.rotate_left(1);
                }
                expected.rotate_left(1);
            }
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
        let parameters = test_camera().uniform([0.; 3]).unwrap();
        let prepare = |mesh: &Mesh, mode| corners(mesh, mode, &parameters, None, None, 136, 72);
        let mut mesh = Mesh::new(triangle()).unwrap();
        assert!(prepare(&mesh, Flat).is_ok());
        assert_eq!(
            corners(&mesh, Flat, &parameters, None, None, 135, 72),
            Err(Failure::ResourceLimit)
        );
        assert_eq!(
            corners(&mesh, Flat, &parameters, None, None, 136, 71),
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
        let camera = test_camera();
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
