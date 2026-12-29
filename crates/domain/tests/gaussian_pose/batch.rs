use super::*;
use energon_domain::{
    Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore, SourceTransform, Step,
    StorageError, read_mesh_obj_bytes,
};
use std::{fs, sync::Arc, time::Instant};

#[test]
fn registered_transition_includes_outer_product_in_both_metrics() {
    let shift = SourceTransform::identity()
        .with_origin_shift([2f64.powi(54), 0., 0.])
        .unwrap();
    let mesh = read_mesh_obj_bytes(b"v 0 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\n", &shift).unwrap();
    let mut g = splats(2);
    g.set_center(1, [0.25, 0., 0.]).unwrap();
    for mode in [Mode::Euclidean, Mode::Geodesic] {
        let weights = WeightField::mesh(
            &mesh,
            Constraints {
                mode,
                radius_m: 1.,
                controls: &[0],
                fixed: &[],
            },
        )
        .unwrap();
        let local = LocalField {
            weights: &weights,
            field: Field::Affine(Affine::rigid(Mat3::IDENTITY, [0., 0.125, 0.]).unwrap()),
        };
        if mode == Mode::Geodesic {
            let err = local.deform_gaussians(&g, |_| None).err().unwrap();
            assert_eq!(
                err.cause,
                Error::Field(energon_domain::deform::Error::Weight(
                    weight_field::Error::MissingBinding
                ))
            );
        }
        let out = local.deform_gaussians(&g, |_| Some(0)).unwrap();
        assert_eq!(out.center(0).unwrap(), [0., 0.125, 0.]);
        assert_eq!(out.rotation_wxyz(0), g.rotation_wxyz(0));
        assert_eq!(out.log_scale(0), g.log_scale(0));
        // The quarter-metre offset would disappear if the origin shift
        // were rounded before differencing. Only u grad(w)^T shears here.
        let d = local.center(&g, 1, Some(0)).unwrap();
        assert_eq!(
            d.f,
            Mat3::from_rows([[1., 0., 0.], [-2.109375 / 8., 1., 0.], [0., 0., 1.]])
        );
        assert_eq!(out.center(1).unwrap(), [0.25, 0.6328125 / 8., 0.]);
        assert!(error(stored(&g, 1), stored(&out, 1), d.f) < 1e-6);
    }
}

#[test]
fn no_op_translation_tombstones_and_late_bad_rows() {
    let mut g = splats(PAGE_LEN + 1);
    g.set_rotation_wxyz(1, [0.; 4]).unwrap();
    g.delete(1).unwrap();
    let tail = PAGE_LEN as u32;
    let c = g.columns();
    for v in [[0.; 3], [-1., 2., 3.]] {
        let out = deform(&g, |row, _| {
            assert_ne!(row, 1);
            Ok(Differential {
                v,
                ..Differential::IDENTITY
            })
        })
        .unwrap();
        assert_eq!(out.active_count(), Ok(PAGE_LEN));
        assert_eq!(out.center(tail).unwrap(), v.map(|x| x as f32));
        let a = out.columns();
        for (src, dst) in c
            .log_scales
            .iter()
            .chain(&c.rotations_wxyz)
            .zip(a.log_scales.iter().chain(&a.rotations_wxyz))
        {
            assert!(src.page_ids().eq(dst.page_ids()));
        }
    }
    let d = jet(SHEAR);
    for which in 0..6 {
        let mut bad = g.clone();
        match which {
            0 => bad.set_center(tail, [f32::NAN; 3]).unwrap(),
            1 => bad.set_rotation_wxyz(tail, [0.; 4]).unwrap(),
            2 => bad.set_rotation_wxyz(tail, [f32::INFINITY; 4]).unwrap(),
            3 => bad.set_log_scale(tail, [f32::NEG_INFINITY; 3]).unwrap(),
            4 => bad.set_log_scale(tail, [-800.; 3]).unwrap(),
            _ => (),
        }
        let err = deform(&bad, |row, _| {
            if which == 5 && row == tail {
                Ok(Differential {
                    v: [f64::MAX; 3],
                    ..d
                })
            } else {
                Ok(d)
            }
        })
        .err()
        .unwrap();
        assert_eq!(err.row, tail);
        match which {
            1 => assert_eq!(err.cause, Error::NonUnitRotation),
            2..=4 => assert!(matches!(err.cause, Error::Attribute(_))),
            _ => assert_eq!(err.cause, Error::NonFinite),
        }
        assert_eq!(bad.rotation_wxyz(0), g.rotation_wxyz(0));
        assert_eq!(bad.log_scale(0), g.log_scale(0));
    }
    println!("identity_translation_pose_page_changes=0 late_failures=6");
}

