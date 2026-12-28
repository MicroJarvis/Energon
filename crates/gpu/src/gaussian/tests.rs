use super::*;
use crate::Projection;
use energon_core::Column;
use energon_domain::{GaussianColumns, Mat4};

fn cloud() -> Gaussians {
    cloud_len(3)
}

fn cloud_len(len: usize) -> Gaussians {
    let col = |x| Column::filled(len, x);
    Gaussians::new(
        0,
        GaussianColumns {
            centers: [col(0.), col(0.), col(-2.)],
            rotations_wxyz: [col(-2.), col(0.), col(0.), col(0.)],
            log_scales: [col(0.), col(-1.), col(-2.)],
            opacity_logits: col(0.),
            sh_dc: [col(0.), col(0.), col(0.)],
            ..Default::default()
        },
    )
    .unwrap()
}

fn request() -> GaussianRequest<'static> {
    GaussianRequest {
        revision: 1,
        object: "g1",
        camera: Camera {
            width: 33,
            height: 17,
            projection: Projection::Orthographic { height_m: 2. },
            near_m: 1.,
            far_m: 4.,
            world_to_view: Mat4::IDENTITY,
        },
        mode: GaussianMode::Color,
        selection: None,
        heatmap: None,
        upload_budget: 80 + 3 * 64 + 4 * (6 + 1),
        max_tile_references: 18,
    }
}

#[test]
fn modes_and_fixed_ranges() {
    for mode in [
        GaussianMode::Color,
        GaussianMode::Heatmap,
        GaussianMode::Selection,
    ] {
        let name = format!("{mode:?}").to_lowercase();
        assert_eq!(name.parse::<GaussianMode>().unwrap(), mode);
    }
    assert_eq!(
        "flat".parse::<GaussianMode>().unwrap_err().code(),
        "invalid_mode"
    );
    let map = Heatmap {
        property: Property::Opacity,
        range: [0., 1.],
    };
    let scale = [0.125, 0.25, 0.5];
    for (i, stop) in Heatmap::PALETTE.iter().enumerate() {
        assert_eq!(map.color(i as f64 * 0.25, scale), *stop);
    }
    let anisotropy = Heatmap {
        property: Property::Anisotropy,
        range: [1., 5.],
    };
    assert_eq!(anisotropy.color(0., scale), Heatmap::PALETTE[3]);
    let max = Heatmap {
        property: Property::ScaleMaxM,
        ..map
    };
    assert_eq!(max.color(0., scale), Heatmap::PALETTE[2]);
    assert_eq!(max.color(0., [3.; 3]), Heatmap::PALETTE[4]);
}

#[test]
fn tombstones_do_not_remap_selection_or_poison_active_rows() {
    let mut g = cloud();
    let camera = request().camera;
    let uniform = camera.uniform([0.; 3]).unwrap();
    g.set_center(1, [f32::NAN; 3]).unwrap();
    assert!(prepare(&g, 3, camera, &uniform, None, None).is_err());
    g.delete(1).unwrap();
    let members = Members::ordered(3, [2]).unwrap();
    let rows = prepare(&g, 2, camera, &uniform, Some(&members), None).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1][..3], [17. / 33., 0., 0.]);
    assert_eq!(rows[0][3][..3], UNSELECTED_LINEAR);
    assert_eq!(rows[1][3][..3], SELECTED_LINEAR);
    assert_eq!([rows[0][3][3], rows[1][3][3]], [0., 1.]);
    assert_eq!(rows[1][0][3], 0.5);
    assert_eq!(rows[0][0][3], 0.5);
    g.set_log_scale(2, [-110.; 3]).unwrap();
    assert!(prepare(&g, 2, camera, &uniform, None, None).is_err());
}

#[test]
fn exact_swaps_do_not_leak_the_long_axis_into_the_image() {
    let scale = [1e7, 0.1, 0.01];
    for q in [[1., 0., 1., 0.], [-3., 0., -3., 0.], [1., 0., -1., 0.]] {
        let rotation = QuaternionWxyz::from_raw(q).unwrap();
        let [x, y] = axes(&Mat3::IDENTITY, [1.; 2], [0.; 2], rotation, scale);
        assert_eq!(x.map(f32::abs), [0., 0., 0.01]);
        assert_eq!(y, [0., 0.1, 0.]);
    }
}

#[test]
fn view_translation_cancels_before_adding_edited_axes() {
    let big = 2f64.powi(60);
    let view = Mat4::from_linear_translation(Mat3::IDENTITY, [-big, 4., big]);
    assert_eq!(
        view_center(&view, [0.5, -4., -2.], [big, 0., -big]),
        [0.5, 0., -2.]
    );
}

