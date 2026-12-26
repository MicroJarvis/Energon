use super::*;
use crate::Projection;
use energon_core::Column;
use energon_domain::{GaussianColumns, Mat4};

fn cloud() -> Gaussians {
    let col = |x| Column::filled(3, x);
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
        origin_m: [0.; 3],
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
    assert_eq!([1, 2, 3].map(|k| rows[0][k][3]), UNSELECTED_LINEAR);
    assert_eq!([1, 2, 3].map(|k| rows[1][k][3]), SELECTED_LINEAR);
    assert_eq!(rows[1][0][3], -0.5);
    assert_eq!(rows[0][0][3], 0.5);
    g.set_log_scale(2, [-110.; 3]).unwrap();
    assert!(prepare(&g, 2, camera, &uniform, None, None).is_err());
}

#[test]
fn exact_swaps_do_not_leak_the_long_axis_into_the_image() {
    let scale = [1e7, 0.1, 0.01];
    for q in [[1., 0., 1., 0.], [-3., 0., -3., 0.], [1., 0., -1., 0.]] {
        let rotation = QuaternionWxyz::from_raw(q).unwrap();
        let [x, y, d] = axes(&Mat3::IDENTITY, [1., 1., -1.], rotation, scale);
        assert_eq!(x.map(f32::abs), [0., 0., 0.01]);
        assert_eq!(y, [0., 0.1, 0.]);
        assert_eq!(d.map(f32::abs), [1e7, 0., 0.]);
    }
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
