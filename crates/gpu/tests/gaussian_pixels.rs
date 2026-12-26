//! Independent f64 CPU oracle and hardware acceptance tests.
use energon_core::{Column, transaction::Metadata};
use energon_domain::{
    FrameMetadata, FrameRequirement, GaussianColumns, GaussianPlyImportOptions, Gaussians, Mat3,
    Mat4, Object, Scene, SceneSnapshot, SceneStore, read_gaussian_ply_bytes,
    selection::{Domain, SelectionIndex, View},
};
use energon_gpu::{
    Camera, Failure, Headless, Projection,
    gaussian::{
        GaussianFrame,
        GaussianMode::{self, Color, Selection},
        GaussianRequest, Heatmap, Property,
    },
};

#[path = "gaussian_pixels/coordinates.rs"]
mod coordinates;

const CAMERA: Camera = Camera {
    width: 69,
    height: 51,
    near_m: 1.,
    far_m: 10.,
    projection: Projection::Orthographic { height_m: 5.1 },
    world_to_view: Mat4::IDENTITY,
};

fn request<'a>() -> GaussianRequest<'a> {
    GaussianRequest {
        revision: 7,
        object: "g1",
        camera: CAMERA,
        mode: Color,
        heatmap: None,
        selection: None,
        upload_budget: u64::MAX,
        max_tile_references: 4_000_000,
    }
}

#[derive(Clone, Copy)]
struct Point {
    p: [f32; 3],
    scale: [f32; 3],
    angle: f32,
    logit: f32,
    rgb: [f32; 3],
}

const RED: Point = Point {
    p: [0., 0., -2.],
    scale: [0.237; 3],
    angle: 0.,
    logit: 0.,
    rgb: [1., 0., 0.],
};

fn cloud(points: &[Point]) -> Gaussians {
    let col =
        |f: &dyn Fn(&Point) -> f32| Column::from_slice(&points.iter().map(f).collect::<Vec<_>>());
    Gaussians::new(
        0,
        GaussianColumns {
            centers: [0, 1, 2].map(|i| col(&|s| s.p[i])),
            log_scales: [0, 1, 2].map(|i| col(&|s| s.scale[i].ln())),
            opacity_logits: col(&|s| s.logit),
            rotations_wxyz: [
                col(&|s| -2. * (s.angle / 2.).cos()),
                col(&|_| 0.),
                col(&|_| 0.),
                col(&|s| -2. * (s.angle / 2.).sin()),
            ],
            sh_dc: [0, 1, 2]
                .map(|i| col(&|s| (s.rgb[i] - 0.5) * (4. * std::f32::consts::PI).sqrt())),
            ..Default::default()
        },
    )
    .unwrap()
}

fn scene(g: Gaussians) -> Scene {
    let mut scene = Scene::default();
    scene.insert(Object::Gaussians(g)).unwrap();
    scene
}

fn snapshot(g: Gaussians) -> SceneSnapshot {
    SceneSnapshot::new(7, scene(g))
}

fn srgb(x: f64) -> u8 {
    let c = if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1. / 2.4) - 0.055
    };
    (255. * c).round() as u8
}

