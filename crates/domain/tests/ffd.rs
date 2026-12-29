//! Numerical witnesses for the displacement (not x+u) and all nine partials.
use energon_core::Column;
use energon_domain::{
    Mat3, Mesh, MeshColumns,
    deform::ffd::{Error, Lattice, Sample},
    weight_field::{Constraints, Mode, Point, WeightField},
};
use std::array::from_fn;

const LO: Point = [-1., -2., 0.25];
const HI: Point = [2., 2., 1.25];
const SHAPE: [usize; 3] = [6, 7, 5];
const FD_MAX: f64 = 1e-8;

fn grid(n: [usize; 3], f: impl Fn(Point) -> Point) -> Lattice {
    let mut offsets = vec![];
    for z in 0..n[2] {
        for y in 0..n[1] {
            for x in 0..n[0] {
                offsets.push(f(from_fn(|i| {
                    let s = n[i] - 3;
                    let j = [x, y, z][i];
                    let a = (j..j + 3)
                        .map(|k| k.saturating_sub(2).min(s))
                        .sum::<usize>();
                    LO[i] + (HI[i] - LO[i]) * a as f64 / (3 * s) as f64
                })));
            }
        }
    }
    Lattice::new(n, LO, HI, offsets).unwrap()
}

fn probes() -> Vec<Point> {
    let mut points = vec![];
    for x in [LO[0], -0.17, 0., 1., HI[0]] {
        for y in [LO[1], -1., 0., 0.39, 1., HI[1]] {
            for z in [LO[2], 0.68, 0.75, HI[2]] {
                points.push([x, y, z]);
            }
        }
    }
    points
}

fn assert_zero(s: Sample) {
    assert_eq!(s.u.map(f64::to_bits), [0; 3]);
    assert_eq!(s.ju.cols.map(|c| c.map(f64::to_bits)), [[0; 3]; 3]);
}

#[test]
fn exact_constants_boundaries_exterior_and_origin() {
    for n in [[4; 3], SHAPE, [4, 17, 9]] {
        let zero = grid(n, |_| [-0., 0., -0.]);
        let delta = [0.1, -0.3, 0.009];
        let uniform = grid(n, |_| delta);
        for p in probes() {
            assert_zero(zero.eval_and_jacobian(p).unwrap());
            let s = uniform.eval_and_jacobian(p).unwrap();
            assert_eq!(s.u, delta);
            assert_zero(Sample { u: [0.; 3], ..s });
            for i in 0..3 {
                for x in [LO[i].next_down(), HI[i].next_up()] {
                    let mut q = p;
                    q[i] = x;
                    assert_zero(uniform.eval_and_jacobian(q).unwrap());
                }
            }
        }
    }
    let q = [0.00001, -0.35, 0.456];
    let origin = [1e12, -1e12, 4.];
    let shift = |p: Point| from_fn(|i| p[i] + origin[i]);
    let offsets = (0..64).map(|i| [i as f64, 2., -0.]).collect::<Vec<_>>();
    let local = Lattice::new([4; 3], LO, HI, offsets.clone()).unwrap();
    let world = Lattice::new([4; 3], shift(LO), shift(HI), offsets).unwrap();
    assert_eq!(world.eval_local(q, origin), local.eval_and_jacobian(q));
    assert_eq!(
        local.eval_and_jacobian([-0., 0., 1.]),
        local.eval_and_jacobian([0., -0., 1.])
    );
}

#[test]
fn greville_reproduces_rigid_linear_and_affine_at_all_codimensions() {
    let linear = Mat3::from_rows([[0.12, 0.1, -0.7], [0.5, -0.3, 0.1], [0.04, -0.2, 0.23]]);
    // 90-degree z rotation minus identity.
    let rigid = Mat3::from_rows([[-1., -1., 0.], [1., -1., 0.], [0.; 3]]);
    for (label, a, b) in [
        ("rigid", rigid, [0.1, 0.2, -0.4]),
        ("linear", linear, [0.; 3]),
        ("affine", linear, [0.1, -0.42, 0.35]),
    ] {
        let u = |p| from_fn(|i| a.mul_vec3(p)[i] + b[i]);
        let mut worst = [0f64; 2];
        for shape in [[4; 3], SHAPE, [9, 6, 8]] {
            let field = grid(shape, u);
            for p in probes() {
                let s = field.eval_and_jacobian(p).unwrap();
                for i in 0..3 {
                    worst[0] = worst[0].max((s.u[i] - u(p)[i]).abs());
                    for j in 0..3 {
                        worst[1] = worst[1].max((s.ju.at(i, j) - a.at(i, j)).abs());
                    }
                }
            }
        }
        println!(
            "FFD {label} max_abs_u={:e} max_abs_Ju={:e}",
            worst[0], worst[1]
        );
        assert!(worst[0] < 1e-13 && worst[1] < 1e-13);
    }
}

