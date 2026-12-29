//! Registered-centre regressions from the P1 independent review.
use super::*;
use energon_domain::{
    FrameMetadata, GaussianPlyExportOptions, GaussianPlyImportOptions, SourceTransform,
    read_gaussian_ply_bytes, read_mesh_obj_bytes, write_gaussian_ply_bytes,
};

fn proxy(shift: Point, x: f64) -> Mesh {
    let transform = SourceTransform::identity()
        .with_origin_shift(shift)
        .unwrap();
    let obj = format!("v {x} 0 0\nv {x} 1 0\nv {x} 0 1\nf 1 2 3\n");
    read_mesh_obj_bytes(obj.as_bytes(), &transform).unwrap()
}

fn weights(mesh: &Mesh, mode: Mode, radius_m: f64) -> WeightField<'_> {
    WeightField::mesh(
        mesh,
        Constraints {
            mode,
            radius_m,
            controls: &[0],
            fixed: &[],
        },
    )
    .unwrap()
}

fn translation(dx: f64) -> Field<'static> {
    Field::Affine(Affine::rigid(Mat3::IDENTITY, [dx, 0., 0.]).unwrap())
}

fn radial_field(centre: Point, delta: Point, radius: f64) -> CompactRbf {
    CompactRbf::fit(radius, &[Control { centre, delta }]).unwrap()
}

#[test]
fn cancelling_gaussian_origin_retains_proxy_shift() {
    // The local result -delta fits in f64, the intermediate origin difference does not.
    let ply = write_gaussian_ply_bytes(
        &splats(&[[0.; 3]]),
        &SourceTransform::identity(),
        &GaussianPlyExportOptions::default().with_frame_comments(false),
    )
    .unwrap();
    let mut count = 0;
    for (origin, delta) in [(2f64.powi(54), 0.25), (4., 2f64.powi(-52))] {
        let opts = GaussianPlyImportOptions::default().with_frame(FrameMetadata {
            origin_shift: [origin, 0., 0.],
            ..FrameMetadata::canonical_world()
        });
        let doc = read_gaussian_ply_bytes(&ply, &opts).unwrap();
        let gs = &doc.gaussians;
        assert_eq!(gs.center(0).unwrap().map(f64::from), [-origin, 0., 0.]);
        let mesh = proxy([delta, 0., 0.], delta);
        assert_eq!(mesh.position(0).unwrap(), [0.; 3]);
        let t = [-1., 0., 0.];
        let cage =
            Lattice::new([4; 3], [(-delta).next_up(), -1., -1.], [1.; 3], vec![t; 64]).unwrap();
        let rbf = radial_field([0.; 3], t, delta.next_down());
        let x = [-delta, 0., 0.];
        for mode in MODES {
            for radius in [4. * delta, delta.next_down()] {
                let w = weights(&mesh, mode, radius);
                assert_eq!(w.center(gs, 0, Some(0)), w.evaluate(x, Some(0)));
                for field in [translation(-1.), Field::Lattice(&cage), Field::Rbf(&rbf)] {
                    let local = LocalField { field, weights: &w };
                    let d = local.center(gs, 0, Some(0)).unwrap();
                    assert_eq!(d, local.evaluate(x, Some(0)).unwrap());
                    if matches!(field, Field::Affine(_)) && radius > delta {
                        assert_eq!(d.v, [-0.6328125, 0., 0.]);
                        assert_eq!(d.determinant, Some(1. - 2.109375 / radius));
                        assert_eq!(d.orientation, Orientation::Folded);
                    } else {
                        exact_identity(d);
                    }
                    count += 1;
                }
            }
        }
    }
    assert_eq!(count, 24);
}

#[test]
fn fold_at_a_nonrepresentable_proxy_coordinate() {
    let mesh = proxy([2f64.powi(54), 0., 0.], 0.);
    let gs = splats(&[[0.25, 0., 0.]]);
    let w = weights(&mesh, Mode::Euclidean, 1.);
    let local = LocalField {
        field: translation(1.),
        weights: &w,
    };
    let d = local.center(&gs, 0, None).unwrap();
    assert_eq!(d.v, [0.6328125, 0., 0.]);
    assert_eq!(d.f, Mat3::from_diagonal([-1.109375, 1., 1.]));
    assert_eq!(d.determinant, Some(-1.109375));
    assert_eq!(d.orientation, Orientation::Folded);
}

