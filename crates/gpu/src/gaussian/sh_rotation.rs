//! G04's full-SH production render, with an independent PNG decoder.
use super::{
    GaussianMode, GaussianRequest, axes,
    compute::{
        Plan,
        probe::{Probe, Trace},
    },
    prepare, shade,
};
use crate::{Camera, Headless, HybridRequest, MeshMode, MeshRequest, Projection, four_view};
use energon_core::Column;
use energon_domain::{
    GaussianColumns, Gaussians, Mat3, Mat4, Mesh, MeshColumns, Metadata, Object, QuaternionWxyz,
    Scene, SceneStore,
    deform::{Affine, Field, sh_rotation::rotate_sh},
    eval_sh_basis,
    weight_field::Sample,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const N: usize = 23 * 23;

fn turn([x, y, z]: [f64; 3], degrees: f64) -> Mat3 {
    let (s, c) = (degrees.to_radians() / 2.).sin_cos();
    let t = s / x.hypot(y).hypot(z);
    QuaternionWxyz::from_raw([c, t * x, t * y, t * z])
        .unwrap()
        .to_rotation_matrix()
}

// The addition theorem gives a bright directional lobe about each local
// axis. Vary the axes across the grid, per asset and per colour channel.
fn highlights(seed: usize) -> Gaussians {
    let mut cols = GaussianColumns {
        sh_rest: vec![Column::default(); 45],
        ..Default::default()
    };
    let mut energy = [[0.; 3]; 3];
    for i in 0..N {
        let x = (i % 23) as f64 / 11. - 1.;
        let y = (i / 23) as f64 / 11. - 1.;
        let z = match seed {
            7 | 9 => 0.1,
            8 => 0.,
            _ => i as f64 * 0.0003 + 0.06 * (x * 4. + seed as f64).sin(),
        };
        for (col, v) in cols.centers.iter_mut().zip([x, y, z]) {
            col.extend_from_slice(&[v as f32]).unwrap();
        }
        for (ch, channel) in energy.iter_mut().enumerate() {
            let phase = seed.min(7) as f64 + ch as f64 * 1.7;
            let axis = [
                x + 0.45 * phase.cos(),
                y + 0.45 * phase.sin(),
                if seed == 9 && i % 2 == 1 { 1. } else { -1. },
            ];
            let basis = eval_sh_basis(axis).unwrap();
            for (k, &value) in basis[1..].iter().enumerate() {
                let band = usize::from(k >= 3) + usize::from(k >= 8);
                let coeff = value * [0.74, 0.52, 0.36][band];
                channel[band] += coeff * coeff;
                cols.sh_rest[15 * ch + k]
                    .extend_from_slice(&[coeff as f32])
                    .unwrap();
            }
        }
    }
    println!("seed={seed} l123_energy_rgb={energy:?}");
    assert!(energy.iter().flatten().all(|&x| x > 10.));
    cols.sh_dc = [-0.85, -0.96, -1.04].map(|x| Column::filled(N, x));
    cols.rotations_wxyz = [1., 0., 0., 0.].map(|x| Column::filled(N, x));
    cols.log_scales = [0.061_f32, 0.039, 0.023].map(|s| Column::filled(N, s.ln()));
    cols.opacity_logits = Column::filled(N, 2.5);
    Gaussians::new(3, cols).unwrap()
}

// Opposite zonal lobes. Row 0 faces the original camera.
fn pair() -> Gaussians {
    let mut cols = GaussianColumns {
        centers: [
            Column::from_slice(&[-9. / 11., -8. / 11.]),
            Column::filled(2, -1.),
            Column::filled(2, 0.1),
        ],
        rotations_wxyz: [1., 0., 0., 0.].map(|x| Column::filled(2, x)),
        log_scales: [0.061_f32, 0.039, 0.023].map(|x| Column::filled(2, x.ln())),
        opacity_logits: Column::filled(2, 2.5),
        sh_dc: [-0.85, -0.96, -1.04].map(|x| Column::filled(2, x)),
        sh_rest: vec![Column::filled(2, 0.); 45],
    };
    for ch in 0..3 {
        for (l, k, w) in [(1, 1, 0.74), (2, 5, 0.52), (3, 11, 0.36)] {
            let v = (w * ((2 * l + 1) as f64 / (4. * std::f64::consts::PI)).sqrt()) as f32;
            cols.sh_rest[15 * ch + k] = Column::from_slice(&[if l % 2 == 0 { v } else { -v }, v]);
        }
    }
    Gaussians::new(3, cols).unwrap()
}

fn bytes(asset: &Gaussians) -> Vec<u8> {
    let c = asset.columns();
    let mut data = Vec::new();
    for i in 0..c.opacity_logits.len() {
        for plane in c
            .centers
            .iter()
            .chain(&c.rotations_wxyz)
            .chain(&c.log_scales)
            .chain([&c.opacity_logits])
            .chain(&c.sh_dc)
            .chain(&c.sh_rest)
        {
            data.extend(plane.get(i).unwrap().to_le_bytes());
        }
    }
    data
}

fn moved(g: &Gaussians, r: Mat3) -> (Gaussians, Gaussians) {
    let mut moved = g.clone();
    let q = QuaternionWxyz::from_rotation_matrix(r)
        .unwrap()
        .as_array()
        .map(|x| x as f32);
    for row in g.active().iter().unwrap() {
        let p = g.center(row).unwrap().map(f64::from);
        moved
            .set_center(row, r.mul_vec3(p).map(|x| x as f32))
            .unwrap();
        moved.set_rotation_wxyz(row, q).unwrap();
    }
    let field = Field::Affine(Affine::rigid(r, [0.; 3]).unwrap());
    let corrected = rotate_sh(&moved, |i| {
        field.weighted(
            g.center(i).unwrap().map(f64::from),
            Sample {
                distance: None,
                weight: 1.,
                gradient: [0.; 3],
            },
        )
    })
    .unwrap();
    (corrected, moved)
}

fn collision(r: Mat3) -> [Gaussians; 4] {
    // Two binary32 source scenes map to one byte-identical pair after storage.
    let mut tie = pair();
    for i in 0..2 {
        let mut p = tie.center(i).unwrap();
        p[1] = 1.;
        tie.set_center(i, p).unwrap();
    }
    let mut distinct = tie.clone();
    let mut p = tie.center(1).unwrap();
    let first = 4_f32 - p[2];
    p[2] = f32::from_bits(p[2].to_bits() + 4);
    assert_eq!(4_f32 - p[2], first.next_down());
    distinct.set_center(1, p).unwrap();
    let a = moved(&tie, r).0;
    let b = moved(&distinct, r).0;
    assert_ne!(bytes(&tie), bytes(&distinct));
    assert_eq!(bytes(&a).len(), 472);
    assert_eq!(bytes(&a), bytes(&b));
    [tie, distinct, a, b]
}

#[test]
fn stored_centers_lose_depth_order() {
    collision(turn([2., -3., 1.], 137.));
}

// Retain Rp until the camera transform, then use the normal f32 upload.
// Rebuild the perspective axes from this same centre and the *stored* q.
fn precise_rows(
    rows: &mut [super::Splat],
    camera: Camera,
    source: &Gaussians,
    r: Mat3,
    asset: &Gaussians,
) {
    let view = camera.world_to_view;
    let projection = camera.view_to_clip().unwrap();
    let factors = [projection.cols[0][0], projection.cols[1][1]];
    for (i, splat) in rows.iter_mut().enumerate() {
        let row = i as u32;
        let point = r.mul_vec3(source.center(row).unwrap().map(f64::from));
        assert_eq!(point.map(|x| x as f32), asset.center(row).unwrap());
        let [x, y, z] = view.mul_point3(point);
        splat[0][..3].copy_from_slice(&[x as f32, y as f32, z as f32]);
        if matches!(camera.projection, Projection::Perspective { .. }) {
            let rotation =
                QuaternionWxyz::from_raw(asset.rotation_wxyz(row).unwrap().map(f64::from)).unwrap();
            let scale = asset
                .log_scale(row)
                .unwrap()
                .map(|s| f64::from(s).exp() as f32);
            let [a, b] = axes(&view.linear(), factors, [x / -z, y / -z], rotation, scale);
            splat[1][..3].copy_from_slice(&a);
            splat[2][..3].copy_from_slice(&b);
        }
    }
}

struct Case<'a> {
    dir: &'a Path,
    seed: usize,
    probe: Probe,
    projection: Projection,
}
impl Case<'_> {
    fn render(
        &self,
        gpu: &mut Headless,
        tag: &str,
        asset: &Gaussians,
        view: Mat3,
        source: Option<(&Gaussians, Mat3)>,
    ) -> Trace {
        let camera = Camera {
            width: 768,
            height: 768,
            near_m: 1.,
            far_m: 7.,
            projection: self.projection,
            world_to_view: Mat4::from_linear_translation(view, [0., 0., -4.]),
        };
        let request = GaussianRequest {
            revision: 1,
            object: "g1",
            camera,
            mode: GaussianMode::Color,
            selection: None,
            heatmap: None,
            upload_budget: 256 << 20,
            max_tile_references: 32_000_000,
        };
        let count = asset.active_count().unwrap();
        assert_eq!(asset.sh_degree(), 3);
        let mut scene = Scene::default();
        scene.insert(Object::Gaussians(asset.clone())).unwrap();
        let perspective = matches!(self.projection, Projection::Perspective { .. });
        let surface = perspective.then(|| {
            // Offscreen triangle. Execute the real opaque pass and verify zero mesh ownership.
            let mesh = Mesh::new(MeshColumns {
                positions: [[100., 101., 100.], [100., 100., 101.], [100.; 3]]
                    .map(|v| Column::from_slice(&v)),
                corner_vertices: Column::from_slice(&[0, 1, 2]),
                ..Default::default()
            })
            .unwrap();
            scene.insert(Object::Mesh(mesh)).unwrap();
            gpu.opaque(
                &scene,
                MeshRequest {
                    revision: 1,
                    object: "m1",
                    mode: MeshMode::Flat,
                    camera,
                    upload_budget: request.upload_budget,
                },
            )
            .unwrap()
            .0
        });
        let uniform = camera.projection_uniform().unwrap();
        let mut rows = prepare(asset, count, camera, &uniform, None, None).unwrap();
        if let Some((g, r)) = source {
            precise_rows(&mut rows, camera, g, r, asset);
        }
        shade(asset, camera, &mut rows).unwrap();
        let plan = Plan::new(request, count, &gpu.device.limits()).unwrap();
        // First render with the uninstrumented production shader. For the source
        // precision case enter at Plan after test-only preparation of camera rows.
        let (pixels, depth, projected) = if let Some(opaque) = &surface {
            let f = if source.is_some() {
                plan.hybrid(gpu, request, uniform, rows.clone(), opaque)
                    .unwrap()
            } else {
                let store = SceneStore::new(scene, 1, usize::MAX, |name| Metadata {
                    name: name.into(),
                    rev: 1,
                })
                .unwrap();
                gpu.render_hybrid_root(
                    &store.snapshot(),
                    HybridRequest {
                        revision: 1,
                        mesh: "m1",
                        gaussian: "g1",
                        camera,
                        upload_budget: request.upload_budget,
                        max_tile_references: request.max_tile_references,
                    },
                )
                .unwrap()
            };
            assert!(!f.owner.contains(&1));
            (f.pixels, f.depth_m, f.projected_rows)
        } else if source.is_some() {
            let f = plan.run(gpu, request, uniform, rows.clone(), None).unwrap();
            (f.pixels, f.expected, f.projected)
        } else {
            let f = gpu.render_quality(&scene, camera).unwrap();
            assert_eq!(f.rendered_sh_degree, Some(3));
            (f.pixels, f.expected_depth_m, f.projected_rows)
        };
        assert_eq!(gpu.backend, wgpu::Backend::Metal);
        assert_eq!(projected as usize, count);
        let mask = depth.iter().map(|&d| u8::from(d > 0.)).collect::<Vec<_>>();
        let covered = mask.iter().filter(|&&x| x != 0).count();
        assert!(
            covered
                > if count == 2 {
                    768 * 768 / 100
                } else {
                    768 * 768 / 2
                }
        );
        let seed = self.seed;
        let path = self.dir.join(format!("{seed}-{tag}"));
        let meta = format!(
            r#"{{"seed":{seed},"tag":"{tag}","covered":{covered},"view_cols":{:?},"backend":"Metal","sh":3,"perspective":{perspective}}}"#,
            camera.world_to_view.cols
        );
        println!("{meta}");
        four_view::write_png(&path.with_extension("png"), &pixels.rgba, &meta).unwrap();
        fs::write(path.with_extension("mask"), mask).unwrap();
        fs::write(path.with_extension("rows"), bytes(asset)).unwrap();
        fs::write(path.with_extension("upload"), bytemuck::cast_slice(&rows)).unwrap();
        let trace = self
            .probe
            .read(gpu, request, rows, surface.as_ref(), &pixels.rgba);
        trace.save(&path.with_extension("trace"));
        trace
    }
}