// Only displacement samples enter the stencil. At a clamped end use the
// degree-four inward formula: the exterior zero extension may be discontinuous.
fn difference(u: impl Fn(Point) -> Point, p: Point, axis: usize, h: f64) -> Point {
    let at = |d: f64| {
        let mut q = p;
        q[axis] += d * h;
        u(q)
    };
    if p[axis] == LO[axis] || p[axis] == HI[axis] {
        let d = if p[axis] == LO[axis] { 1. } else { -1. };
        let [a, b, c, e, f] = [0., d, 2. * d, 3. * d, 4. * d].map(at);
        from_fn(|i| {
            d * (-25. * a[i] + 48. * b[i] - 36. * c[i] + 16. * e[i] - 3. * f[i]) / (12. * h)
        })
    } else {
        let [a, b, c, d] = [-2., -1., 1., 2.].map(at);
        from_fn(|i| (a[i] - 8. * b[i] + 8. * c[i] - d[i]) / (12. * h))
    }
}

fn check_fd(p: Point, h: f64, sample: impl Fn(Point) -> Sample) -> f64 {
    let ju = sample(p).ju;
    let mut worst = 0f64;
    for j in 0..3 {
        let fd = difference(|q| sample(q).u, p, j, h);
        for (i, &value) in fd.iter().enumerate() {
            let error = (value - ju.at(i, j)).abs();
            assert!(error < FD_MAX, "{p:?} row={i} col={j} error={error:e}");
            worst = worst.max(error);
        }
    }
    worst
}

#[test]
fn all_partials_across_spans_and_inward_at_faces_edges_corners() {
    let offsets = (0..SHAPE.iter().product::<usize>())
        .map(|r| {
            let t = r as f64;
            [
                (t * 7.1).sin(),
                (t * t + 0.4).cos(),
                if r % 2 == 0 { 1.3 } else { -1.1 },
            ]
        })
        .collect();
    let f = Lattice::new(SHAPE, LO, HI, offsets).unwrap();
    let mut stats = [(0, 0f64); 6];
    let mut check = |category: usize, p, h| {
        let e = check_fd(p, h, |q| f.eval_and_jacobian(q).unwrap());
        stats[category].0 += 9;
        stats[category].1 = stats[category].1.max(e);
    };
    for p in probes() {
        let boundary = (0..3).filter(|&i| p[i] == LO[i] || p[i] == HI[i]).count();
        let knot = [0., 1.].contains(&p[0]) || p[1].fract() == 0. || p[2] == 0.75;
        check(
            if boundary == 0 && knot { 4 } else { boundary },
            p,
            2f64.powi(-12),
        );
    }
    for r in 0..512 {
        let p = from_fn(|j| {
            LO[j] + (HI[j] - LO[j]) * (((r * [71, 137, 211][j]) % 512) as f64 + 0.5) / 512.
        });
        check(0, p, 2f64.powi(-14));
    }
    // A simple interior knot is C². Off-centre stencils straddling it
    // retain only O(h²) accuracy, so use a shorter physical step.
    let h = 2f64.powi(-19);
    for axis in 0..3 {
        for k in -7..=7 {
            let mut p = [0.3, 0.42, 0.64];
            p[axis] = [1., -1., 0.75][axis] + k as f64 * h / 4.;
            check(5, p, h);
        }
    }
    for (label, (n, max)) in ["regular", "face", "edge", "corner", "knot", "cross"]
        .into_iter()
        .zip(stats)
    {
        println!("FFD {label} partials={n} max_abs_Ju={max:e} limit={FD_MAX:e}");
        assert!(n > 0);
    }
}