#[test]
fn storage_rounding_cannot_publish_illegal_attributes() {
    let mut g = splats(1);
    // The f64 result is valid but rounds to a log above ln(f64::MAX).
    g.set_log_scale(0, [709.; 3]).unwrap();
    let d = jet(Mat3::IDENTITY.scale(0.78271f64.exp()));
    assert!(stored(&g, 0).transformed(d).is_ok());
    assert!(matches!(
        deform(&g, |_, _| Ok(d)).err().unwrap().cause,
        Error::Attribute(_)
    ));
    g.set_rotation_wxyz(0, [2., 0., 0., 0.]).unwrap();
    assert_eq!(
        deform(&g, |_, _| Ok(Differential::IDENTITY))
            .err()
            .unwrap()
            .cause,
        Error::NonUnitRotation
    );
}

#[test]
#[ignore = "real SceneStore spill with 144 MiB of pinned pages"]
fn cold_geometry_and_mask_failures_never_publish_a_prefix() {
    let dir = std::env::temp_dir().join(format!("energon-pose-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // Pin exactly 9215 pages (8935 scalar + 280 active) in another store.
    // This forces every page of the other object to spill independently of ordering.
    let z = Column::filled(8935 * PAGE_LEN, 0.);
    let ballast = Gaussians::new(
        0,
        GaussianColumns {
            centers: from_fn(|_| z.clone()),
            log_scales: from_fn(|_| z.clone()),
            rotations_wxyz: from_fn(|_| z.clone()),
            sh_dc: from_fn(|_| z.clone()),
            opacity_logits: z,
            ..Default::default()
        },
    )
    .unwrap();
    let metadata = |name: &str| Metadata {
        name: name.into(),
        rev: 1,
    };
    let mut shared = Scene::default();
    shared.insert(Object::Gaussians(ballast.clone())).unwrap();
    let pins = SceneStore::new(shared, 1, usize::MAX, metadata).unwrap();
    let mut scene = Scene::default();
    let filler = scene.insert(Object::Gaussians(ballast)).unwrap();
    let src = splats(PAGE_LEN + 1);
    let id = scene.insert(Object::Gaussians(src.clone())).unwrap();
    let store =
        SceneStore::new_with_spill_dir(scene, 1, usize::MAX, metadata, Some(dir.clone())).unwrap();
    let mut tx = store
        .begin(
            Options {
                if_rev: Some(1),
                reserve_bytes: 0,
                budget_bytes: 0,
            },
            &[Step::On(filler, 1), Step::On(id, 1)],
        )
        .unwrap();
    for _ in 0..2 {
        tx.step(|e| {
            e.set_visible(false);
            Ok(())
        })
        .unwrap();
    }
    tx.commit().unwrap();
    store.flush_spills().unwrap();
    assert_eq!(store.cold_stats(), (29, 0));
    let root = store.snapshot();
    let before = store.usage();
    let d = Differential {
        v: [1., 2., 3.],
        ..jet(SHEAR)
    };
    let apply = || deform(&src, |_, _| Ok(d));
    let start = Instant::now();
    let out = apply().unwrap();
    let elapsed = start.elapsed();
    for row in [0, PAGE_LEN as u32] {
        assert_eq!(out.center(row).unwrap(), [1., 2., 3.]);
        assert!(error(stored(&src, row), stored(&out, row), SHEAR) < 1e-6);
    }
    let mut failures = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = fs::read(&path).unwrap();
        let first = f32::from_ne_bytes(bytes[..4].try_into().unwrap());
        // Leave SH and opacity untouched, including their cold pages.
        if first == 0.25 || first == 0.5 {
            continue;
        }
        for expected in [StorageError::ColdCorrupt, StorageError::ColdIo] {
            if expected == StorageError::ColdIo {
                fs::remove_file(&path).unwrap();
            } else {
                let mut damaged = bytes.clone();
                damaged[17] ^= 1;
                fs::write(&path, damaged).unwrap();
            }
            assert_eq!(apply().err().unwrap().cause, Error::Storage(expected));
            assert!(Arc::ptr_eq(&root, &store.snapshot()));
            assert_eq!(store.usage(), before);
            fs::write(&path, &bytes).unwrap();
            failures += 1;
        }
    }
    assert_eq!(failures, 42);
    let tail = PAGE_LEN as u32;
    assert_eq!(src.center(tail).unwrap(), [0.; 3]);
    assert_eq!(stored(&apply().unwrap(), tail), stored(&out, tail));
    assert_eq!(store.cold_stats(), (29, 0));
    println!(
        "cold_pages=29 geometry_and_mask=21 failures={failures} rows={} draft={elapsed:?} root_unchanged=true",
        tail + 1
    );
    drop((out, root, store, pins, src));
    fs::remove_dir(dir).unwrap();
}

#[test]
#[ignore = "synthetic X01: 200k triangles, 1M bound SH3 centres"]
fn x01_million() {
    const N: usize = 1_000_000;
    const W: usize = 401;
    const V: usize = W * 251;
    let positions: Vec<_> = (0..V)
        .map(|i| [(i % W) as f32 / 400. - 0.5, (i / W) as f32 / 250., 0.])
        .collect();
    let mut triangles = Vec::with_capacity(600_000);
    for i in 0..V - W {
        if i % W < W - 1 {
            triangles.extend([i, i + 1, i + W, i + W, i + 1, i + 1 + W].map(|x| x as u32));
        }
    }
    let centers = |n| {
        from_fn(|i| Column::from_slice(&(0..n).map(|j| positions[j % V][i]).collect::<Vec<_>>()))
    };
    let mesh = Mesh::new(MeshColumns {
        positions: centers(V),
        corner_vertices: Column::from_slice(&triangles),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(mesh.faces().count(), Ok(200_000));
    let g = Gaussians::new(
        3,
        GaussianColumns {
            centers: centers(N),
            log_scales: [-5., -6., -8.].map(|x| Column::filled(N, x)),
            rotations_wxyz: Q.map(|x| Column::filled(N, (-x / 11.) as f32)),
            sh_dc: from_fn(|_| Column::filled(N, 0.25)),
            sh_rest: (0..45)
                .map(|j| Column::filled(N, j as f32 / 100.))
                .collect(),
            opacity_logits: Column::filled(N, 0.5),
        },
    )
    .unwrap();
    let start = Instant::now();
    let top = V - W + 200;
    let weights = WeightField::mesh(
        &mesh,
        Constraints {
            mode: Mode::Euclidean,
            radius_m: 0.75,
            controls: &[top as u32],
            fixed: &[200],
        },
    )
    .unwrap();
    let (s, c) = 10f64.to_radians().sin_cos();
    let r = Mat3::from_rows([[1., 0., 0.], [0., c, -s], [0., s, c]]);
    let field = LocalField {
        field: Field::Affine(Affine::rigid(r, [0.; 3]).unwrap()),
        weights: &weights,
    };
    // Every binding is exactly at its proxy vertex. Evaluate P1 once per
    // distinct location and use that same jet for the mesh and all splats.
    let mut proxy = mesh.clone();
    let mut jets = Vec::with_capacity(V);
    for (i, p) in positions.iter().enumerate() {
        let d = field.sample(i as u32).unwrap();
        proxy
            .set_position(i as u32, from_fn(|j| (f64::from(p[j]) + d.v[j]) as f32))
            .unwrap();
        jets.push(d);
    }
    let sampling = start.elapsed();
    let batch = Instant::now();
    let out = deform(&g, |row, _| Ok(jets[row as usize % V])).unwrap();
    let elapsed = batch.elapsed();
    let src = stored(&g, 0);
    let mut max_error = 0f64;
    let mut fixed = 0;
    for row in 0..N as u32 {
        let i = row as usize % V;
        let d = jets[i];
        assert_eq!(out.center(row), proxy.position(i as u32));
        if d == Differential::IDENTITY {
            assert_eq!(out.center(row).unwrap(), positions[i]);
            assert_eq!(out.rotation_wxyz(row), g.rotation_wxyz(row));
            assert_eq!(out.log_scale(row), g.log_scale(row));
            fixed += 1;
        } else {
            let e = error(src, stored(&out, row), d.f);
            assert!(e.is_finite() && e < 1e-6);
            max_error = max_error.max(e);
        }
    }
    assert!(fixed > 0 && fixed < N);
    let [_, y, z] = out.center(top as u32).unwrap();
    assert!((z.atan2(y).to_degrees() - 10.).abs() < 1e-5);
    fn attrs(g: &Gaussians) -> Vec<energon_core::PageId<'_>> {
        let c = g.columns();
        c.sh_dc
            .iter()
            .chain(&c.sh_rest)
            .chain([&c.opacity_logits])
            .flat_map(Column::page_ids)
            .collect::<Vec<_>>()
    }
    assert_eq!(attrs(&g), attrs(&out));
    println!(
        "X01 triangles=200000 vertices={V} SH3={N} sampling_and_mesh={sampling:?} batch={elapsed:?} fixed={fixed} fixed_drift=0 binding_drift=0 max_f32_covariance={max_error:e}"
    );
}

#[test]
fn nonunit_rotations_and_unrepresentable_f32_scales_abort_on_the_last_page() {
    let row = PAGE_LEN as u32;
    let g = splats(PAGE_LEN + 1);
    let mut bad = g.clone();
    let stretch = jet(Mat3::from_diagonal([2., 1., 1.]));
    let check = |src: &Gaussians, tail| {
        let err = deform(src, |i, _| Ok(if i == row { tail } else { stretch }))
            .err()
            .unwrap();
        assert_eq!(err.row, row);
        assert_eq!(stored(src, 0), stored(&g, 0));
        err.cause
    };
    for d in [
        Differential::IDENTITY,
        Differential {
            v: [1.; 3],
            ..Differential::IDENTITY
        },
        stretch,
        jet(SHEAR),
    ] {
        for q in [[2., 0., 0., 0.], [0.; 4], [1e-9; 4]] {
            bad.set_rotation_wxyz(row, q).unwrap();
            assert_eq!(check(&bad, d), Error::NonUnitRotation);
            assert_eq!(bad.rotation_wxyz(row), Ok(q));
        }
    }
    bad.set_rotation_wxyz(row, [1., 0., 0., 0.]).unwrap();
    // The true upper boundary is below the nearest f32 log. Neighboring
    // values across both boundaries must follow the actual f32 activation.
    let high = f64::from(f32::MAX).ln();
    let low = -150. * std::f64::consts::LN_2;
    assert!((high as f32).exp().is_infinite());
    assert_eq!((low as f32).next_down().exp(), 0.);
    for (input, k) in [
        (88., 4.),
        (88., (high - 1e-6 - 88.).exp()),
        (-103., 0.25),
        (400., 1.),
        (-400., 1.),
    ] {
        bad.set_log_scale(row, [input, 0., 0.]).unwrap();
        let d = jet(Mat3::from_diagonal([k, 1., 1.]));
        let x = stored(&bad, row)
            .transformed(d)
            .unwrap()
            .scale
            .as_log_array()[0];
        let sigma = (x as f32).exp();
        assert!(sigma == 0. || !sigma.is_finite());
        assert!(matches!(
            check(&bad, d),
            Error::Attribute(energon_domain::ContractError::InvalidScale { .. })
        ));
        println!("rejected_log={x} f32_exp={sigma} row={row}");
    }
    let valid = [(high as f32).next_down(), low as f32, 0.];
    bad.set_log_scale(row, valid).unwrap();
    let out = deform(&bad, |_, _| Ok(Differential::IDENTITY)).unwrap();
    assert_eq!(out.log_scale(row), Ok(valid));
    println!("nonunit_rejections=12 late_scale_rejections=5 original_unchanged=true");
}
