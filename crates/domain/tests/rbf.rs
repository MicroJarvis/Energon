//! N3 black-box interpolation, derivative and full-size local deformation checks.
use energon_core::Column;
use energon_domain::{
    GaussianColumns, Gaussians, Mesh, MeshColumns,
    rbf::{CompactRbf, Control, Error, Evaluation, MAX_CONTROLS},
    weight_field::{Constraints, Mode, Point, WeightField},
};
use std::{array::from_fn, time::Instant};

fn mesh(points: &[[f32; 3]], faces: &[[u32; 3]]) -> Mesh {
    Mesh::new(MeshColumns {
        positions: from_fn(|i| {
            Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>())
        }),
        corner_vertices: Column::from_slice(faces.as_flattened()),
        ..Default::default()
    })
    .unwrap()
}

fn control(centre: Point, delta: Point) -> Control {
    Control { centre, delta }
}

fn bits(v: Evaluation) -> [[u64; 3]; 4] {
    let [a, b, c] = v.jacobian;
    [v.displacement, a, b, c].map(|p| p.map(f64::to_bits))
}

fn zero(v: Evaluation) {
    assert_eq!(bits(v), [[0; 3]; 4]);
}

const DELTA: Point = [0.01, -0.02, 0.03];

#[test]
fn centre_boundary_outside_and_extreme_scales() {
    for r in [1e-200, 1., f32::MAX as f64, 1e200, f64::MAX] {
        let field = CompactRbf::fit(r, &[control([0.; 3], DELTA)]).unwrap();
        let at = |x| field.evaluate([x, 0., 0.]).unwrap();
        assert_eq!(at(0.).displacement, DELTA);
        assert_eq!(bits(at(0.))[1..], [[0; 3]; 3]);
        let half = at(r * 0.5);
        for (i, d) in DELTA.into_iter().enumerate() {
            assert_eq!(half.displacement[i], d * 0.1875);
            assert!((half.jacobian[i][0] * r + 1.25 * d).abs() < 1e-14);
        }
        let inside = at(r.next_down());
        assert!(inside.displacement[0] > 0. && inside.displacement[0] < 1e-60);
        assert!((inside.jacobian[0][0] * r).abs() < 1e-44);
        zero(at(r));
        zero(at(-r));
        if r < f64::MAX {
            zero(at(r.next_up()));
        }
        zero(field.evaluate([0.8 * r, 0.8 * r, 0.]).unwrap());
    }
    for r in 1..=100 {
        let radius = f64::from(r);
        let f = CompactRbf::fit(radius, &[control([0.; 3], DELTA)]).unwrap();
        for x in 0..r {
            for y in 0..r {
                if x * x + y * y == r * r {
                    zero(f.evaluate([x as f64, y as f64, 0.]).unwrap());
                }
            }
        }
    }
    let f = CompactRbf::fit(1e-200, &[control([-f64::MAX; 3], DELTA)]).unwrap();
    zero(f.evaluate([f64::MAX; 3]).unwrap());
    assert_eq!(f.evaluate([-f64::MAX; 3]).unwrap().displacement, DELTA);
}