#[test]
fn tensor_indexing_and_axis_permutation() {
    let mut net = vec![[0.; 3]; 64];
    net[1 + 4 * 2 + 16 * 3] = [1., -1., 0.4];
    let f = Lattice::new([4; 3], [0.; 3], [1.; 3], net).unwrap();
    let p = [0.25, 0.51, 0.63];
    let [x, y, z] = p;
    let expected = 3. * x * (1. - x) * (1. - x) * 3. * y * y * (1. - y) * z * z * z;
    assert!((f.eval_and_jacobian(p).unwrap().u[0] - expected).abs() < 1e-15);
    let [nx, ny, nz] = SHAPE;
    let mut a = vec![[0.; 3]; nx * ny * nz];
    let mut b = a.clone();
    let rot = |[x, y, z]: Point| [y, z, x];
    for (i, entry) in a.iter_mut().enumerate() {
        let [x, y, z] = [i % nx, i / nx % ny, i / nx / ny];
        *entry = [(i as f64).cos(), x as f64 * y as f64, z as f64 - 1.5];
        b[y + ny * (z + nz * x)] = rot(*entry);
    }
    let f = Lattice::new(SHAPE, LO, HI, a).unwrap();
    let g = Lattice::new([ny, nz, nx], rot(LO), rot(HI), b).unwrap();
    for p in probes() {
        let a = f.eval_and_jacobian(p).unwrap();
        let b = g.eval_and_jacobian(rot(p)).unwrap();
        for i in 0..3 {
            assert!((rot(a.u)[i] - b.u[i]).abs() < 1e-13);
            for j in 0..3 {
                assert!((a.ju.at((i + 1) % 3, (j + 1) % 3) - b.ju.at(i, j)).abs() < 1e-13);
            }
        }
    }
}

#[test]
fn invalid_data_and_numerical_overflow_are_errors() {
    let offsets = vec![[0.; 3]; 64];
    for n in [[0, 4, 4], [4, 3, 4], [4, 4, usize::MAX]] {
        assert_eq!(
            Lattice::new(n, LO, HI, offsets.clone()),
            Err(Error::Resolution)
        );
    }
    assert_eq!(
        Lattice::new([4; 3], LO, HI, vec![]),
        Err(Error::ControlCount)
    );
    for (lo, hi) in [
        (LO, LO),
        (HI, LO),
        ([-f64::MAX; 3], [f64::MAX; 3]),
        ([0.; 3], [f64::from_bits(1); 3]),
    ] {
        assert_eq!(
            Lattice::new([4; 3], lo, hi, offsets.clone()),
            Err(Error::Bounds)
        );
    }
    let good = grid([4; 3], |_| [0.; 3]);
    for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let p = [0., 0., v];
        assert_eq!(
            Lattice::new([4; 3], p, HI, offsets.clone()),
            Err(Error::NonFinite)
        );
        assert_eq!(
            Lattice::new([4; 3], LO, HI, vec![p; 64]),
            Err(Error::NonFinite)
        );
        assert_eq!(good.eval_and_jacobian(p), Err(Error::NonFinite));
        assert_eq!(good.eval_local(LO, p), Err(Error::NonFinite));
    }
    let mut net = offsets;
    net[0] = [f64::MAX; 3];
    net[1] = [-f64::MAX; 3];
    let f = Lattice::new([4; 3], LO, HI, net).unwrap();
    assert_eq!(f.eval_and_jacobian(LO), Err(Error::NonFinite));
    assert_zero(f.eval_and_jacobian(HI).unwrap());
}

#[test]
fn n1_transition_includes_weight_gradient_and_fixed_is_exact() {
    let m = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[0., 0.5, 1.]),
            Column::from_slice(&[0., 0.25, 0.]),
            Column::filled(3, 0.5),
        ],
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        ..Default::default()
    })
    .unwrap();
    let f = grid(SHAPE, |[x, y, z]| {
        [0.01 + x * 0.02, 0.025 - y * 0.05, z * 0.05]
    });
    for mode in [Mode::Euclidean, Mode::Geodesic] {
        let w = WeightField::mesh(
            &m,
            Constraints {
                mode,
                radius_m: 2.,
                controls: &[0],
                fixed: &[2],
            },
        )
        .unwrap();
        let p = [0.5, 0.25, 0.5];
        assert_zero(
            f.eval_and_jacobian([1., 0., 0.5])
                .unwrap()
                .weighted(w.sample(2).unwrap())
                .unwrap(),
        );
        let mut max = 0f64;
        for step in 0..64 {
            let mut x = p;
            x[0] += step as f64 / 1024.;
            max = max.max(check_fd(x, 2f64.powi(-14), |q| {
                f.eval_and_jacobian(q)
                    .unwrap()
                    .weighted(w.evaluate(q, Some(1)).unwrap())
                    .unwrap()
            }));
        }
        println!("FFD weighted {mode:?} partials=576 max_abs_Ju={max:e}");
    }
}

