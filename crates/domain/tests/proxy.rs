use energon_core::{Column, PAGE_BYTES, PAGE_LEN};
use energon_domain::{
    GaussianColumns, Gaussians, Mat3, Mesh, MeshColumns, Metadata, Object, Options, Scene,
    SceneStore, Step, proxy::*,
};
use std::{array::from_fn, sync::Arc};

#[path = "proxy/x01.rs"]
mod x01;

const OPTIONS: Options = Options {
    if_rev: None,
    reserve_bytes: 0,
    budget_bytes: usize::MAX,
};
fn positions(p: &[[f32; 3]]) -> [Column<f32>; 3] {
    from_fn(|i| Column::from_slice(&p.iter().map(|p| p[i]).collect::<Vec<_>>()))
}
fn surface(p: &[[f32; 3]], faces: &[[u32; 3]]) -> Mesh {
    Mesh::new(MeshColumns {
        positions: positions(p),
        corner_vertices: Column::from_slice(faces.as_flattened()),
        ..Default::default()
    })
    .unwrap()
}
fn cloud(p: &[[f32; 3]]) -> Gaussians {
    let n = p.len();
    Gaussians::new(
        3,
        GaussianColumns {
            centers: positions(p),
            rotations_wxyz: [1., 0., 0., 0.].map(|v| Column::filled(n, v)),
            log_scales: [-5., -6., -7.].map(|v| Column::filled(n, v)),
            opacity_logits: Column::filled(n, 1.),
            sh_dc: [-0., 0.125, 0.25].map(|v| Column::filled(n, v)),
            sh_rest: (1..=45)
                .map(|i| Column::filled(n, (i as f32 * 1.375).sin() * 0.25))
                .collect(),
        },
    )
    .unwrap()
}
fn scene(m: Mesh, g: Gaussians) -> (SceneStore, Registration) {
    let mut scene = Scene::default();
    let mesh = scene.insert(Object::Mesh(m)).unwrap();
    let gs = scene.insert(Object::Gaussians(g)).unwrap();
    let store = SceneStore::new(scene, 1, usize::MAX, |id| Metadata {
        name: id.into(),
        rev: 1,
    })
    .unwrap();
    (
        store,
        Registration {
            mesh,
            gs,
            mesh_rev: 1,
            gs_rev: 1,
            max_distance_m: 1.,
        },
    )
}
fn error(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.into_iter()
        .zip(b)
        .map(|(x, y)| (x - y).powi(2))
        .sum::<f64>()
        .sqrt()
}

use energon_domain::{
    Fault, Field as Scalar, QuaternionWxyz, Root, SourceTransform, StorageError,
    deform::{Field, ffd::Lattice},
    eval_sh_basis,
    rbf::{CompactRbf, Control},
    read_mesh_obj_bytes,
    weight_field::{Constraints, Mode},
};
const TRI: [[f32; 3]; 3] = [[0.; 3], [1., 0., 0.], [0., 1., 0.]];
const TURN: Mat3 = Mat3::from_diagonal([1., -1., -1.]);
fn rigid(rotation: Mat3, translation: [f64; 3]) -> Driver<'static> {
    Driver::Rigid {
        rotation,
        translation,
    }
}
fn simple(p: &[[f32; 3]]) -> (SceneStore, Registration) {
    scene(surface(&TRI, &[[0, 1, 2]]), cloud(p))
}
fn assets(root: &Root<Mesh, Gaussians>, reg: Registration) -> (&Mesh, &Gaussians) {
    let Object::Mesh(m) = root.state().objects().get(reg.mesh).unwrap() else {
        unreachable!()
    };
    let Object::Gaussians(g) = root.state().objects().get(reg.gs).unwrap() else {
        unreachable!()
    };
    (m, g)
}
fn coefficients(g: &Gaussians, row: u32) -> Vec<u32> {
    g.columns()
        .sh_dc
        .iter()
        .chain(&g.columns().sh_rest)
        .map(|c| c.get(row as usize).unwrap().to_bits())
        .collect()
}
#[test]
fn closed_features_ties_tombstones_and_exact_sums() {
    let mut m = surface(
        &[[0., 0., 0.], [3., 0., 0.], [0., 3., 0.], [3., 3., 0.]],
        &[
            [1, 3, 2],
            [0, 1, 2],
            [1, 3, 2],
            [0, 1, 2],
            [0, 1, 2],
            [0, 1, 2],
            [0, 1, 2],
        ],
    );
    m.delete_face(0).unwrap();
    let mut g = cloud(&[
        [1., 1., 0.125],
        [f32::NAN; 3],
        [1., 2., -0.25],
        [3., 3., 0.],
        [-0.5, -0.25, 0.],
        [1., -0.5, 0.],
    ]);
    g.delete(1).unwrap();
    let (store, reg) = scene(m, g);
    let root = store.snapshot();
    let b = bind(&root, reg).unwrap();
    assert_eq!(
        b.rows().iter().map(|a| (a.row, a.face)).collect::<Vec<_>>(),
        [(0, 1), (2, 1), (3, 2), (4, 1), (5, 1)]
    );
    for r in b.rows() {
        let w = r.barycentric.map(|x| x * (1u64 << 53) as f64);
        assert!(w.iter().all(|v| v.fract() == 0. && *v >= 0.));
        assert_eq!(w.map(|x| x as u64).into_iter().sum::<u64>(), 1 << 53);
        assert!(r.frame.is_orthogonal(1e-14) && r.frame.determinant() > 0.);
    }
    assert_eq!(b.rows()[1].offset_m[2], -0.25);
    assert_eq!(b.rows()[3].barycentric, [1., 0., 0.]);
    assert_eq!(b.rows()[4].barycentric[2], 0.);
    assert_eq!(b.max_reconstruction_error_m(), 0.);
    follow(&store, Some(&b), b.version(), rigid(TURN, [0.; 3]), OPTIONS).unwrap();
    let after = store.snapshot();
    let (_, g) = assets(&after, reg);
    assert!(!g.active().is_active(1).unwrap());
    assert_eq!(g.center(4).unwrap(), [-0.5, 0.25, 0.]);
    assert_eq!(g.center(5).unwrap(), [1., 0.5, 0.]);
}

