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