#[test]
#[ignore = "M04/X01 synthetic full-size positions only, no binding search, SH update or rendering"]
fn full_size_handles_bases_and_registered_centres() {
    use energon_domain::{GaussianColumns, Gaussians};
    let theta = 10f64.to_radians();
    let (sin, cos) = theta.sin_cos();
    for (case, nx) in [("M04", 300u32), ("X01", 400)] {
        let width = nx + 1;
        let points = (0..251 * width)
            .map(|i| {
                [
                    0.4 * (i % width) as f32 / nx as f32,
                    (i / width) as f32 / 500.,
                    0.,
                ]
            })
            .collect::<Vec<_>>();
        let indices = (0..250 * width)
            .filter(|i| i % width != nx)
            .flat_map(|i| [i, i + 1, i + width, i + 1, i + width + 1, i + width])
            .collect::<Vec<_>>();
        let m = Mesh::new(MeshColumns {
            positions: from_fn(|j| {
                Column::from_slice(&points.iter().map(|p| p[j]).collect::<Vec<_>>())
            }),
            corner_vertices: Column::from_slice(&indices),
            ..Default::default()
        })
        .unwrap();
        let handles = (250 * width..251 * width).collect::<Vec<_>>();
        let base = (0..width).collect::<Vec<_>>();
        let w = WeightField::mesh(
            &m,
            Constraints {
                mode: Mode::Geodesic,
                controls: &handles,
                fixed: &base,
                radius_m: 0.6,
            },
        )
        .unwrap();
        let displacement = |[_, y, z]: Point| {
            if case == "M04" {
                [0.01, 0., 0.]
            } else {
                [0., (cos - 1.) * y - sin * z, sin * y + (cos - 1.) * z]
            }
        };
        let offsets = (0..64)
            .map(|i| {
                displacement(from_fn(|j| {
                    ((i / 4usize.pow(j as u32)) % 4) as f64 * 2. / 3. - 1.
                }))
            })
            .collect();
        let cage = Lattice::new([4; 3], [-1.; 3], [1.; 3], offsets).unwrap();
        let mut output = Vec::with_capacity(points.len());
        let mut max_error = 0f64;
        let mut max_angle = 0f64;
        for row in w.rows().iter().unwrap() {
            let p = m.position(row).unwrap().map(f64::from);
            let s = cage
                .eval_and_jacobian(p)
                .unwrap()
                .weighted(w.sample(row).unwrap())
                .unwrap();
            let moved: [f32; 3] = from_fn(|i| (p[i] + s.u[i]) as f32);
            if row < width {
                assert_zero(s);
                assert_eq!(moved, points[row as usize]);
            } else if row >= 250 * width {
                for i in 0..3 {
                    max_error =
                        max_error.max((moved[i] as f64 - p[i] - displacement(p)[i]).abs() * 1000.);
                }
                if case == "X01" {
                    max_angle = max_angle
                        .max((f64::from(moved[2]).atan2(moved[1] as f64).to_degrees() - 10.).abs());
                }
            } else {
                assert_eq!(
                    w.sample(row).unwrap().region(),
                    energon_domain::weight_field::Region::Transition
                );
            }
            output.push(moved);
        }
        assert!(max_error <= 0.2 && max_angle <= 0.5);
        for t in indices.as_chunks::<3>().0 {
            let [a, b, c] = [t[0], t[1], t[2]].map(|r| output[r as usize].map(f64::from));
            assert!((b[0] - a[0]) * (c[1] - a[1]) > (b[1] - a[1]) * (c[0] - a[0]));
        }
        let mut centres = 0;
        if case == "X01" {
            centres = 1_000_000;
            let zero = Column::filled(centres, 0.);
            let gs = Gaussians::new(
                3,
                GaussianColumns {
                    centers: from_fn(|j| {
                        Column::from_slice(
                            &points
                                .iter()
                                .cycle()
                                .take(centres)
                                .map(|p| p[j])
                                .collect::<Vec<_>>(),
                        )
                    }),
                    rotations_wxyz: from_fn(|j| Column::filled(centres, f32::from(j == 0))),
                    log_scales: from_fn(|_| Column::filled(centres, -5.)),
                    sh_dc: from_fn(|_| zero.clone()),
                    sh_rest: vec![zero.clone(); 45],
                    opacity_logits: zero,
                },
            )
            .unwrap();
            for i in 0..centres {
                let v = i % points.len();
                let sw = w.center(&gs, i as u32, Some(v as u32)).unwrap();
                let p = gs.center(i as u32).unwrap().map(f64::from);
                let s = cage.eval_and_jacobian(p).unwrap().weighted(sw).unwrap();
                assert_eq!(output[v], from_fn(|j| (p[j] + s.u[j]) as f32));
            }
        }
        println!(
            "FFD {case} faces={} centres={centres} max_control_axis_mm={max_error:e} max_angle_deg={max_angle:e} fixed_mm=0 flips=0 centre_mismatches=0",
            indices.len() / 3
        );
    }
}

