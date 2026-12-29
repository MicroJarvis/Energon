//! P1 numerical witnesses. No adapter, transaction or Gaussian attribute writes.
use energon_core::Column;
use energon_domain::{
    GaussianColumns, Gaussians, Mat3, Mesh, MeshColumns,
    deform::{Affine, Differential, Error, Field, LocalField, Orientation, ffd::Lattice},
    rbf::{CompactRbf, Control},
    weight_field::{self, Constraints, Mode, Point, Region, Sample, WeightField},
};
use std::array::from_fn;

const POINTS: [[f32; 3]; 4] = [[0.; 3], [0.25, 0., 0.], [0.5, 0.25, 0.125], [1., 0.5, 0.]];
const FACES: [[u32; 3]; 2] = [[0, 1, 3], [1, 2, 3]];
const MODES: [Mode; 2] = [Mode::Euclidean, Mode::Geodesic];
const HANDLE: Control = Control {
    centre: [0., 0.125, -0.125],
    delta: [0.125, -0.0625, 0.03125],
};

fn positions(points: &[[f32; 3]]) -> [Column<f32>; 3] {
    from_fn(|i| Column::from_slice(&points.iter().map(|p| p[i]).collect::<Vec<_>>()))
}

fn mesh(points: &[[f32; 3]], faces: &[[u32; 3]]) -> Mesh {
    Mesh::new(MeshColumns {
        positions: positions(points),
        corner_vertices: Column::from_slice(faces.as_flattened()),
        ..Default::default()
    })
    .unwrap()
}

fn splats(points: &[[f32; 3]]) -> Gaussians {
    let zero = Column::filled(points.len(), 0.);
    Gaussians::new(
        3,
        GaussianColumns {
            centers: positions(points),
            rotations_wxyz: from_fn(|i| Column::filled(points.len(), f32::from(i == 0))),
            log_scales: from_fn(|_| Column::filled(points.len(), -5.)),
            sh_dc: from_fn(|_| zero.clone()),
            sh_rest: vec![zero.clone(); 45],
            opacity_logits: zero,
        },
    )
    .unwrap()
}

fn spec(mode: Mode) -> Constraints<'static> {
    Constraints {
        mode,
        radius_m: 1.5,
        controls: &[0],
        fixed: &[3],
    }
}

// Single Bezier span, Greville coordinates -1, 0, 1, 2. The spline
// reproduces this multi-affine polynomial exactly, including mixed terms.
fn polynomial([x, y, z]: Point) -> (Point, Mat3) {
    let u = [4. + x * y - 2. * z, -3. + y * z + x, 2. + z * x - y];
    let j = Mat3::from_rows([[y, x, -2.], [1., z, y], [z, -1., x]]);
    (u.map(|v| v / 32.), j.scale(1. / 32.))
}

fn lattice() -> Lattice {
    let offsets = (0..64)
        .map(|n| polynomial([n % 4, n / 4 % 4, n / 16].map(|i| i as f64 - 1.)).0)
        .collect();
    Lattice::new([4; 3], [-1.; 3], [2.; 3], offsets).unwrap()
}

fn radial(x: Point, c: Point) -> (f64, Point) {
    let d: Point = from_fn(|j| x[j] - c[j]);
    let r = d.iter().map(|v| v * v).sum::<f64>().sqrt();
    (r, d.map(|v| v / r))
}

fn kernel(t: f64) -> (f64, f64) {
    assert!((0. ..1.).contains(&t));
    (
        (1. + 4. * t) * (1. - t).powi(4),
        -20. * t * (1. - t).powi(3),
    )
}

// Independent closed-form oracle on chart 2. Control path 0 -> 1 -> x,
// fixed path 3 -> x. Euclidean support is clipped by the fixed anchor.
fn mask(x: Point, mode: Mode) -> (f64, Point) {
    let anchor = POINTS[3].map(f64::from);
    if mode == Mode::Euclidean {
        let (r, g) = radial(x, [0.; 3]);
        let radius = 1.25f64.sqrt();
        let (k, dk) = kernel(r / radius);
        return (k, g.map(|v| v * dk / radius));
    }
    let (r, g) = radial(x, POINTS[1].map(f64::from));
    let d = r + 0.25;
    let (f, h) = radial(x, anchor);
    let (a, da) = kernel(d / 1.5);
    let (b, db) = kernel(d / (d + f));
    (
        a * b,
        from_fn(|j| b * da * g[j] / 1.5 + a * db * (f * g[j] - d * h[j]) / (d + f).powi(2)),
    )
}