// Rotate a diagonal covariance explicitly, then multiply through the
// perspective derivative. No production projection, binning or shader code.
fn oracle(camera: Camera, sorted: &[Point], u: f64, v: f64) -> ([u8; 3], f64, f64, bool) {
    let mut t = 1.;
    let mut color = [0.; 3];
    let mut depth = 0.;
    let mut edge = false;
    for s in sorted {
        let [x, y, z] = s.p.map(f64::from);
        let d = -z;
        if !(camera.near_m..camera.far_m).contains(&d) {
            continue;
        }
        let (f, dz) = match camera.projection {
            Projection::Orthographic { height_m } => (camera.height as f64 / height_m, 0.),
            Projection::Perspective { fov_y_radians } => (
                camera.height as f64 / (2. * d * (fov_y_radians / 2.).tan()),
                1. / d,
            ),
        };
        let dx = (u - camera.width as f64 / 2.) / f - x;
        let dy = (camera.height as f64 / 2. - v) / f - y;
        let (sn, cs) = f64::from(s.angle).sin_cos();
        let [a, b, c] = s.scale.map(|k| f64::from(k).powi(2));
        let xx = a * cs * cs + b * sn * sn + c * x * x * dz * dz;
        let yy = a * sn * sn + b * cs * cs + c * y * y * dz * dz;
        let xy = (a - b) * cs * sn + c * x * y * dz * dz;
        let r2 = (yy * dx * dx + xx * dy * dy - 2. * xy * dx * dy) / (xx * yy - xy * xy);
        edge |= (6.25..12.25).contains(&r2);
        if r2 > 9. || t < 1. / 255. {
            continue;
        }
        let alpha = (-0.5 * r2).exp() / (1. + (-f64::from(s.logit)).exp());
        for (out, rgb) in color.iter_mut().zip(s.rgb) {
            *out += t * alpha * f64::from(rgb);
        }
        depth += t * alpha * d;
        t *= 1. - alpha;
    }
    let rgb = color.map(|c| srgb(c + t * 0.125));
    if t == 1. {
        return (rgb, 0., 1., edge);
    }
    let d = depth / (1. - t);
    let ndc = (d - camera.near_m) / (camera.far_m - camera.near_m);
    let ndc = match camera.projection {
        Projection::Orthographic { .. } => ndc,
        Projection::Perspective { .. } => ndc * camera.far_m / d,
    };
    (rgb, d, ndc, edge)
}

fn compare(frame: &GaussianFrame, points: &[Point]) {
    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| b.p[2].total_cmp(&a.p[2]));
    let camera = frame.camera;
    let mut sum = [0u64; 2];
    let mut max = [0u8; 2];
    let mut counts = [0; 2];
    let mut depth_max = 0f64;
    let mut ndc_max = 0f64;
    for (i, pixel) in frame.pixels.rgba.as_chunks::<4>().0.iter().enumerate() {
        let x = i as u32 % camera.width;
        let y = i as u32 / camera.width;
        let (rgb, d, z, edge) = oracle(camera, &sorted, x as f64 + 0.5, y as f64 + 0.5);
        let k = usize::from(edge);
        assert_eq!(pixel[3], 255);
        assert_eq!(frame.pixels.depth[i] < 1., z < 1., "coverage {x},{y}");
        for (a, b) in pixel.iter().zip(rgb) {
            let diff = a.abs_diff(b);
            assert!(diff <= 1, "at {x},{y}: {pixel:?} vs {rgb:?}");
            max[k] = max[k].max(diff);
            sum[k] += u64::from(diff);
        }
        counts[k] += 1;
        depth_max = depth_max.max((d - f64::from(frame.expected_depth_m[i])).abs());
        ndc_max = ndc_max.max((z - f64::from(frame.pixels.depth[i])).abs());
    }
    assert!(
        depth_max <= 2e-5 && ndc_max <= 2e-6,
        "depth {depth_max} ndc {ndc_max}"
    );
    assert!(counts[1] > 0);
    let mae = [0, 1].map(|i| sum[i] as f64 / (3. * f64::from(counts[i])));
    println!(
        "{:?} interior/edge pixels={counts:?} RGB MAE={mae:?} max={max:?} depth_m={depth_max:e} ndc={ndc_max:e} refs={}",
        camera.projection, frame.tile_references
    );
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn colored_edges_depth_and_clipping_match_f64() {
    let mut gpu = Headless::open().unwrap();
    let points = [
        Point {
            p: [0.18, -0.19, -4.],
            scale: [0.55, 0.18, 0.8],
            angle: 0.67,
            rgb: [0., 0., 1.],
            logit: 1.4,
        },
        Point {
            p: [0.65, -0.37, -1.8],
            scale: [0.11, 0.58, 0.82],
            angle: -0.31,
            logit: 1.9,
            ..RED
        },
        Point {
            p: [-0.29, 0.1, -1.8],
            scale: [0.77, 0.39, 0.14],
            angle: 0.41,
            rgb: [0., 1., 0.],
            logit: 0.61,
        },
        Point {
            p: [-3.54, 1.14, -2.],
            scale: [0.36; 3],
            ..RED
        },
        Point {
            p: [0., 0., -1.],
            rgb: [0.15, 0.35, 0.85],
            ..RED
        },
        Point {
            p: [0., 0., -10.],
            ..RED
        },
        Point {
            p: [0., 0., -0.999],
            ..RED
        },
        Point {
            p: [0., 0., 0.],
            ..RED
        },
        Point {
            p: [0., 0., 8.],
            ..RED
        },
    ];
    let snap = snapshot(cloud(&points));
    for projection in [
        CAMERA.projection,
        Projection::Perspective {
            fov_y_radians: std::f64::consts::FRAC_PI_2,
        },
    ] {
        let req = GaussianRequest {
            camera: Camera {
                projection,
                ..CAMERA
            },
            ..request()
        };
        let frame = gpu.render_gaussians(&snap, req).unwrap();
        assert_eq!((frame.active_rows, frame.projected_rows), (9, 5));
        assert_eq!(frame.mode, Color);
        assert_eq!(frame.rendered_sh_degree, Some(0));
        assert!(frame.selection_mask.is_none());
        compare(&frame, &points);
        assert_eq!(
            gpu.render_gaussians(&snapshot(cloud(&points[..5])), req)
                .unwrap()
                .pixels,
            frame.pixels
        );
    }
}

