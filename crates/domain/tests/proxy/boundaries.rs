use super::*;
use std::fs;

const ORDERS: [[u32; 3]; 3] = [[0, 1, 2], [1, 2, 0], [2, 0, 1]];
const A: [f32; 3] = [1., 1., 0.];
const O: [f32; 3] = [0.; 3];

fn reject_then_retry(
    store: &SceneStore,
    reg: Registration,
    bad: &[(u32, [f32; 3])],
    reason: Error,
    good: &[(u32, [f32; 3])],
) {
    let root = store.snapshot();
    let usage = store.usage();
    let b = bind(&root, reg).unwrap();
    let run = |edits| {
        follow(
            store,
            Some(&b),
            b.version(),
            Driver::Positions(edits),
            OPTIONS,
        )
    };
    assert_eq!(run(bad).unwrap_err(), reason);
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
    assert_eq!(store.usage(), usage);
    assert_eq!(
        (root.state().rev(), root.undo_len(), root.redo_len()),
        (1, 0, 0)
    );
    b.check(&root, b.version(), b.rows()).unwrap();
    run(good).unwrap();
    let next = store.snapshot();
    assert_eq!(next.undo_len(), 1);
    for &(id, p) in good {
        assert_eq!(assets(&next, reg).0.position(id).unwrap(), p);
    }
    store.undo(next.tx_id()).unwrap();
    assert_eq!(store.snapshot().redo_len(), 1);
}

#[test]
fn b1_aspect_both_sides_in_every_cyclic_order() {
    let x = f32::from_bits;
    let bad = [x(0xa5049602), x(0x32abcc77), 0.];
    let good = [x(0xa515e13a), bad[1], 0.];
    for ids in ORDERS {
        let pair = |c| scene(surface(&[A, O, c], &[ids]), cloud(&[O]));
        let (store, reg) = pair(bad);
        let root = store.snapshot();
        assert_eq!(bind(&root, reg).unwrap_err(), Error::DegenerateFace(0));
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        let (store, reg) = pair(good);
        reject_then_retry(
            &store,
            reg,
            &[(2, bad)],
            Error::DegenerateFace(0),
            &[(2, [good[0].next_down(), good[1], 0.])],
        );
    }
}

#[test]
fn b2_volume_both_sides_in_every_cyclic_order() {
    let x = f32::from_bits;
    let source = [0., x(0x3456bf95), 0.];
    let bad = [x(0x25734095), x(0x32e92aad), 0.];
    let good = [bad[0], bad[1].next_up(), 0.];
    // At -90 and +100, cubed squared areas escape the binary64 exponent range.
    for exp in [-90, 0, 100] {
        let scaled = |p: [f32; 3]| p.map(|v| v * 2f32.powi(exp));
        for ids in ORDERS {
            let (store, reg) = scene(
                surface(&[scaled(A), O, scaled(source)], &[ids]),
                cloud(&[O]),
            );
            reject_then_retry(
                &store,
                reg,
                &[(2, scaled(bad))],
                Error::InvalidGradient(0),
                &[(2, scaled(good))],
            );
        }
    }
}

#[test]
fn inverse_boundary_is_strict_and_independent_of_corner_order() {
    // diag(k,1/k,1) has normalized determinant exactly 10^-15 at k=10^5.
    let k = 100_000f32;
    for ids in ORDERS {
        for bad in [k, k.next_up(), 1_000_000., 10_000_000.] {
            let (store, reg) = scene(
                surface(&[O, [1., 0., 0.], [0., k, 0.]], &[ids]),
                cloud(&[O]),
            );
            let edits = |v| [(1, [v, 0., 0.]), (2, [0., 1., 0.])];
            reject_then_retry(
                &store,
                reg,
                &edits(bad),
                Error::InvalidGradient(0),
                &edits(k.next_down()),
            );
        }
    }
}

fn shell(x: f32, side: f32) -> (Mesh, [f32; 3]) {
    let tx = SourceTransform::identity()
        .with_origin_shift([f64::from(x), 0., 0.])
        .unwrap();
    let (x64, d) = (f64::from(x), f64::from(side));
    let obj = format!("v {x64} 0 0\nv {x64} {d} 0\nv {x64} 0 {d}\nf 1 2 3\n");
    let mesh = read_mesh_obj_bytes(obj.as_bytes(), &tx).unwrap();
    assert_eq!(mesh.position(0).unwrap(), O);
    assert_eq!(mesh.position(1).unwrap(), [0., side, 0.]);
    assert_eq!(mesh.position(2).unwrap(), [0., 0., side]);
    (mesh, [x, side / 4., side / 4.])
}

