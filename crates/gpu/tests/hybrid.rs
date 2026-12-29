//! Hardware checks against closed-form ray/plane and Gaussian samples.
use energon_core::Column;
use energon_domain::{
    GaussianColumns, Gaussians, Mat4, Mesh, MeshColumns, Metadata, Object, Scene, SceneStore,
};
use energon_gpu::{Camera, Headless, HybridRequest, Projection};
use std::{fmt::Debug, sync::Arc};

fn ok<T>(r: Result<T, impl Debug>) -> Result<T, String> {
    r.map_err(|e| format!("{e:?}"))
}

fn columns(points: &[[f32; 3]]) -> [Column<f32>; 3] {
    std::array::from_fn(|i| Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>()))
}

fn splats(depths: &[f32]) -> Result<Gaussians, String> {
    let n = depths.len();
    let centers = depths.iter().map(|&d| [0., 0., -d]).collect::<Vec<_>>();
    let mut g = ok(Gaussians::new(
        0,
        GaussianColumns {
            centers: columns(&centers),
            log_scales: std::array::from_fn(|_| Column::filled(n, 0.)),
            rotations_wxyz: std::array::from_fn(|i| {
                Column::filled(n, if i == 0 { 1. } else { 0. })
            }),
            // ID 0 is deleted. Remaining rows cycle red, green, blue.
            sh_dc: columns(
                &(0..n)
                    .map(|i| std::array::from_fn(|c| if (i + 2) % 3 == c { 2. } else { -2. }))
                    .collect::<Vec<_>>(),
            ),
            opacity_logits: Column::filled(n, 0.),
            sh_rest: vec![],
        },
    ))?;
    if n > 0 {
        ok(g.delete(0))?;
    }
    Ok(g)
}

