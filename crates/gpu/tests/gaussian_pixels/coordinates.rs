//! Projection must agree with the imported source and per-axis edits, even
//! where distinct world coordinates collide in the local f32 columns.
use super::*;
use energon_core::{
    Axis, PAGE_BYTES,
    transaction::{Options, Step},
};
use energon_domain::{Field, GaussianPlyDocument, selection::Predicate};

fn compare<T: PartialEq + std::fmt::Debug>(reference: &mut Option<T>, current: T) {
    if let Some(expected) = reference {
        assert_eq!(*expected, current);
    } else {
        *reference = Some(current);
    }
}

fn import(points: &[[f32; 3]], origin_shift: [f64; 3], tx: f64) -> GaussianPlyDocument {
    let rows: Vec<_> = points
        .iter()
        .map(|&[x, d, c]| [x, 0., -d, c, -2., -c, 2., -4., -4., -4., 1., 0., 0., 0.])
        .collect();
    let source = FrameMetadata {
        origin_shift,
        source_to_canonical: Some(Mat4::from_linear_translation(Mat3::IDENTITY, [tx, 0., 0.])),
        canonical_to_source: None,
        ..FrameMetadata::canonical_world()
    };
    read_gaussian_ply_bytes(
        &sh0_ply(&rows),
        &GaussianPlyImportOptions::default().with_frame(source),
    )
    .unwrap()
}

