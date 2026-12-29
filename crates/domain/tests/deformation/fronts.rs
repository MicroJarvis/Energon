//! R3 review cases. References use exact fractions for axis-aligned paths
//! and 800-digit decimal square roots for the two-segment and extreme cases.
use super::*;

fn relative(actual: f64, expected: f64) {
    assert_ne!(expected, 0.);
    assert!(
        (actual / expected - 1.).abs() <= 32. * f64::EPSILON,
        "{actual:e} vs {expected:e}"
    );
}

fn fronts(surface: &Mesh, radius_m: f64) -> WeightField<'_> {
    WeightField::mesh(
        surface,
        Constraints {
            mode: Mode::Geodesic,
            controls: &[0],
            fixed: &[1],
            radius_m,
        },
    )
    .unwrap()
}

fn translation(dx: f64) -> Field<'static> {
    Field::Affine(Affine::new(Mat3::IDENTITY, [dx, 0., 0.]).unwrap())
}

fn check_fold(w: &WeightField<'_>, point: [f32; 3], shift: f64, gradient: f64, det: f64) {
    let gs = splats(&[point]);
    let sample = w.center(&gs, 0, Some(1)).unwrap();
    relative(sample.gradient[0], gradient);
    let field = LocalField {
        weights: w,
        field: translation(shift),
    };
    let d = field.center(&gs, 0, Some(1)).unwrap();
    assert_eq!(d, field.evaluate(point.map(f64::from), Some(1)).unwrap());
    assert_eq!(d.orientation, Orientation::Folded);
    relative(d.determinant.unwrap(), det);
}

#[test]
fn same_direction_with_exact_or_indistinguishable_distances() {
    // dt/dx = -e/(2x-e)². The first pair has an exact d,f,d+f.
    // In the other pairs f rounds to d, so even f-d would lose the slope.
    for (e, x, shift, gradient, det) in [
        (
            2f32.powi(-110),
            13. * 2f32.powi(-63),
            -9. / 1024.,
            121.18343195266272,
            -0.0650887573964497,
        ),
        (
            2f32.powi(-112),
            2f32.powi(-56),
            -8.,
            0.31249999999999994,
            -1.4999999999999996,
        ),
        (2f32.powi(-116), 2f32.powi(-58), -8., 0.3125, -1.5),
        (2f32.powi(-120), 2f32.powi(-60), -8., 0.3125, -1.5),
    ] {
        for sign in [1f32, -1.] {
            let surface = mesh(&[[0.; 3], [sign * e, 0., 0.], [0., e, 0.]], &[[0, 1, 2]]);
            let w = fronts(&surface, 1.);
            check_fold(
                &w,
                [sign * x, 0., 0.],
                shift * f64::from(sign),
                gradient * f64::from(sign),
                det,
            );
        }
    }
}

#[test]
fn nearly_parallel_last_segments_after_nonzero_prefixes() {
    let h = 2f32.powi(-60);
    let e = h * h;
    // Chart 4 is reached via 0->2 and 1->3. Off-surface lengths are
    // h+hypot(x,y) and h+hypot(x-e,y). Each component can cancel.
    let surface = mesh(
        &[[0., -h, 0.], [e, -h, 0.], [0.; 3], [e, 0., 0.], [0., h, 0.]],
        &[[0, 2, 3], [0, 3, 1], [2, 4, 3]],
    );
    let w = fronts(&surface, 1.);
    for (x, y, gx, gy) in [
        (1., 1., -0.018956303681194157, 0.07257282719800974),
        (2., 1., 0.015235588132818405, 0.029211012992192097),
        (1., 2., -0.02858093135546974, 0.02921101299219209),
        (0., 1., -0.15625, -6.606856988583543e-18),
        (3., 4., -0.003541666666666678, 0.009166666666666651),
    ] {
        let s = w
            .center(&splats(&[[x * h, y * h, 0.]]), 0, Some(4))
            .unwrap();
        relative(s.gradient[0], gx);
        relative(s.gradient[1], gy);
    }
}

#[test]
fn overlapping_euclidean_controls_keep_distinct_complements() {
    let e = 2f32.powi(-60);
    let surface = mesh(&[[0.; 3], [e, 0., 0.], [0., e, 0.]], &[[0, 1, 2]]);
    for controls in [[0, 1], [1, 0]] {
        let w = WeightField::mesh(
            &surface,
            Constraints {
                controls: &controls,
                fixed: &[],
                radius_m: 2f64.powi(-30),
                mode: Mode::Euclidean,
            },
        )
        .unwrap();
        for (x, sign) in [(e / 4., 1.), (3. * e / 4., -1.)] {
            check_fold(
                &w,
                [x, 0., 0.],
                sign,
                -sign * 3.899999996479601,
                -2.899999996479601,
            );
        }
        assert_eq!(
            w.evaluate([f64::from(e) / 2., 0., 0.], None)
                .unwrap()
                .gradient,
            [0.; 3]
        );
    }
    // S and its derivative overflow binary64 before normalization.
    let w = WeightField::mesh(
        &surface,
        Constraints {
            controls: &[0, 1],
            fixed: &[],
            radius_m: 1.,
            mode: Mode::Euclidean,
        },
    )
    .unwrap();
    let x = 2f64.powi(-600);
    relative(w.evaluate([x, 0., 0.], None).unwrap().gradient[0], -20. * x);
}