fn panel(left: f32, right: f32) -> Result<Mesh, String> {
    let mut mesh = ok(Mesh::new(MeshColumns {
        positions: columns(&[
            [-2., -2., -left],
            [2., -2., -right],
            [2., 2., -right],
            [-2., 2., -left],
            [-4., -4., -1.],
            [4., -4., -1.],
            [0., 4., -1.],
        ]),
        corner_vertices: Column::from_slice(&[4, 5, 6, 0, 1, 2, 0, 2, 3]),
        ..Default::default()
    }))?;
    ok(mesh.delete_face(0))?;
    Ok(mesh)
}
fn store(mesh: Mesh, g: Gaussians) -> Result<SceneStore, String> {
    let mut scene = Scene::default();
    ok(scene.insert(Object::Mesh(mesh)))?;
    ok(scene.insert(Object::Gaussians(g)))?;
    ok(SceneStore::new(scene, 9, usize::MAX, metadata))
}
fn metadata(id: &str) -> Metadata {
    Metadata {
        name: id.into(),
        rev: 1,
    }
}
fn request() -> HybridRequest<'static> {
    HybridRequest {
        revision: 9,
        mesh: "m1",
        gaussian: "g1",
        camera: Camera {
            world_to_view: Mat4::IDENTITY,
            projection: Projection::Orthographic { height_m: 5. },
            near_m: 1.,
            far_m: 9.,
            width: 65,
            height: 65,
        },
        upload_budget: 32 << 20,
        max_tile_references: 1 << 20,
    }
}
fn srgb(c: f64) -> u8 {
    let v = if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1. / 2.4) - 0.055
    };
    (v * 255.).round() as u8
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn crossing_and_stable_ties() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    println!("adapter={}", gpu.adapter_name());
    let req = request();
    let scene = store(panel(3., 5.)?, splats(&[1., 4., 4., 6.])?)?;
    let root = scene.snapshot();
    let f = ok(gpu.render_hybrid_root(&root, req))?;
    assert_eq!(f.active_rows, 3);
    println!(
        "backend={:?} uploaded={} references={}",
        f.backend, f.upload_bytes, f.tile_references
    );
    // Both triangles share the diagonal through the central sample. Every
    // center in the pane has a known plane depth 4 + 0.5*x.
    let mut max_error = 0;
    for y in 7..58 {
        for x in 7..58 {
            let u = (x as f64 - 32.) / 13.;
            let v = (y as f64 - 32.) / 13.;
            let i = y * 65 + x;
            let surface = 4. + 0.5 * u;
            let alpha = if u > 0. {
                0.5 * (-0.5 * (u * u + v * v)).exp()
            } else {
                0.
            };
            let t = 1. - alpha;
            let normal = [1. / 5f64.sqrt(), 0., 2. / 5f64.sqrt()];
            let fg = [alpha, t * alpha, 0.];
            assert_eq!(f.owner[i], if u > 0. { 2 } else { 1 }, "x={x} y={y}");
            assert!((f.depth_m[i] as f64 - surface.min(4.)).abs() < 2e-6);
            assert!((f.pixels.depth[i] as f64 - (surface.min(4.) - 1.) / 8.).abs() < 1e-6);
            for c in 0..3 {
                let expected = srgb(fg[c] + t * t * (1. + normal[c]) * 0.5);
                max_error = max_error.max(expected.abs_diff(f.pixels.rgba[4 * i + c]));
            }
        }
    }
    println!("crossing=2601/2601 max_rgb_error={max_error}");
    assert!(max_error <= 1);
    let replay = ok(gpu.render_hybrid_root(&root, req))?;
    assert_eq!(f.pixels, replay.pixels);
    assert_eq!(f.owner, replay.owner);
    assert_eq!(f.depth_m, replay.depth_m);
    assert!(Arc::ptr_eq(&root, &scene.snapshot()));
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn perspective_neighbors_clip_and_limits() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    req.camera.projection = Projection::Perspective {
        fov_y_radians: std::f64::consts::FRAC_PI_2,
    };
    let center = 32 * 65 + 32;
    for (d, owner) in [
        (4f32.next_down(), 2),
        (4., 1),
        (4f32.next_up(), 1),
        (1., 2),
        (1f32.next_down(), 1),
        (-2., 1),
        (9., 1),
    ] {
        let scene = store(panel(4., 4.)?, splats(&[1., d])?)?;
        let root = scene.snapshot();
        let f = ok(gpu.render_hybrid_root(&root, req))?;
        assert_eq!(f.owner[center], owner, "d={d}");
        assert_eq!(f.depth_m[center], if owner == 1 { 4. } else { d });
        if d != 1. {
            assert_eq!(f.pixels.depth[0], 1.);
            assert_eq!(f.owner[0], 0);
            assert_eq!(f.depth_m[0], 0.);
        }
        let expected = if owner == 1 {
            [0.5, 0.5, 1.]
        } else {
            [0.75, 0.25, 0.5]
        };
        for (c, v) in expected.into_iter().enumerate() {
            assert!(f.pixels.rgba[center * 4 + c].abs_diff(srgb(v)) <= 1);
        }
    }
    for (surface, d, owner) in [(1., 2., 1), (9., 9., 0), (9., 9f32.next_down(), 2)] {
        let scene = store(panel(surface, surface)?, splats(&[1., d])?)?;
        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
        assert_eq!(f.owner[center], owner);
    }
    let scene = store(panel(4., 4.)?, splats(&[1., 3.])?)?;
    let root = scene.snapshot();
    let camera = req.camera;
    for (r, code) in [
        (HybridRequest { revision: 8, ..req }, "stale_rev"),
        (
            HybridRequest {
                upload_budget: 1,
                ..req
            },
            "resource_limit",
        ),
        (
            HybridRequest {
                max_tile_references: 0,
                ..req
            },
            "resource_limit",
        ),
        (
            HybridRequest {
                camera: Camera {
                    width: u32::MAX,
                    ..camera
                },
                ..req
            },
            "resource_limit",
        ),
        (
            HybridRequest {
                camera: Camera {
                    height: 0,
                    ..camera
                },
                ..req
            },
            "invalid_camera",
        ),
        (
            HybridRequest {
                camera: Camera {
                    near_m: f64::NAN,
                    ..camera
                },
                ..req
            },
            "invalid_camera",
        ),
        (
            HybridRequest {
                camera: Camera {
                    far_m: f64::INFINITY,
                    ..camera
                },
                ..req
            },
            "invalid_camera",
        ),
    ] {
        assert_eq!(gpu.render_hybrid_root(&root, r).unwrap_err().code(), code);
    }
    let mut empty = panel(4., 4.)?;
    ok(empty.delete_face(1))?;
    ok(empty.delete_face(2))?;
    for (m, g, code) in [
        (empty, splats(&[1., 3.])?, "invalid_mesh"),
        (panel(4., 4.)?, splats(&[3.])?, "invalid_gaussian"),
    ] {
        assert_eq!(
            gpu.render_hybrid_root(&store(m, g)?.snapshot(), req)
                .unwrap_err()
                .code(),
            code
        );
    }
    let f = ok(gpu.render_hybrid_root(&root, req))?;
    assert_eq!(f.owner[center], 2);
    assert!(Arc::ptr_eq(&root, &scene.snapshot()));
    Ok(())
}