fn single_rbf(x: Point) -> (Point, Mat3) {
    let (r, g) = radial(x, HANDLE.centre);
    let (k, dk) = kernel(r / 1.5);
    let j = Mat3::from_rows(HANDLE.delta.map(|a| g.map(|b| a * dk * b / 1.5)));
    (HANDLE.delta.map(|v| k * v), j)
}

// Deliberately broken product rule, only compiled into this test.
fn missing_outer(w: f64, ju: Mat3) -> Mat3 {
    Mat3::from_rows(from_fn(|i| {
        from_fn(|j| Mat3::IDENTITY.at(i, j) + w * ju.at(i, j))
    }))
}

const H: f64 = 1. / 8192.;
const FD_TOL: f64 = 2e-11;
const ANALYTIC_TOL: f64 = 2e-14;

// Five-point fourth-order central differences on positions only.
fn stencil(x: Point, position: impl Fn(Point) -> Point) -> Mat3 {
    Mat3::from_cols(from_fn(|j| {
        let [a, b, c, d] = [-2., -1., 1., 2.].map(|step| {
            let mut q = x;
            q[j] += step * H;
            position(q)
        });
        from_fn(|i| (8. * (c[i] - b[i]) - (d[i] - a[i])) / (12. * H))
    }))
}

#[test]
fn transition_all_nine_partials_and_missing_term() {
    let proxy = mesh(&POINTS, &FACES);
    let cage = lattice();
    let rbf = CompactRbf::fit(1.5, &[HANDLE]).unwrap();
    for mode in MODES {
        let weights = WeightField::mesh(&proxy, spec(mode)).unwrap();
        for (name, field) in [("FFD", Field::Lattice(&cage)), ("RBF", Field::Rbf(&rbf))] {
            let local = LocalField {
                field,
                weights: &weights,
            };
            let mut maxima = [0f64; 4];
            let mut min_bad = f64::INFINITY;
            let mut rejected = 0;
            let mut count = 0;
            for n in 0..(16 * 12 * 10) {
                let (i, j, k) = (n / 120, n / 10 % 12, n % 10);
                let x = [
                    (20 + i * 2) as f64 / 64.,
                    (5 + j) as f64 / 64.,
                    (2 + k) as f64 / 64.,
                ];
                let s = weights.evaluate(x, Some(2)).unwrap();
                assert_eq!(s.region(), Region::Transition);
                let d = local.evaluate(x, Some(2)).unwrap();
                assert_eq!(d.orientation, Orientation::Positive);
                let fd = stencil(x, |q| {
                    // Bypass the P1 API. Only N1, N2 and N3 values enter.
                    let w = weights.evaluate(q, Some(2)).unwrap().weight;
                    let u = if name == "FFD" {
                        cage.eval_and_jacobian(q).unwrap().u
                    } else {
                        rbf.evaluate(q).unwrap().displacement
                    };
                    from_fn(|a| q[a] + w * u[a])
                });
                let (w, g) = mask(x, mode);
                let (u, ju) = if name == "FFD" {
                    polynomial(x)
                } else {
                    single_rbf(x)
                };
                let reference = Mat3::from_rows(from_fn(|a| {
                    assert!((d.v[a] - w * u[a]).abs() < ANALYTIC_TOL);
                    from_fn(|b| Mat3::IDENTITY.at(a, b) + w * ju.at(a, b) + u[a] * g[b])
                }));
                let broken = missing_outer(s.weight, field.evaluate(x).unwrap().ju);
                let errors = |m: Mat3| [fd.max_abs_diff(&m), reference.max_abs_diff(&m)];
                let [e1, e2] = errors(d.f);
                let [b1, b2] = errors(broken);
                assert!(fd.is_finite() && reference.is_finite() && broken.is_finite());
                assert!(
                    e1 < FD_TOL && e2 < ANALYTIC_TOL,
                    "{name} {mode:?} {x:?} {e1:e} {e2:e}"
                );
                if b1 >= FD_TOL && b2 >= ANALYTIC_TOL {
                    rejected += 1;
                }
                for (max, e) in maxima.iter_mut().zip([e1, e2, b1, b2]) {
                    *max = max.max(e);
                }
                min_bad = min_bad.min(b1).min(b2);
                count += 1;
            }
            let [fd, analytic, bad_fd, bad_analytic] = maxima;
            println!(
                "P1 {mode:?} {name} n={count} partials={} h={H} fd_tol={FD_TOL:e} analytic_tol={ANALYTIC_TOL:e} max_fd={fd:e} max_analytic={analytic:e} rejected={rejected} bad_max_fd={bad_fd:e} bad_max_analytic={bad_analytic:e} bad_min={min_bad:e}",
                count * 9
            );
            assert_eq!(count, 1920);
            assert_eq!(rejected, count);
            assert!(min_bad > 1e-6);
        }
    }
}