#[test]
fn source_axes_survive_local_collisions_and_single_axis_edits() {
    let big = 2f64.powi(60);
    let closer = 2f32.next_down();
    let mut doc = import(&[[0., 2., 2.], [0., closer, -2.]], [big, 0., 0.3], 0.);
    let g = &mut doc.gaussians;
    assert_eq!(g.center(0), g.center(1));
    assert_eq!(g.world_parts(0).unwrap(), ([0., 0., -2.], [0.; 3]));
    let mut local = g.center(1).unwrap();
    local[0] = 0.25;
    g.set_center(1, local).unwrap();
    assert_eq!(
        g.world_parts(1).unwrap(),
        ([0.25, 0., -f64::from(closer)], [big, 0., 0.])
    );
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn near_far_and_horizontal_positions_are_anchor_invariant() {
    let mut gpu = Headless::open().unwrap();
    let req = aligned_request(65);
    for (x, depth, visible) in [
        (0., 1f32.next_down(), false),
        (0., 1., true),
        (0., 10f32.next_down(), true),
        (0., 10., false),
        (0.5, 2., true),
    ] {
        let mut reference = None;
        for shift in [[0.; 3], [0., 0., 0.3], [0., 0., 8.], [16_777_216., 0., 0.]] {
            let doc = import(&[[x, depth, 2.]], shift, 0.);
            let p = [f64::from(x), 0., -f64::from(depth)];
            assert_eq!(doc.world_center(0).unwrap(), p);
            let source = scene(doc.gaussians);
            let id = source.resolve("g1").unwrap();
            let selected = SelectionIndex::new(&source, id, Domain::Gaussian)
                .unwrap()
                .preview(&Predicate::Aabb { min: p, max: p })
                .unwrap();
            let frame = gpu
                .render_gaussians(
                    &SceneSnapshot::new(7, source),
                    GaussianRequest {
                        mode: Selection,
                        selection: Some(&selected),
                        ..req
                    },
                )
                .unwrap();
            assert_eq!(frame.projected_rows, u32::from(visible));
            let mask = frame.selection_mask.unwrap();
            let i = 32 * 65 + if x == 0. { 32 } else { 64 };
            assert_eq!(mask[i], u8::from(visible));
            assert_eq!(frame.expected_depth_m[i], if visible { depth } else { 0. });
            if visible && x == 0. {
                assert_eq!(mask.iter().filter(|&&v| v != 0).count(), 5);
            }
            let result = (
                frame.pixels,
                frame.expected_depth_m,
                mask,
                frame.upload_bytes,
            );
            compare(&mut reference, result);
        }
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn adjacent_depth_and_true_ties_survive_manual_and_auto_anchors() {
    let mut gpu = Headless::open().unwrap();
    for blue in [2f32.next_down(), 2.] {
        let mut reference = None;
        for (z, auto) in [(0., false), (0.3, false), (16_777_216., false), (0., true)] {
            let tx = if auto { 1. } else { 0. };
            let points = [[0., -4., 2.], [0., 2., 2.], [0., blue, -2.]];
            let mut doc = import(&points[usize::from(!auto)..], [0., 0., z], tx);
            if auto {
                assert_eq!(doc.gaussians.origin_shift(), Some([1., 0., 4.]));
            }
            let mut req = aligned_request(65);
            req.camera.world_to_view = Mat4::from_linear_translation(Mat3::IDENTITY, [-tx, 0., 0.]);
            let frame = gpu
                .render_gaussians(&snapshot(doc.gaussians.clone()), req)
                .unwrap();
            assert_eq!(frame.projected_rows, 2);
            let [red, _, blue_channel, _] = center(&frame);
            assert_eq!(blue_channel > red, blue < 2.);
            compare(&mut reference, frame.pixels);

            let p = [tx, 0., -f64::from(blue)];
            doc.crop_world_box(p, p).unwrap();
            assert_eq!(doc.active_count().unwrap(), if blue < 2. { 1 } else { 2 });
            let cropped = gpu.render_gaussians(&snapshot(doc.gaussians), req).unwrap();
            assert_eq!(cropped.expected_depth_m[32 * 65 + 32], blue);
        }
    }
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn transaction_edit_keeps_local_displacement_and_other_source_axes() {
    let big = 2f64.powi(60);
    let doc = import(&[[0., 1., 2.]], [big, 0., 0.3], 0.);
    let source = scene(doc.gaussians);
    let id = source.resolve("g1").unwrap();
    let store = SceneStore::new(source, 7, 1 << 20, |name| Metadata {
        name: name.into(),
        rev: 1,
    })
    .unwrap();
    let before = store.snapshot();
    let mut tx = store
        .begin(
            Options {
                if_rev: Some(7),
                reserve_bytes: PAGE_BYTES,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(id, 1)],
        )
        .unwrap();
    tx.step(|edit| edit.write(Field::Position(Axis::X), 0, 0.25))
        .unwrap();
    tx.commit().unwrap();
    let after = store.snapshot();
    let mut gpu = Headless::open().unwrap();
    let req = aligned_request(65);
    let mut edited = req;
    edited.revision = after.state().rev();
    edited.camera.world_to_view = Mat4::from_linear_translation(Mat3::IDENTITY, [-big, 0., 0.]);
    let frame = gpu.render_gaussians_root(&after, edited).unwrap();
    let reference = import(&[[0.25, 1., 2.]], [0.; 3], 0.);
    let expected = gpu
        .render_gaussians(&snapshot(reference.gaussians), req)
        .unwrap();
    assert_eq!(frame.pixels, expected.pixels);
    assert_eq!(frame.expected_depth_m[32 * 65 + 48], 1.);
    let old = gpu.render_gaussians_root(&before, req).unwrap();
    assert_eq!(old.expected_depth_m[32 * 65 + 32], 1.);
    assert_ne!(old.pixels, frame.pixels);
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn off_axis_perspective_ray_has_zero_projected_length() {
    let mut gpu = Headless::open().unwrap();
    let mut req = aligned_request(129);
    req.camera.projection = Projection::Perspective {
        fov_y_radians: std::f64::consts::FRAC_PI_2,
    };
    // The third axis (-0.6, 0, 0.8) is parallel to the center ray.
    let mut reference = None;
    for long in [1., 1e3, 1e4, 1e5, 1e6, 1e7] {
        let mut g = stack(1, 2., 6., [2., -2., -2.]);
        g.set_center(0, [1.5, 0., -2.]).unwrap();
        g.set_rotation_wxyz(0, [3., 0., -1., 0.]).unwrap();
        g.set_log_scale(0, [0.025f32, 0.08, long].map(f32::ln))
            .unwrap();
        let frame = gpu.render_gaussians(&snapshot(g), req).unwrap();
        let mut hits = 0;
        for (i, &d) in frame.expected_depth_m.iter().enumerate() {
            let x = ((i % 129) as f64 + 0.5 - 112.875) / 1.0078125;
            let y = ((i / 129) as f64 + 0.5 - 64.5) / 2.58;
            let inside = x * x + y * y <= 9.;
            assert_eq!(d, if inside { 2. } else { 0. });
            hits += usize::from(inside);
        }
        assert_eq!(hits, 72);
        let result = (frame.pixels, frame.tile_references);
        compare(&mut reference, result);
    }
}