#[test]
fn duplicate_policy_bad_inputs_and_unstable_systems() {
    let c = control([0.; 3], [0., 0., 1.]);
    let d = control([-0.; 3], [-0., 0., 1.]);
    let fit = |v: &[Control]| CompactRbf::fit(1., v);
    let f = fit(&[d, c, d]).unwrap();
    assert_eq!(f.control_count(), 1);
    assert_eq!(
        bits(f.evaluate([-0.; 3]).unwrap())[0],
        [0, 0, 1f64.to_bits()]
    );
    let other = control([-0., 0., 0.], [0., 1e-300, 1.]);
    for input in [[other, d, c], [c, d, other]] {
        assert_eq!(fit(&input).err(), Some(Error::Conflict([0.; 3])));
    }
    assert_eq!(fit(&[]).err(), Some(Error::Empty));
    assert_eq!(fit(&[c; MAX_CONTROLS + 1]).err(), Some(Error::TooMany));
    for r in [
        0.,
        -0.,
        -1.,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        f64::from_bits(1),
    ] {
        assert_eq!(CompactRbf::fit(r, &[c]).err(), Some(Error::InvalidRadius));
    }
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            fit(&[control([bad; 3], DELTA)]).err(),
            Some(Error::NonFinite)
        );
        assert_eq!(
            fit(&[control([0.; 3], [bad; 3])]).err(),
            Some(Error::NonFinite)
        );
        assert_eq!(f.evaluate([bad; 3]), Err(Error::NonFinite));
    }
    for distance in [1e-300, 1e-9, 1e-6] {
        assert_eq!(
            fit(&[c, control([distance, 0., 0.], DELTA)]).err(),
            Some(Error::IllConditioned)
        );
    }
    assert_eq!(
        fit(&[
            control([0.; 3], [f64::MAX, 0., 0.]),
            control([0.2, 0., 0.], [-f64::MAX, 0., 0.])
        ])
        .err(),
        Some(Error::NonFinite)
    );
    // This positive pivot (~1.058e-10) passes the factorization test.
    // Cancellation in the fitted values must still fail the residual gate.
    let unstable = [
        control([0.; 3], [0.3, 0., 0.]),
        control([2.3e-6, 0., 0.], [-0.1, 0., 0.]),
    ];
    assert_eq!(fit(&unstable).err(), Some(Error::IllConditioned));
    let tiny = CompactRbf::fit(1e-200, &[control([0.; 3], [1e200, 0., 0.])]).unwrap();
    assert_eq!(tiny.evaluate([5e-201, 0., 0.]), Err(Error::NonFinite));
    assert_eq!(f.evaluate(c.centre).unwrap().displacement, c.delta);
}

#[test]
fn grid_matches_canonical_full_scan_even_across_boundaries() {
    let mut controls = (-6..=6)
        .flat_map(|i| {
            (-2..=2).map(move |j| {
                let x = f64::from(i) * 0.7;
                let y = f64::from(j) * 0.9;
                control([x, y, x * y / 5.], [x.sin(), y.cos(), x * y])
            })
        })
        .collect::<Vec<_>>();
    let radius = 1.3;
    let grid = CompactRbf::fit(radius, &controls).unwrap();
    controls.reverse();
    let reverse = CompactRbf::fit(radius, &controls).unwrap();
    // A disjoint zero constraint beyond the integer grid forces full scans
    // without changing the original lower triangular factor or its order.
    controls.push(control([1e100, 0., 0.], [0.; 3]));
    let full = CompactRbf::fit(radius, &controls).unwrap();
    let mut n = 0;
    for i in -80..=80 {
        let x = i as f64 * radius / 16.;
        for j in -20..=20 {
            for x in [x.next_down(), x, x.next_up()] {
                let p = [x, j as f64 * radius / 8., x.sin()];
                let expected = bits(full.evaluate(p).unwrap());
                assert_eq!(bits(grid.evaluate(p).unwrap()), expected);
                assert_eq!(bits(reverse.evaluate(p).unwrap()), expected);
                n += 1;
            }
        }
    }
    assert!(grid.max_residual_m() < 1e-13);
    println!(
        "N3 grid queries={n} mismatches=0 max_residual_m={:e}",
        grid.max_residual_m()
    );
}

fn finite_difference(x: Point, eval: impl Fn(Point) -> Evaluation) -> f64 {
    let h = 1e-6;
    let v = eval(x);
    let mut worst = 0f64;
    for b in 0..3 {
        let offset = |dx| {
            let mut p = x;
            p[b] += dx;
            eval(p).displacement
        };
        let upper = offset(h);
        let lower = offset(-h);
        for a in 0..3 {
            let numeric = (upper[a] - lower[a]) / (2. * h);
            worst = worst.max((numeric - v.jacobian[a][b]).abs());
        }
    }
    worst
}