#[test]
fn thin_cage_differences_precede_blending_on_every_axis() {
    for h in [1., 1e-10, 1e-20, 1e-100, 1e-300] {
        for axis in 0..3 {
            let mut hi = [1.; 3];
            let mut p = [0.5; 3];
            hi[axis] = h;
            p[axis] = 0.;
            let net = (0..64)
                .map(|k| {
                    let index = [k % 4, k / 4 % 4, k / 16];
                    let mut u = [0.; 3];
                    u[axis] = if index[(axis + 2) % 3] == 0 {
                        -16. * (index[axis] as f64 * h / 3.)
                    } else {
                        0.125
                    };
                    u
                })
                .collect();
            let s = Lattice::new([4; 3], [0.; 3], hi, net)
                .unwrap()
                .eval_and_jacobian(p)
                .unwrap();
            // At the midpoint the varying line has Bernstein weight 1/8.
            assert_eq!(s.u[axis], 7. / 64.);
            let error = (s.ju.at(axis, axis) + 2.).abs();
            let mut f = s.ju;
            for i in 0..3 {
                f.cols[i][i] += 1.;
            }
            let det = f.determinant();
            eprintln!("axis={axis} h={h:e} derivative_error={error:e} det={det}");
            assert!(error < 1e-13 && (det + 1.).abs() < 1e-13);
        }
    }
}

#[test]
fn exact_world_box_keeps_both_boundary_residuals() {
    let cage = |lo, hi| {
        Lattice::new(
            [4; 3],
            [lo, 999999., -1.],
            [hi, 1000002., 1.],
            (0..64).map(|i| [0.125 + (i % 4) as f64, 0., 0.]).collect(),
        )
        .unwrap()
    };
    for (lo, hi, inside) in [
        (1f64.next_up(), 5., false),
        (1., 5., true),
        (1f64.next_down(), 5., true),
        (0., 1f64.next_down(), false),
        (0., 1., true),
        (0., 1f64.next_up(), true),
    ] {
        let lattice = cage(lo, hi);
        let s = lattice.eval_local([-3., 0., -0.], [4., 1e6, 0.]).unwrap();
        assert_eq!(s, lattice.eval_and_jacobian([1., 1e6, 0.]).unwrap());
        if inside {
            assert!(s.u[0] >= 0.125 && s.ju.at(0, 0) > 0.);
        } else {
            assert_zero(s);
        }
    }
    // Both origins round away +/- 1/4. The exact local coordinate must
    // still select the correct side and contribute to the spline parameter.
    let lo = 2f64.powi(54);
    let hi = lo + 4.;
    let lattice = cage(lo, hi);
    for (origin, sign) in [(lo, 1.), (hi, -1.)] {
        let at = |x| lattice.eval_local([x, 0., 0.], [origin, 1e6, 0.]).unwrap();
        assert_zero(at(-sign * 0.25));
        assert_eq!(at(sign * 0.25).u[0] - at(0.).u[0], sign * 0.1875);
    }
}