#[test]
fn translation_equivalence_across_unrepresentable_local_coordinates() {
    let reference = proxy([0.; 3], 0.);
    let t = [1., 0., 0.];
    let mut count = 0;
    for (a, b, p) in [(4., 1e6, 2f64.powi(-52)), (2f64.powi(54), 0., 0.25)] {
        let mesh = proxy([a, b, 0.], 0.);
        let gs = splats(&[[p as f32, 0., 0.]]);
        let cage = |x, y| {
            Lattice::new([4; 3], [x - 8., y - 1., -1.], [x, y + 1., 1.], vec![t; 64]).unwrap()
        };
        let affine =
            |x| Field::Affine(Affine::new(Mat3::from_diagonal([2., 1., 1.]), [x, 0., 0.]).unwrap());
        let shifted = cage(-a, -b);
        let world = cage(0., 0.);
        let radial = radial_field([-a, -b, 0.], t, p.next_down());
        let world_radial = radial_field([0.; 3], t, p.next_down());
        for mode in MODES {
            let w = weights(&mesh, mode, 1.);
            let wr = weights(&reference, mode, 1.);
            assert_eq!(
                w.center(&gs, 0, Some(0)).unwrap(),
                wr.center(&gs, 0, Some(0)).unwrap()
            );
            for (field, expected) in [
                (Field::Lattice(&shifted), Field::Lattice(&world)),
                (Field::Rbf(&radial), Field::Rbf(&world_radial)),
                (affine(a), affine(0.)),
            ] {
                let d = LocalField { field, weights: &w }
                    .center(&gs, 0, Some(0))
                    .unwrap();
                let other = LocalField {
                    field: expected,
                    weights: &wr,
                }
                .center(&gs, 0, Some(0))
                .unwrap();
                assert_eq!(d, other);
                if matches!(field, Field::Affine(_)) {
                    if p == 0.25 {
                        assert_eq!((d.v[0], d.f.at(0, 0)), (0.158203125, 1.10546875));
                    }
                } else {
                    exact_identity(d);
                }
                count += 1;
            }
        }
    }
    assert_eq!(count, 12);
}

#[test]
fn sub_ulp_sides_of_support_and_nonconstant_cage() {
    // Both centres round to -1 in the proxy frame. Only the positive
    // residual lies inside. The linear spline reproduces u_x = 1 + x.
    let mesh = proxy([1., 0., 0.], 1.);
    let e = 2f64.powi(-56);
    let gs = splats(&[[e as f32, 0., 0.], [-(e as f32), 0., 0.]]);
    let cage = Lattice::new(
        [4; 3],
        [-1.; 3],
        [2.; 3],
        (0..64).map(|i| [(i % 4) as f64, 0., 0.]).collect(),
    )
    .unwrap();
    let rbf = radial_field([0.; 3], [1., 0., 0.], 1.);
    for mode in MODES {
        let w = weights(&mesh, mode, 1.);
        let inside = w.center(&gs, 0, Some(0)).unwrap();
        assert_eq!(inside.weight, 5. * e.powi(4));
        assert_eq!(inside.gradient, [20. * e.powi(3), 0., 0.]);
        assert_eq!(w.center(&gs, 1, Some(0)).unwrap().region(), Region::Fixed);
        let w = weights(&mesh, mode, 2.);
        for field in [Field::Lattice(&cage), Field::Rbf(&rbf)] {
            let local = LocalField { field, weights: &w };
            exact_identity(local.center(&gs, 1, Some(0)).unwrap());
            let d = local.center(&gs, 0, Some(0)).unwrap();
            let u = if matches!(field, Field::Lattice(_)) {
                e
            } else {
                5. * e.powi(4)
            };
            assert_eq!(d.v[0], 0.1875 * u);
        }
    }
}

#[test]
fn shifted_geodesic_preserves_both_fronts_and_rbf_derivative() {
    // Query chart 2 via 0 -> 1 -> x, with fixed predecessor 3.
    let a = 2f64.powi(54);
    let surface = |shift| {
        read_mesh_obj_bytes(
            b"v 0 0 0\nv 0 1 0\nv 0 2 0\nv 0 1 1\nf 1 2 4\nf 2 3 4\n",
            &SourceTransform::identity()
                .with_origin_shift([shift, 0., 0.])
                .unwrap(),
        )
        .unwrap()
    };
    let local = surface(a);
    let world = surface(0.);
    let gs = splats(&[[0.25, 1., 0.]]);
    let spec = Constraints {
        mode: Mode::Geodesic,
        radius_m: 2.,
        controls: &[0],
        fixed: &[3],
    };
    let eval = |mesh: &Mesh, shift: f64| {
        let w = WeightField::mesh(mesh, spec).unwrap();
        let sample = w.center(&gs, 0, Some(2)).unwrap();
        assert_eq!(sample.distance.unwrap().metres, 1.25);
        let rbf = radial_field([-shift, 1., 0.], [0.25, -0.125, 0.5], 1.);
        let d = LocalField {
            field: Field::Rbf(&rbf),
            weights: &w,
        }
        .center(&gs, 0, Some(2))
        .unwrap();
        assert!(d.v[0] > 0. && d.f.at(2, 0) < 0.);
        (sample, d)
    };
    assert_eq!(eval(&local, a), eval(&world, 0.));
}