fn exact_identity(d: Differential) {
    assert_eq!(d, Differential::IDENTITY);
    assert_eq!(d.v.map(f64::to_bits), [0; 3]);
    assert_eq!(
        d.f.cols.map(|col| col.map(f64::to_bits)),
        Mat3::IDENTITY.cols.map(|col| col.map(f64::to_bits))
    );
}

fn rotation() -> Mat3 {
    let (s, c) = 10f64.to_radians().sin_cos();
    Mat3::from_rows([[1., 0., 0.], [0., c, -s], [0., s, c]])
}

#[test]
fn zero_controls_and_rigid_maps_in_all_regions() {
    let proxy = mesh(&POINTS, &FACES);
    let zero = [-0., 0., -0.];
    let cage = Lattice::new([4; 3], [-1.; 3], [2.; 3], vec![zero; 64]).unwrap();
    let rbf = CompactRbf::fit(
        2.,
        &[Control {
            centre: zero,
            delta: zero,
        }],
    )
    .unwrap();
    for mode in MODES {
        let weights = WeightField::mesh(
            &proxy,
            Constraints {
                controls: &[0, 1],
                ..spec(mode)
            },
        )
        .unwrap();
        assert_eq!(weights.sample(1).unwrap().region(), Region::Control);
        assert_eq!(weights.sample(2).unwrap().region(), Region::Transition);
        assert_eq!(weights.sample(3).unwrap().region(), Region::Fixed);
        for field in [
            Field::Affine(Affine::new(Mat3::IDENTITY, zero).unwrap()),
            Field::Lattice(&cage),
            Field::Rbf(&rbf),
        ] {
            let local = LocalField {
                field,
                weights: &weights,
            };
            for row in 0..4 {
                exact_identity(local.sample(row).unwrap());
            }
        }
        let t = [0.0625, -0.25, 0.125];
        let quarter_turn = Mat3::from_rows([[0., -1., 0.], [1., 0., 0.], [0., 0., 1.]]);
        for (r, t) in [(rotation(), zero), (Mat3::IDENTITY, t), (quarter_turn, t)] {
            let local = LocalField {
                field: Field::Affine(Affine::rigid(r, t).unwrap()),
                weights: &weights,
            };
            for row in [0, 1] {
                let x = weights.position(row).unwrap();
                let d = local.sample(row).unwrap();
                assert_eq!(d.f, r);
                assert!(d.f.orthogonality_error() < 1e-15);
                assert!((d.determinant.unwrap() - 1.).abs() < 1e-15);
                assert_eq!(d.orientation, Orientation::Positive);
                let target = r.mul_vec3(x);
                for i in 0..3 {
                    assert!((x[i] + d.v[i] - target[i] - t[i]).abs() < 1e-15);
                }
            }
            exact_identity(local.sample(3).unwrap());
        }
    }
}

fn control() -> Sample {
    Sample {
        weight: 1.,
        gradient: [0.; 3],
        distance: None,
    }
}