#[test]
fn all_nine_derivatives_raw_overlap_and_weight_product() {
    let m = mesh(
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [1., 1., 0.]],
        &[[0, 1, 2], [1, 3, 2]],
    );
    let controls = [
        control([0.; 3], DELTA),
        control([1., 0., 0.], [-0.03, 0.02, 0.01]),
    ];
    for n in 1..=2 {
        let f = CompactRbf::fit(1.5, &controls[..n]).unwrap();
        assert!(f.max_residual_m() < 1e-15);
        for c in &controls[..n] {
            let v = f.evaluate(c.centre).unwrap();
            for (x, d) in v.displacement.into_iter().zip(c.delta) {
                assert!((x - d).abs() < 1e-15);
            }
        }
        for mode in [Mode::Euclidean, Mode::Geodesic] {
            let w = WeightField::mesh(
                &m,
                Constraints {
                    mode,
                    radius_m: 1.5,
                    controls: &[0, 1][..n],
                    fixed: &[3],
                },
            )
            .unwrap();
            let mut raw = 0f64;
            let mut product = 0f64;
            let mut negative = 0f64;
            let mut points = vec![
                [0.; 3],
                [1., 0., 0.],
                [-1.5, 0., 0.],
                [-1.5 + 1e-7, 0., 0.],
                [-1.5 - 1e-7, 0., 0.],
            ];
            points.extend((1..=512).map(|i| {
                let t = i as f64 / 513.;
                [0.2 + t * 0.6, 0.1 + t * 0.3, (t * 9.).cos() * 0.2]
            }));
            for &x in &points {
                raw = raw.max(finite_difference(x, |p| f.evaluate(p).unwrap()));
                let weighted = |p| f.evaluate_weighted(p, &w, Some(2)).unwrap();
                product = product.max(finite_difference(x, weighted));
                let wrong =
                    w.evaluate(x, Some(2)).unwrap().weight * f.evaluate(x).unwrap().jacobian[0][0];
                negative = negative.max((wrong - weighted(x).jacobian[0][0]).abs());
            }
            zero(f.evaluate_weighted([1., 1., 0.], &w, Some(3)).unwrap());
            zero(f.evaluate_weighted([10.; 3], &w, Some(2)).unwrap());
            println!(
                "N3 mode={mode:?} controls={n} components={} max_abs_raw={raw:e} max_abs_weighted={product:e} missing_term={negative:e}",
                points.len() * 9
            );
            assert!(raw < 1e-8 && product < 1e-8 && negative > 1e-5);
        }
    }
}

#[test]
fn row_face_corner_and_control_permutations_are_bit_identical() {
    let points = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [1., 1., 0.]];
    let faces = [[0, 1, 2], [1, 3, 2]];
    let evaluate = |reverse: bool, mode| {
        let row = |i| if reverse { 3 - i } else { i };
        let mut p = points;
        let mut t = faces;
        let mut ids = [row(0), row(1)];
        if reverse {
            p.reverse();
            t.reverse();
            for f in &mut t {
                *f = f.map(row);
                f.rotate_left(1);
            }
            ids.reverse();
        }
        let m = mesh(&p, &t);
        let w = WeightField::mesh(
            &m,
            Constraints {
                mode,
                radius_m: 2.,
                controls: &ids,
                fixed: &[row(3)],
            },
        )
        .unwrap();
        let f = CompactRbf::fit(
            2.,
            &ids.map(|i| {
                control(
                    w.position(i).unwrap(),
                    if i == row(0) { DELTA } else { [0.05; 3] },
                )
            }),
        )
        .unwrap();
        [0, 1, 2, 3].map(|i| {
            bits(
                f.evaluate_weighted(w.position(row(i)).unwrap(), &w, Some(row(i)))
                    .unwrap(),
            )
        })
    };
    for mode in [Mode::Euclidean, Mode::Geodesic] {
        assert_eq!(evaluate(false, mode), evaluate(true, mode));
    }
}