#[test]
fn perspective_basis_cancels_the_camera_ray_before_narrowing() {
    let mut g = cloud();
    for i in 0..3 {
        g.set_center(i, [if i == 2 { 0. } else { 1.5 }, 0., -2.])
            .unwrap();
        g.set_rotation_wxyz(i, [3., 0., -1., 0.]).unwrap();
        g.set_log_scale(
            i,
            [0.025f32, 0.08, if i == 0 { 1. } else { 1e7 }].map(f32::ln),
        )
        .unwrap();
    }
    let camera = Camera {
        width: 129,
        height: 129,
        projection: Projection::Perspective {
            fov_y_radians: std::f64::consts::FRAC_PI_2,
        },
        ..request().camera
    };
    let uniform = camera.uniform([0.; 3]).unwrap();
    let rows = prepare(&g, 3, camera, &uniform, None, None).unwrap();
    for row in &rows[..2] {
        assert!((row[1][0] - 0.03125).abs() < 1e-7);
        assert!(row[1][2].abs() < 1e-8);
        assert!((row[2][1] - 0.08).abs() < 1e-7);
    }
    assert!(rows[2][1][2].abs() > 5e6);
}

#[test]
fn identical_attributes_still_validate_centers_and_changed_fields() {
    let mut g = cloud();
    let camera = request().camera;
    let uniform = camera.uniform([0.; 3]).unwrap();
    let prepare = |g: &Gaussians| prepare(g, 3, camera, &uniform, None, None);
    g.set_center(1, [0.25, 0., -3.]).unwrap();
    let rows = prepare(&g).unwrap();
    assert_eq!(rows[1][0], [0.25, 0., -3., 0.5]);
    assert_eq!(rows[2], rows[0]);
    g.set_sh_dc(2, [0., 1., 0.]).unwrap();
    assert_ne!(prepare(&g).unwrap()[2][3], rows[2][3]);
    g.set_opacity_logit(1, f32::INFINITY).unwrap();
    assert!(prepare(&g).is_err());
    g.set_opacity_logit(1, 0.).unwrap();
    g.set_center(1, [f32::NAN; 3]).unwrap();
    assert!(prepare(&g).is_err());
}

#[test]
fn the_last_partial_page_preserves_physical_ids_and_attributes() {
    let boundary = energon_core::PAGE_LEN as u32;
    let mut g = cloud_len(boundary as usize + 2);
    g.delete(boundary - 1).unwrap();
    g.set_opacity_logit(boundary, 2.).unwrap();
    g.set_log_scale(boundary, [0.; 3]).unwrap();
    g.set_sh_dc(boundary + 1, [2.; 3]).unwrap();
    let camera = request().camera;
    let uniform = camera.uniform([0.; 3]).unwrap();
    let prepare = |selection| {
        prepare(
            &g,
            g.active_count().unwrap(),
            camera,
            &uniform,
            selection,
            None,
        )
        .unwrap()
    };
    let rows = prepare(None);
    assert_eq!(rows.len(), boundary as usize + 1);
    let i = boundary as usize - 1;
    assert_eq!(rows[i][0][3], sigmoid(2.).unwrap() as f32);
    assert_eq!(rows[i][2][1], 1.);
    assert_eq!(rows[i + 1][3], [1., 1., 1., 0.]);
    let ids = Members::ordered(boundary + 2, [boundary]).unwrap();
    let rows = prepare(Some(&ids));
    assert_eq!(rows[i][3], [1., 0., 0., 1.]);
    assert_eq!(rows[i + 1][3][3], 0.);
}

#[test]
fn fixed_buffers_and_workgroups_are_checked_before_dispatch() {
    let mut req = request();
    let limits = wgpu::Limits::default();
    assert!(compute::Plan::new(req, 3, &limits).is_ok());
    for limited in [
        wgpu::Limits {
            max_storage_buffer_binding_size: 33 * 17 * 12 - 1,
            ..limits.clone()
        },
        wgpu::Limits {
            max_buffer_size: 33 * 17 * 12 - 1,
            ..limits.clone()
        },
        wgpu::Limits {
            max_compute_workgroups_per_dimension: 2,
            ..limits.clone()
        },
        wgpu::Limits {
            max_compute_invocations_per_workgroup: 255,
            ..limits.clone()
        },
        wgpu::Limits {
            max_uniform_buffer_binding_size: 79,
            ..limits.clone()
        },
    ] {
        assert_eq!(
            compute::Plan::new(req, 3, &limited).err(),
            Some(Failure::ResourceLimit)
        );
    }
    req.upload_budget -= 1;
    assert_eq!(
        compute::Plan::new(req, 3, &limits).err(),
        Some(Failure::ResourceLimit)
    );
}

#[test]
#[ignore = "requires a hardware Metal or Vulkan adapter"]
fn destroyed_device_cannot_return_previous_gaussian_frame() {
    let mut scene = Scene::default();
    scene.insert(Object::Gaussians(cloud())).unwrap();
    let snapshot = SceneSnapshot::new(1, scene);
    let mut gpu = Headless::open().unwrap();
    let req = GaussianRequest {
        upload_budget: u64::MAX,
        ..request()
    };
    let first = gpu.render_gaussians(&snapshot, req).unwrap();
    assert_eq!(first.tile_references, 18);
    gpu.device.destroy();
    let _ = gpu.device.poll(wgpu::PollType::Poll);
    assert!(matches!(
        gpu.render_gaussians(&snapshot, req),
        Err(Failure::DeviceLost(_))
    ));
    let Object::Gaussians(g) = snapshot.read_at(1).unwrap().get("g1").unwrap() else {
        unreachable!()
    };
    assert_eq!(g.rotation_wxyz(0).unwrap(), [-2., 0., 0., 0.]);
}