#[test]
fn exact_sign_before_rounding_and_extreme_exponents() {
    use Orientation::*;
    let eval = |a, t, w| {
        Field::Affine(Affine::new(a, t).unwrap())
            .weighted([0.; 3], w)
            .unwrap()
    };
    for scale in [f64::MAX, 1e150, 1e-150, f64::from_bits(1)] {
        for (sign, expected) in [(-1., Folded), (0., Singular), (1., Positive)] {
            let a = Mat3::from_diagonal([sign * scale, scale, scale]);
            let d = eval(a, [0.; 3], control());
            assert_eq!(d.f, a);
            assert_eq!(d.orientation, expected);
            assert_eq!(
                d.determinant,
                if scale > 1. && sign != 0. {
                    None
                } else {
                    Some(0.)
                }
            );
        }
    }
    // Two nearly equal products both round to 1, but their difference is negative.
    let e = f64::EPSILON;
    let a = Mat3::from_rows([[1. + e, 1., 0.], [1., 1. - e, 0.], [0., 0., 1.]]);
    assert_eq!(a.determinant(), 0.);
    let d = eval(a, [0.; 3], control());
    assert_eq!(d.orientation, Folded);
    assert_eq!(d.determinant, Some(-e * e));
    // The outer product contributes the only nonzero determinant bit.
    let a = Mat3::from_rows([[1., 2., 0.], [2., 1., 0.], [0., 0., 1.]]);
    let w = Sample {
        weight: 0.5,
        gradient: [1., 0., 0.],
        distance: None,
    };
    for (tail, expected) in [
        (0., Singular),
        (-f64::from_bits(1), Folded),
        (2f64.powi(-56), Positive),
    ] {
        let d = eval(a, [tail, 0., 0.], w);
        assert_eq!(d.f.determinant(), 0.);
        assert_eq!(d.orientation, expected);
        assert_eq!(d.determinant, Some(tail));
    }
}

#[test]
fn outer_product_reverses_naive_positive_sign_for_every_field() {
    // Exact matrix determinant lemma gives 1 + tx + 2ty + 2tz = -2^-10.
    let t = [171876.5283203125, -2355439.3969726563, 2269500.6323242188];
    let w = Sample {
        weight: 0.5,
        gradient: [1., 2., 2.],
        distance: None,
    };
    let cage = Lattice::new([4; 3], [-1.; 3], [1.; 3], vec![t; 64]).unwrap();
    let rbf = CompactRbf::fit(
        1.,
        &[Control {
            centre: [0.; 3],
            delta: t,
        }],
    )
    .unwrap();
    for field in [
        Field::Affine(Affine::new(Mat3::IDENTITY, t).unwrap()),
        Field::Lattice(&cage),
        Field::Rbf(&rbf),
    ] {
        let d = field.weighted([0.; 3], w).unwrap();
        assert!(d.f.determinant() > 0.);
        assert_eq!(d.orientation, Orientation::Folded);
        assert_eq!(d.determinant, Some(-1. / 1024.));
    }
}

#[test]
fn registered_centers_seams_and_permutations() {
    let gs = splats(&POINTS);
    let cage = lattice();
    let rbf = CompactRbf::fit(1.5, &[HANDLE]).unwrap();
    let proxy = mesh(&POINTS, &FACES);
    let permutation = [2, 3, 0, 1];
    let mut reordered = POINTS;
    for (i, p) in POINTS.into_iter().enumerate() {
        reordered[permutation[i] as usize] = p;
    }
    reordered[2][1] = -0.;
    let other = mesh(
        &reordered,
        &FACES.map(|face| face.map(|i| permutation[i as usize])),
    );
    let other_gs = splats(&reordered);
    for mode in MODES {
        let weights = WeightField::mesh(&proxy, spec(mode)).unwrap();
        let reordered = WeightField::mesh(
            &other,
            Constraints {
                controls: &[2],
                fixed: &[1],
                ..spec(mode)
            },
        )
        .unwrap();
        for field in [Field::Lattice(&cage), Field::Rbf(&rbf)] {
            let local = LocalField {
                field,
                weights: &weights,
            };
            let remapped = LocalField {
                field,
                weights: &reordered,
            };
            for (i, row) in permutation.into_iter().enumerate() {
                let d = local.sample(i as u32).unwrap();
                assert_eq!(d, local.center(&gs, i as u32, Some(i as u32)).unwrap());
                assert_eq!(d, remapped.sample(row).unwrap());
                assert_eq!(d, remapped.center(&other_gs, row, Some(row)).unwrap());
            }
            if mode == Mode::Euclidean {
                let own = WeightField::gaussians(&gs, spec(mode)).unwrap();
                let independent = LocalField {
                    field,
                    weights: &own,
                };
                for row in 0..4 {
                    assert_eq!(local.sample(row), independent.sample(row));
                    assert_eq!(local.sample(row), local.center(&gs, row, None));
                }
            } else {
                assert_eq!(
                    local.center(&gs, 0, None),
                    Err(Error::Weight(weight_field::Error::MissingBinding))
                );
                assert!(local.center(&gs, 1, Some(4)).is_err());
            }
        }
    }
    let mut split = proxy;
    split.mark_seam(1).unwrap();
    let weights = WeightField::mesh(
        &split,
        Constraints {
            fixed: &[],
            ..spec(Mode::Geodesic)
        },
    )
    .unwrap();
    for field in [Field::Lattice(&cage), Field::Rbf(&rbf)] {
        let local = LocalField {
            field,
            weights: &weights,
        };
        assert_ne!(local.sample(0).unwrap().v, [0.; 3]);
        for row in 1..4 {
            exact_identity(local.sample(row).unwrap());
            // Same centre as the control, but explicitly on the far side.
            exact_identity(local.center(&gs, 0, Some(row)).unwrap());
        }
    }
}