#[test]
#[ignore = "requires hardware and real L3 spill threshold"]
fn hybrid_cold_snapshot_and_corrupt_pages() -> Result<(), String> {
    use energon_domain::{Options, Step};
    use std::fs;
    let mut gpu = ok(Headless::open())?;
    let dir = std::env::temp_dir().join(format!("u1-cold-{}", std::process::id()));
    ok(fs::create_dir(&dir))?;
    let mut scene = Scene::default();
    // 9215 pinned pages, just below the actual 144 MiB trigger. Only
    // the two diagnostic objects are eligible for eviction.
    let padding = ok(scene.insert(Object::Mesh(ok(Mesh::new(MeshColumns {
        positions: std::array::from_fn(|_| Column::filled(3040 * 4096, 0.)),
        ..Default::default()
    }))?)))?;
    let pins = ok(SceneStore::new(scene.clone(), 1, usize::MAX, metadata))?;
    let m = ok(scene.insert(Object::Mesh(panel(4., 4.)?)))?;
    let g = ok(scene.insert(Object::Gaussians(splats(&[1., 3., 5.])?)))?;
    let s = ok(SceneStore::new_with_spill_dir(
        scene,
        9,
        usize::MAX,
        metadata,
        Some(dir.clone()),
    ))?;
    let mut req = HybridRequest {
        mesh: "m2",
        ..request()
    };
    let hot = ok(gpu.render_hybrid_root(&s.snapshot(), req))?;
    let mut batch = ok(s.begin(
        Options {
            if_rev: Some(9),
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
        &[Step::On(padding, 1), Step::On(m, 1), Step::On(g, 1)],
    ))?;
    for _ in 0..3 {
        ok(batch.step(|e| {
            e.set_visible(false);
            Ok(())
        }))?;
    }
    ok(batch.commit())?;
    ok(s.flush_spills())?;
    let root = s.snapshot();
    req.revision = 10;
    let (files, restores) = s.cold_stats();
    assert_eq!((files, restores), (21, 0));
    let cold = ok(gpu.render_hybrid_root(&root, req))?;
    assert_eq!(hot.pixels, cold.pixels);
    assert_eq!(hot.owner, cold.owner);
    let mut attempts = 0;
    for entry in ok(fs::read_dir(&dir))? {
        let path = ok(entry)?.path();
        let original = ok(fs::read(&path))?;
        let mut changed = original.clone();
        changed[0] ^= 1;
        ok(fs::write(&path, changed))?;
        for code in ["cold_corrupt", "cold_io"] {
            if code == "cold_io" {
                ok(fs::remove_file(&path))?;
            }
            let failure = gpu.render_hybrid_root(&root, req).unwrap_err();
            assert_eq!(failure.code(), code);
            assert!(Arc::ptr_eq(&root, &s.snapshot()));
            assert_eq!((root.undo_len(), root.redo_len()), (1, 0));
            attempts += 1;
        }
        ok(fs::write(&path, original))?;
    }
    assert_eq!(attempts, 2 * files);
    assert_eq!(s.cold_stats(), (files, 0));
    ok(s.undo(root.tx_id()))?;
    req.revision = 11;
    let recovered = ok(gpu.render_hybrid_root(&s.snapshot(), req))?;
    assert_eq!(hot.pixels, recovered.pixels);
    assert_eq!(hot.owner, recovered.owner);
    println!(
        "cold_reads={files} failures={attempts} restored={}",
        s.cold_stats().1
    );
    assert_eq!(s.cold_stats().1, files);
    drop((root, s, pins));
    ok(fs::remove_dir(dir))?;
    Ok(())
}

#[test]
#[ignore = "requires the two built endpoints, GPU sibling and hardware"]
fn cli_mcp_json_pipe() -> Result<(), String> {
    let bins = std::env::var_os("ENERGON_D5_BIN_DIR").ok_or("set ENERGON_D5_BIN_DIR")?;
    let status = ok(std::process::Command::new("python3")
        .args(["-I", "-B", "tests/hybrid.py"])
        .arg(bins)
        .status())?;
    assert!(status.success());
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn rotated_perspective_plane_stays_coplanar() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    req.camera.projection = Projection::Perspective { fov_y_radians: 1.3 };
    req.camera.world_to_view = Mat4::from_cols([
        [0., 1., 0., 0.],
        [-1., 0., 0., 0.],
        [0., 0., 1., 0.],
        [0., 0., -1., 1.],
    ]);
    req.camera.width = 79;
    for d in [2.1f32, 2.5, 3., 4.1, 5.25, 6.7] {
        let scene = store(panel(d, d)?, splats(&[1., d])?)?;
        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
        let mut covered = 0;
        for i in 0..f.owner.len() {
            if f.owner[i] == 1 {
                covered += 1;
                assert_eq!(f.depth_m[i], d + 1.);
            }
        }
        assert!(covered > 200);
        assert_eq!(f.owner[32 * 79 + 39], 1, "d={d}");
    }
    req.camera.width = 1;
    req.camera.height = 1;
    let scene = store(panel(8., 8.)?, splats(&[1., 3., 2.])?)?;
    let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
    assert_eq!(f.owner, [2]);
    assert_eq!(f.depth_m, [3.]);
    // Green, then red, then 25% linear gray through both.
    assert_eq!(
        f.pixels.rgba,
        [srgb(0.28125), srgb(0.53125), srgb(0.03125), 255]
    );
    Ok(())
}
