//! R4 signed-gradient regressions. Reference values come from rational
//! evaluation of the differentiated kernels, or 550 decimal digits for √5.
use super::*;
use energon_domain::{SourceTransform, read_mesh_obj_bytes};

fn relative(x: f64, reference: f64) {
    assert_ne!(reference, 0.);
    assert!(
        (x / reference - 1.).abs() <= 8. * f64::EPSILON,
        "{x:e} vs {reference:e}"
    );
}

fn translated(w: &WeightField<'_>, p: [f32; 3], shift: Point) -> Differential {
    let field = LocalField {
        weights: w,
        field: Field::Affine(Affine::new(Mat3::IDENTITY, shift).unwrap()),
    };
    let d = field.center(&splats(&[p]), 0, Some(1)).unwrap();
    assert_eq!(field.evaluate(p.map(f64::from), Some(1)).unwrap(), d);
    d
}

#[test]
fn mixed_scales_are_invariant_under_rotation_reflection_and_reordering() {
    for p in [60, 64, 80, 100, 120] {
        let a = 2f32.powi(-p);
        for sign in [1f32, -1.] {
            let mut previous = None;
            for rotated in [false, true] {
                let rot = |[x, y, z]: [f32; 3]| if rotated { [y, -x, z] } else { [x, y, z] };
                let m = mesh(
                    &[
                        [-3. * a, -4. * a, 0.],
                        [0., sign * 10. * a, 0.],
                        [3. * a, 4. * a, 0.],
                    ]
                    .map(rot),
                    &[[0, 1, 2]],
                );
                for controls in [[0, 1, 2], [2, 0, 1], [1, 2, 0]] {
                    let w = WeightField::mesh(
                        &m,
                        Constraints {
                            controls: &controls,
                            fixed: &[],
                            mode: Mode::Euclidean,
                            radius_m: 10. * f64::from(a) * (1. + 2f64.powi(-20)),
                        },
                    )
                    .unwrap();
                    let sample = w.center(&splats(&[[0.; 3]]), 0, None).unwrap();
                    let axis = usize::from(!rotated);
                    let slope = 0.9362813104764726 * 2f64.powi(p - 60);
                    relative(sample.gradient[axis], slope * f64::from(sign));
                    assert_eq!(sample.gradient[1 - axis], 0.);
                    relative(sample.weight, 0.31579031904606114);
                    let d = translated(&w, [0.; 3], rot([0., -2. * sign, 0.]).map(f64::from));
                    relative(d.determinant.unwrap(), 1. - 2. * slope);
                    assert_eq!(d.orientation, Orientation::Folded);
                    if let Some(old) = previous {
                        assert_eq!(d.determinant, old);
                    }
                    previous = Some(d.determinant);
                }
            }
        }
    }
}

#[test]
fn bisector_preserves_sub_ulp_offsets_and_the_nearest_direction() {
    for p in [56, 58, 60] {
        let a = 2f32.powi(-p);
        let m = mesh(&[[-a, 0., 0.], [a, 0., 0.], [0., a, 0.]], &[[0, 1, 2]]);
        let w = WeightField::mesh(
            &m,
            Constraints {
                mode: Mode::Euclidean,
                radius_m: 2. * f64::from(a),
                controls: &[0, 1],
                fixed: &[],
            },
        )
        .unwrap();
        let mid = w.evaluate([0.; 3], None).unwrap();
        assert_eq!(mid.gradient, [0.; 3]);
        assert_eq!(mid.distance.unwrap().gradient, [1., 0., 0.]);
        for sign in [-1f32, 1.] {
            let point = [sign * a * a, 0., 0.];
            let s = w.center(&splats(&[point]), 0, None).unwrap();
            let sign = f64::from(sign);
            assert_eq!(s.distance.unwrap().gradient, [-sign, 0., 0.]);
            relative(s.gradient[0], sign * 3.1365864052844663);
            relative(s.weight, 0.3157894736842105);
            let d = translated(&w, point, [-sign, 0., 0.]);
            relative(d.determinant.unwrap(), -2.1365864052844663);
            assert_eq!(d.orientation, Orientation::Folded);
        }
    }
}

