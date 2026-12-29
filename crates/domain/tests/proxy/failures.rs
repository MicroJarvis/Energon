use super::*;
use std::fs;

#[test]
fn reject_incomplete_stale_or_invalid_certificates() {
    let (store, reg) = simple(&[[0.25, 0.25, 0.125]; 3]);
    let root = store.snapshot();
    let b = bind(&root, reg).unwrap();
    let v = b.version();
    let check = |rows: &[Attachment]| b.check(&root, v, rows);
    let mut cases = 0;
    let mut reject = |result: Result<(), Error>, expected: Error| {
        assert_eq!(result, Err(expected));
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        cases += 1;
    };
    reject(
        follow(&store, None, v, rigid(TURN, [0.; 3]), OPTIONS).map(drop),
        Error::MissingBinding,
    );
    reject(b.check(&root, v + 1, b.rows()), Error::StaleBinding);
    reject(check(&[]), Error::MissingRow(0));
    reject(check(&b.rows()[..2]), Error::MissingRow(2));
    let mut rows = b.rows().to_vec();
    rows.remove(1);
    reject(check(&rows), Error::MissingRow(1));
    let other = simple(&[[0.; 3]]).1.gs;
    for (bad, expected) in [
        (
            Registration { mesh_rev: 9, ..reg },
            Error::StaleRevision(reg.mesh),
        ),
        (
            Registration { gs_rev: 9, ..reg },
            Error::StaleRevision(reg.gs),
        ),
        (
            Registration { gs: other, ..reg },
            Error::MissingObject(other),
        ),
        (
            Registration {
                mesh: reg.gs,
                ..reg
            },
            Error::MissingObject(reg.gs),
        ),
        (
            Registration {
                max_distance_m: f64::NAN,
                ..reg
            },
            Error::Unregistered,
        ),
        (
            Registration {
                max_distance_m: -1.,
                ..reg
            },
            Error::Unregistered,
        ),
        (
            Registration {
                max_distance_m: 0.124,
                ..reg
            },
            Error::OutsideShell(0),
        ),
    ] {
        reject(bind(&root, bad).map(drop), expected);
    }
    let mut rows = b.rows().to_vec();
    rows[1].row = u32::MAX;
    reject(check(&rows), Error::StaleRow(u32::MAX));
    rows[1] = b.rows()[1];
    rows[1].face = u32::MAX;
    reject(check(&rows), Error::StaleFace(u32::MAX));
    rows[1] = b.rows()[1];
    rows[1].vertices.swap(0, 1);
    reject(check(&rows), Error::StaleFace(0));
    rows[1] = b.rows()[1];
    for w in [
        [-1., 1., 1.],
        [0.; 3],
        [f64::NAN; 3],
        [0.5, 0.25, 0.25f64.next_up()],
        [0.25, 0.5, 0.25],
    ] {
        rows[1].barycentric = w;
        reject(check(&rows), Error::InvalidBarycentric(1));
    }
    rows[1] = b.rows()[1];
    for f in [
        Mat3::from_diagonal([1., 1., -1.]),
        Mat3::IDENTITY.scale(2.),
        Mat3::IDENTITY.scale(0.),
        Mat3::IDENTITY.scale(f64::NAN),
        TURN,
    ] {
        rows[1].frame = f;
        reject(check(&rows), Error::InvalidFrame(0));
    }
    rows[1] = b.rows()[1];
    for z in [0., f64::INFINITY] {
        rows[1].offset_m[2] = z;
        reject(check(&rows), Error::InvalidOffset(1));
    }
    println!("certificate_rejections={cases}/{cases}");
    assert_eq!(cases, 27);
}