#[test]
fn registered_residual_changes_winner_even_when_both_distances_round_to_one() {
    let tx = SourceTransform::identity()
        .with_origin_shift([1., 0., 0.])
        .unwrap();
    let mesh = read_mesh_obj_bytes(
        b"v -1 0 0\nv -1 1 0\nv -1 0 1\nv 1 0 0\nv 1 1 0\nv 1 0 1\nf 1 2 3\nf 4 5 6\n",
        &tx,
    )
    .unwrap();
    let d = 2f32.powi(-60);
    let (store, reg) = scene(
        mesh,
        cloud(&[[d, 0.25, 0.25], [-d, 0.25, 0.25], [0., 0.25, 0.25]]),
    );
    let root = store.snapshot();
    let b = bind(&root, reg).unwrap();
    let rebuilt = b.reconstruct(&root, b.version()).unwrap();
    assert_eq!(rebuilt[0][0], f64::from(d));
    assert_eq!(rebuilt[1][0], -f64::from(d));
    assert_eq!(
        b.rows().iter().map(|r| r.face).collect::<Vec<_>>(),
        [1, 0, 0]
    );
    assert!(matches!(
        bind(
            &root,
            Registration {
                max_distance_m: 1f64.next_down(),
                ..reg
            }
        ),
        Err(Error::OutsideShell(0))
    ));
    follow(&store, Some(&b), b.version(), rigid(TURN, [0.; 3]), OPTIONS).unwrap();
    let after = store.snapshot();
    let (_, g) = assets(&after, reg);
    assert_eq!(g.center(0).unwrap(), [d, -0.25, -0.25]);
    assert_eq!(g.center(1).unwrap(), [-d, -0.25, -0.25]);
}