#[test]
fn subnormal_and_rounded_zero_weight_still_differentiate() {
    for (power, bits) in [
        (118, 281),
        (119, 18),
        (120, 1),
        (121, 0),
        (122, 0),
        (123, 0),
    ] {
        let h = 2f32.powi(power);
        let surface = mesh(&[[0.; 3], [0., h, 0.], [0., 0., h]], &[[0, 1, 2]]);
        let w = fronts(&surface, 8. * f64::from(h));
        let point = [f32::from_bits(1), h, 0.];
        let x = point.map(f64::from);
        let shift = -2f64.powi(925 + 4 * (power - 120));
        let gradient = 1.5500563489621124e-278 * 2f64.powi(4 * (120 - power));
        let s = w.evaluate(x, Some(1)).unwrap();
        assert_eq!(s.weight.to_bits(), bits);
        assert_eq!(s.region(), Region::Transition);
        check_fold(&w, point, shift, gradient, -3.3963623046875);
        let delta = [shift, 0., 0.];
        let cage = Lattice::new([4; 3], [0.; 3], [2. * f64::from(h); 3], vec![delta; 64]).unwrap();
        let rbf = CompactRbf::fit(1., &[Control { centre: x, delta }]).unwrap();
        for field in [Field::Lattice(&cage), Field::Rbf(&rbf)] {
            let d = field.weighted(x, s).unwrap();
            assert_eq!(d.orientation, Orientation::Folded);
            relative(d.determinant.unwrap(), -3.3963623046875);
        }
        relative(
            cage.deformation(x, [0.; 3], s)
                .unwrap()
                .gradient()
                .unwrap()
                .at(0, 0),
            -3.3963623046875,
        );
        relative(
            cage.eval_and_jacobian(x)
                .unwrap()
                .weighted(s)
                .unwrap()
                .ju
                .at(0, 0),
            -4.3963623046875,
        );
        relative(
            rbf.evaluate_weighted(x, &w, Some(1)).unwrap().jacobian[0][0],
            -4.3963623046875,
        );
        if power == 120 {
            check_fold(
                &w,
                [f32::from_bits(2), h, 0.],
                shift,
                8. * gradient,
                -34.1708984375,
            );
        }
    }
}

#[test]
fn overflowing_front_sum_has_finite_weight_and_gradient() {
    let surface = mesh(&[[0.; 3], [0., 1., 0.], [0., 0., 1.]], &[[0, 1, 2]]);
    let w = fronts(&surface, f64::MAX);
    let local = LocalField {
        weights: &w,
        field: translation(f64::MAX),
    };
    let half = f64::MAX / 2.;
    for (x, weight, gx, det) in [
        (
            half.next_down(),
            0.035156250000000014,
            -1.303754213969063e-309,
            0.765625,
        ),
        (half, 0.03515625, -1.303754213969063e-309f64, 0.765625),
        (
            half.next_up(),
            0.035156249999999986,
            -1.303754213969063e-309,
            0.765625,
        ),
        (
            f64::MAX * 0.75,
            0.0029296875000000013,
            -2.444539151192e-310,
            0.9560546875,
        ),
    ] {
        let point = [x, 0., 0.];
        let s = w.evaluate(point, Some(1)).unwrap();
        relative(s.weight, weight);
        assert!(s.gradient[0].to_bits().abs_diff(gx.to_bits()) <= 1);
        relative(
            local.evaluate(point, Some(1)).unwrap().determinant.unwrap(),
            det,
        );
    }
    exact_identity(local.evaluate([f64::MAX, 0., 0.], Some(1)).unwrap());
}

#[test]
fn tiny_cutoff_value_preserves_single_multi_and_rbf_slopes() {
    // Exact distance from -1 is 1-eps. Its fourth-power kernel rounds to
    // zero, but the slope survives and a large RBF coefficient rescales both.
    let eps = 2f64.powi(-270);
    let x = [-eps, 0., 0.];
    let centre = [-1., 0., 0.];
    let surface = mesh(&[[-1., 0., 0.], [2., 0., 0.], [-1., 1., 0.]], &[[0, 1, 2]]);
    let shift = 2f64.powi(810);
    for controls in [&[0][..], &[0, 1][..]] {
        let w = WeightField::mesh(
            &surface,
            Constraints {
                controls,
                fixed: &[],
                radius_m: 1.,
                mode: Mode::Euclidean,
            },
        )
        .unwrap();
        let sample = w.evaluate(x, None).unwrap();
        assert_eq!(sample.weight, 0.);
        relative(sample.gradient[0], -20. / shift);
        let d = translation(shift).weighted(x, sample).unwrap();
        assert_eq!(d.orientation, Orientation::Folded);
        relative(d.determinant.unwrap(), -19.);
    }
    let rbf = CompactRbf::fit(
        1.,
        &[Control {
            centre,
            delta: [shift, 0., 0.],
        }],
    )
    .unwrap();
    let result = rbf.evaluate(x).unwrap();
    relative(result.displacement[0], 5. * eps);
    relative(result.jacobian[0][0], -20.);
    assert_eq!(rbf.evaluate([0.; 3]).unwrap(), Default::default());
}
