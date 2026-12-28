//! Independent analytic pixel oracles. Run with --include-ignored --nocapture.
use energon_core::Column;
use energon_domain::{
    Mat3, Mat4, Mesh, MeshColumns, Object, Scene, SceneSnapshot, SourceTransform,
    read_mesh_ply_bytes,
};
use energon_gpu::{
    Camera, Failure, Headless,
    MeshMode::{self, *},
    MeshRequest, Projection, Readback,
};
use std::process::Command;

const MODES: [MeshMode; 3] = [Shaded, Flat, Wire];
const BACKGROUND: [u8; 3] = [99; 3];

fn snapshot(mesh: Mesh) -> SceneSnapshot {
    let mut scene = Scene::default();
    scene.insert(Object::Mesh(mesh)).unwrap();
    SceneSnapshot::new(7, scene)
}

fn request(camera: Camera, mode: MeshMode) -> MeshRequest<'static> {
    MeshRequest {
        revision: 7,
        object: "m1",
        mode,
        camera,
        upload_budget: 7_200_064,
    }
}

fn draw(gpu: &mut Headless, scene: &SceneSnapshot, camera: Camera, mode: MeshMode) -> Readback {
    let frame = gpu.render_mesh(scene, request(camera, mode)).unwrap();
    assert_eq!(
        (frame.mode, frame.camera, frame.revision),
        (mode, camera, 7)
    );
    assert_eq!(
        (frame.pixels.width, frame.pixels.height),
        (camera.width, camera.height)
    );
    frame.pixels
}

fn normal_rgb(n: [f64; 3]) -> [u8; 3] {
    let len = n.iter().map(|v| v * v).sum::<f64>().sqrt();
    n.map(|v| {
        let x = (1. + v / len) * 0.5;
        let s = if x <= 0.0031308 {
            12.92 * x
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        };
        (255. * s).round() as u8
    })
}

fn compare(name: &str, pixels: &Readback, oracle: impl Fn(f64, f64) -> ([u8; 3], f64)) {
    let count = (pixels.width * pixels.height) as usize;
    assert_eq!((pixels.rgba.len(), pixels.depth.len()), (count * 4, count));
    let mut covered = 0;
    let mut ink = 0;
    let mut rgb_sum = 0u64;
    let mut rgb_max = 0;
    let mut depth_max = 0f64;
    for (i, rgba) in pixels.rgba.as_chunks::<4>().0.iter().enumerate() {
        let x = i as u32 % pixels.width;
        let y = i as u32 / pixels.width;
        let (rgb, z) = oracle(x as f64 + 0.5, y as f64 + 0.5);
        assert_eq!(rgba[3], 255);
        let depth = pixels.depth[i] as f64;
        assert_eq!(depth < 1., z < 1., "{name} coverage {x},{y}");
        covered += usize::from(depth < 1.);
        ink += usize::from(rgba[..3] != BACKGROUND);
        depth_max = depth_max.max((depth - z).abs());
        for (a, b) in rgba.iter().zip(rgb) {
            let diff = a.abs_diff(b);
            assert!(diff <= 1, "{name} at {x},{y} got {rgba:?} expected {rgb:?}");
            rgb_max = rgb_max.max(diff);
            rgb_sum += u64::from(diff);
        }
    }
    assert!(depth_max <= 2e-6, "{name} z error {depth_max}");
    assert!(covered > 0 && covered < count);
    println!(
        "{name} covered={covered}/{count} ink={ink} IoU=1 rgb_max={rgb_max} MAE={:.6} z_max={depth_max:.3e}",
        rgb_sum as f64 / (3 * count) as f64
    );
}

fn fold_camera() -> Camera {
    // 100 pixels/m. Shift off integer/half-integer edge ties. Row pitch needs padding.
    Camera {
        width: 154,
        height: 150,
        near_m: 1.,
        far_m: 9.,
        world_to_view: Mat4::from_linear_translation(
            Mat3::from_rows([[1., 0., 0.], [0., 0.8, -0.6], [0., 0.6, 0.8]]),
            [-0.49875, -0.0025, -4.],
        ),
        projection: Projection::Orthographic { height_m: 1.5 },
    }
}

