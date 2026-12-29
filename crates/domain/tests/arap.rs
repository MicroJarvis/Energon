use energon_core::Column;
use energon_domain::{
    Mesh, MeshColumns,
    arap::{Error, Solver, Stats},
    weight_field::{
        Constraints,
        Mode::{Euclidean, Geodesic},
        Point,
    },
};
use std::array::from_fn;

const P: [[f32; 3]; 5] = [
    [0., 0., 0.],
    [1., 0., 0.],
    [0., 1., 0.],
    [1., 1., 0.],
    [0.4, 0.6, 0.],
];
const F: [[u32; 3]; 4] = [[0, 1, 4], [1, 3, 4], [3, 2, 4], [2, 0, 4]];
const SPEC: Constraints = Constraints {
    mode: Geodesic,
    radius_m: 4.,
    controls: &[3],
    fixed: &[0, 1],
};
const D: [Point; 1] = [[0.01, 0., 0.]];

fn mesh(points: &[[f32; 3]], faces: &[[u32; 3]]) -> Mesh {
    Mesh::new(MeshColumns {
        positions: from_fn(|k| {
            Column::from_slice(&points.iter().map(|p| p[k]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(faces.as_flattened()),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn zero_iterations_rigid_rotation_translation_and_rank() {
    let m = mesh(&P, &F);
    let mut solver = Solver::default();
    let zero = solver.solve(&m, SPEC, &[[-0., 0., 0.]], 0).unwrap();
    assert!(zero.edits.is_empty());
    assert_eq!(zero.iterations, 0);
    assert!(matches!(
        solver.solve(&m, SPEC, &D, 0),
        Err(Error::NotConverged { iterations: 0, .. })
    ));
    let rigid = Constraints {
        controls: &[0, 1, 2],
        fixed: &[],
        ..SPEC
    };
    for angle in [0f64, 0.7] {
        let (s, c) = angle.sin_cos();
        let delta = |[x, y, _]: [f32; 3]| {
            [
                0.01 + (c - 1.) * x as f64 - s * y as f64,
                -0.05 + s * x as f64 + (c - 1.) * y as f64,
                0.1,
            ]
        };
        let sol = solver.solve(&m, rigid, &P.map(delta)[..3], 2).unwrap();
        assert_eq!(sol.edits.len(), 5);
        assert_eq!(sol.iterations, 1);
        assert!(sol.residual_m < 1e-12);
        for (r, p) in sol.edits {
            let q = P[r as usize];
            for k in 0..3 {
                assert!((p[k] as f64 - q[k] as f64 - delta(q)[k]).abs() < 1e-7);
            }
        }
    }
    for fixed in [&[][..], &[0]] {
        assert!(matches!(
            solver.solve(&m, Constraints { fixed, ..SPEC }, &D, 128),
            Err(Error::Underconstrained(_))
        ));
    }
    let mut collinear = P;
    collinear[4] = [0.5, 0.5, 0.];
    let line = Constraints {
        controls: &[0, 3],
        fixed: &[4],
        ..SPEC
    };
    assert!(matches!(
        solver.solve(&mesh(&collinear, &F), line, &D, 128),
        Err(Error::Underconstrained(_))
    ));
}

#[test]
fn drag_cache_equals_cold_and_failed_retry_preserves_last_good() {
    let m = mesh(&P, &F);
    let mut solver = Solver::default();
    let mut iterations = 0;
    let mut residual = 0f64;
    for i in 1..=32 {
        let delta = [[0.0005 * i as f64, 0., 0.]];
        let cold = Solver::default().solve(&m, SPEC, &delta, 128).unwrap();
        let mut warm = solver.solve(&m, SPEC, &delta, 128).unwrap();
        assert_eq!(warm.cache_hit, i > 1);
        warm.cache_hit = false;
        assert_eq!(cold, warm);
        assert!(warm.residual_m <= warm.tolerance_m);
        iterations += warm.iterations;
        residual = residual.max(warm.residual_m);
        for &(row, p) in &warm.edits {
            assert!(![0, 1].contains(&row));
            if row == 3 {
                assert_eq!(p, [(1. + delta[0][0]) as f32, 1., 0.]);
            }
        }
    }
    println!(
        "32 drags vs 32 cold, bit-identical. {:?} iterations={iterations} max_residual_m={residual}",
        solver.stats()
    );
    let before = solver.stats();
    assert_eq!(
        before,
        Stats {
            builds: 1,
            hits: 31,
            invalidations: 0
        }
    );
    let changed = Constraints {
        radius_m: 2.,
        ..SPEC
    };
    let error = solver.solve(&m, changed, &D, 1).unwrap_err();
    println!("one iteration {error:?}");
    assert!(
        matches!(error,Error::NotConverged{iterations:1,residual_m,tolerance_m} if residual_m>tolerance_m)
    );
    assert_eq!(before, solver.stats());
    assert!(solver.solve(&m, SPEC, &D, 128).unwrap().cache_hit);
    assert!(!solver.solve(&m, changed, &D, 128).unwrap().cache_hit);
    assert_eq!(solver.stats().invalidations, 1);
}

#[test]
fn matrix_key_includes_all_live_rows_weights_constraints_topology_and_draft() {
    let m = mesh(&P, &F);
    let mut solver = Solver::default();
    let mut miss = |mesh: &Mesh, spec: Constraints<'_>| {
        let sol = solver.solve(mesh, spec, &D, 128).unwrap();
        assert!(!sol.cache_hit);
        assert_eq!(sol, Solver::default().solve(mesh, spec, &D, 128).unwrap());
        assert!(solver.solve(mesh, spec, &D, 128).unwrap().cache_hit);
    };
    miss(&m, SPEC);
    miss(
        &m,
        Constraints {
            controls: &[2],
            ..SPEC
        },
    );
    miss(&m, SPEC);
    miss(
        &m,
        Constraints {
            fixed: &[0, 2],
            ..SPEC
        },
    );
    miss(&m, SPEC);
    miss(
        &m,
        Constraints {
            radius_m: 3.,
            ..SPEC
        },
    );
    miss(&m, SPEC);
    let mut draft = m.clone();
    draft.set_position(4, [0.5, 0.6, 0.]).unwrap();
    miss(&draft, SPEC);
    let mut reversed = F;
    reversed[0].reverse();
    miss(&mesh(&P, &reversed), SPEC);
    miss(&m, SPEC);
    let mut masked = m.clone();
    masked.delete_face(0).unwrap();
    miss(&masked, SPEC);
    let mut extra = P.to_vec();
    extra.push([4., 0., 0.]);
    let mut more = mesh(&extra, &F);
    miss(&more, SPEC);
    more.delete_vertex(5).unwrap();
    miss(&more, SPEC);
    println!("system substitutions {:?}", solver.stats());
    assert_eq!(
        solver.stats(),
        Stats {
            builds: 13,
            hits: 13,
            invalidations: 12
        }
    );
}

#[test]
fn permutations_signed_zero_and_unrelated_sheets() {
    for mode in [Euclidean, Geodesic] {
        let mut points = P.to_vec();
        points.extend([[0., 0., 0.1], [1., 0., 0.1], [0., 1., 0.1], [0., 1., 0.2]]);
        let mut faces = F.to_vec();
        faces.extend([[5, 6, 7], [2, 3, 8]]);
        let mut m = mesh(&points, &faces);
        m.delete_face(5).unwrap();
        let mut s = Solver::default();
        let spec = Constraints { mode, ..SPEC };
        let first = s.solve(&m, spec, &D, 128).unwrap();
        assert!(first.edits.iter().all(|(r, _)| *r < 5));
        m.set_position(0, [-0., 0., -0.]).unwrap();
        assert!(s.solve(&m, spec, &D, 128).unwrap().cache_hit);
        points.reverse();
        let mut swapped = F.map(|[a, b, c]| [8 - b, 8 - c, 8 - a]);
        swapped.reverse();
        let second = s
            .solve(
                &mesh(&points, &swapped),
                Constraints {
                    controls: &[5],
                    fixed: &[7, 8],
                    ..spec
                },
                &D,
                128,
            )
            .unwrap();
        let undo = second
            .edits
            .into_iter()
            .map(|(r, p)| (8 - r, p))
            .collect::<Vec<_>>();
        assert_eq!(first.edits, undo);
        assert_eq!(first.residual_m, second.residual_m);
    }
}

#[test]
fn nonfinite_degenerate_singular_folds_collisions_and_precision() {
    let mut s = Solver::default();
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut q = P;
        q[2][1] = x as f32;
        assert_eq!(
            s.solve(&mesh(&q, &F), SPEC, &D, 50).unwrap_err().code(),
            "non_finite"
        );
        assert_eq!(
            s.solve(&mesh(&P, &F), SPEC, &[[x, 0., 0.]], 50)
                .unwrap_err()
                .code(),
            "non_finite"
        );
    }
    let tri = [[0, 1, 2]];
    let spec = Constraints {
        mode: Euclidean,
        controls: &[2],
        fixed: &[0, 1],
        ..SPEC
    };
    for y in [0., 1e-10] {
        let mut q = P;
        q[2] = [0.1, y, 0.];
        assert_eq!(
            s.solve(&mesh(&q, &tri), spec, &D, 20),
            Err(Error::InvalidFace(0))
        );
    }
    assert_eq!(
        s.solve(&mesh(&P, &tri), spec, &[[0., -2., 0.]], 20),
        Err(Error::Fold(0))
    );
    let mut points = P[..3].to_vec();
    points.extend([[0., 0., 0.1], [1., 0., 0.1], [0., 1., 0.1]]);
    let two = mesh(&points, &[[0, 1, 2], [3, 4, 5]]);
    assert_eq!(
        s.solve(&two, spec, &[[0., 0., 0.3]], 20),
        Err(Error::Intersection(0))
    );
    assert!(matches!(
        s.solve(
            &two,
            Constraints {
                controls: &[2, 5],
                ..spec
            },
            &D,
            20
        ),
        Err(Error::Underconstrained(_))
    ));
    let far = P.map(|[x, y, z]| [x + 1e6, y, z]);
    assert_eq!(
        s.solve(&mesh(&far, &tri), spec, &D, 20),
        Err(Error::Precision(2))
    );
    assert_eq!(s.stats(), Stats::default());
}

#[test]
fn tilted_surface_proper_rotation_in_three_dimensions() {
    let curved = P.map(|[x, y, _]| [x, y, 0.15 * x * y]);
    let m = mesh(&curved, &F);
    let (s, c) = 0.6f64.sin_cos();
    let delta = |[_, y, z]: [f32; 3]| {
        [
            0.,
            (c - 1.) * y as f64 - s * z as f64,
            s * y as f64 + (c - 1.) * z as f64,
        ]
    };
    let sol = Solver::default()
        .solve(
            &m,
            Constraints {
                controls: &[2, 3],
                ..SPEC
            },
            &[delta(curved[2]), delta(curved[3])],
            2,
        )
        .unwrap();
    assert_eq!(sol.iterations, 1);
    assert_eq!(sol.edits.len(), 3);
    for (row, p) in sol.edits {
        let original = curved[row as usize];
        for i in 0..3 {
            assert!((p[i] as f64 - original[i] as f64 - delta(original)[i]).abs() < 1e-7);
        }
    }
}

#[test]
fn zero_budget_checks_every_displacement_before_rounding() {
    let mesh = mesh(&P, &F);
    let mut solver = Solver::default();
    let spec = Constraints {
        controls: &[2, 3],
        ..SPEC
    };
    let zeros = [[0., -0., 0.], [-0., 0., -0.]];
    assert!(
        solver
            .solve(&mesh, spec, &zeros, 0)
            .unwrap()
            .edits
            .is_empty()
    );
    let stats = solver.stats();
    for x in [1e-160, 1e-162, 1e-200, f64::MIN_POSITIVE, f64::from_bits(1)] {
        for sign in [-1., 1.] {
            for d in [
                [sign * x, 0., -0.],
                [0., sign * x, 0.],
                [0., 0., sign * x],
                [sign * x, -sign * x, sign * x],
            ] {
                let error = solver.solve(&mesh, spec, &[zeros[0], d], 0).unwrap_err();
                assert!(
                    matches!(error, Error::NotConverged { iterations:0, residual_m, tolerance_m }
                    if residual_m >= x && residual_m > tolerance_m)
                );
                assert_eq!(solver.stats(), stats);
            }
        }
    }
}

#[test]
fn identical_mesh_instances_have_independent_cache_keys() {
    let (a, b) = (mesh(&P, &F), mesh(&P, &F));
    let mut solver = Solver::default();
    for (i, m) in [&a, &b, &a].into_iter().enumerate() {
        assert!(!solver.solve(m, SPEC, &D, 128).unwrap().cache_hit);
        let stats = solver.stats();
        assert_eq!(
            (stats.builds, stats.hits, stats.invalidations),
            (i as u64 + 1, 0, i as u64)
        );
    }
    assert!(solver.solve(&a, SPEC, &[[0.; 3]], 0).unwrap().cache_hit);
}

#[test]
fn geodesic_seam_rotations_and_convergence_match_isolated_sides() {
    let vertices = [
        [0., 0., 0.],
        [1., 0., 0.],
        [2., 0., 0.],
        [0., 1., 0.],
        [1., 1., 0.],
        [2., 1., 0.],
    ];
    let mut m = mesh(&vertices, &[[0, 1, 3], [1, 4, 3], [1, 2, 4], [2, 5, 4]]);
    let mut solver = Solver::default();
    let spec = Constraints {
        mode: Geodesic,
        radius_m: 3.,
        controls: &[0, 5],
        fixed: &[],
    };
    let anchored = Constraints {
        fixed: &[1],
        ..spec
    };
    let open = solver
        .solve(&m, anchored, &[[0., 0.01, 0.], [0.; 3]], 512)
        .unwrap();
    assert!(open.edits.iter().any(|&(r, _)| r == 2));
    m.mark_seam(3).unwrap();
    let locked = solver
        .solve(&m, anchored, &[[0., 0.01, 0.], [0.; 3]], 512)
        .unwrap();
    assert!(!locked.cache_hit && locked.edits.iter().all(|&(r, _)| r == 0 || r == 3));
    for (i, [left, right]) in [[0.01, 0.], [0., -0.01], [0.01, -0.002], [0.0001, 0.02]]
        .into_iter()
        .enumerate()
    {
        let deltas = [[0., left, 0.], [0., right, 0.]];
        let together = solver.solve(&m, spec, &deltas, 512).unwrap();
        assert_eq!(together.cache_hit, i != 0);
        assert_eq!(together.free, 2);
        let mut expected = Vec::new();
        let mut iterations = 0;
        let mut residual = 0f64;
        for (row, d) in [0, 5].into_iter().zip(deltas) {
            let single = Solver::default()
                .solve(
                    &m,
                    Constraints {
                        controls: &[row],
                        ..spec
                    },
                    &[d],
                    512,
                )
                .unwrap();
            assert_eq!(single.edits.len(), if d[1] == 0. { 0 } else { 2 });
            iterations = iterations.max(single.iterations);
            residual = residual.max(single.residual_m);
            expected.extend(single.edits);
        }
        let mut actual = together.edits;
        for edits in [&mut actual, &mut expected] {
            edits.sort_by_key(|e| e.0);
        }
        assert_eq!(actual, expected);
        assert!(actual.iter().all(|&(r, _)| r != 1 && r != 4));
        assert_eq!(
            (together.iterations, together.residual_m),
            (iterations, residual)
        );
        println!(
            "mark_seam left={left} right={right} isolated=joint {actual:?} {:?}",
            solver.stats()
        );
    }
}