#[test]
fn center_uses_shifted_coordinates_for_both_factors() {
    let transform = energon_domain::SourceTransform::identity()
        .with_origin_shift([8., 0., 0.])
        .unwrap();
    let proxy = energon_domain::read_mesh_obj_bytes(
        b"v 8 0 0\nv 8.25 0 0\nv 8.5 0.25 0.125\nv 9 0.5 0\nf 1 2 4\nf 2 3 4\n",
        &transform,
    )
    .unwrap();
    let gs = splats(&[[8.5, 0.25, 0.125], [8.5, 0.25, 0.25]]);
    let cage = lattice();
    for mode in MODES {
        let weights = WeightField::mesh(&proxy, spec(mode)).unwrap();
        let local = LocalField {
            field: Field::Lattice(&cage),
            weights: &weights,
        };
        let d = local.sample(2).unwrap();
        assert_ne!(d.v, [0.; 3]);
        assert_eq!(d, local.center(&gs, 0, Some(2)).unwrap());
        let offset = local.center(&gs, 1, Some(2)).unwrap();
        assert_ne!(d, offset);
        assert_eq!(offset, local.evaluate([0.5, 0.25, 0.25], Some(2)).unwrap());
    }
}

#[test]
fn exterior_and_invalid_inputs() {
    let cage = lattice();
    let rbf = CompactRbf::fit(
        1.,
        &[Control {
            centre: [0.; 3],
            ..HANDLE
        }],
    )
    .unwrap();
    let transition = Sample {
        weight: 0.5,
        gradient: [1., 2., 3.],
        distance: None,
    };
    for (field, boundary) in [
        (Field::Lattice(&cage), 2f64.next_up()),
        (Field::Rbf(&rbf), 1.),
    ] {
        for x in [boundary, 3.] {
            exact_identity(field.weighted([x, -0., 0.], transition).unwrap());
        }
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                field.weighted([v, 0., 0.], control()),
                Err(Error::NonFinite)
            );
            assert_eq!(
                field.weighted(
                    [0.; 3],
                    Sample {
                        weight: v,
                        ..transition
                    }
                ),
                Err(Error::NonFinite)
            );
            assert_eq!(
                field.weighted(
                    [0.; 3],
                    Sample {
                        gradient: [v; 3],
                        ..transition
                    }
                ),
                Err(Error::NonFinite)
            );
            assert_eq!(
                Affine::new(Mat3::from_diagonal([v; 3]), [0.; 3]).unwrap_err(),
                Error::NonFinite
            );
            assert_eq!(
                Affine::rigid(Mat3::IDENTITY, [v; 3]).unwrap_err(),
                Error::NonFinite
            );
        }
        for weight in [-0.1, 0., 1., 1.1] {
            assert_eq!(
                field.weighted(
                    [0.; 3],
                    Sample {
                        weight,
                        ..transition
                    }
                ),
                Err(Error::InvalidWeight)
            );
        }
    }
    for r in [
        Mat3::from_diagonal([-1., 1., 1.]),
        Mat3::IDENTITY.scale(1.01),
    ] {
        assert_eq!(
            Affine::rigid(r, [0.; 3]).unwrap_err(),
            Error::InvalidRotation
        );
    }
    let huge = Field::Affine(Affine::new(Mat3::IDENTITY, [f64::MAX; 3]).unwrap());
    assert_eq!(huge.weighted([0.; 3], transition), Err(Error::NonFinite));
    let proxy = mesh(&POINTS, &FACES);
    for mode in MODES {
        let conflict = Constraints {
            fixed: &[0],
            ..spec(mode)
        };
        assert_eq!(
            WeightField::mesh(&proxy, conflict).err(),
            Some(weight_field::Error::Conflict(0))
        );
    }
    assert!(
        CompactRbf::fit(
            1.,
            &[
                HANDLE,
                Control {
                    delta: [0.; 3],
                    ..HANDLE
                }
            ]
        )
        .is_err()
    );
    assert!(Lattice::new([4; 3], [0.; 3], [1.; 3], vec![[0.; 3]; 63]).is_err());
}