#[test]
#[ignore = "full-size synthetic local field and position storage, no rendering"]
fn m04_x01_control_and_base() {
    for (case, nx, ny, centres) in [("M04", 300, 250, 0), ("X01", 400, 250, 1_000_000)] {
        let points = (0..=ny)
            .flat_map(|j| {
                (0..=nx).map(move |i| [0.4 * i as f32 / nx as f32, 0.5 * j as f32 / ny as f32, 0.])
            })
            .collect::<Vec<_>>();
        let width = nx + 1;
        let faces = (0..ny)
            .flat_map(|j| {
                (0..nx).flat_map(move |i| {
                    let a = j * width + i;
                    [[a, a + 1, a + width], [a + 1, a + 1 + width, a + width]]
                })
            })
            .collect::<Vec<_>>();
        let m = mesh(&points, &faces);
        let ids = (0..=10)
            .map(|i| ny * width + i * nx / 10)
            .collect::<Vec<_>>();
        let base = (0..width).collect::<Vec<_>>();
        let start = Instant::now();
        let w = WeightField::mesh(
            &m,
            Constraints {
                mode: Mode::Geodesic,
                radius_m: 0.6,
                controls: &ids,
                fixed: &base,
            },
        )
        .unwrap();
        let targets = ids
            .iter()
            .map(|&i| control(w.position(i).unwrap(), [0.01, 0., 0.]))
            .collect::<Vec<_>>();
        let f = CompactRbf::fit(0.6, &targets).unwrap();
        let mut max_error = 0f64;
        let mut drift = 0f64;
        let mut moved = 0;
        let mut samples = Vec::new();
        let mut check = |row: u32, x: Point, s: Evaluation| {
            let after = (x[0] + s.displacement[0]) as f32;
            let dx = f64::from(after) - x[0];
            if row < width {
                zero(s);
                drift = drift.max(dx.abs() * 1000.);
            } else if ids.contains(&row) {
                max_error = max_error.max((dx - 0.01).abs() * 1000.);
            }
            moved += usize::from(dx != 0.);
        };
        for row in w.rows().iter().unwrap() {
            let p = w.position(row).unwrap();
            let v = f.evaluate_weighted(p, &w, Some(row)).unwrap();
            check(row, p, v);
            samples.push(v);
        }
        let mesh_time = start.elapsed();
        if centres != 0 {
            let zero = Column::filled(centres, 0.);
            let gs = Gaussians::new(
                3,
                GaussianColumns {
                    centers: from_fn(|a| {
                        Column::from_slice(
                            &points
                                .iter()
                                .cycle()
                                .take(centres)
                                .map(|p| p[a])
                                .collect::<Vec<_>>(),
                        )
                    }),
                    rotations_wxyz: from_fn(|a| {
                        if a == 0 {
                            Column::filled(centres, 1.)
                        } else {
                            zero.clone()
                        }
                    }),
                    log_scales: from_fn(|_| Column::filled(centres, -5.)),
                    sh_dc: from_fn(|_| zero.clone()),
                    sh_rest: vec![zero.clone(); 45],
                    opacity_logits: zero,
                },
            )
            .unwrap();
            for i in 0..centres {
                let row = i % points.len();
                let x = gs.center(i as u32).unwrap().map(f64::from);
                let s = f
                    .evaluate(x)
                    .unwrap()
                    .weighted(w.center(&gs, i as u32, Some(row as u32)).unwrap())
                    .unwrap();
                assert_eq!(bits(s), bits(samples[row]));
                check(row as u32, x, s);
            }
        }
        println!(
            "N3 {case} vertices={} faces={} SH3_centres={centres} controls={} base={} moved={moved} max_control_error_mm={max_error:e} fixed_drift_mm={drift} proxy_mismatches=0 residual_m={:e} mesh={mesh_time:?} total={:?}",
            points.len(),
            faces.len(),
            ids.len(),
            width,
            f.max_residual_m(),
            start.elapsed()
        );
        assert!(moved > points.len() / 2 && max_error <= 0.2 && drift == 0.);
    }
}

#[test]
fn orientation_preserves_diagonal_tails_and_cancelling_cofactors() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let sign = |jacobian| {
        Evaluation {
            jacobian,
            ..Evaluation::default()
        }
        .orientation()
    };
    let tiny = 2f64.powi(-56);
    for (x, expected) in [(-tiny, Less), (0., Equal), (tiny, Greater)] {
        // A rounded diagonal would turn all three determinants into zero.
        assert_eq!(1. + x, 1.);
        assert_eq!(sign([[x, 1., 0.], [1., 0., 0.], [0.; 3]]), Some(expected));
    }

    // Row 1 of the three R1 regressions and a positive control. Each
    // measured J is exactly a column times [1,2,2], so det(I+J) is
    // 1 + a + 2b + 2c, respectively -2^-56, -2^-10, -2^-48, +2^-56.
    for (column, expected) in [
        (
            [
                -0.7754636228030249,
                -0.08201894998146374,
                -0.030249238617023798,
            ],
            Less,
        ),
        (
            [171876.5283203125, -2355439.3969726563, 2269500.6323242188],
            Less,
        ),
        (
            [-4.4638816994127914, 0.9078494629371008, 0.8240913867692932],
            Less,
        ),
        (
            [
                -0.7754636228030249,
                -0.08201894998146374,
                -81. * 0.00037344739033362697,
            ],
            Greater,
        ),
    ] {
        let rows = column.map(|a| [a, 2. * a, 2. * a]);
        assert_eq!(sign(rows), Some(expected));
        assert_eq!(
            sign([rows[1], rows[2], rows[0]].map(|[a, b, c]| [b, c, a])),
            Some(expected)
        );
    }
}