#[test]
fn degenerate_inputs_flips_and_failed_second_write_are_atomic() {
    let mut cases = 0;
    for v in [[0.; 3], [2., 0., 0.], [0.5, 1e-12, 0.], [0., f32::NAN, 0.]] {
        let (store, reg) = scene(
            surface(&[TRI[0], TRI[1], v], &[[0, 1, 2]]),
            cloud(&[[0.; 3]]),
        );
        let root = store.snapshot();
        assert!(matches!(
            bind(&root, reg),
            Err(Error::DegenerateFace(0) | Error::NonFiniteVertex(2))
        ));
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        cases += 1;
    }
    let (store, reg) = simple(&[[f32::INFINITY; 3]]);
    assert_eq!(
        bind(&store.snapshot(), reg).unwrap_err(),
        Error::NonFiniteCenter(0)
    );
    let (store, reg) = simple(&[]);
    assert_eq!(
        bind(&store.snapshot(), reg).unwrap_err(),
        Error::MissingBinding
    );
    cases += 2;
    let (store, reg) = simple(&[[0.25, 0.25, 0.125]]);
    let root = store.snapshot();
    let usage = store.usage();
    let b = bind(&root, reg).unwrap();
    for (d, reason) in [
        (Driver::Positions(&[(2, [0., -1., 0.])]), Error::Fold(0)),
        (
            Driver::Positions(&[(2, [0., 0., 0.])]),
            Error::DegenerateFace(0),
        ),
        (Driver::Positions(&[(2, [0., 0., 1.])]), Error::Fold(0)),
        (
            Driver::Positions(&[(2, [0., 0.01, 0.])]),
            Error::InvalidGradient(0),
        ),
        (
            Driver::Positions(&[(2, [f32::NAN; 3])]),
            Error::NonFiniteVertex(2),
        ),
        (
            rigid(Mat3::from_diagonal([1., -1., 1.]), [0.; 3]),
            Error::InvalidRigid,
        ),
        (
            rigid(Mat3::IDENTITY.scale(0.), [0.; 3]),
            Error::InvalidRigid,
        ),
        (rigid(Mat3::IDENTITY, [f64::NAN; 3]), Error::InvalidRigid),
    ] {
        assert_eq!(
            follow(&store, Some(&b), b.version(), d, OPTIONS).unwrap_err(),
            reason
        );
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        assert_eq!(store.usage(), usage);
        cases += 1;
    }
    let tiny = Options {
        budget_bytes: 3 * PAGE_BYTES,
        ..OPTIONS
    };
    let Error::Transaction(f) =
        follow(&store, Some(&b), b.version(), rigid(TURN, [0.; 3]), tiny).unwrap_err()
    else {
        unreachable!()
    };
    assert_eq!(
        (f.step, f.object, f.fault),
        (2, Some(reg.gs), Fault::ResourceLimit)
    );
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
    assert_eq!(store.usage(), usage);
    assert_eq!(root.undo_len() + root.redo_len(), 0);
    cases += 1;
    println!("geometry_and_transaction_rejections={cases}/{cases}");
    assert_eq!(cases, 15);
}

#[test]
fn independent_geometry_topology_and_target_changes_invalidate_binding() {
    for change in 0..4 {
        let (store, reg) = simple(&[[0.25, 0.25, 0.125]; 2]);
        let b = bind(&store.snapshot(), reg).unwrap();
        let id = if change < 2 { reg.mesh } else { reg.gs };
        let mut tx = store.begin(OPTIONS, &[Step::On(id, 1)]).unwrap();
        tx.step(|e| match change {
            0 => e.write(Scalar::Position(energon_core::Axis::X), 1, 2.),
            1 => e.edit_mesh(|m| {
                let mut next = m.clone();
                next.delete_face(0)?;
                Ok((Some(next), ()))
            }),
            2 => e.write(Scalar::OpacityLogit, 0, 2.),
            _ => e.delete_splat(1).map(drop),
        })
        .unwrap();
        tx.commit().unwrap();
        let before = store.snapshot();
        assert_eq!(
            follow(&store, Some(&b), b.version(), rigid(TURN, [0.; 3]), OPTIONS).unwrap_err(),
            Error::StaleRevision(id)
        );
        assert!(Arc::ptr_eq(&before, &store.snapshot()));
    }
    println!("revision_rejections=4/4");
}

#[test]
fn last_page_invalid_pose_or_sh_never_publishes_geometry() {
    for bad_pose in [true, false] {
        let mut g = cloud(&vec![[0.25, 0.25, 0.125]; PAGE_LEN + 1]);
        let last = PAGE_LEN as u32;
        if bad_pose {
            g.set_rotation_wxyz(last, [0.; 4]).unwrap();
        } else {
            g.set_sh_rest(last, 44, f32::NAN).unwrap();
        }
        let (store, reg) = scene(surface(&TRI, &[[0, 1, 2]]), g);
        let before = store.snapshot();
        let b = bind(&before, reg).unwrap();
        let err = follow(&store, Some(&b), b.version(), rigid(TURN, [0.; 3]), OPTIONS).unwrap_err();
        if bad_pose {
            assert!(matches!(err,Error::Pose(e) if e.row==last));
        } else {
            assert!(
                matches!(err,Error::Appearance(energon_domain::deform::sh_rotation::Error::InvalidSh(r)) if r==last)
            );
        }
        assert!(Arc::ptr_eq(&before, &store.snapshot()));
    }
    println!("late_page_rejections=2/2");
}