fn fold() -> Mesh {
    // PV7's +Z and +Y faces with unnormalized normals on their shared edge.
    Mesh::new(MeshColumns {
        positions: [[0., 1., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]]
            .map(|v| Column::from_slice(&v)),
        vertex_normals: Some(
            [[0.; 4], [1., 1., 0., 1.], [1., 1., 1., 0.]].map(|v| Column::from_slice(&v)),
        ),
        corner_vertices: Column::from_slice(&[0, 1, 2, 0, 3, 1]),
        ..Default::default()
    })
    .unwrap()
}

fn fold_pixel(mode: MeshMode, x: f64, y: f64) -> ([u8; 3], f64) {
    let u = x - 27.125;
    let v = (y - 75.25).abs();
    let top = y < 75.25;
    let (height, advance) = if top { (80., 0.6) } else { (60., 0.8) };
    let s = v / height;
    let margin = 1. - u / 100. - s;
    if u < 0. || margin < 0. {
        return (BACKGROUND, 1.);
    }
    let rgb = match mode {
        Wire => {
            let diagonal = margin * height / (1. + (height / 100.).powi(2)).sqrt();
            if u.min(v).min(diagonal) <= 0.5 {
                [255; 3]
            } else {
                BACKGROUND
            }
        }
        Flat if top => normal_rgb([0., 0., 1.]),
        Flat => normal_rgb([0., 1., 0.]),
        Shaded if top => normal_rgb([0., 1. - s, 1.]),
        Shaded => normal_rgb([0., 1., 1. - s]),
    };
    (rgb, (3. - advance * s) / 8.)
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn pv7_fold_all_pixels_and_replay() {
    let mut gpu = Headless::open().unwrap();
    let camera = fold_camera();
    let scene = snapshot(fold());
    let frames = MODES.map(|mode| {
        let pixels = draw(&mut gpu, &scene, camera, mode);
        compare(&format!("PV7 {mode:?}"), &pixels, |x, y| {
            fold_pixel(mode, x, y)
        });
        pixels
    });
    for (a, b) in [(0, 1), (1, 2), (0, 2)] {
        let changed = frames[a]
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(frames[b].rgba.as_chunks::<4>().0)
            .filter(|(x, y)| x != y)
            .count();
        println!("PV7 {:?}/{:?} changed={changed}", MODES[a], MODES[b]);
        assert!(changed > 6800);
        assert_eq!(frames[a].depth, frames[b].depth);
    }
    assert_eq!(draw(&mut gpu, &scene, camera, Shaded), frames[0]);
}

const X02_VIEWS: [(&str, [f64; 3]); 4] = [
    ("front", [0., 0., 1.]),
    ("right", [1., 0., 0.]),
    ("back", [0., 0., -1.]),
    ("left", [-1., 0., 0.]),
];

fn x02(variant: i32) -> ([(Camera, [f64; 4]); 4], Mesh) {
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/x02.py", &variant.to_string()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut rows = output.stdout.splitn(5, |b| *b == b'\n');
    let views: [_; 4] = std::array::from_fn(|_| {
        let values: Vec<f64> = std::str::from_utf8(rows.next().unwrap())
            .unwrap()
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        let view = Mat4::from_cols(std::array::from_fn(|i| {
            std::array::from_fn(|j| values[i * 4 + j])
        }));
        let mask: [f64; 4] = values[16..].try_into().unwrap();
        (view, mask)
    });
    let mesh = read_mesh_ply_bytes(rows.next().unwrap(), &SourceTransform::identity()).unwrap();
    assert_eq!(mesh.faces().iter().unwrap().count(), 100_000);

    let views = views.map(|(world_to_view, mask)| {
        let camera = Camera {
            width: 384,
            height: 384,
            near_m: 1.,
            far_m: 17.,
            world_to_view,
            projection: Projection::Orthographic { height_m: 6. },
        };
        (camera, mask)
    });
    (views, mesh)
}

#[test]
#[ignore = "requires Python 3 and a hardware Metal or Vulkan adapter"]
fn x02_five_frozen_boxes_four_cameras_three_modes() {
    let mut gpu = Headless::open().unwrap();
    for variant in 1..=5 {
        let (views, mesh) = x02(variant);
        let scene = snapshot(mesh);
        for ((camera, [left, top, right, bottom]), (name, normal)) in
            views.into_iter().zip(X02_VIEWS)
        {
            let extent = if normal[0] == 0. {
                32 + 2 * variant
            } else {
                48 + 4 * variant
            };
            let depth = (7. - extent as f64 / 64.) / 16.;
            // Each visible grid cell is split on a diagonal. At most 1.36 x 1.28 px,
            // so its triangle inradius is below 0.5 px. Every covered centre is ink.
            for mode in MODES {
                let frame = draw(&mut gpu, &scene, camera, mode);
                let color = if mode == Wire {
                    [255; 3]
                } else {
                    normal_rgb(normal)
                };
                compare(&format!("X02-{variant} {name} {mode:?}"), &frame, |x, y| {
                    if (left..right).contains(&x) && (top..bottom).contains(&y) {
                        (color, depth)
                    } else {
                        (BACKGROUND, 1.)
                    }
                });
            }
        }
    }
}

#[test]
#[ignore = "requires Python 3 and a hardware Metal or Vulkan adapter"]
fn smooth_cube_distinguishes_modes_in_all_four_views() {
    let (views, _) = x02(1);
    let half = 47.75;
    // Vertex bits select +X, +Y, +Z. Each visible diagonal runs bottom-left to top-right.
    let axes = |scale: f32| {
        [1, 2, 4].map(|bit| {
            let values: [f32; 8] =
                std::array::from_fn(|i| if i & bit == 0 { -scale } else { scale });
            Column::from_slice(&values)
        })
    };
    let faces = [
        [4, 5, 7, 6],
        [5, 1, 3, 7],
        [1, 0, 2, 3],
        [0, 4, 6, 2],
        [6, 7, 3, 2],
        [0, 1, 5, 4],
    ];
    let indices: Vec<_> = faces
        .into_iter()
        .flat_map(|[a, b, c, d]| [a, b, c, a, c, d])
        .collect();
    let scene = snapshot(
        Mesh::new(MeshColumns {
            positions: axes(half as f32 / 64.),
            vertex_normals: Some(axes(1.)),
            corner_vertices: Column::from_slice(&indices),
            ..Default::default()
        })
        .unwrap(),
    );
    let mut gpu = Headless::open().unwrap();
    for ((camera, _), (name, [nx, _, nz])) in views.into_iter().zip(X02_VIEWS) {
        for mode in MODES {
            let frame = draw(&mut gpu, &scene, camera, mode);
            compare(&format!("cube {name} {mode:?}"), &frame, |x, y| {
                let (u, v) = (x - 192., 192. - y);
                let margin = half - u.abs().max(v.abs());
                if margin < 0. {
                    return (BACKGROUND, 1.);
                }
                let rgb = match mode {
                    Shaded => normal_rgb([half * nx + u * nz, v, half * nz - u * nx]),
                    Flat => normal_rgb([nx, 0., nz]),
                    Wire if margin <= 0.5 || (u - v).abs() / std::f64::consts::SQRT_2 <= 0.5 => {
                        [255; 3]
                    }
                    Wire => BACKGROUND,
                };
                (rgb, (7. - half / 64.) / 16.)
            });
        }
    }
}

const CLIP_CAMERA: Camera = Camera {
    width: 65,
    height: 65,
    projection: Projection::Orthographic { height_m: 2. },
    near_m: 3.,
    far_m: 23.,
    world_to_view: Mat4::IDENTITY,
};
const PERSPECTIVE: Projection = Projection::Perspective {
    fov_y_radians: std::f64::consts::FRAC_PI_2,
};

fn triangle(points: [[f32; 3]; 3], indices: [u32; 3]) -> SceneSnapshot {
    snapshot(
        Mesh::new(MeshColumns {
            positions: std::array::from_fn(|axis| Column::from_slice(&points.map(|p| p[axis]))),
            vertex_normals: Some([0., 0., 1.].map(|v| Column::filled(3, v))),
            corner_vertices: Column::from_slice(&indices),
            ..Default::default()
        })
        .unwrap(),
    )
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn degeneracy_is_independent_of_the_first_vertex() {
    let mut gpu = Headless::open().unwrap();
    let camera = Camera {
        near_m: 1.,
        far_m: 5.,
        ..CLIP_CAMERA
    };
    let u = 2_f32.powi(-56);
    for indices in [[0, 1, 2], [1, 2, 0], [2, 0, 1]] {
        let scene = |c| triangle([[0.75, 0.25, -2.], [0., 0., -2.], c], indices);
        let collinear = scene([9. * u, 3. * u, -2.]);
        let thin = scene([u, 0., -2.]);
        for mode in MODES {
            let err = gpu
                .render_mesh(&collinear, request(camera, mode))
                .unwrap_err();
            assert_eq!(err.code(), "invalid_mesh");
            // Its area is positive, but the projection covers no pixel centre.
            assert!(
                draw(&mut gpu, &thin, camera, mode)
                    .depth
                    .iter()
                    .all(|&z| z == 1.)
            );
        }
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn near_inclusive_far_exclusive_for_nonbinary_slopes() {
    let mut gpu = Headless::open().unwrap();
    for (projection, n, f, endpoint, inside) in [
        (CLIP_CAMERA.projection, 3., 23., 3., 1201),
        (PERSPECTIVE, 3., 23., 3., 145),
        (CLIP_CAMERA.projection, 1., 42., 42., 1201),
        (PERSPECTIVE, 7., 10., 10., 13),
        // On Metal, w * reciprocal(w) can round below 1 for w=41.
        (PERSPECTIVE, 1., 41., 41., 1),
    ] {
        let camera = Camera {
            projection,
            near_m: n,
            far_m: f,
            ..CLIP_CAMERA
        };
        for mode in MODES {
            let counts = [-0.01, 0., 0.01].map(|delta| {
                let d = (endpoint + delta) as f32;
                let scene = triangle(
                    [[-0.75, -0.75, -d], [0.75, -0.75, -d], [0., 0.75, -d]],
                    [0, 1, 2],
                );
                let pixels = draw(&mut gpu, &scene, camera, mode);
                let d = f64::from(d);
                let scale = if projection == PERSPECTIVE { f / d } else { 1. };
                let z = if (n..f).contains(&d) {
                    (d - n) / (f - n) * scale
                } else {
                    1.
                };
                let count = pixels.depth.iter().filter(|&&v| v < 1.).count();
                assert_eq!(
                    count,
                    if z < 1. { inside } else { 0 },
                    "{mode:?} {projection:?} d={d}"
                );
                assert!((f64::from(pixels.depth[32 * 65 + 32]) - z).abs() < 2e-6);
                if d == n {
                    assert_eq!(pixels.depth[32 * 65 + 32], 0.);
                }
                if z == 1. {
                    assert!(
                        pixels
                            .rgba
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .all(|p| p == &[99, 99, 99, 255])
                    );
                }
                count
            });
            println!("clip {projection:?} {mode:?} n={n} f={f} d={endpoint} +/-0.01 {counts:?}");
        }
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn interior_depth_survives_the_clip_divide_and_depth_rounding() {
    let mut gpu = Headless::open().unwrap();
    let u = 2_f64.powi(-26);
    let large = 2_f64.powi(75);
    for (projection, near_m, far_m, sample) in [
        (CLIP_CAMERA.projection, 1., 8., 8_f32.next_down()),
        (PERSPECTIVE, 61., 102., 102_f32.next_down()),
        (PERSPECTIVE, 1., 316., 315.99),
        // Even when ideal z rounds to the clear code, d is strictly inside.
        (PERSPECTIVE, 1., 4096., 4095.99),
        (
            CLIP_CAMERA.projection,
            1. + 3. * u,
            1. + 21. * u,
            (1. + 16. * u) as f32,
        ),
        (
            PERSPECTIVE,
            1. + 3. * u,
            1. + 21. * u,
            (1. + 16. * u) as f32,
        ),
        // The same three-step interval at a scale where the rasterizer's
        // reciprocal w alone is insufficient to reconstruct depth on Metal.
        (
            PERSPECTIVE,
            (1.125 + 3. * u) * large,
            (1.125 + 21. * u) * large,
            ((1.125 + 16. * u) * large) as f32,
        ),
    ] {
        let camera = Camera {
            near_m,
            far_m,
            projection,
            ..CLIP_CAMERA
        };
        let (n, f) = (near_m as f32, far_m as f32);
        let effective = Camera {
            near_m: n.into(),
            far_m: f.into(),
            ..camera
        };
        for d in [n.next_down(), n, sample, f, f.next_up()] {
            let a = if projection == PERSPECTIVE {
                0.75 * d
            } else {
                0.75
            };
            let scene = triangle([[-a, -a, -d], [a, -a, -d], [0., a, -d]], [0, 1, 2]);
            let inside = (n..f).contains(&d);
            let scale = if projection == PERSPECTIVE {
                f64::from(f) / f64::from(d)
            } else {
                1.
            };
            let z =
                (f64::from(d) - effective.near_m) * scale / (effective.far_m - effective.near_m);
            for mode in MODES {
                let image = draw(&mut gpu, &scene, camera, mode);
                if camera != effective {
                    assert_eq!(image, draw(&mut gpu, &scene, effective, mode));
                }
                let mut count = 0;
                for (i, &depth) in image.depth.iter().enumerate() {
                    let x = (i % 65) as f64 - 32.;
                    let y = 32. - (i / 65) as f64;
                    let covered = inside && y >= -24.375 && 2. * x.abs() + y <= 24.375;
                    assert_eq!(depth < 1., covered, "{camera:?} {mode:?} d={d} pixel {i}");
                    if covered {
                        count += 1;
                        if d == n {
                            assert_eq!(depth, 0.);
                        } else if camera == effective {
                            assert_eq!(depth, (z as f32).min(1_f32.next_down()));
                        } else {
                            assert!((f64::from(depth) - z).abs() <= 2e-6);
                        }
                    } else {
                        assert_eq!(depth, 1.);
                        assert_eq!(image.rgba[4 * i..4 * i + 4], [99, 99, 99, 255]);
                    }
                }
                assert_eq!(count, if inside { 1201 } else { 0 });
            }
        }
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn clipping_preserves_the_visible_part_of_crossing_triangles() {
    let mut gpu = Headless::open().unwrap();
    for projection in [CLIP_CAMERA.projection, PERSPECTIVE] {
        let perspective = projection == PERSPECTIVE;
        for (n, f, bottom, top) in [
            (3., 23., 2., 8.),
            (3., 23., 16., 32.),
            // One f32 step inside and two outside. Rounding clip.z to the
            // nearest value can move the intersection from 1/3 to 1/4.
            (
                61.,
                102.,
                f64::from(102_f32.next_down()),
                f64::from(102_f32.next_up().next_up()),
            ),
        ] {
            let camera = Camera {
                projection,
                near_m: n,
                far_m: f,
                ..CLIP_CAMERA
            };
            // Both projections have NDC corners (+/-0.75,-0.75), (0,0.75).
            let radius = |d: f64| if perspective { 0.75 * d } else { 0.75 };
            let a = radius(bottom) as f32;
            let b = radius(top) as f32;
            let scene = triangle(
                [
                    [-a, -a, -(bottom as f32)],
                    [a, -a, -(bottom as f32)],
                    [0., b, -(top as f32)],
                ],
                [0, 1, 2],
            );
            // NDC depth is affine in screen Y. Intersect with the clipping
            // planes before snapping the new vertices to Metal's 1/256 px grid.
            let depth = |d: f64| (d - n) / (f - n) * if perspective { f / d } else { 1. };
            let (z0, z1) = (depth(bottom), depth(top));
            let y_at = |z: f64| ((56.875 - 48.75 * (z - z0) / (z1 - z0)) * 256.).round() / 256.;
            let (lo, hi) = (z0.max(0.), z1.min(1.));
            let (y0, y1) = (y_at(lo), y_at(hi));
            for mode in MODES {
                let pixels = draw(&mut gpu, &scene, camera, mode);
                let mut grid_error = 0_f64;
                let mut max_error = 0_f64;
                let mut covered = 0;
                for (i, &value) in pixels.depth.iter().enumerate() {
                    let x = ((i % 65) as f64 - 32.) / 32.5;
                    let t = ((32. - (i / 65) as f64) / 32.5 + 0.75) / 1.5;
                    // Perspective is affine in reciprocal distance along a screen line.
                    let d = if perspective {
                        1. / ((1. - t) / bottom + t / top)
                    } else {
                        bottom + (top - bottom) * t
                    };
                    let visible =
                        (0.0..=1.).contains(&t) && x.abs() < 0.75 * (1. - t) && (n..f).contains(&d);
                    assert_eq!(
                        value < 1.,
                        visible,
                        "{projection:?} {mode:?} {bottom}->{top} pixel {i}"
                    );
                    if visible {
                        covered += 1;
                        let y = (i / 65) as f64 + 0.5;
                        let snapped = lo + (hi - lo) * (y - y0) / (y1 - y0);
                        grid_error = grid_error.max((f64::from(value) - snapped).abs());
                        max_error = max_error.max((f64::from(value) - depth(d)).abs());
                    }
                }
                println!(
                    "cross {projection:?} {mode:?} {bottom}->{top} covered={covered} dz={max_error:e} grid_dz={grid_error:e}"
                );
                assert!((1..1201).contains(&covered));
                assert!(max_error < 1e-4);
                if cfg!(target_vendor = "apple") {
                    assert!(grid_error < 2e-6);
                }
            }
        }
    }
}

fn layers(indices: &[u32], front_z: f32, back_z: f32) -> Mesh {
    let f = [front_z; 3];
    let b = [back_z; 3];
    let front = [1., 1., 1., 0., 0., 0.];
    let back = [0., 0., 0., 1., 1., 1.];
    Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[-0.875, 0.875, 0., -0.375, 0.375, 0.]),
            Column::from_slice(&[-0.875, -0.875, 0.875, -0.375, -0.375, 0.375]),
            Column::from_slice(&[f, b].concat()),
        ],
        vertex_normals: Some([front, back, [0.; 6]].map(|c| Column::from_slice(&c))),
        corner_vertices: Column::from_slice(indices),
        ..Default::default()
    })
    .unwrap()
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn distinct_depths_just_inside_far_occlude_in_either_order() {
    let mut gpu = Headless::open().unwrap();
    for (projection, far) in [(CLIP_CAMERA.projection, 8_f32), (PERSPECTIVE, 1.5)] {
        let camera = Camera {
            projection,
            near_m: 1.,
            far_m: far.into(),
            ..CLIP_CAMERA
        };
        let back = far.next_down();
        let front = back.next_down();
        let scene = |indices: &[u32]| snapshot(layers(indices, -front, -back));
        let center = 32 * 65 + 32;
        for mode in MODES {
            let nearer = draw(&mut gpu, &scene(&[0, 1, 2]), camera, mode);
            let farther = draw(&mut gpu, &scene(&[3, 4, 5]), camera, mode);
            assert!(nearer.depth[center] < farther.depth[center]);
            assert!(farther.depth[center] < 1.);
            for order in [[0, 1, 2, 3, 4, 5], [3, 4, 5, 0, 1, 2]] {
                assert_eq!(draw(&mut gpu, &scene(&order), camera, mode), nearer);
            }
        }
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn opaque_overlap_ties_tombstones_culling_and_clipping() {
    let camera = Camera {
        width: 64,
        height: 64,
        near_m: 1.,
        far_m: 5.,
        projection: Projection::Orthographic { height_m: 2. },
        world_to_view: Mat4::IDENTITY,
    };
    let mut gpu = Headless::open().unwrap();
    let both = [0, 1, 2, 3, 4, 5];
    let reversed = [3, 4, 5, 0, 1, 2];
    let center = 32 * 64 + 32;
    for mode in MODES {
        let front = draw(
            &mut gpu,
            &snapshot(layers(&both[..3], -2., -4.)),
            camera,
            mode,
        );
        let back = draw(
            &mut gpu,
            &snapshot(layers(&both[3..], -2., -4.)),
            camera,
            mode,
        );
        assert_eq!(front.depth[center], 0.25);
        assert_eq!(back.depth[center], 0.75);
        if mode == Wire {
            assert!(back.rgba.as_chunks::<4>().0.contains(&[255; 4]));
        }
        let mut deleted = layers(&both, -2., -4.);
        deleted.delete_face(0).unwrap();
        assert_eq!(draw(&mut gpu, &snapshot(deleted), camera, mode), back);
        for order in [both, reversed] {
            let result = draw(&mut gpu, &snapshot(layers(&order, -2., -4.)), camera, mode);
            assert_eq!(result, front);
        }
    }
    // Equal depth retains the first physical face. Different normals identify it.
    for (order, expected) in [(both, [255, 188, 188]), (reversed, [188, 255, 188])] {
        let frame = draw(
            &mut gpu,
            &snapshot(layers(&order, -2., -2.)),
            camera,
            Shaded,
        );
        assert_eq!(frame.rgba[center * 4..center * 4 + 3], expected);
    }
    for (indices, z) in [
        ([0, 1, 2], -0.5),
        ([0, 1, 2], -5.),
        ([0, 1, 2], -6.),
        ([0, 2, 1], -2.),
    ] {
        let blank = draw(&mut gpu, &snapshot(layers(&indices, z, -4.)), camera, Flat);
        assert!(blank.depth.iter().all(|&v| v == 1.));
        assert!(
            blank
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p == &[99, 99, 99, 255])
        );
    }
    let near = draw(
        &mut gpu,
        &snapshot(layers(&both[..3], -1., -4.)),
        camera,
        Flat,
    );
    assert_eq!(near.depth[center], 0.);
    let camera = Camera {
        projection: Projection::Perspective {
            fov_y_radians: std::f64::consts::FRAC_PI_2,
        },
        ..camera
    };
    let projected = draw(&mut gpu, &snapshot(layers(&both, -2., -4.)), camera, Shaded);
    assert!((projected.depth[center] - 0.625).abs() < 1e-6);
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn invalid_requests_never_return_the_previous_pixels() {
    use energon_core::transaction::Metadata;
    use energon_domain::SceneStore;
    let mut gpu = Headless::open().unwrap();
    let mut scene = Scene::default();
    scene.insert(Object::Mesh(fold())).unwrap();
    scene
        .insert(Object::Mesh(Mesh::new(MeshColumns::default()).unwrap()))
        .unwrap();
    let store = SceneStore::new(scene, 7, 32 * energon_core::PAGE_BYTES, |id| Metadata {
        name: id.into(),
        rev: 0,
    })
    .unwrap();
    let root = store.snapshot();
    let camera = fold_camera();
    let mut req = request(camera, Shaded);
    req.upload_budget = 208;
    let frame = gpu.render_mesh_root(&root, req).unwrap();
    assert_eq!(frame.upload_bytes, 208);
    for (bad, code) in [
        (MeshRequest { revision: 8, ..req }, "stale_rev"),
        (
            MeshRequest {
                object: "m2",
                ..req
            },
            "invalid_mesh",
        ),
        (
            MeshRequest {
                object: "m3",
                ..req
            },
            "invalid_mesh",
        ),
        (
            MeshRequest {
                upload_budget: 207,
                ..req
            },
            "resource_limit",
        ),
        (
            MeshRequest {
                camera: Camera {
                    width: u32::MAX,
                    ..camera
                },
                ..req
            },
            "resource_limit",
        ),
        (
            MeshRequest {
                camera: Camera { width: 0, ..camera },
                ..req
            },
            "invalid_camera",
        ),
        (
            MeshRequest {
                camera: Camera {
                    near_m: camera.far_m,
                    ..camera
                },
                ..req
            },
            "invalid_camera",
        ),
        (
            MeshRequest {
                camera: Camera {
                    projection: Projection::Orthographic { height_m: f64::NAN },
                    ..camera
                },
                ..req
            },
            "invalid_camera",
        ),
    ] {
        let error: Failure = gpu.render_mesh_root(&root, bad).unwrap_err();
        assert_eq!(error.code(), code, "{error:?}");
    }
    assert_eq!(
        gpu.render_mesh_root(&root, req).unwrap().pixels,
        frame.pixels
    );
}