fn control() -> energon_domain::weight_field::Sample {
    energon_domain::weight_field::Sample {
        distance: None,
        weight: 1.,
        gradient: [0.; 3],
    }
}

#[test]
fn cancellation_survives_weighting_and_identity_addition() {
    let p = [0.5, 0., 0.5];
    for power in [-64, -964] {
        let h = 9. * 2f64.powi(power);
        let scale = 2f64.powi(power + 3);
        for eps in [2f64.powi(-10), 2f64.powi(-56), 0., -2f64.powi(-56), -0.5] {
            for end in [0., 1.] {
                let d = [end, -scale, -eps * scale, -end];
                let net = (0..64)
                    .map(|k| [0.125, if k / 4 % 4 == 1 { d[k % 4] } else { 0. }, 0.])
                    .collect();
                let cage = Lattice::new([4; 3], [0.; 3], [1., h, 1.], net).unwrap();
                let sample = cage.eval_and_jacobian(p).unwrap();
                let f = cage.deformation(p, [0.; 3], control()).unwrap();
                assert_eq!(sample.ju.at(1, 1), -1. - eps);
                assert_eq!(f.gradient().unwrap().at(1, 1), -eps);
                assert_eq!(f.determinant_sign(), (-eps).partial_cmp(&0.).unwrap());
                assert_eq!(f.above_minimum_determinant(), -eps > 0.05);
                eprintln!(
                    "blend power={power} eps={eps:e} end={end} Jyy={} Fyy={} det={:?}",
                    sample.ju.at(1, 1),
                    f.gradient().unwrap().at(1, 1),
                    f.determinant_sign()
                );
                let mut w = control();
                w.weight = 0.5;
                w.gradient = [-8., 0., 0.];
                // u_x = 1/8. The product-rule term cancels the x identity.
                let g = cage.deformation(p, [0.; 3], w).unwrap();
                assert!(g.determinant_sign().is_eq());
                w.gradient[0] = 0.;
                assert!(
                    cage.deformation(p, [0.; 3], w)
                        .unwrap()
                        .above_minimum_determinant()
                );
            }
        }
    }
}

#[test]
fn product_rule_uses_unrounded_displacement() {
    // At y=1/2 the four control values blend to (1+eps)/8, which
    // rounds to 1/8. The exact gradient contribution is -1-eps.
    for eps in [2f64.powi(-56), 0., -2f64.powi(-56)] {
        let values = [1., -1., 1., eps];
        let net = (0..64).map(|k| [values[k / 4 % 4], 0., 0.]).collect();
        let cage = Lattice::new([4; 3], [0.; 3], [1.; 3], net).unwrap();
        let mut w = control();
        w.weight = 0.5;
        w.gradient[0] = -8.;
        let f = cage.deformation([0.5; 3], [0.; 3], w).unwrap();
        assert_eq!(f.u, [0.0625, 0., 0.]);
        assert_eq!(f.determinant_sign(), (-eps).partial_cmp(&0.).unwrap());
        assert_eq!(f.gradient().unwrap().at(0, 0), -eps);
    }
}

#[test]
fn determinant_sign_and_strict_volume_threshold() {
    let n = 2f64.powi(27);
    for eps in [2f64.powi(-10), 2f64.powi(-56), 0., -2f64.powi(-56)] {
        let cols = [[1., eps, -1.], [n, n + 1., 1.], [n - 1., n, 1.]];
        let net = (0..64)
            .map(|k| {
                from_fn(|i| {
                    let j = [k % 4, k / 4 % 4, k / 16];
                    (0..3)
                        .map(|axis| j[axis] as f64 * (cols[axis][i] - f64::from(axis == i)))
                        .sum()
                })
            })
            .collect();
        let cage = Lattice::new([4; 3], [0.; 3], [3.; 3], net).unwrap();
        let f = cage.deformation([0.; 3], [0.; 3], control()).unwrap();
        let naive = f.gradient().unwrap().determinant();
        assert!(naive > 0.);
        assert_eq!(f.determinant_sign(), (-eps).partial_cmp(&0.).unwrap());
        eprintln!(
            "direct eps={eps:e} naive={naive} exact={:?}",
            f.determinant_sign()
        );
    }
    // F = diag(1/2,1/2,1+d/5). At d=-4, det=1/20 exactly.
    for d in [(-4f64).next_down(), -4., (-4f64).next_up()] {
        let net = (0..64)
            .map(|k| {
                [
                    -((k % 4) as f64),
                    -((k / 4 % 4) as f64),
                    d * (k / 16) as f64,
                ]
            })
            .collect();
        let cage = Lattice::new([4; 3], [0.; 3], [6., 6., 15.], net).unwrap();
        let f = cage.deformation([0.; 3], [0.; 3], control()).unwrap();
        assert_eq!(f.above_minimum_determinant(), d > -4.);
    }
}