#[test]
fn rigid_half_turn_and_translation_are_exact_and_atomic() {
    let points = [[0.25, 0.25, 0.125], [0.5, 0.5, -0.125]];
    for rotation in [Mat3::IDENTITY, TURN] {
        let (store, reg) = simple(&points);
        let root = store.snapshot();
        let (_, old) = assets(&root, reg);
        let b = bind(&root, reg).unwrap();
        assert_eq!(b.max_reconstruction_error_m(), 0.);
        let result = follow(
            &store,
            Some(&b),
            b.version(),
            rigid(rotation, [1., 2., 3.]),
            OPTIONS,
        )
        .unwrap();
        assert_eq!(result.max_error_m, 0.);
        let next = store.snapshot();
        let (m, g) = assets(&next, reg);
        assert_eq!(next.undo_len(), 1);
        assert_eq!(
            m.position(2).unwrap(),
            [1., 2. + rotation.at(1, 1) as f32, 3.]
        );
        let updated = Registration {
            mesh_rev: 2,
            gs_rev: 2,
            ..reg
        };
        let after = bind(&next, updated).unwrap();
        assert_eq!(after.max_reconstruction_error_m(), 0.);
        for (i, p) in points.into_iter().enumerate() {
            let row = i as u32;
            let expected = rotation.mul_vec3(p.map(f64::from));
            let actual = from_fn(|k| expected[k] + (k + 1) as f64);
            assert_eq!(g.center(row).unwrap(), actual.map(|x| x as f32));
            assert_eq!(
                after.reconstruct(&next, after.version()).unwrap()[i],
                actual
            );
            assert_eq!(g.log_scale(row), old.log_scale(row));
            assert_eq!(g.sh_dc(row), old.sh_dc(row));
            assert_eq!(
                coefficients(g, row) == coefficients(old, row),
                rotation == Mat3::IDENTITY
            );
            assert_eq!(axes(g, row), rotation);
        }
        assert!(matches!(
            b.check(&next, b.version(), b.rows()),
            Err(Error::StaleRevision(_))
        ));
        store.undo(next.tx_id()).unwrap();
        let undo = store.snapshot();
        let (m0, g0) = assets(&undo, reg);
        assert_eq!(m0.position(2).unwrap(), TRI[2]);
        assert_eq!(g0.center(1).unwrap(), points[1]);
        assert_eq!(coefficients(g0, 0), coefficients(old, 0));
        assert!(b.check(&undo, b.version(), b.rows()).is_err());
        store.redo(undo.tx_id()).unwrap();
        let redo = store.snapshot();
        let (m1, g1) = assets(&redo, reg);
        assert_eq!(m1.position(2), m.position(2));
        assert_eq!(g1.center(1), g.center(1));
        assert_eq!(coefficients(g1, 1), coefficients(g, 1));
    }
}

fn axes(g: &Gaussians, row: u32) -> Mat3 {
    QuaternionWxyz::from_raw_preserve_sign(g.rotation_wxyz(row).unwrap().map(f64::from))
        .unwrap()
        .to_rotation_matrix()
}
fn covariance(g: &Gaussians) -> Mat3 {
    let r = axes(g, 0);
    let variance = g.log_scale(0).unwrap().map(|v| (2. * f64::from(v)).exp());
    r.mul_mat(&Mat3::from_diagonal(variance))
        .mul_mat(&r.transpose())
}

#[test]
fn ffd_rbf_arap_match_independent_shear_geometry_and_radiance() {
    let delta = [0.25, 0.125, 0.];
    let cage = Lattice::new([4; 3], [-1.; 3], [2.; 3], vec![delta; 64]).unwrap();
    let rbf = CompactRbf::fit(
        1.,
        &[Control {
            centre: [0., 1., 0.],
            delta,
        }],
    )
    .unwrap();
    let constraints = Constraints {
        mode: Mode::Euclidean,
        radius_m: 0.9,
        controls: &[2],
        fixed: &[0, 1],
    };
    for (name, driver) in [
        (
            "FFD",
            Driver::Weighted {
                field: Field::Lattice(&cage),
                constraints,
            },
        ),
        (
            "RBF",
            Driver::Weighted {
                field: Field::Rbf(&rbf),
                constraints,
            },
        ),
        (
            "ARAP",
            Driver::Arap {
                constraints: Constraints {
                    radius_m: 2.,
                    mode: Mode::Geodesic,
                    ..constraints
                },
                displacements: &[delta],
                iterations: 128,
            },
        ),
    ] {
        let (store, reg) = simple(&[[0.25, 0.5, 0.125]]);
        let root = store.snapshot();
        let (_, old) = assets(&root, reg);
        let b = bind(&root, reg).unwrap();
        let start = std::time::Instant::now();
        let result = follow(&store, Some(&b), b.version(), driver, OPTIONS).unwrap();
        println!(
            "{name} gate={:?} report={:?}",
            start.elapsed(),
            result.report
        );
        assert_eq!(result.report.fixed_vertices, 2);
        let after = store.snapshot();
        let (mesh, g) = assets(&after, reg);
        assert_eq!(mesh.position(2).unwrap(), [0.25, 1.125, 0.]);
        let expected = [0.375, 0.5625, 0.125 * 1.125f64.sqrt()];
        let center = error(expected, g.center(0).unwrap().map(f64::from));
        assert!(center < 1e-8);
        let f = Mat3::from_rows([[1., 0.25, 0.], [0., 1.125, 0.], [0., 0., 1.125f64.sqrt()]]);
        let sigma = f.mul_mat(&covariance(old)).mul_mat(&f.transpose());
        let relative = covariance(g).max_abs_diff(&sigma) / sigma.max_abs();
        assert!(relative < 1e-6);
        assert_ne!(g.log_scale(0), old.log_scale(0));
        assert_ne!(axes(g, 0), axes(old, 0));
        assert_eq!(g.sh_dc(0), old.sh_dc(0));
        // Closed-form 2D polar angle, independent of the P3 Jacobi solver.
        let (s, c) = (-0.25f64).atan2(2.125).sin_cos();
        let mut worst = [0f64; 3];
        for k in 0..64 {
            let z = (k as f64 + 0.5) / 32. - 1.;
            let (u, v) = (2.4 * k as f64).sin_cos();
            let r = (1. - z * z).sqrt();
            let (x, y) = (u * r, v * r);
            let before = eval_sh_basis([x, y, z]).unwrap();
            let rotated = eval_sh_basis([c * x - s * y, s * x + c * y, z]).unwrap();
            for channel in 0..3 {
                for (band, range) in [0..3, 3..8, 8..15].into_iter().enumerate() {
                    let channel_sum = |gs: &Gaussians, basis: [f64; 16]| {
                        range
                            .clone()
                            .map(|i| {
                                f64::from(gs.sh_rest(0, channel * 15 + i).unwrap()) * basis[i + 1]
                            })
                            .sum::<f64>()
                    };
                    worst[band] =
                        worst[band].max((channel_sum(old, before) - channel_sum(g, rotated)).abs());
                }
            }
        }
        assert!(worst.iter().all(|x| *x < 5e-8));
        println!(
            "{name} center_m={center:e} covariance_relative={relative:e} SH1_2_3_max={worst:?}"
        );
    }
}