#[test]
fn orientation_handles_cubic_overflow_underflow_and_mixed_exponents() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let cycle = |x, y, z| {
        Evaluation {
            jacobian: [[-1., x, 0.], [0., -1., y], [z, 0., -1.]],
            ..Evaluation::default()
        }
        .orientation()
    };
    // The determinant is xyz, even if its magnitude cannot fit in f64.
    for x in [1e150, 1e-150, f64::MAX, f64::from_bits(1)] {
        assert_eq!(cycle(x, x, x), Some(Greater));
        assert_eq!(cycle(-x, x, x), Some(Less));
        assert_eq!(cycle(x, x, 0.), Some(Equal));
    }
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(cycle(0., 0., x), None);
    }
    for (x, expected) in [(f64::from_bits(1), Greater), (-f64::from_bits(1), Less)] {
        let j = [[x, 1., 0.], [1., 0., 0.], [0., 0., f64::MAX]];
        assert_eq!(
            Evaluation {
                jacobian: j,
                ..Evaluation::default()
            }
            .orientation(),
            Some(expected)
        );
    }
}

#[test]
fn support_is_closed_outside_at_large_origins_and_mixed_scales() {
    let o = 2f64.powi(100);
    let step = o.next_up() - o;
    let field = CompactRbf::fit(5. * step, &[control([o, o, 0.], DELTA)]).unwrap();
    let x = o + 3. * step;
    let y = o + 4. * step;
    assert_ne!(
        field.evaluate([x.next_down(), y, 0.]).unwrap(),
        Evaluation::default()
    );
    for p in [[x, y, 0.], [x.next_up(), y, 0.], [x, y, f64::from_bits(1)]] {
        zero(field.evaluate(p).unwrap());
    }
}

#[test]
fn control_residuals_are_independent_of_derivative_overflow() {
    let delta = [-4e307, 0., 0.];
    for scale in [1., 2., 4.] {
        let radius = 0.25 * scale;
        let other = [radius / 2., 0., 0.];
        let field =
            CompactRbf::fit(radius, &[control([0.; 3], [0.; 3]), control(other, delta)]).unwrap();
        assert_eq!(field.max_residual_m(), 0.);
        assert_eq!(field.evaluate(other).unwrap().displacement, delta);
        let first = field.evaluate([0.; 3]);
        if scale == 1. {
            assert_eq!(first, Err(Error::NonFinite));
        } else {
            let first = first.unwrap();
            assert_eq!(first.displacement, [0.; 3]);
            assert!(first.jacobian[0][0].is_finite());
            assert_eq!(first.orientation(), Some(std::cmp::Ordering::Less));
        }
    }
}

#[test]
fn distinguish_value_overflow_from_raw_and_weighted_derivatives() {
    // Both controls interpolate, but the overlapping kernels exceed f64
    // at the midpoint. The position identifies the bad displacement.
    let delta = [1.79e308, 0., 0.];
    let f = CompactRbf::fit(
        1.,
        &[control([0.; 3], delta), control([0.5, 0., 0.], delta)],
    )
    .unwrap();
    let mid = [0.25, 0., 0.];
    assert_eq!(f.evaluate(mid), Err(Error::NonFiniteDisplacement(mid)));

    // At r=1/8, K > 1/2. The product derivative 2 K K' can
    // overflow with a finite K' term and a displacement within f32.
    let radius = 1e-300;
    let x = [radius / 8., 0., 0.];
    let m = mesh(&[[0.; 3], [1., 0., 0.], [0., 1., 0.]], &[[0, 1, 2]]);
    let weights = WeightField::mesh(
        &m,
        Constraints {
            mode: Mode::Euclidean,
            radius_m: radius,
            controls: &[0],
            fixed: &[],
        },
    )
    .unwrap();
    for amplitude in [8e7, 2e8] {
        let field = CompactRbf::fit(radius, &[control([0.; 3], [amplitude, 0., 0.])]).unwrap();
        let raw = field.evaluate(x);
        if amplitude == 8e7 {
            let sample = raw.unwrap();
            assert!((sample.displacement[0] as f32).is_finite());
            assert!(sample.jacobian[0][0].is_finite());
            assert_eq!(
                sample.weighted(weights.evaluate(x, None).unwrap()),
                Err(Error::NonFinite)
            );
        } else {
            assert_eq!(raw, Err(Error::NonFinite));
        }
        assert_eq!(
            field.evaluate_weighted(x, &weights, None),
            Err(Error::NonFinite)
        );
    }
}