#[test]
#[ignore = "requires Apple Metal and Python 3"]
fn synchronized_metal_png() {
    let mut gpu = Headless::open().unwrap();
    println!("adapter={}", gpu.adapter_name());
    let evidence = env::var_os("ENERGON_P3_EVIDENCE_DIR");
    let dir = evidence
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| env::temp_dir().join(format!("p3-{}", std::process::id())));
    fs::create_dir(&dir).unwrap();
    let oblique = ([2., -3., 1.], 137., 0.);
    for (seed, (axis, angle, yaw)) in [
        ([0., 1., 0.], 90., 0.),
        ([1., 0., 0.], 180., 19.),
        ([2., -3., 1.], 137., -27.),
        ([1., 4., -2.], 119., 15.),
        ([-5., 1., 3.], 164., -18.),
        ([3., -2., 5.], 78., 8.),
        oblique,
        oblique,
        oblique,
        oblique,
    ]
    .into_iter()
    .enumerate()
    {
        println!("case {seed} axis={axis:?} angle={angle} yaw={yaw}");
        let g = if seed == 6 { pair() } else { highlights(seed) };
        let r = turn(axis, angle);
        let v = turn([0., 1., 0.], yaw);
        let camera = v.mul_mat(&r.transpose());
        let perspective = (3..6).contains(&seed);
        let witness = match seed {
            3 => Some(([661, 498], 206)),
            4 => Some(([536, 318], 337)),
            _ => None,
        };
        let projection = if perspective {
            Projection::Perspective {
                fov_y_radians: 34_f64.to_radians(),
            }
        } else {
            Projection::Orthographic { height_m: 2.35 }
        };
        let case = Case {
            dir: &dir,
            seed,
            probe: Probe::new(&gpu, perspective, witness.map(|x| x.1)),
            projection,
        };
        let base = case.render(&mut gpu, "base", &g, v, None);
        if seed < 3 {
            for (l, (lo, hi)) in [(0, 3), (3, 8), (8, 15)].into_iter().enumerate() {
                let mut ablated = g.columns().clone();
                for ch in ablated.sh_rest.as_chunks_mut::<15>().0.iter_mut() {
                    for plane in &mut ch[lo..hi] {
                        *plane = Column::filled(N, 0.);
                    }
                }
                case.render(
                    &mut gpu,
                    &format!("omit{}", l + 1),
                    &Gaussians::new(3, ablated).unwrap(),
                    v,
                    None,
                );
            }
        }
        let (corrected, negative) = moved(&g, r);
        for (label, geometry) in [("precise", Some((&g, r))), ("stored", None)] {
            let tag = format!("{label}-positive");
            let key = format!("{seed}-{tag}");
            let positive = case.render(&mut gpu, &tag, &corrected, camera, geometry);
            let (peak, changed) =
                base.compare(&positive, &key, &dir.join(format!("{key}.changed")));
            if geometry.is_some() {
                assert!(peak < 1e-4);
                assert_eq!(changed, 0);
            } else if let Some((xy, row)) = witness {
                assert_eq!(changed, 1);
                base.cutoff(&positive, xy, row);
            } else if seed == 6 || seed == 7 || seed == 9 {
                assert!(changed > 0);
            }
            let control = case.render(
                &mut gpu,
                &format!("{label}-negative"),
                &negative,
                camera,
                geometry,
            );
            positive.assert_same_geometry(&control);
        }
        if seed == 6 {
            let [tie, distinct, a, b] = collision(r);
            for (tag, asset, view) in [
                ("tie", tie, v),
                ("distinct", distinct, v),
                ("tie-rot", a, camera),
                ("distinct-rot", b, camera),
            ] {
                case.render(&mut gpu, tag, &asset, view, None);
            }
            for near in 0..2 {
                let mut adjacent = g.clone();
                for i in 0..2 {
                    let mut p = g.center(i).unwrap();
                    let d = 4_f32 - p[2];
                    p[2] = 4. - if i == near { d.next_down() } else { d };
                    adjacent.set_center(i, p).unwrap();
                }
                let t = case.render(&mut gpu, &format!("near{near}"), &adjacent, v, None);
                t.assert_near_first(near);
            }
        }
    }
    assert!(
        Command::new("python3")
            .arg("-c")
            .arg(include_str!("sh_rotation.py"))
            .arg(&dir)
            .status()
            .unwrap()
            .success()
    );
    if evidence.is_none() {
        fs::remove_dir_all(dir).unwrap();
    }
}