#[test]
fn face_alignment_is_cyclic_with_no_epsilon_dead_zone() {
    use energon_domain::deform::ffd::{Deformation, FaceChange};
    let net = (0..64)
        .map(|k| [0., -2. * (k / 4 % 4) as f64, -2. * (k / 16) as f64])
        .collect();
    let rotation = Lattice::new([4; 3], [0.; 3], [3.; 3], net)
        .unwrap()
        .deformation([0.; 3], [0.; 3], control())
        .unwrap();
    for s in [
        2f32.powi(-56),
        0.,
        -2f32.powi(-56),
        f32::from_bits(1),
        -f32::from_bits(1),
    ] {
        let mut old = [[0.; 3], [0., s, 1.], [1., 1., 0.]];
        let mut new = [old[0], old[1], [1., -1., 1.]];
        for _ in 0..3 {
            let change = FaceChange::reversed(old, new).unwrap().unwrap();
            assert_eq!(
                change.transported_alignment(&Deformation::identity()),
                (-s).partial_cmp(&0.).unwrap()
            );
            // Rotate the destination by 180 degrees about x. Its dot with
            // the transported source normal still has sign(-s+s²).
            let rotated = new.map(|[x, y, z]| [x, -y, -z]);
            let change = FaceChange::reversed(old, rotated).unwrap().unwrap();
            assert_eq!(
                change.transported_alignment(&rotation),
                (-s).partial_cmp(&0.).unwrap()
            );
            old.rotate_left(1);
            new.rotate_left(1);
        }
    }
}

#[test]
fn positive_raw_alignment_does_not_prove_orientation() {
    use energon_domain::deform::ffd::{Deformation, FaceChange};
    use std::cmp::Ordering::{Greater, Less};

    let s = 2f32.powi(-20);
    let thin = [[0.; 3], [1., 3. * s, 0.], [2., 6.5 * s, 0.]];
    let cases = [
        // The cubic maps y=2 to 1 but has derivative -1 at both y=0 and y=2.
        (
            [[0.; 3], [1., 0., 0.], [0., 2., 0.]],
            [5., -3.75, 1., -1.],
            [0., 0., 1.],
            Less,
        ),
        // Half-turn plus translation. Rounding the stored y values flips the thin face.
        (
            thin,
            [-14., -16., -18., -20.],
            [-16., -16. - 4. * s, -16. - 6. * s],
            Less,
        ),
        (thin, [2., 0., -2., -4.], [0., -3. * s, -6.5 * s], Greater),
    ];
    for (before, dy, stored_y, expected) in cases {
        let offsets = (0..64)
            .map(|k| [0., dy[k / 4 % 4], -2. * ((k / 16) as f64 - 1.)])
            .collect();
        let lattice = Lattice::new([4; 3], [-1.; 3], [2.; 3], offsets).unwrap();
        let fields = before.map(|p| {
            lattice
                .deformation(p.map(f64::from), [0.; 3], control())
                .unwrap()
        });
        let after = from_fn(|i| from_fn(|j| (f64::from(before[i][j]) + fields[i].u[j]) as f32));
        assert_eq!(after.map(|p| p[1]), stored_y);
        let face = FaceChange::reversed(before, after).unwrap().unwrap();
        assert_eq!(
            face.transported_alignment(&Deformation::identity()),
            expected.reverse()
        );
        for f in &fields {
            assert_eq!(f.gradient().unwrap().determinant(), 1.);
            assert_eq!(face.transported_alignment(f), expected);
        }
    }
    assert!(FaceChange::reversed([[0.; 3]; 3], thin).unwrap().is_none());
}