fn relative(actual: f64, expected: f64) {
    assert_ne!(expected, 0.);
    assert!(
        (actual / expected - 1.).abs() <= 16. * f64::EPSILON,
        "{actual:e} vs {expected:e}"
    );
}

fn translated_proxy(origin: Point, x: f64) -> Mesh {
    let base = SourceTransform::identity();
    let transform = SourceTransform::from_matrix(
        energon_domain::Mat4::from_linear_translation(Mat3::IDENTITY, origin),
        base.unit(),
        base.source_up(),
    )
    .unwrap()
    .with_origin_shift(origin)
    .unwrap();
    let obj = format!("v {x} 0 0\nv {x} 1 0\nv {x} 0 1\nf 1 2 3\n");
    read_mesh_obj_bytes(obj.as_bytes(), &transform).unwrap()
}

#[test]
fn oblique_support_survives_rebasing_and_rescaling() {
    // The exact square differs from 25 by -6*2^-51 + 2^-102 inside.
    // Reference values from the unrounded radius and the product K5*K10.
    let eps = 2f64.powi(-51);
    for mode in MODES {
        for scale in [1., 2f64.powi(-165)] {
            let amplitude = scale * 2f64.powi(165);
            for side in [-1., 0., 1.] {
                let dx = side * eps;
                let point = [(3. + dx) * scale, 4. * scale, 0.];
                let mut reference = None;
                let shifts = if scale == 1. {
                    &[0., 8.][..]
                } else {
                    &[0.][..]
                };
                for &shift in shifts {
                    // The scaled offset lies below binary32. Carry it in the proxy origin.
                    let centre = [shift, 0., 0.];
                    let (origin, gs_x) = if scale == 1. {
                        ([-3. - shift, -4., 0.], dx as f32)
                    } else {
                        (point.map(|a| -a), 0.)
                    };
                    let mesh = translated_proxy(origin, shift);
                    assert_eq!(mesh.position(0).unwrap().map(f64::from), centre);
                    let gs = splats(&[[gs_x, 0., 0.]]);
                    let rbf = radial_field(centre, [amplitude, 0., 0.], 5. * scale);
                    let query = |r, field| {
                        let w = weights(&mesh, mode, r * scale);
                        let local = LocalField { weights: &w, field };
                        let d = local.center(&gs, 0, Some(0)).unwrap();
                        if centre == [0.; 3] {
                            assert_eq!(d, local.evaluate(point, Some(0)).unwrap());
                        }
                        d
                    };
                    let pair = [
                        query(5., translation(amplitude)),
                        query(10., Field::Rbf(&rbf)),
                    ];
                    assert_eq!(pair, *reference.get_or_insert(pair));
                    for (d, v, det) in [
                        (pair[0], 1.8859282135963437e-15, -15.986931199999995),
                        (pair[1], 3.5361154004931447e-16, -2.1850495999999997),
                    ] {
                        if side < 0. {
                            relative(d.v[0], v * scale);
                            relative(d.determinant.unwrap(), det);
                            assert_eq!(d.orientation, Orientation::Folded);
                        } else {
                            exact_identity(d);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn geodesic_ratio_resolves_both_sides_of_each_anchor() {
    let eps = 2f64.powi(-60);
    for shift in [0., 2f64.powi(54)] {
        let mesh = proxy([shift, 0., 0.], 0.);
        let w = WeightField::mesh(
            &mesh,
            Constraints {
                mode: Mode::Geodesic,
                radius_m: 2.,
                controls: &[0],
                fixed: &[1],
            },
        )
        .unwrap();
        assert_eq!(w.sample(0).unwrap().region(), Region::Control);
        assert_eq!(w.sample(1).unwrap().region(), Region::Fixed);
        for sign in [-1., 1.] {
            let x = sign * eps;
            let gs = splats(&[[x as f32, 1., 0.], [x as f32, 0., 0.]]);
            let fixed = w.center(&gs, 0, Some(1)).unwrap();
            relative(fixed.weight, 5.306061960250027e-73);
            relative(fixed.gradient[0], sign * 2.4469891754994467e-54);
            let d = LocalField {
                weights: &w,
                field: translation(-sign * 2f64.powi(180)),
            }
            .center(&gs, 0, Some(1))
            .unwrap();
            assert_eq!(d.orientation, Orientation::Folded);
            relative(d.determinant.unwrap(), -2.75);
            let control = w.center(&gs, 1, Some(0)).unwrap();
            // K(|x|/2) K(|x|/(|x| + sqrt(1+x²))) has slope -25x + O(x²).
            assert_eq!(control.weight, 1f64.next_down());
            relative(control.gradient[0], -25. * x);
            relative(control.gradient[1], -20. * eps.powi(2));
        }
    }
}

#[test]
fn clipped_radius_and_geodesic_prefix_keep_the_exact_side() {
    // sqrt(2) rounds up. Treating the rounded support as exact moves a fixed vertex.
    let surface = mesh(&[[0.; 3], [1., 0., 0.], [2., 0., 0.], [1., 1., 0.]], &FACES);
    let clipped = WeightField::mesh(
        &surface,
        Constraints {
            mode: Mode::Euclidean,
            controls: &[0],
            fixed: &[3],
            radius_m: 2.,
        },
    )
    .unwrap();
    assert_eq!(clipped.sample(3).unwrap().region(), Region::Fixed);
    for (x, region) in [
        (1f64.next_down(), Region::Transition),
        (1f64.next_up(), Region::Fixed),
    ] {
        assert_eq!(
            clipped.evaluate([x, 1., 0.], None).unwrap().region(),
            region
        );
    }

    // Chart 2 has prefix 0 -> 1, of length 1. The last segment rounds to 5.
    let graph = weights(&surface, Mode::Geodesic, 6.);
    let sample = graph.evaluate([4f64.next_down(), 4., 0.], Some(2)).unwrap();
    assert_eq!(sample.distance.unwrap().metres, 6.);
    relative(sample.weight, 4.032513900054019e-65 * (5f64 / 6.).powi(4));
    assert_eq!(
        graph.evaluate([4., 4., 0.], Some(2)).unwrap().region(),
        Region::Fixed
    );
}

#[test]
fn rounded_axis_at_vertex_and_neighbouring_rbf_cell() {
    let eps = 2f64.powi(-60);
    let surface = mesh(
        &[[eps as f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        &[[0, 1, 2]],
    );
    for mode in MODES {
        let w = weights(&surface, mode, 1.);
        let at_vertex = w.sample(1).unwrap();
        assert_eq!(at_vertex.distance.unwrap().metres, 1.);
        relative(at_vertex.weight, 5. * eps.powi(4));
        relative(at_vertex.gradient[0], -20. * eps.powi(3));
    }
    // A contribution in the previous grid cell must equal a full scan,
    // including scales for which the squares underflow or overflow binary64.
    for scale in [2f64.powi(-600), 1., 2f64.powi(600)] {
        let control = Control {
            centre: [eps * scale, 0., 0.],
            delta: [1., 0., 0.],
        };
        let far = Control {
            centre: [scale * 2f64.powi(54), 0., 0.],
            delta: [0.; 3],
        };
        let grid = CompactRbf::fit(scale, &[control]).unwrap();
        let scan = CompactRbf::fit(scale, &[control, far]).unwrap();
        let point = [scale, 0., 0.];
        let inside = grid.evaluate(point).unwrap();
        assert_eq!(inside, scan.evaluate(point).unwrap());
        relative(inside.displacement[0], 5. * eps.powi(4));
        relative(inside.jacobian[0][0], -20. * eps.powi(3) / scale);
    }
}

// The control path’s last segment starts at (0,y,0) after a unit prefix. A prefix
// can hide length underflow in the weight but not in the directional slope.
#[test]
fn subnormal_geodesic_tip_with_and_without_fixed_front() {
    let ply = write_gaussian_ply_bytes(
        &splats(&[[0.; 3]]),
        &SourceTransform::identity(),
        &GaussianPlyExportOptions::default().with_frame_comments(false),
    )
    .unwrap();
    let surface = |y| {
        mesh(
            &[[-1., y, 0.], [0., y, 0.], [1., y, 0.], [0., y + 2., 0.]],
            &[[0, 1, 3], [1, 2, 3]],
        )
    };
    let m = surface(0.);
    let shifted = surface(1.);
    // 800-digit references, including the binary64 value of 1.9.
    for (axes, fixed, shift, gy, det) in [
        (2, true, 7., -0.12429611388044781, 0.12992720283686535),
        (2, false, 1.9, -0.4419417382415922, 0.16031069734097486),
        (3, true, 10.5, -0.1014873520059889, -0.06561719606288349),
        (3, false, 3., -0.3608439182435161, -0.08253175473054832),
    ] {
        let dy = (1. / f64::from(axes)).sqrt();
        let spec = Constraints {
            mode: Mode::Geodesic,
            radius_m: 2.,
            controls: &[0],
            fixed: if fixed { &[2] } else { &[] },
        };
        let w = WeightField::mesh(&m, spec).unwrap();
        let registered = WeightField::mesh(&shifted, spec).unwrap();
        let field = Field::Affine(Affine::new(Mat3::IDENTITY, [0., shift, 0.]).unwrap());
        let local = LocalField { weights: &w, field };
        for u in [
            f64::from_bits(1),
            f64::from_bits(2),
            f64::MIN_POSITIVE,
            2f64.powi(-80),
        ] {
            let x = [u, u, if axes == 3 { u } else { 0. }];
            let s = w.evaluate(x, Some(2)).unwrap();
            let d = local.evaluate(x, Some(2)).unwrap();
            let distance = s.distance.unwrap();
            assert_eq!(distance.metres, 1.);
            assert_eq!(s.weight, if fixed { 9. / 256. } else { 3. / 16. });
            let check = |actual: f64, expected: f64| {
                assert!(
                    (actual - expected).abs() <= 2e-15 * expected.abs(),
                    "{actual:e} vs {expected:e}"
                )
            };
            for (i, v) in x.into_iter().enumerate() {
                check(distance.gradient[i], if v == 0. { 0. } else { dy });
            }
            // At this scale the fixed distance points along -x. Its
            // derivative contributes 15/256 times that direction.
            check(s.gradient[0], if fixed { gy - 15. / 256. } else { gy });
            check(s.gradient[1], gy);
            check(s.gradient[2], if axes == 3 { gy } else { 0. });
            check(d.determinant.unwrap(), det);
            assert_eq!(
                d.orientation,
                if axes == 3 {
                    Orientation::Folded
                } else {
                    Orientation::Positive
                }
            );

            // y=1+u cannot be represented as a single f64.
            let opts = GaussianPlyImportOptions::default().with_frame(FrameMetadata {
                origin_shift: x,
                ..FrameMetadata::canonical_world()
            });
            let mut gs = read_gaussian_ply_bytes(&ply, &opts).unwrap().gaussians;
            for (y, weights) in [(0., &w), (1., &registered)] {
                gs.set_center(0, [0., y, 0.]).unwrap();
                assert_eq!(weights.center(&gs, 0, Some(2)).unwrap(), s);
                assert_eq!(
                    LocalField { weights, field }
                        .center(&gs, 0, Some(2))
                        .unwrap(),
                    d
                );
            }
        }
    }
}

#[test]
fn direction_is_scale_invariant_across_exponent_boundaries() {
    let m = mesh(&[[0.; 3], [0., 1., 0.], [1., 0., 0.]], &[[0, 1, 2]]);
    for (mode, controls) in [
        (Mode::Geodesic, &[0][..]),
        (Mode::Euclidean, &[0][..]),
        (Mode::Euclidean, &[0, 1][..]),
    ] {
        let w = WeightField::mesh(
            &m,
            Constraints {
                mode,
                radius_m: 1.,
                controls,
                fixed: &[],
            },
        )
        .unwrap();
        let zero = w.evaluate([-0., 0., -0.], Some(0)).unwrap();
        assert_eq!(zero.distance.unwrap().gradient, [0.; 3]);
        assert_eq!(zero.gradient, [0.; 3]);
        for unit in [
            f64::from_bits(1),
            f64::MIN_POSITIVE / 4.,
            f64::MIN_POSITIVE.next_down(),
            f64::MIN_POSITIVE,
            f64::MIN_POSITIVE.next_up(),
            2f64.powi(1021),
        ] {
            for ray in [[-1., -2., 2.], [2., -1., -2.], [-2., -2., 1.]] {
                let x = ray.map(|v| v * unit);
                let s = w.evaluate(x, Some(0)).unwrap();
                let d = s.distance.unwrap();
                relative(d.metres, 3. * unit);
                for (actual, v) in d.gradient.into_iter().zip(ray) {
                    relative(actual, v / 3.);
                }
            }
        }
    }
}

#[test]
fn subnormal_radius_ratio_preserves_unprefixed_kernel_slope() {
    let m = mesh(&[[0.; 3], [1., 0., 0.], [0., 1., 0.]], &[[0, 1, 2]]);
    let r = f64::MIN_POSITIVE;
    let u = f64::from_bits(1);
    for mode in MODES {
        let w = weights(&m, mode, r);
        for x in [[u, u, 0.], [2. * u; 3]] {
            let s = w.evaluate(x, Some(0)).unwrap();
            // Differentiate K directly in x/R, without dividing by |x|.
            let t = x.map(|v| (v / r).powi(2)).into_iter().sum::<f64>().sqrt();
            for (v, g) in x.into_iter().zip(s.gradient) {
                if v == 0. {
                    assert_eq!(g, 0.);
                } else {
                    relative(g, -20. * (v / r) * (1. - t).powi(3) / r);
                }
            }
        }
    }
}

fn shifted_splat(origin: Point, local: [f32; 3]) -> Gaussians {
    let ply = write_gaussian_ply_bytes(
        &splats(&[[0.; 3]]),
        &SourceTransform::identity(),
        &GaussianPlyExportOptions::default().with_frame_comments(false),
    )
    .unwrap();
    let opts = GaussianPlyImportOptions::default().with_frame(FrameMetadata {
        source_to_canonical: Some(energon_domain::Mat4::from_linear_translation(
            Mat3::IDENTITY,
            origin,
        )),
        canonical_to_source: None,
        origin_shift: origin,
        ..FrameMetadata::canonical_world()
    });
    let mut gs = read_gaussian_ply_bytes(&ply, &opts).unwrap().gaussians;
    gs.set_center(0, local).unwrap();
    gs
}

#[test]
fn mixed_scale_directions_preserve_both_folds() {
    let surface = |y| mesh(&[[0., y, 0.], [-10., y, 0.], [0., y, 1.]], &[[0, 1, 2]]);
    let local = surface(0.);
    let shifted = surface(1.);
    let u = f64::from_bits(1);
    let h = 2f64.powi(540);
    // Binary64 samples from the 900-digit references. The exact determinant
    // predicate acts on these samples, including the signed subnormal slopes.
    for (p, a, t, shifted_t, direction, w, gradient, f, det) in [
        (
            [2.5, 9. * u, 0.],
            [[1., 0., 0.], [0., 1., -h], [0., 0., 1.]],
            [0., 0., h / 2.],
            [0., 0., h / 2.],
            [1., 4. * u, 0.],
            0.0692138671875,
            [-0.164794921875, -u, 0.],
            [
                [1., 0., 0.],
                [0., 1., -0.0692138671875 * h],
                [-0.164794921875 * h / 2., -u * h / 2., 1.],
            ],
            -1.21484375,
        ),
        (
            [3., 77. * u, -144. * u],
            [[1., 0., 0.], [0., -63., 0.], [0., -32., 1.]],
            [0., 16., 0.],
            [0., 80., 32.],
            [1., 26. * u, -48. * u],
            0.015625,
            [-0.05859375, -2. * u, 3. * u],
            [
                [1., 0., 0.],
                [-0.9375, -32. * u, 48. * u],
                [144. * u, -0.5, 1.],
            ],
            -8. * u,
        ),
    ] {
        let gs = shifted_splat(p, [0., 1., 0.]);
        for (mode, controls) in [
            (Mode::Euclidean, &[0][..]),
            (Mode::Geodesic, &[0][..]),
            (Mode::Euclidean, &[0, 1][..]),
        ] {
            let spec = Constraints {
                mode,
                controls,
                fixed: &[],
                radius_m: 4.,
            };
            let weights = WeightField::mesh(&local, spec).unwrap();
            let registered = WeightField::mesh(&shifted, spec).unwrap();
            let field = |v| Field::Affine(Affine::new(Mat3::from_rows(a), v).unwrap());
            let s = weights.evaluate(p, Some(0)).unwrap();
            let d = LocalField {
                weights: &weights,
                field: field(t),
            }
            .evaluate(p, Some(0))
            .unwrap();
            let sr = registered.center(&gs, 0, Some(0)).unwrap();
            let dr = LocalField {
                weights: &registered,
                field: field(shifted_t),
            }
            .center(&gs, 0, Some(0))
            .unwrap();
            assert_eq!((s, d), (sr, dr));
            for (sample, jet) in [(s, d), (sr, dr)] {
                let dist = sample.distance.unwrap();
                assert_eq!(dist.metres, p[0]);
                assert_eq!(dist.gradient.map(f64::to_bits), direction.map(f64::to_bits));
                assert_eq!(sample.weight, w);
                assert_eq!(
                    sample.gradient.map(f64::to_bits),
                    gradient.map(f64::to_bits)
                );
                assert_eq!(
                    jet.f.cols.map(|c| c.map(f64::to_bits)),
                    Mat3::from_rows(f).cols.map(|c| c.map(f64::to_bits))
                );
                assert_eq!(jet.determinant, Some(det));
                assert_eq!(jet.orientation, Orientation::Folded);
            }
        }
    }
}

#[test]
fn direction_scale_boundaries_and_subnormal_midpoints() {
    let m = mesh(&[[0.; 3], [-10., 0., 0.], [0., 0., 1.]], &[[0, 1, 2]]);
    let u = f64::from_bits(1);
    for mode in MODES {
        let w = weights(&m, mode, 4.);
        let distance = |p| w.evaluate(p, Some(0)).unwrap().distance.unwrap();
        for e in [-500, 500] {
            let boundary = 2f64.powi(e);
            for x in [boundary.next_down(), boundary, boundary.next_up()] {
                for sign in [-1., 1.] {
                    let y = if e < 0 { u } else { 9. * (boundary * u) };
                    for axis in 0..3 {
                        let mut p = [x, sign * y, 0.];
                        p.rotate_left(axis);
                        let mut expected = [1., sign * y / x, 0.];
                        expected.rotate_left(axis);
                        let d = distance(p);
                        assert_eq!(d.metres, x);
                        assert_eq!(d.gradient.map(f64::to_bits), expected.map(f64::to_bits));
                    }
                }
            }
        }
        // y/x is 1.5u. The positive y² in the squared norm puts the
        // true quotient strictly below the midpoint even when hypot == x.
        for e in [1, 500, 501, 540, 1023] {
            let x = 2f64.powi(e);
            let y = 1.5 * (x * u);
            for sign in [-1., 1.] {
                for (a, expected) in [(x.next_down(), 2. * u), (x, u), (x.next_up(), u)] {
                    assert_eq!(
                        distance([a, sign * y, 0.]).gradient[1].to_bits(),
                        (sign * expected).to_bits()
                    );
                }
                if e >= 500 {
                    // x ± 1 rounds to x in f64. Keep the signed residual in
                    // the registered offset until the exact midpoint test.
                    for (shift, expected) in [(-1., 2. * u), (1., u)] {
                        let gs = shifted_splat([x, sign * y, 0.], [shift, 0., 0.]);
                        let d = w.center(&gs, 0, Some(0)).unwrap().distance.unwrap();
                        assert_eq!(d.gradient[1].to_bits(), (sign * expected).to_bits());
                    }
                }
            }
        }
    }
}

#[test]
fn subnormal_direction_is_not_an_intermediate_weight_factor() {
    let m = mesh(&[[0.; 3], [-10., 0., 0.], [0., 0., 1.]], &[[0, 1, 2]]);
    let u = f64::from_bits(1);
    for mode in MODES {
        let w = weights(&m, mode, 4.);
        // At d=2, gy/u would equal -7.5. The nonzero y² increases
        // d and makes the derivative magnitude strictly smaller.
        let s = w.evaluate([2., 48. * u, 0.], Some(0)).unwrap();
        assert_eq!(s.gradient[1], -7. * u);
        // Multiplying the rounded direction 3u by the radial slope
        // would give zero instead of the correctly rounded -u.
        let s = w.evaluate([2.5, 8. * u, 0.], Some(0)).unwrap();
        assert_eq!(s.distance.unwrap().gradient[1], 3. * u);
        assert_eq!(s.gradient[1], -u);
    }
    let w = WeightField::mesh(
        &m,
        Constraints {
            mode: Mode::Geodesic,
            controls: &[0],
            fixed: &[1],
            radius_m: 4.,
        },
    )
    .unwrap();
    // The two-front derivative crosses -u/2 between these neighbours.
    for (y, gy) in [(8., 0.), (9., -u)] {
        let s = w.evaluate([2.5, y * u, 0.], Some(0)).unwrap();
        assert_eq!(s.gradient[1], gy);
    }
}

// Compare all single-active paths, both directly and with a unit shift in y.
fn check_subnormal_sample(
    p: Point,
    radius_m: f64,
    linear: Mat3,
    translations: [Point; 2],
    check: impl Fn(Sample, Differential),
) {
    let surface = |y| mesh(&[[0., y, 0.], [-10., y, 0.], [0., y, 1.]], &[[0, 1, 2]]);
    let local = surface(0.);
    let shifted = surface(1.);
    let gs = shifted_splat(p, [0., 1., 0.]);
    let field = |t| Field::Affine(Affine::new(linear, t).unwrap());
    let mut reference = None;
    for (mode, controls) in [
        (Mode::Euclidean, &[0][..]),
        (Mode::Geodesic, &[0][..]),
        (Mode::Euclidean, &[0, 1][..]),
    ] {
        let spec = Constraints {
            mode,
            controls,
            fixed: &[],
            radius_m,
        };
        let weights = WeightField::mesh(&local, spec).unwrap();
        let registered = WeightField::mesh(&shifted, spec).unwrap();
        let s = weights.evaluate(p, Some(0)).unwrap();
        let d = LocalField {
            weights: &weights,
            field: field(translations[0]),
        }
        .evaluate(p, Some(0))
        .unwrap();
        let sr = registered.center(&gs, 0, Some(0)).unwrap();
        let dr = LocalField {
            weights: &registered,
            field: field(translations[1]),
        }
        .center(&gs, 0, Some(0))
        .unwrap();
        for (sample, jet) in [(s, d), (sr, dr)] {
            assert_eq!((sample, jet), *reference.get_or_insert((s, d)));
            check(sample, jet);
        }
    }
}

#[test]
fn normal_directions_with_subnormal_slopes_keep_the_fold() {
    let u = f64::from_bits(1);
    let n = f64::MIN_POSITIVE;
    let linear = Mat3::from_rows([[1., 0., 0.], [0., -63., 0.], [0., -32., 1.]]);
    // Bracket the length by 3 and 3+(y²+z²)/6.
    // Rational evaluation at both endpoints gives the same rounded slopes.
    for (k, gy, gz) in [
        (316., -263882790666259., 527765581332517.),
        (350., -263882790666261., 527765581332521.),
        (828., -263882790666289., 527765581332577.),
        (862., -263882790666291., 527765581332581.),
    ] {
        let dy = n + k * u;
        let dz = -2. * (n + (k - 2.) * u);
        check_subnormal_sample(
            [3., 3. * dy, 3. * dz],
            4.,
            linear,
            [[0., 16., 0.], [0., 80., 32.]],
            |s, d| {
                assert_eq!(s.weight, 1. / 64.);
                assert_eq!(s.distance.unwrap().gradient, [1., dy, dz]);
                assert_eq!(
                    s.gradient.map(f64::to_bits),
                    [-15. / 256., gy * u, gz * u].map(f64::to_bits)
                );
                assert_eq!(d.determinant, Some(-8. * u));
                assert_eq!(d.orientation, Orientation::Folded);
            },
        );
    }
}

#[test]
fn half_ulp_slope_is_independent_of_unrelated_axis() {
    let u = f64::from_bits(1);
    let h = 2f64.powi(577);
    let a = Mat3::from_rows([[1., 0., 0.], [0., 1., -h], [0., 0., 1.]]);
    let x = 1. - 2f64.powi(-20);
    let y = 0.025 * 2f64.powi(-1014);
    // At the rounded length x, |gy|/u = 20*y*2^1014. The actual
    // length correction is far smaller than the gap to either midpoint.
    for z in [0., u] {
        for sign in [-1., 1.] {
            for (v, expected) in [(y.next_down(), 0.), (y, -u), (y.next_up(), -u)] {
                check_subnormal_sample(
                    [x, sign * v, z],
                    1.,
                    a,
                    [[0., 0., sign * h / 2.]; 2],
                    |s, d| {
                        assert_eq!(s.gradient[1], sign * expected);
                        assert_eq!(s.gradient[2], 0.);
                        if expected == 0. {
                            assert_eq!(d.determinant, Some(1.));
                            assert_eq!(d.orientation, Orientation::Positive);
                        } else {
                            assert_eq!(d.determinant, Some(-1.4999980926513672));
                            assert_eq!(d.orientation, Orientation::Folded);
                        }
                    },
                );
            }
        }
    }
}

#[test]
fn normal_directions_with_two_fronts_round_after_combining() {
    let m = mesh(&[[0.; 3], [-10., 0., 0.], [0., 0., 1.]], &[[0, 1, 2]]);
    let w = WeightField::mesh(
        &m,
        Constraints {
            mode: Mode::Geodesic,
            controls: &[0],
            fixed: &[1],
            radius_m: 4.,
        },
    )
    .unwrap();
    let n = f64::MIN_POSITIVE;
    let u = f64::from_bits(1);
    // Fraction reference for d ≈ 3, f ≈ 13 and t=d/(d+f). Each
    // transverse offset multiplies K'(d/4)K(t)/(4d) plus
    // K(d/4)K'(t)(f/d-d/f)/(d+f)² before the single rounding.
    for sign in [-1., 1.] {
        let p = [3., sign * 3. * (n + 350. * u), -sign * 6. * (n + 348. * u)];
        let s = w.evaluate(p, Some(0)).unwrap();
        assert_eq!(s.gradient[1], -sign * 208057946603536. * u);
        assert_eq!(s.gradient[2], sign * 416115893207072. * u);
    }
}