fn center(frame: &GaussianFrame) -> [u8; 4] {
    let i = (frame.camera.height / 2 * frame.camera.width + frame.camera.width / 2) as usize;
    frame.pixels.rgba[4 * i..4 * i + 4].try_into().unwrap()
}

// R1: aligned centers at exactly 64 px/m, including the single-pixel stress case.
fn aligned_request(side: u32) -> GaussianRequest<'static> {
    GaussianRequest {
        camera: Camera {
            width: side,
            height: side,
            projection: Projection::Orthographic {
                height_m: f64::from(side) / 64.,
            },
            ..CAMERA
        },
        ..request()
    }
}

fn stack(count: usize, depth: f32, logit: f32, dc: [f32; 3]) -> Gaussians {
    let col = |x| Column::filled(count, x);
    Gaussians::new(
        0,
        GaussianColumns {
            centers: [col(0.), col(0.), col(-depth)],
            log_scales: std::array::from_fn(|_| col(0.01f32.ln())),
            rotations_wxyz: [1., 0., 0., 0.].map(col),
            opacity_logits: col(logit),
            sh_dc: dc.map(col),
            ..Default::default()
        },
    )
    .unwrap()
}

fn check_stack(frame: &GaussianFrame, rgb: [f64; 3], expected: f64) {
    let i = frame.expected_depth_m.len() / 2;
    let d = f64::from(frame.expected_depth_m[i]);
    let z = f64::from(frame.pixels.depth[i]);
    let reference = rgb.map(srgb);
    let pixel = center(frame);
    println!(
        "stack {:?} n={} refs={} bytes={} RGB={pixel:?} reference={reference:?} depth={d} error={:e} elapsed={:?}",
        frame.backend,
        frame.active_rows,
        frame.tile_references,
        frame.upload_bytes,
        (d - expected).abs(),
        frame.elapsed
    );
    assert_eq!(pixel[3], 255);
    for (actual, want) in pixel.into_iter().zip(reference) {
        assert!(actual.abs_diff(want) <= 1);
    }
    assert!((d - expected).abs() <= 2e-5);
    assert!((z - (expected - 1.) / 9.).abs() <= 2e-6);
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn sub_ulp_depth_steps_contribute_to_the_mean() {
    let mut gpu = Headless::open().unwrap();
    for n in [1000, 10_000, 100_000] {
        let mut g = stack(n + 1, 8.01, -10., [-2., -2., 2.]);
        g.set_center(0, [0., 0., -8.]).unwrap();
        g.set_opacity_logit(0, 0.).unwrap();
        g.set_sh_dc(0, [2., -2., -2.]).unwrap();
        let frame = gpu
            .render_gaussians(&snapshot(g), aligned_request(385))
            .unwrap();
        assert_eq!(frame.tile_references, 4 * (n as u32 + 1));
        let t = (1. - 1. / (1. + 10f64.exp())).powi(n as i32);
        let bg = 0.125 * 0.5 * t;
        let d = (8. + f64::from(8.01f32) * (1. - t)) / (2. - t);
        check_stack(&frame, [0.5 + bg, bg, 0.5 * (1. - t) + bg], d);
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn million_weak_layers_preserve_transmittance_and_budget() {
    let mut gpu = Headless::open().unwrap();
    let req = GaussianRequest {
        max_tile_references: 1_000_000,
        upload_budget: 68_000_088,
        ..aligned_request(1)
    };
    let n = 999_999;
    for logit in [-17.34f32, -17.32, -14.] {
        let mut g = stack(n + 1, 2., logit, [-2.; 3]);
        g.set_center(n as u32, [0., 0., -8.]).unwrap();
        g.set_opacity_logit(n as u32, 40.).unwrap();
        g.set_sh_dc(n as u32, [2.; 3]).unwrap();
        let frame = gpu.render_gaussians(&snapshot(g), req).unwrap();
        assert_eq!(frame.upload_bytes, req.upload_budget);
        assert_eq!(frame.tile_references, req.max_tile_references);
        let t = (1. - 1. / (1. + (-f64::from(logit)).exp())).powi(n as i32);
        check_stack(&frame, [t; 3], 2. + 6. * t);
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn equivalent_axis_swaps_have_identical_coverage() {
    let mut gpu = Headless::open().unwrap();
    for long in [1e3, 1e4, 1e5, 1e6, 1e7] {
        let mut render = |scale: [f32; 3], q| {
            let mut g = stack(1, 2., 6., [2., -2., -2.]);
            g.set_log_scale(0, scale.map(f32::ln)).unwrap();
            g.set_rotation_wxyz(0, q).unwrap();
            gpu.render_gaussians(&snapshot(g), aligned_request(33))
                .unwrap()
        };
        let direct = render([0.01, 0.1, long], [1., 0., 0., 0.]);
        let swapped = render([long, 0.1, 0.01], [1., 0., 1., 0.]);
        assert_eq!(direct.tile_references, 6);
        assert_eq!(direct.tile_references, swapped.tile_references);
        assert_eq!(direct.pixels.depth.iter().filter(|&&z| z < 1.).count(), 99);
        assert_eq!(swapped.pixels.rgba[4 * (16 * 33 + 18)], 99);
        assert_eq!(direct.pixels, swapped.pixels);
        assert_eq!(direct.expected_depth_m, swapped.expected_depth_m);
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn physical_id_ties_revision_and_exact_budgets() {
    let mut gpu = Headless::open().unwrap();
    let blue = Point {
        rgb: [0., 0., 1.],
        ..RED
    };
    let mut g = cloud(&[RED, blue, RED]);
    g.set_opacity_logit(0, f32::NAN).unwrap();
    g.delete(0).unwrap();
    let snap = snapshot(g);
    let frame = gpu.render_gaussians(&snap, request()).unwrap();
    assert_eq!(frame.active_rows, 2);
    assert_eq!(
        center(&frame),
        [srgb(0.28125), srgb(0.03125), srgb(0.53125), 255]
    );
    let reversed = gpu
        .render_gaussians(&snapshot(cloud(&[RED, blue])), request())
        .unwrap();
    assert_ne!(center(&frame), center(&reversed));
    let near = Point {
        p: [0., 0., -2f32.next_down()],
        ..RED
    };
    let ordered = gpu
        .render_gaussians(&snapshot(cloud(&[blue, near])), request())
        .unwrap();
    assert_eq!(center(&ordered), center(&reversed));
    let bytes = 80 + 2 * 64 + 4 * (5 * 4 + 1 + u64::from(frame.tile_references));
    assert_eq!(frame.upload_bytes, bytes);
    let exact = GaussianRequest {
        upload_budget: bytes,
        max_tile_references: frame.tile_references,
        ..request()
    };
    for req in [
        GaussianRequest {
            upload_budget: bytes - 1,
            ..exact
        },
        GaussianRequest {
            upload_budget: 0,
            ..exact
        },
        GaussianRequest {
            max_tile_references: frame.tile_references - 1,
            ..exact
        },
        GaussianRequest {
            camera: Camera {
                width: u32::MAX,
                ..CAMERA
            },
            ..exact
        },
    ] {
        assert_eq!(
            gpu.render_gaussians(&snap, req).unwrap_err(),
            Failure::ResourceLimit
        );
    }
    assert_eq!(
        gpu.render_gaussians(
            &snap,
            GaussianRequest {
                revision: 6,
                ..exact
            }
        )
        .unwrap_err(),
        Failure::StaleRev
    );
    assert_eq!(
        gpu.render_gaussians(&snap, exact).unwrap().pixels,
        frame.pixels
    );
    let blank = gpu
        .render_gaussians(
            &snapshot(cloud(&[Point {
                p: [0., 0., 2.],
                ..RED
            }])),
            GaussianRequest {
                max_tile_references: 0,
                ..request()
            },
        )
        .unwrap();
    assert_eq!((blank.tile_references, blank.projected_rows), (0, 0));
    assert!(blank.pixels.depth.iter().all(|&z| z == 1.));
    assert!(
        blank
            .pixels
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&p| p == [99, 99, 99, 255])
    );
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn independent_mask_survives_early_stop_and_rejects_stale_selections() {
    let near = Point { logit: 6., ..RED };
    let far = Point {
        p: [0., 0., -3.],
        ..RED
    };
    let mut source = scene(cloud(&[near, far]));
    let id = source.resolve("g1").unwrap();
    let index = SelectionIndex::new(&source, id, Domain::Gaussian).unwrap();
    let sel = index.explicit([1]).unwrap();
    let empty = index.explicit([]).unwrap();
    let screen = index
        .with_view(
            View {
                camera: 1,
                view_rev: 2,
                layer: 3,
                depth_policy: 4,
            },
            &[],
        )
        .unwrap()
        .explicit([1])
        .unwrap();
    let snap = SceneSnapshot::new(7, source.clone());
    let mut gpu = Headless::open().unwrap();
    let req = GaussianRequest {
        mode: Selection,
        selection: Some(&sel),
        ..request()
    };
    let frame = gpu.render_gaussians(&snap, req).unwrap();
    assert_eq!(frame.mode, Selection);
    let mask = frame.selection_mask.as_ref().unwrap();
    assert_eq!(mask.iter().filter(|&&x| x != 0).count(), 1);
    assert_eq!(mask[mask.len() / 2], 1);
    assert_eq!(frame.expected_depth_m[mask.len() / 2], 2.);
    let [r, g, b, _] = center(&frame);
    assert_eq!([r, g, b], [137; 3]);
    for (other, code) in [(&screen, "stale_view"), (&empty, "invalid_selection")] {
        assert_eq!(
            gpu.render_gaussians(
                &snap,
                GaussianRequest {
                    selection: Some(other),
                    ..req
                }
            )
            .unwrap_err()
            .code(),
            code
        );
    }
    let Object::Gaussians(g) = source.get_mut(id).unwrap() else {
        unreachable!()
    };
    g.delete(0).unwrap();
    assert_eq!(
        gpu.render_gaussians(&SceneSnapshot::new(7, source), req)
            .unwrap_err()
            .code(),
        "stale_selection"
    );
    let store = SceneStore::new(scene(cloud(&[near, far])), 7, 1 << 20, |name| Metadata {
        name: name.into(),
        rev: 4,
    })
    .unwrap();
    let root = store.snapshot();
    let handle = root.state().objects().resolve("g1").unwrap();
    let selected = SelectionIndex::at(&root, handle, Domain::Gaussian)
        .unwrap()
        .explicit([1])
        .unwrap();
    let root_req = GaussianRequest {
        selection: Some(&selected),
        ..req
    };
    let root_frame = gpu.render_gaussians_root(&root, root_req).unwrap();
    assert_eq!(root_frame.binding.rev, 4);
    assert_eq!(root_frame.pixels, frame.pixels);
    assert_eq!(
        gpu.render_gaussians_root(
            &root,
            GaussianRequest {
                revision: 8,
                ..root_req
            }
        )
        .unwrap_err(),
        Failure::StaleRev
    );
    assert_eq!(
        gpu.render_gaussians_root(&root, req).unwrap_err().code(),
        "stale_selection"
    );
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn explicit_heatmap_and_invalid_input_recovery() {
    let mut gpu = Headless::open().unwrap();
    let snap = snapshot(cloud(&[RED]));
    let heat = Heatmap {
        property: Property::Opacity,
        range: [0., 1.],
    };
    let req = GaussianRequest {
        mode: GaussianMode::Heatmap,
        heatmap: Some(heat),
        ..request()
    };
    let frame = gpu.render_gaussians(&snap, req).unwrap();
    assert_eq!(frame.heatmap, Some(heat));
    let expected = [0.015, 0.28, 0.26].map(|x| srgb(0.5 * x + 0.0625));
    assert_eq!(center(&frame)[..3], expected);
    let narrow = Heatmap {
        range: [0., 0.5],
        ..heat
    };
    let other = gpu
        .render_gaussians(
            &snap,
            GaussianRequest {
                heatmap: Some(narrow),
                ..req
            },
        )
        .unwrap();
    assert_ne!(frame.pixels.rgba, other.pixels.rgba);
    assert_eq!(frame.pixels.depth, other.pixels.depth);
    for range in [[1., 0.], [0., 0.], [f32::NAN, 0.], [0., f32::INFINITY]] {
        assert_eq!(
            gpu.render_gaussians(
                &snap,
                GaussianRequest {
                    heatmap: Some(Heatmap { range, ..heat }),
                    ..req
                }
            )
            .unwrap_err(),
            Failure::InvalidHeatmap
        );
    }
    for bad in [
        GaussianRequest {
            mode: Selection,
            ..request()
        },
        GaussianRequest { mode: Color, ..req },
        GaussianRequest {
            camera: Camera {
                near_m: f64::NAN,
                ..CAMERA
            },
            ..req
        },
        GaussianRequest {
            object: "missing",
            ..req
        },
        GaussianRequest {
            heatmap: None,
            ..req
        },
    ] {
        assert!(gpu.render_gaussians(&snap, bad).is_err());
    }
    for point in [
        Point {
            scale: [1e10; 3],
            ..RED
        },
        Point {
            scale: [0.; 3],
            ..RED
        },
        Point {
            logit: f32::INFINITY,
            ..RED
        },
        Point {
            p: [f32::NAN; 3],
            ..RED
        },
        Point {
            rgb: [f32::NAN; 3],
            ..RED
        },
    ] {
        assert_eq!(
            gpu.render_gaussians(&snapshot(cloud(&[point])), req)
                .unwrap_err()
                .code(),
            "invalid_gaussian"
        );
    }
    let mut g = cloud(&[RED]);
    g.set_rotation_wxyz(0, [0.; 4]).unwrap();
    assert!(matches!(
        gpu.render_gaussians(&snapshot(g), req),
        Err(Failure::InvalidGaussian(_))
    ));
    assert_eq!(
        gpu.render_gaussians(&snap, req).unwrap().pixels,
        frame.pixels
    );
}

fn sh0_ply(rows: &[[f32; 14]]) -> Vec<u8> {
    let fields = [
        "x", "y", "z", "f_dc_0", "f_dc_1", "f_dc_2", "opacity", "scale_0", "scale_1", "scale_2",
        "rot_0", "rot_1", "rot_2", "rot_3",
    ];
    let mut bytes = format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {}\n",
        rows.len()
    )
    .into_bytes();
    for name in fields {
        bytes.extend(format!("property float {name}\n").as_bytes());
    }
    bytes.extend(b"end_header\n");
    for v in rows.iter().flatten() {
        bytes.extend(v.to_le_bytes());
    }
    bytes
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn c4_nonzero_origin_restores_world_projection() {
    let bytes = sh0_ply(&[[
        0.5, 0., -2., 1., 0., 0., 0., -1.5, -1.5, -1.5, 1., 0., 0., 0.,
    ]]);
    let mut gpu = Headless::open().unwrap();
    let mut frames = Vec::new();
    for origin_shift in [[0.; 3], [3., 1., -8.]] {
        let metadata = FrameMetadata {
            origin_shift,
            ..FrameMetadata::canonical_world()
        };
        let doc = read_gaussian_ply_bytes(
            &bytes,
            &GaussianPlyImportOptions::default().with_frame(metadata),
        )
        .unwrap();
        let origin_m = doc.source_transform.unwrap().origin_shift();
        assert_eq!(origin_m, origin_shift);
        let frame = gpu
            .render_gaussians(&snapshot(doc.gaussians), request())
            .unwrap();
        assert_eq!(frame.origin_m, origin_m);
        let i = (25 * 69 + 39) as usize;
        assert_eq!(frame.expected_depth_m[i], 2.);
        frames.push(frame.pixels);
    }
    assert_eq!(frames[0], frames[1]);

    // A translated C4 source automatically anchors at its first world point.
    // The sub-meter displacement disappears if narrowed before camera composition.
    let shift = [1_073_741_824., -268_435_456., 67_108_864.];
    let source = FrameMetadata {
        source_to_canonical: Some(Mat4::from_linear_translation(Mat3::IDENTITY, shift)),
        canonical_to_source: None,
        ..FrameMetadata::canonical_world()
    };
    let doc = read_gaussian_ply_bytes(
        &bytes,
        &GaussianPlyImportOptions::default().with_frame(source),
    )
    .unwrap();
    let anchor = [shift[0] + 0.5, shift[1], shift[2] - 2.];
    assert_eq!(doc.gaussians.center(0).unwrap(), [0.; 3]);
    assert_eq!(doc.source_transform.unwrap().origin_shift(), anchor);
    let camera = Camera {
        world_to_view: Mat4::from_linear_translation(Mat3::IDENTITY, shift.map(|x| -x)),
        ..CAMERA
    };
    let req = GaussianRequest {
        camera,
        ..request()
    };
    let store = SceneStore::new(scene(doc.gaussians.clone()), 7, 1 << 20, |name| Metadata {
        name: name.into(),
        rev: 4,
    })
    .unwrap();
    for frame in [
        gpu.render_gaussians(&snapshot(doc.gaussians), req).unwrap(),
        gpu.render_gaussians_root(&store.snapshot(), req).unwrap(),
    ] {
        assert_eq!(frame.origin_m, anchor);
        assert_eq!(frame.pixels, frames[0]);
        assert_eq!(frame.expected_depth_m[25 * 69 + 39], 2.);
    }

    // An import-only PLY without a transform cannot be placed in world space.
    let raw = read_gaussian_ply_bytes(
        &bytes,
        &GaussianPlyImportOptions::default().with_requirement(FrameRequirement::ImportOnly),
    )
    .unwrap();
    assert_eq!(raw.gaussians.origin_shift(), None);
    assert!(matches!(
        gpu.render_gaussians(&snapshot(raw.gaussians), request()),
        Err(Failure::InvalidGaussian(_))
    ));
}