#[test]
fn b3_sub_ulp_translation_rejects_without_touching_cold_pages_and_recovers() {
    for (x, side) in [(2f32.powi(51), 1.), (1., 2f32.powi(-51))] {
        let (mesh, p) = shell(x, side);
        let (dir, pins, store, mut reg) = failures::cold_scene(mesh, cloud(&[p]), "precision");
        reg.max_distance_m = 0.;
        let root = store.snapshot();
        let b = bind(&root, reg).unwrap();
        assert_eq!(b.rows()[0].barycentric, [0.5, 0.25, 0.25]);
        assert_eq!(b.max_reconstruction_error_m(), 0.);
        let before = (store.usage(), store.history_stats(), store.cold_stats());
        let files = || {
            fs::read_dir(&dir)
                .unwrap()
                .map(|f| {
                    let path = f.unwrap().path();
                    let data = fs::read(&path).unwrap();
                    (path, data)
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let pages = files();
        assert!(!pages.is_empty());
        let run = |delta| {
            follow(
                &store,
                Some(&b),
                b.version(),
                rigid(Mat3::IDENTITY, delta),
                OPTIONS,
            )
        };
        let dx = 0.1875 * f64::from(side);
        assert_eq!(dx + f64::from(x), f64::from(x));
        assert_eq!(run([dx, 0., 0.]).unwrap_err(), Error::PrecisionLoss(0));
        store.flush_spills().unwrap();
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        assert_eq!(
            (root.state().rev(), root.undo_len(), root.redo_len()),
            (2, 1, 0)
        );
        assert_eq!(
            (store.usage(), store.history_stats(), store.cold_stats()),
            before
        );
        assert_eq!(files(), pages);
        assert_eq!(bind(&store.snapshot(), reg).unwrap().rows(), b.rows());
        assert_eq!(run([0., f64::from(side), 0.]).unwrap().max_error_m, 0.);
        let next = store.snapshot();
        let (m, g) = assets(&next, reg);
        assert_eq!(m.position(0).unwrap(), [0., side, 0.]);
        assert_eq!(g.center(0).unwrap(), [x, 1.25 * side, 0.25 * side]);
        assert_eq!(next.undo_len(), 2);
        store.undo(next.tx_id()).unwrap();
        let undo = store.snapshot();
        assert_eq!(assets(&undo, reg).0.position(0).unwrap(), O);
        assert_eq!(assets(&undo, reg).1.center(0).unwrap(), p);
        println!(
            "B3 X={} side={} dx={dx} cold_pages={} unchanged retry+undo=ok",
            f64::from(x),
            f64::from(side),
            pages.len()
        );
        drop((root, next, undo, pins));
        store.close().unwrap();
        fs::remove_dir(dir).unwrap();
    }
}

#[test]
fn obj_precision_loss_blocks_an_otherwise_acceptable_residual() {
    let (m, p) = shell(2f32.powi(51), 1.);
    let (store, reg) = scene(m, cloud(&[p]));
    let root = store.snapshot();
    let b = bind(&root, reg).unwrap();
    let failure = follow_checked(
        &store,
        Some(&b),
        b.version(),
        rigid(Mat3::IDENTITY, [2f64.powi(-14), 0., 0.]),
        Fixed::default(),
        OPTIONS,
    )
    .unwrap_err();
    assert!(matches!(failure.cause, Error::Codec(Codec::MeshObj, _)));
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
}

#[test]
fn accepted_sub_ulp_residual_is_reported_in_metres() {
    // Smaller than an f32 Gaussian ULP, still representable by OBJ.
    let (m, p) = shell(2f32.powi(20), 1.);
    let (store, reg) = scene(m, cloud(&[p]));
    let b = bind(&store.snapshot(), reg).unwrap();
    let dx = 2f64.powi(-14);
    let result = follow(
        &store,
        Some(&b),
        b.version(),
        rigid(Mat3::IDENTITY, [dx, 0., 0.]),
        OPTIONS,
    )
    .unwrap();
    assert_eq!(result.max_error_m, dx);
}

#[test]
fn weighted_volume_compares_against_one_twentieth_before_rounding() {
    let (store, reg) = simple(&[O]);
    let root = store.snapshot();
    let b = bind(&root, reg).unwrap();
    let run = |z| {
        let map =
            energon_domain::deform::Affine::new(Mat3::from_diagonal([1., 1., z]), [0.125, 0., 0.])
                .unwrap();
        let driver = Driver::Weighted {
            field: Field::Affine(map),
            constraints: Constraints {
                mode: Mode::Euclidean,
                radius_m: 1.,
                controls: &[0, 1, 2],
                fixed: &[],
            },
        };
        follow(&store, Some(&b), b.version(), driver, OPTIONS)
    };
    // The nearest binary64 to 1/20 lies strictly above it.
    assert_eq!(
        run(0.05f64.next_down()).unwrap_err(),
        Error::InvalidGradient(0)
    );
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
    run(0.05).unwrap();
    assert_eq!(
        assets(&store.snapshot(), reg).1.center(0).unwrap(),
        [0.125, 0., 0.]
    );
}