#[test]
fn clipped_irrational_support_resolves_deep_cancellation() {
    let a = 2f32.powi(-60);
    let m = mesh(&[[-a, 0., 0.], [a, 0., 0.], [0., 2. * a, 0.]], &[[0, 1, 2]]);
    let w = WeightField::mesh(
        &m,
        Constraints {
            mode: Mode::Euclidean,
            radius_m: 1.,
            controls: &[1, 0],
            fixed: &[2],
        },
    )
    .unwrap();
    assert_eq!(w.evaluate([0.; 3], None).unwrap().gradient, [0.; 3]);
    for sign in [-1., 1.] {
        for (p, g) in [
            (120, 2.7680980415017244),
            (149, 5.1559843895988994e-9),
            (800, 5.518034564679811e-205),
        ] {
            let s = w.evaluate([sign * 2f64.powi(-p), 0., 0.], None).unwrap();
            relative(s.gradient[0], sign * g);
        }
    }
}

#[test]
fn stationary_product_and_adjacent_floats() {
    let a = 2f32.powi(-60);
    for (n, e, r, before, after) in [
        (13., 3., 63., 1.9707557704310381, -1.9707557704310372),
        (41., 16., 123.5, 0.8910082290048957, -0.8910082290048952),
    ] {
        let m = mesh(&[[0.; 3], [e * a, 0., 0.], [0., a, 0.]], &[[0, 1, 2]]);
        let w = WeightField::mesh(
            &m,
            Constraints {
                mode: Mode::Geodesic,
                radius_m: r * f64::from(a),
                controls: &[0],
                fixed: &[1],
            },
        )
        .unwrap();
        let x = f64::from(n * a);
        assert_eq!(w.evaluate([x, 0., 0.], Some(1)).unwrap().gradient, [0.; 3]);
        for shift in [1., -1.] {
            let d = translated(&w, [n * a, 0., 0.], [shift, 0., 0.]);
            assert_eq!(d.f, Mat3::IDENTITY);
            assert_eq!(d.determinant, Some(1.));
            assert_eq!(d.orientation, Orientation::Positive);
        }
        for (q, g) in [(x.next_down(), before), (x.next_up(), after)] {
            relative(w.evaluate([q, 0., 0.], Some(1)).unwrap().gradient[0], g);
        }
    }
}

#[test]
fn registered_residual_survives_bisector_and_stationary_product() {
    let a = 2f64.powi(-60);
    for sign in [-1., 1.] {
        let transform = SourceTransform::identity()
            .with_origin_shift([-sign * a * a, 0., 0.])
            .unwrap();
        for (mode, e, q, r, fixed, controls, slope) in [
            (
                Mode::Euclidean,
                3.,
                2.,
                2.,
                &[][..],
                &[0, 1][..],
                3.1365864052844663,
            ),
            (
                Mode::Geodesic,
                4.,
                14.,
                63.,
                &[1][..],
                &[0][..],
                -0.0009622830910307801,
            ),
        ] {
            let obj = format!("v {a} 0 0\nv {} 0 0\nv {a} {a} 0\nf 1 2 3\n", e * a);
            let m = read_mesh_obj_bytes(obj.as_bytes(), &transform).unwrap();
            let w = WeightField::mesh(
                &m,
                Constraints {
                    mode,
                    controls,
                    fixed,
                    radius_m: r * a,
                },
            )
            .unwrap();
            let x = q * a;
            assert_eq!(x + sign * a * a, x);
            assert_eq!(w.evaluate([x, 0., 0.], Some(1)).unwrap().gradient, [0.; 3]);
            let g = splats(&[[x as f32, 0., 0.]]);
            relative(w.center(&g, 0, Some(1)).unwrap().gradient[0], sign * slope);
        }
    }
}
