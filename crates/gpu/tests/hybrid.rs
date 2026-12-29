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

fn triangles(points: &[[f32; 3]], indices: &[u32]) -> Result<Mesh, String> {
    ok(Mesh::new(MeshColumns {
        positions: columns(points),
        corner_vertices: Column::from_slice(indices),
        ..Default::default()
    }))
}

fn green(center: [f32; 3], scale: f32) -> Result<Gaussians, String> {
    ok(Gaussians::new(
        0,
        GaussianColumns {
            centers: columns(&[center]),
            log_scales: std::array::from_fn(|_| Column::filled(1, scale)),
            rotations_wxyz: [1., 0., 0., 0.].map(|x| Column::filled(1, x)),
            opacity_logits: Column::filled(1, 0.),
            sh_dc: columns(&[[-2., 2., -2.]]),
            sh_rest: vec![],
        },
    ))
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn subpixel_fan_preserves_slopes_and_adjacent_distances() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    req.camera = Camera {
        width: 384,
        height: 384,
        far_m: 17.,
        projection: Projection::Orthographic { height_m: 6. },
        world_to_view: Mat4::from_linear_translation(energon_domain::Mat3::IDENTITY, [0., 0., -8.]),
        ..req.camera
    };
    for slope in [-4., 4.] {
        // x=192.5 hits d=8 exactly. Only the central vertex moves.
        for d in [
            8. - 1. / 32768.,
            8f32.next_down(),
            8.,
            8f32.next_up(),
            8. + 1. / 32768.,
            9.,
        ] {
            let mut reference = None;
            for delta in [0., 1. / 1024.] {
                let points = [
                    (-32., -32.),
                    (32., -32.),
                    (32., 32.),
                    (-32., 32.),
                    (delta, 0.),
                ]
                .map(|(u, v)| [(u + 0.5) / 64., (v - 0.5) / 64., -slope * u / 64.]);
                let mesh = triangles(&points, &[0, 1, 4, 1, 2, 4, 2, 3, 4, 3, 0, 4])?;
                let scene = store(mesh, green([1. / 128., -1. / 128., 8. - d], -3.)?)?;
                let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
                for y in 183..=201 {
                    let i = y * 384 + 192;
                    let front = d < 8.;
                    assert_eq!(
                        f.owner[i],
                        if front { 2 } else { 1 },
                        "slope={slope} d={d} y={y}"
                    );
                    assert_eq!(f.depth_m[i], d.min(8.));
                    assert_eq!(f.pixels.depth[i], (d.min(8.) - 1.) / 16.);
                    let r = (y as f64 - 192.) / (64. * (-3f64).exp());
                    let alpha = if front {
                        0.5 * (-0.5 * r * r).exp()
                    } else {
                        0.
                    };
                    for (c, n) in [slope as f64, 0., 1.].into_iter().enumerate() {
                        let mesh = 0.5 * (1. + n / 17f64.sqrt());
                        let rgb = srgb((1. - alpha) * mesh + if c == 1 { alpha } else { 0. });
                        assert!(f.pixels.rgba[i * 4 + c].abs_diff(rgb) <= 1);
                    }
                }
                if let Some((pixels, owner, depth)) = reference {
                    assert_eq!(f.owner, owner);
                    assert_eq!(f.depth_m, depth);
                    assert_eq!(f.pixels, pixels);
                }
                reference = Some((f.pixels, f.owner, f.depth_m));
            }
        }
        println!("slope={slope} 6 depths x 2 fans x 19 samples, full frames identical");
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn perspective_slanted_ties_follow_camera() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    req.camera = Camera {
        width: 101,
        height: 81,
        far_m: 32.,
        projection: Projection::Perspective {
            fov_y_radians: std::f64::consts::FRAC_PI_2,
        },
        ..req.camera
    };
    for turn in [false, true] {
        if turn {
            req.camera.world_to_view = Mat4::from_cols([
                [0., 1., 0., 0.],
                [-1., 0., 0., 0.],
                [0., 0., 1., 0.],
                [0., 0., -1., 1.],
            ]);
        }
        let world = |x: f32, y: f32, z: f32| if turn { [y, -x, z + 1.] } else { [x, y, z] };
        let h = 1.53125;
        let points = [(-h, -h), (h, -h), (h, h), (-h, h)].map(|(x, y)| world(x, y, -4. - x / 2.));
        let scene = store(
            triangles(&points, &[0, 1, 2, 0, 2, 3])?,
            green(world(0., 0., -4.), -0.5)?,
        )?;
        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
        let rgb = if turn {
            [188, 143, 249]
        } else {
            [221, 188, 249]
        };
        for y in 25..=55 {
            let i = y * 101 + 50;
            assert_eq!(f.owner[i], 1);
            assert_eq!(f.depth_m[i], 4.);
            assert_eq!(f.pixels.depth[i], 24. / 31.);
            assert_eq!(f.pixels.rgba[i * 4..i * 4 + 3], rgb);
        }
        // The same plane away from the optical axis. On its near side
        // d=4/(1-x/81) is closer than the Gaussian, including at ties.
        for x in -19..=0 {
            let i = (40 * 101 + 50 + x) as usize;
            let exact = (4. / (1. - f64::from(x) / 81.)) as f32;
            assert_eq!(f.owner[i], 1);
            assert_eq!(f.depth_m[i], exact, "rotated={turn} x={x}");
        }
        println!("perspective rotated={turn} ties=31/31 depth=4 rgb={rgb:?}");
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn overlapping_faces_use_linear_order_even_when_ndc_rounds_to_a_tie() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    req.camera.projection = Projection::Perspective {
        fov_y_radians: std::f64::consts::FRAC_PI_2,
    };
    req.camera.far_m = 32.;
    let i = 32 * 65 + 32;
    let ndc = |d: f32| ((d as f64 - 1.) * 32. / (31. * d as f64)) as f32;
    let d = 8f32;
    assert_eq!(ndc(d), ndc(d.next_down()));
    // Sloping, flat and back-facing triangles. The two visible faces cross
    // near the centre. The closest geometric triangle is back-facing.
    for flat in [d.next_down(), d, d.next_up()] {
        let points = [
            [-2., -2., -7.],
            [2., -2., -9.],
            [0., 2., -8.],
            [-2., -2., -flat],
            [2., -2., -flat],
            [0., 2., -flat],
            [-2., -2., -2.],
            [2., -2., -2.],
            [0., 2., -2.],
        ];
        for first in [true, false] {
            let indices = if first {
                [0, 1, 2, 3, 4, 5, 8, 7, 6]
            } else {
                [8, 7, 6, 3, 4, 5, 0, 1, 2]
            };
            let scene = store(triangles(&points, &indices)?, splats(&[1., 12.])?)?;
            let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
            let slope = [221, 188, 249];
            let horizontal = [188, 188, 255];
            let expected = if d < flat || (d == flat && first) {
                slope
            } else {
                horizontal
            };
            assert_eq!(f.owner[i], 1);
            assert_eq!(f.depth_m[i], d.min(flat));
            assert_eq!(f.pixels.depth[i], ndc(d.min(flat)));
            for (pixel, rgb) in [(i - 1, slope), (i, expected), (i + 1, horizontal)] {
                assert_eq!(f.pixels.rgba[pixel * 4..pixel * 4 + 3], rgb);
            }
        }
    }
    // Projecting an off-axis vertex to a local origin gives a non-binary
    // slope per pixel. Its residual must survive at the optical axis.
    let mut small = req;
    small.camera.width = 33;
    small.camera.height = 33;
    for depth in [7.75, 31.] {
        let h = depth / 2.;
        let points = [
            [-h, -h, -depth + h / 2.],
            [h, -h, -depth - h / 2.],
            [0., h, -depth],
        ];
        let scene = store(
            triangles(&points, &[0, 1, 2])?,
            green([0., 0., -depth], -3.)?,
        )?;
        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), small))?;
        let center = 16 * 33 + 16;
        assert_eq!(f.owner[center], 1);
        assert_eq!(f.depth_m[center], depth);
        assert_eq!(f.pixels.depth[center], ndc(depth));
    }
    // An exceptionally wide frustum needs multiple private depth bands.
    // A far fragment must survive in pixels without nearer coverage.
    req.camera.near_m = 2f64.powi(-100);
    req.camera.far_m = 2f64.powi(32);
    let h = 2f32.powi(27);
    let mesh = triangles(
        &[
            [-h, -h, -h],
            [h, -h, -h],
            [0., h, -h],
            [-1., -1., -4.],
            [1., -1., -4.],
            [0., 1., -4.],
        ],
        &[3, 4, 5, 0, 1, 2],
    )?;
    let scene = store(mesh, splats(&[1., -2.])?)?;
    let frame = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
    assert_eq!(frame.depth_m[i], 4.);
    assert_eq!(frame.depth_m[i + 12], h);
    assert_eq!(frame.pixels.depth[i], 1f32.next_down());
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn sloping_clip_boundaries_and_parallel_planes() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    let center = 32 * 65 + 32;
    for projection in [
        req.camera.projection,
        Projection::Perspective {
            fov_y_radians: std::f64::consts::FRAC_PI_2,
        },
    ] {
        req.camera.projection = projection;
        for d in [1., 9.] {
            let scene = store(panel(d - 2., d + 2.)?, splats(&[1., -2.])?)?;
            let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
            if d == 1. {
                assert_eq!(f.owner[center - 1..=center + 1], [0, 1, 1]);
                assert_eq!(f.depth_m[center], 1.);
            } else {
                assert_eq!(f.owner[center - 1..=center + 1], [1, 0, 0]);
                assert_eq!(f.depth_m[center], 0.);
            }
        }
    }
    // A visible plane parallel to -Z (n.z=0). The ray 8 pixels to the
    // right crosses x=1 at d=32.5/8. Include a nonzero subpixel triangle.
    let wall = triangles(
        &[
            [1., -2., -6.],
            [1., -2., -2.],
            [1., 2., -2.],
            [1., 2., -6.],
            [0., 0., -2.],
            [1e-20, 0., -2.],
            [0., 1e-20, -2.],
        ],
        &[0, 1, 2, 0, 2, 3, 4, 5, 6],
    )?;
    let scene = store(wall, splats(&[1., 32.5 / 8.])?)?;
    let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
    assert_eq!(f.owner[center + 8], 1);
    assert_eq!(f.depth_m[center + 8], 32.5 / 8.);
    assert_eq!(f.owner[center], 2);
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn grazing_diagonal_preserves_neighbors_and_face_order() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    req.camera = Camera {
        width: 384,
        height: 384,
        far_m: 17.,
        projection: Projection::Orthographic { height_m: 6. },
        world_to_view: Mat4::from_linear_translation(energon_domain::Mat3::IDENTITY, [0., 0., -8.]),
        ..req.camera
    };
    let (x, y, a) = (91.5 / 64., 95.5 / 64., 137. / 524288.);
    let index = |j: i32| ((96 + j) * 384 + (283 + j)) as usize;
    // Every vertex satisfies a * (d - 8) = 7 * (X + Y - x - y).
    // The pixel centers below have barycentrics (1/4-j/64, 1/4+j/64, 1/2)
    // for both triangles, so they are interior with d exactly 8.
    for h in [1., 0.75] {
        let slope = [(-1., -h), (1., -h), (0., h)]
            .map(|(q, t)| [x + q / 2. + a * t / 2., y - q / 2. + a * t / 2., -7. * t]);
        for d in [16., 8., 8f32.next_up(), 8f32.next_down()] {
            let scene = store(triangles(&slope, &[0, 1, 2])?, green([x, y, 8. - d], -3.)?)?;
            let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
            for j in -6..=6 {
                let i = index(j);
                assert_eq!(f.owner[i], if d < 8. { 2 } else { 1 }, "h={h} d={d} j={j}");
                assert_eq!(f.depth_m[i], d.min(8.));
                assert_eq!(f.pixels.depth[i], (d.min(8.) - 1.) / 16.);
                if d >= 8. {
                    assert_eq!(f.pixels.rgba[4 * i..4 * i + 4], [238, 238, 188, 255]);
                } else {
                    let r = f64::from(j) / (64. * (-3f64).exp());
                    let alpha = 0.5 * (-r * r).exp();
                    let length = (98. + f64::from(a).powi(2)).sqrt();
                    for (c, n) in [7., 7., f64::from(a)].into_iter().enumerate() {
                        let base = 0.5 * (1. + n / length);
                        let rgb = srgb((1. - alpha) * base + if c == 1 { alpha } else { 0. });
                        assert!(f.pixels.rgba[4 * i + c].abs_diff(rgb) <= 1);
                    }
                }
            }
        }
        for d in [8f32.next_down(), 8., 8f32.next_up()] {
            let flat = [(-0.5, -0.5), (0.5, -0.5), (0., 0.5)].map(|(u, v)| [x + u, y + v, 8. - d]);
            for first in [false, true] {
                let points = if first { [slope, flat] } else { [flat, slope] };
                let mesh = triangles(points.as_flattened(), &[0, 1, 2, 3, 4, 5])?;
                let scene = store(mesh, green([x, y, -8.], -3.)?)?;
                let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
                let rgb = if d > 8. || (d == 8. && first) {
                    [238, 238, 188]
                } else {
                    [188, 188, 255]
                };
                for j in 0..3 {
                    let i = index(j);
                    assert_eq!(f.owner[i], 1);
                    assert_eq!(f.depth_m[i], d.min(8.));
                    assert_eq!(f.pixels.depth[i], (d.min(8.) - 1.) / 16.);
                    assert_eq!(
                        f.pixels.rgba[4 * i..4 * i + 3],
                        rgb,
                        "h={h} d={d} first={first} j={j}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn expanded_planes_keep_the_same_interior_depth() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    req.camera = Camera {
        width: 384,
        height: 384,
        far_m: 17.,
        projection: Projection::Orthographic { height_m: 6. },
        world_to_view: Mat4::from_linear_translation(energon_domain::Mat3::IDENTITY, [0., 0., -8.]),
        ..req.camera
    };
    // Both families satisfy K*(x+y)+z=0 regardless of the extension.
    // Every tested pixel center lies strictly inside the face on x=-y.
    for (extent, k) in [
        (4., 1.),
        (37_795_713_024., 1.),
        (9_448_928_256., 1.),
        (4., 7_651_618.),
        (3521. + 229. / 4096., 7_651_618.),
        (3095. + 957. / 1024., 7_757_448.5),
    ] {
        let h = 1. / 4096.;
        let mut points = if k == 1. {
            [[-1., -1., 2.], [extent, 0., -extent], [-1., 1., 0.]]
        } else {
            [
                [-0.5, 0.5 - h, k * h],
                [extent, -extent + 2. * h, -2. * k * h],
                [-0.5, 0.5 + h, -k * h],
            ]
        };
        let k = f64::from(k);
        let len = (2. * k * k + 1.).sqrt();
        for _ in 0..3 {
            for g in [16., 8., 8f32.next_up(), 8f32.next_down()] {
                let scene = store(
                    triangles(&points, &[0, 1, 2])?,
                    green([1. / 128., -1. / 128., 8. - g], -3.)?,
                )?;
                let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
                for j in -6..=6 {
                    let i = (192 + j) as usize * 385;
                    let d = g.min(8.);
                    assert_eq!(
                        f.owner[i],
                        if g < 8. { 2 } else { 1 },
                        "extent={extent} g={g} j={j}"
                    );
                    assert_eq!(f.depth_m[i], d);
                    assert_eq!(f.pixels.depth[i], (d - 1.) / 16.);
                    let r = f64::from(j) / (64. * (-3f64).exp());
                    let alpha = if g < 8. { 0.5 * (-r * r).exp() } else { 0. };
                    for (c, n) in [k, k, 1.].into_iter().enumerate() {
                        let mesh = 0.5 * (1. + n / len);
                        let want = srgb((1. - alpha) * mesh + if c == 1 { alpha } else { 0. });
                        assert!(f.pixels.rgba[i * 4 + c].abs_diff(want) <= 1);
                    }
                }
            }
            points.rotate_left(1);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn perspective_large_depth_ratio_preserves_face_order_at_both_scales() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    req.camera.projection = Projection::Perspective {
        fov_y_radians: std::f64::consts::FRAC_PI_2,
    };
    let i = 32 * 65 + 32;
    for power in [54, 55, 56] {
        let w = 2f32.powi(power);
        for s in [1., 1. / w] {
            req.camera.near_m = f64::from(s);
            req.camera.far_m = f64::from(2. * w * s);
            // The center hit 8*S*W/(W+4) rounds to exactly 8*S.
            let mut slope =
                [[-2., -2., -4.], [w / 2., 0., -w], [-2., 2., -4.]].map(|p| p.map(|x| x * s));
            let flat = [[-2., -2., -6.], [2., -2., -6.], [0., 2., -6.]].map(|p| p.map(|x| x * s));
            let points = [slope, flat];
            for indices in [[0, 1, 2, 3, 4, 5], [3, 4, 5, 0, 1, 2]] {
                let mesh = triangles(points.as_flattened(), &indices)?;
                let scene = store(mesh, green([0., 0., -6. * s], (s / 4.).ln())?)?;
                let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
                assert_eq!((f.owner[i], f.depth_m[i]), (1, 6. * s));
                assert_eq!(f.pixels.rgba[4 * i..4 * i + 3], [188, 188, 255]);
            }
            for _ in 0..3 {
                for g in [6., 8f32.next_down(), 8., 8f32.next_up(), 16.] {
                    let mesh = triangles(&slope, &[0, 1, 2])?;
                    let scene = store(mesh, green([0., 0., -g * s], (s / 4.).ln())?)?;
                    let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
                    let (owner, rgb) = if g < 8. {
                        (2, [183, 225, 162])
                    } else {
                        (1, [249, 188, 221])
                    };
                    assert_eq!(f.owner[i], owner, "power={power} s={s} g={g}");
                    assert_eq!(f.depth_m[i], g.min(8.) * s);
                    assert_eq!(f.pixels.depth[i], 1. - 1. / g.min(8.));
                    assert_eq!(f.pixels.rgba[4 * i..4 * i + 3], rgb);
                }
                slope.rotate_left(1);
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn equal_far_vertices_keep_the_visible_contour_under_permutation() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    for (r, b, k, opaque, blended) in [
        (
            31.,
            169395. / 65536.,
            19_368_042.,
            [255, 190, 188],
            [187, 226, 137],
        ),
        (45., 2., 4_089_041., [255, 189, 188], [188, 225, 137]),
    ] {
        // K*(r*x+y)+z=0. The first two vertices lie beyond far and
        // the third behind the eye. Each target ray hits z=0 exactly.
        for scale in [1_f32, 2f32.powi(-21)] {
            let h = 1. / 1024.;
            let mut face = [
                [1. / 16., -r / 16. + h, -k * h],
                [-b, b * r + h, -k * h],
                [1. / 16., -r / 16. - h, k * h],
            ]
            .map(|p| p.map(|x| x * scale));
            let s = f64::from(scale);
            for perspective in [false, true] {
                // For the odd, non-square perspective viewport move
                // the world origin onto the ray of pixel (64,48).
                let (width, height, x, y, projection, translation, at) = if perspective {
                    (
                        257,
                        193,
                        64,
                        48,
                        Projection::Perspective {
                            fov_y_radians: 2. * (193_f64 / 1024.).atan(),
                        },
                        [-s, 0.75 * s, -8. * s],
                        [0., 0.],
                    )
                } else {
                    (
                        384,
                        384,
                        192,
                        192 + (r as u32 - 1) / 2,
                        Projection::Orthographic { height_m: 6. * s },
                        [0., 0., -8. * s],
                        [scale / 128., -r * scale / 128.],
                    )
                };
                req.camera = Camera {
                    width,
                    height,
                    projection,
                    near_m: s,
                    far_m: 17. * s,
                    world_to_view: Mat4::from_linear_translation(
                        energon_domain::Mat3::IDENTITY,
                        translation,
                    ),
                };
                let i = (width * y + x) as usize;
                for _ in 0..3 {
                    for g in [16., 8., 8f32.next_up(), 8f32.next_down()] {
                        let scene = store(
                            triangles(&face, &[0, 1, 2])?,
                            green([at[0], at[1], (8. - g) * scale], scale.ln() - 3.)?,
                        )?;
                        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
                        let (owner, rgb) = if g < 8. { (2, blended) } else { (1, opaque) };
                        let d = g.min(8.);
                        let ndc = if perspective {
                            17. * (f64::from(d) - 1.) / (16. * f64::from(d))
                        } else {
                            (f64::from(d) - 1.) / 16.
                        };
                        assert_eq!(
                            (f.owner[i], f.depth_m[i]),
                            (owner, d * scale),
                            "r={r} g={g} scale={scale} perspective={perspective}"
                        );
                        assert_eq!(f.pixels.depth[i], ndc as f32);
                        assert_eq!(
                            f.pixels.rgba[4 * i..4 * i + 4],
                            [rgb[0], rgb[1], rgb[2], 255]
                        );
                    }
                    face.rotate_left(1);
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn depth_midpoint_rounds_once_to_even() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let req = request();
    let i = 32 * 65 + 32;
    for left in [4_f32, 4_f32.next_up()] {
        let right = left.next_up();
        let mid = if left.to_bits() & 1 == 0 { left } else { right };
        let scene = store(panel(left, right)?, green([0., 0., -8.], -3.)?)?;
        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
        assert_eq!(f.depth_m[i - 1..=i + 1], [left, mid, right]);
    }
    Ok(())
}

fn front_camera(scale: f32) -> Camera {
    let s = f64::from(scale);
    Camera {
        width: 384,
        height: 384,
        near_m: s,
        far_m: 17. * s,
        world_to_view: Mat4::from_linear_translation(
            energon_domain::Mat3::IDENTITY,
            [0., 0., -8. * s],
        ),
        projection: Projection::Orthographic { height_m: 6. * s },
    }
}

fn thin_face(r: f32, power: i32) -> [[f32; 3]; 3] {
    let a = 1. / 64. + 2_f32.powi(-24);
    let k = 1.234567_f32 * 2_f32.powi(power);
    let h = 1. / 1024.;
    [
        [a, -r * a + h, -k * h],
        [-2., 2. * r + h, -k * h],
        [a, -r * a - h, k * h],
    ]
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn lost_gradient_ratio_is_recovered_before_gaussians() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    for (r, power) in [(5., 32), (7., 29)] {
        let y = 192 + (r as usize - 1) / 2;
        let i = 384 * y + 192;
        for sign in [1., -1.] {
            for scale in [1_f32, 2_f32.powi(-23)] {
                req.camera = front_camera(scale);
                let mut face =
                    thin_face(r, power).map(|[x, y, z]| [x * scale, y * scale, sign * z * scale]);
                // The ray has r*X + Y = 0, so both slopes have d=8s.
                for _ in 0..3 {
                    for g in [8_f32.next_down(), 8., 8_f32.next_up(), 16.] {
                        let scene = store(
                            triangles(&face, &[0, 1, 2])?,
                            green(
                                [scale / 128., -r * scale / 128., (8. - g) * scale],
                                scale.ln() - 3.,
                            )?,
                        )?;
                        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
                        let stats = f.depth_stats;
                        assert!(
                            stats.exact > 0
                                && stats.corrected > 0
                                && stats.corrected <= stats.exact
                        );
                        assert_eq!(stats.patch_bytes, stats.corrected as u64 * 12);
                        assert_eq!(
                            (f.owner[i], f.depth_m[i]),
                            (if g < 8. { 2 } else { 1 }, g.min(8.) * scale)
                        );
                        let k = f64::from(sign * 1.234567_f32 * 2_f32.powi(power));
                        let normal = [k * f64::from(r), k, 1.];
                        let length = normal[0].hypot(k).hypot(1.);
                        for (j, n) in normal.into_iter().enumerate() {
                            let mesh = 0.5 * (1. + n / length);
                            let linear = if g < 8. {
                                0.5 * (mesh + f64::from(j == 1))
                            } else {
                                mesh
                            };
                            assert_eq!(f.pixels.rgba[4 * i + j], srgb(linear));
                        }
                        assert_eq!(f.pixels.rgba[4 * i + 3], 255);
                    }
                    face.rotate_left(1);
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn original_midpoint_and_both_perturbations_round_once() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    for perspective in [false, true] {
        req.camera = front_camera(1.);
        let mut x = 1. / 128.;
        if perspective {
            req.camera.width = 385;
            req.camera.height = 385;
            req.camera.projection = Projection::Perspective {
                fov_y_radians: 2. * 0.375_f64.atan(),
            };
            x = 0.;
        }
        let i = 192 * req.camera.width as usize + 192;
        let (a, b) = (0.7301, 0.9);
        for left in [8_f32, 8_f32.next_up()] {
            req.camera.world_to_view = Mat4::from_linear_translation(
                energon_domain::Mat3::IDENTITY,
                [0., 0., -f64::from(left)],
            );
            for side in [-1, 0, 1] {
                // All three rays have half their weight on A. Depth
                // is left + 2^-21 - side*2^-51, before any rounding.
                let face = [
                    [x - a, -b / 2., side as f32 * 2_f32.powi(-50)],
                    [x + a, -b, -2_f32.powi(-20)],
                    [x + a, b, -2_f32.powi(-20)],
                ];
                let want = if side < 0 || (side == 0 && left.to_bits() & 1 != 0) {
                    left.next_up()
                } else {
                    left
                };
                for g in [left, 16.] {
                    let scene = store(
                        triangles(&face, &[0, 1, 2])?,
                        green([x, -x, left - g], -3.)?,
                    )?;
                    let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
                    let hit = g < want;
                    assert!(f.depth_stats.exact > 0);
                    assert_eq!(
                        (f.owner[i], f.depth_m[i]),
                        (if hit { 2 } else { 1 }, want.min(g))
                    );
                    assert_eq!(
                        f.pixels.rgba[4 * i..4 * i + 4],
                        if hit {
                            [137, 225, 188, 255]
                        } else {
                            [188, 188, 255, 255]
                        }
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Metal or Vulkan"]
fn exact_candidates_reenter_clip_order_and_transmittance() -> Result<(), String> {
    let mut gpu = ok(Headless::open())?;
    let mut req = request();
    let i = 384 * 194 + 192;
    let tri = thin_face(5., 32);
    let flat = [[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]];
    let points = [tri, flat].concat();
    let at = |g: f32| green([1. / 128., -5. / 128., 8. - g], -3.);
    for (indices, rgb) in [
        ([0, 1, 2, 3, 4, 5], [254, 203, 188]),
        ([3, 4, 5, 0, 1, 2], [188, 188, 255]),
    ] {
        req.camera = front_camera(1.);
        let scene = store(triangles(&points, &indices)?, at(8.)?)?;
        // The uncorrected sliver would be clipped and lose even if
        // submitted first. Both faces now compete at exactly 8.
        req.camera.far_m = f64::from(8_f32.next_up());
        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
        assert_eq!((f.owner[i], f.depth_m[i]), (1, 8.));
        assert_eq!(f.pixels.rgba[4 * i..4 * i + 3], rgb);
        req.camera.near_m = 8.;
        req.camera.far_m = 17.;
        let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
        assert_eq!(f.pixels.depth[i], 0.);
        assert_eq!(f.pixels.rgba[4 * i..4 * i + 3], rgb);
    }
    req.camera = front_camera(1.);
    let scene = store(triangles(&tri, &[0, 1, 2])?, at(16.)?)?;
    let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
    let total = f.upload_bytes;
    assert!(f.depth_stats.patch_bytes > 0);
    req.upload_budget = total - 1;
    assert!(matches!(
        gpu.render_hybrid_root(&scene.snapshot(), req),
        Err(energon_gpu::Failure::ResourceLimit)
    ));
    req.upload_budget = total;
    assert_eq!(
        ok(gpu.render_hybrid_root(&scene.snapshot(), req))?.upload_bytes,
        total
    );
    req = request();
    req.camera = front_camera(1.);
    req.camera.near_m = f64::from(8_f32.next_up());
    let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
    assert_eq!((f.owner[i], f.depth_m[i]), (2, 16.));
    // Red and green ahead, blue at a tie, then the sliver's normal.
    let gs = ok(Gaussians::new(
        0,
        GaussianColumns {
            centers: columns(&[2., 1., 0.].map(|z| [1. / 128., -5. / 128., z])),
            log_scales: std::array::from_fn(|_| Column::filled(3, -3.)),
            rotations_wxyz: [1., 0., 0., 0.].map(|x| Column::filled(3, x)),
            opacity_logits: Column::filled(3, 0.),
            sh_dc: columns(&[[2., -2., -2.], [-2., 2., -2.], [-2., -2., 2.]]),
            sh_rest: vec![],
        },
    ))?;
    req.camera = front_camera(1.);
    let scene = store(triangles(&[tri, tri].concat(), &[0, 1, 2, 3, 4, 5])?, gs)?;
    let f = ok(gpu.render_hybrid_root(&scene.snapshot(), req))?;
    assert_eq!(f.depth_stats.exact, 2 * f.depth_stats.unique_pixels);
    assert_eq!((f.owner[i], f.depth_m[i]), (2, 6.));
    let n = 26_f64.sqrt();
    assert_eq!(
        f.pixels.rgba[4 * i..4 * i + 4],
        [
            srgb(0.5 + 0.125 * (1. + 5. / n)),
            srgb(0.25 + 0.125 * (1. + 1. / n)),
            srgb(0.125),
            255
        ]
    );
    Ok(())
}