#[path = "proxy/boundaries.rs"]
mod boundaries;

#[path = "proxy/failures.rs"]
mod failures;

#[test]
fn translation_of_nondyadic_vertices_preserves_every_sh_bit() {
    let points = [[0.1, 0.2, 0.3], [0.8, 0.5, 0.4], [0.1, 0.8, -0.4]];
    let (store, reg) = scene(surface(&points, &[[0, 1, 2]]), cloud(&[[0.25, 0.5, 0.1]]));
    let old = store.snapshot();
    let b = bind(&old, reg).unwrap();
    follow(
        &store,
        Some(&b),
        b.version(),
        rigid(Mat3::IDENTITY, [0.12, 0.003, 1.2]),
        OPTIONS,
    )
    .unwrap();
    let new = store.snapshot();
    let (_, a) = assets(&old, reg);
    let (_, z) = assets(&new, reg);
    assert_eq!(coefficients(a, 0), coefficients(z, 0));
    assert_eq!(a.rotation_wxyz(0), z.rotation_wxyz(0));
    assert_eq!(a.log_scale(0), z.log_scale(0));
}

#[test]
fn staged_gaussian_replacement_composes_with_masks_and_scalar_patches() {
    let (store, reg) = simple(&[[0.; 3]; 4]);
    let mut tx = store
        .begin(OPTIONS, &[Step::On(reg.gs, 1), Step::Action, Step::Action])
        .unwrap();
    tx.step(|e| {
        e.write(Scalar::OpacityLogit, 0, 3.)?;
        e.delete_splat(1)?;
        Ok(())
    })
    .unwrap();
    tx.step(|e| {
        e.edit_gaussians(|base| {
            assert!(!base.active().is_active(1)?);
            assert_eq!(base.opacity_logit(0)?, 3.);
            let mut next = base.clone();
            next.set_sh_rest(0, 44, 2.)?;
            next.set_opacity_logit(0, 4.)?;
            next.delete(2)?;
            Ok((Some(next), ()))
        })
    })
    .unwrap();
    tx.step(|e| {
        assert!(!e.active(2)?);
        assert_eq!(e.read(Scalar::OpacityLogit, 0)?, 4.);
        e.write(Scalar::OpacityLogit, 0, 5.)?;
        e.delete_splat(3)?;
        assert_eq!(e.gaussians()?.active_count()?, 1);
        Ok(())
    })
    .unwrap();
    tx.commit().unwrap();
    let root = store.snapshot();
    let (_, g) = assets(&root, reg);
    assert_eq!(g.active_count().unwrap(), 1);
    assert_eq!(g.sh_rest(0, 44).unwrap(), 2.);
    assert_eq!(g.opacity_logit(0).unwrap(), 5.);
}