#[test]
#[ignore = "X01 synthetic 200k proxy faces and one million registered SH3 centres"]
fn x01_full_gradient_on_bound_centers() {
    const WIDTH: u32 = 401;
    const TOP: u32 = 250 * WIDTH;
    let points: Vec<_> = (0..TOP + WIDTH)
        .map(|v| [(v % WIDTH) as f32 / 1000., (v / WIDTH) as f32 / 500., 0.])
        .collect();
    let faces: Vec<_> = (0..TOP)
        .filter(|v| v % WIDTH != WIDTH - 1)
        .flat_map(|v| [[v, v + 1, v + WIDTH], [v + 1, v + 1 + WIDTH, v + WIDTH]])
        .collect();
    assert_eq!(faces.len(), 200_000);
    let proxy = mesh(&points, &faces);
    let controls: Vec<_> = (TOP..TOP + WIDTH).collect();
    let fixed: Vec<_> = (0..WIDTH).collect();
    let weights = WeightField::mesh(
        &proxy,
        Constraints {
            mode: Mode::Geodesic,
            radius_m: 0.75,
            controls: &controls,
            fixed: &fixed,
        },
    )
    .unwrap();
    let r = rotation();
    let local = LocalField {
        field: Field::Affine(Affine::rigid(r, [0.; 3]).unwrap()),
        weights: &weights,
    };
    let mut samples = Vec::with_capacity(points.len());
    let mut min_det = f64::INFINITY;
    for v in 0..TOP + WIDTH {
        let d = local.sample(v).unwrap();
        let p = points[v as usize].map(f64::from);
        assert_eq!(d.orientation, Orientation::Positive);
        min_det = min_det.min(d.determinant.unwrap());
        if v < WIDTH {
            exact_identity(d);
        } else if v >= TOP {
            assert_eq!(d.f, r);
            assert!((d.v[2].atan2(p[1] + d.v[1]).to_degrees() - 10.).abs() < 1e-12);
        } else {
            assert_eq!(weights.sample(v).unwrap().region(), Region::Transition);
            assert!(d.v[2] > 0.);
        }
        samples.push(d);
    }
    let n = 1_000_000;
    let gs = splats(&points.iter().copied().cycle().take(n).collect::<Vec<_>>());
    for row in 0..n {
        let v = row % points.len();
        let d = local.center(&gs, row as u32, Some(v as u32)).unwrap();
        assert_eq!(d, samples[v]);
    }
    println!(
        "P1 X01 geodesic faces={} vertices={} controls={} fixed={} sh={} centers={n} mismatches=0 min_det={min_det:e}",
        faces.len(),
        points.len(),
        controls.len(),
        fixed.len(),
        gs.sh_degree()
    );
}

#[path = "deformation/registered.rs"]
mod registered;

#[path = "deformation/fronts.rs"]
mod fronts;

#[path = "deformation/cancellation.rs"]
mod cancellation;