pub(super) fn cold_scene(
    m: Mesh,
    g: Gaussians,
    label: &str,
) -> (std::path::PathBuf, SceneStore, SceneStore, Registration) {
    let dir = std::env::temp_dir().join(format!("energon-p4-{label}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // Hold 8935 scalar + 280 mask pages in a second store as in P2.
    // Exactly the two registered objects are eligible for eviction.
    let z = Column::filled(8935 * PAGE_LEN, 0.);
    let filler = Gaussians::new(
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
    let meta = |name: &str| Metadata {
        name: name.into(),
        rev: 1,
    };
    let mut pinned = Scene::default();
    pinned.insert(Object::Gaussians(filler.clone())).unwrap();
    let pins = SceneStore::new(pinned, 1, usize::MAX, meta).unwrap();
    let mut scene = Scene::default();
    let padding = scene.insert(Object::Gaussians(filler)).unwrap();
    let mesh = scene.insert(Object::Mesh(m)).unwrap();
    let gs = scene.insert(Object::Gaussians(g)).unwrap();
    let store =
        SceneStore::new_with_spill_dir(scene, 1, usize::MAX, meta, Some(dir.clone())).unwrap();
    let mut hide = store
        .begin(
            OPTIONS,
            &[Step::On(padding, 1), Step::On(mesh, 1), Step::On(gs, 1)],
        )
        .unwrap();
    for _ in 0..3 {
        hide.step(|e| {
            e.set_visible(false);
            Ok(())
        })
        .unwrap();
    }
    hide.commit().unwrap();
    store.flush_spills().unwrap();
    let reg = Registration {
        mesh,
        mesh_rev: 2,
        gs,
        gs_rev: 2,
        max_distance_m: 1.,
    };
    (dir, pins, store, reg)
}

#[test]
#[ignore = "production 144 MiB spill threshold, 125 real cold pages"]
fn cold_mesh_mask_centers_pose_and_color_faults_are_atomic() {
    let (dir, pins, store, reg) = cold_scene(
        surface(&TRI, &[[0, 1, 2]]),
        cloud(&vec![[0.25, 0.25, 0.125]; PAGE_LEN + 1]),
        "faults",
    );
    assert_eq!(store.cold_stats(), (125, 0));
    let root = store.snapshot();
    let before = store.usage();
    let b = bind(&root, reg).unwrap();
    let run = || follow(&store, Some(&b), b.version(), rigid(TURN, [0.; 3]), OPTIONS);
    let files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    assert_eq!(files.len(), 125);
    let mut refused = 0;
    for (path, bytes) in &files {
        for expected in [StorageError::ColdCorrupt, StorageError::ColdIo] {
            if expected == StorageError::ColdIo {
                fs::remove_file(path).unwrap();
            } else {
                let mut damaged = bytes.clone();
                damaged[13] ^= 1;
                fs::write(path, damaged).unwrap();
            }
            assert_eq!(bind(&root, reg).unwrap_err(), Error::Storage(expected));
            assert_eq!(run().unwrap_err(), Error::Storage(expected));
            assert!(Arc::ptr_eq(&root, &store.snapshot()));
            assert_eq!(store.usage(), before);
            assert_eq!(store.cold_stats(), (125, 0));
            fs::write(path, bytes).unwrap();
            refused += 2;
        }
    }
    assert_eq!(refused, 500);
    let result = run().unwrap();
    assert_eq!(result.active, PAGE_LEN + 1);
    store.flush_spills().unwrap();
    let next = store.snapshot();
    let (m, g) = assets(&next, reg);
    let (m0, g0) = assets(&root, reg);
    assert_eq!(m.position(2).unwrap(), [0., -1., 0.]);
    assert_eq!(m0.position(2).unwrap(), TRI[2]);
    for row in [0, PAGE_LEN as u32] {
        assert_eq!(g.center(row).unwrap(), [0.25, -0.25, -0.125]);
        assert_eq!(g0.center(row).unwrap(), [0.25, 0.25, 0.125]);
        assert_eq!(axes(g, row), TURN);
        assert_ne!(coefficients(g, row), coefficients(g0, row));
    }
    for (path, bytes) in files {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    println!(
        "cold_pages=125 cold_rejections={refused}/500 retry=ok history={} rows={}",
        next.undo_len(),
        result.active
    );
    drop((root, next, pins));
    store.close().unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn import_only_without_a_world_frame_cannot_be_registered() {
    use energon_domain::{
        FrameRequirement, GaussianPlyExportOptions, GaussianPlyImportOptions,
        read_gaussian_ply_bytes, write_gaussian_ply_bytes,
    };
    let bare = write_gaussian_ply_bytes(
        &cloud(&[[0.; 3]]),
        &SourceTransform::identity(),
        &GaussianPlyExportOptions::default().with_frame_comments(false),
    )
    .unwrap();
    let doc = read_gaussian_ply_bytes(
        &bare,
        &GaussianPlyImportOptions::default().with_requirement(FrameRequirement::ImportOnly),
    )
    .unwrap();
    let (store, reg) = scene(surface(&TRI, &[[0, 1, 2]]), doc.gaussians);
    assert_eq!(
        bind(&store.snapshot(), reg).unwrap_err(),
        Error::Unregistered
    );
}
