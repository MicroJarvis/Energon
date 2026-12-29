//! P2 shape, registration and draft atomicity.
use energon_core::{Column, PAGE_LEN};
use energon_domain::{
    GaussianColumns, Gaussians, LogScale, Mat3, QuaternionWxyz,
    deform::{
        Affine, Differential, Field, LocalField, Orientation,
        gaussian_pose::{Error, Pose, deform},
    },
    weight_field::{self, Constraints, Mode, Sample, WeightField},
};
use std::{
    array::from_fn,
    io::Write,
    process::{Command, Stdio},
};

#[path = "gaussian_pose/batch.rs"]
mod batch;

const Q: [f64; 4] = [10., 4., -2., 1.];
const SHEAR: Mat3 = Mat3::from_rows([[1.2, 0.3, -0.7], [-0.1, 0.8, 0.2], [0.6, -0.1, 1.1]]);
const CONTROL: Sample = Sample {
    weight: 1.,
    gradient: [0.; 3],
    distance: None,
};

fn jet(f: Mat3) -> Differential {
    Field::Affine(Affine::new(f, [0.; 3]).unwrap())
        .weighted([0.; 3], CONTROL)
        .unwrap()
}
fn pose(q: [f64; 4], log: [f64; 3]) -> Pose {
    Pose {
        rotation: QuaternionWxyz::from_raw_preserve_sign(q).unwrap(),
        scale: LogScale::new(log).unwrap(),
    }
}
fn stored(g: &Gaussians, row: u32) -> Pose {
    pose(
        g.rotation_wxyz(row).unwrap().map(f64::from),
        g.log_scale(row).unwrap().map(f64::from),
    )
}
fn covariance(p: Pose) -> Mat3 {
    let r = p.rotation.to_rotation_matrix();
    r.mul_mat(&Mat3::from_diagonal(p.scale.to_linear().map(|s| s * s)))
        .mul_mat(&r.transpose())
}
fn error(src: Pose, out: Pose, f: Mat3) -> f64 {
    let reference = f.mul_mat(&covariance(src)).mul_mat(&f.transpose());
    covariance(out).max_abs_diff(&reference) / reference.max_abs()
}
fn splats(n: usize) -> Gaussians {
    Gaussians::new(
        0,
        GaussianColumns {
            centers: from_fn(|_| Column::filled(n, 0.)),
            log_scales: [-5., -6., -8.].map(|x| Column::filled(n, x)),
            rotations_wxyz: Q.map(|x| Column::filled(n, (-x / 11.) as f32)),
            sh_dc: from_fn(|_| Column::filled(n, 0.25)),
            opacity_logits: Column::filled(n, 0.5),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn rigid_scale_and_translation_keep_axis_correspondence_even_at_repeated_roots() {
    let r = pose([0., 1., 2., 3.], [0.; 3])
        .rotation
        .to_rotation_matrix();
    for log in [
        [0.; 3],
        [1., 1., -12.],
        [1., 1. + 1e-13, 1. - 1e-13],
        [-700., 0., 700.],
    ] {
        let p = pose(Q, log);
        for v in [[0.; 3], [1., 2., -3.]] {
            assert_eq!(
                p.transformed(Differential {
                    v,
                    ..Differential::IDENTITY
                }),
                Ok(p)
            );
        }
        for k in [1., 0.25, 2.] {
            let out = p.transformed(jet(r.scale(k))).unwrap();
            assert!(
                out.rotation
                    .to_rotation_matrix()
                    .max_abs_diff(&r.mul_mat(&p.rotation.to_rotation_matrix()))
                    < 4e-15
            );
            for (s, t) in log.into_iter().zip(out.scale.as_log_array()) {
                assert!((s + k.ln() - t).abs() < 2e-13);
            }
        }
    }
}

#[test]
fn deterministic_shears_thin_discs_needles_and_near_spheres() {
    let mut peak = [0f64; 4];
    for i in 0..4096 {
        let a = i as f64 * 0.037;
        let q = [a.sin(), a.cos(), (3. * a).cos(), (7. * a).sin()];
        let log = match i % 4 {
            0 => [0., 1e-14, -1e-14],
            1 => [0., 0., 1e-6f64.ln()],
            2 => [0., 1e6f64.ln(), 0.],
            _ => [a.sin() * 13., a.cos() * 13., 0.],
        };
        let src = pose(q, log);
        let f = Mat3::from_rows([
            [1., a.cos(), a.sin()],
            [0., 1. + 0.6 * a.cos(), -a.sin()],
            [0., 0., 0.8],
        ]);
        let d = jet(f);
        let out = src.transformed(d).unwrap();
        assert_eq!(out, pose(q.map(|x| -x), log).transformed(d).unwrap());
        assert!(
            out.scale
                .to_linear()
                .iter()
                .all(|s| s.is_finite() && *s > 0.)
        );
        let r = out.rotation.to_rotation_matrix();
        let norm = out
            .rotation
            .as_array()
            .map(|x| x * x)
            .iter()
            .sum::<f64>()
            .sqrt();
        for (p, x) in peak.iter_mut().zip([
            error(src, out, f),
            r.orthogonality_error(),
            (r.determinant() - 1.).abs(),
            (norm - 1.).abs(),
        ]) {
            assert!(x.is_finite());
            *p = p.max(x);
        }
    }
    println!(
        "cases=4096 max_relative_covariance={:e} orthogonality={:e} determinant={:e} unit={:e}",
        peak[0], peak[1], peak[2], peak[3]
    );
    assert!(peak[0] < 4e-14 && peak[1] < 4e-15 && peak[2] < 4e-15 && peak[3] < 5e-16);
}

#[test]
#[ignore = "independent 90-digit Python Decimal covariance and volume oracle"]
fn decimal_reference() {
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", include_str!("gaussian_pose/reference.py")])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let rigid = pose([4., -3., 2., 1.], [0.; 3])
        .rotation
        .to_rotation_matrix();
    for f in [
        SHEAR,
        rigid,
        Mat3::IDENTITY,
        Mat3::from_rows([[1., 0., 0.], [-2.109375 / 8., 1., 0.], [0., 0., 1.]]),
        Mat3::from_diagonal([0.4, 0.4, 2.]),
        Mat3::from_diagonal([1e-6, 1., 1e6]),
        Mat3::IDENTITY.scale(2.),
        Mat3::from_rows([[1., 1e-13, 0.], [0., 1., 0.], [0., 0., 1.]]),
    ] {
        let d = jet(f);
        for q in [Q, [1., 0., 0., 0.], [0., 1., -2., 4.]] {
            for log in [
                [0.; 3],
                [1., 1., 1. + 1e-12],
                [1., 2., -3.],
                [0., 0., 1e-6f64.ln()],
                [0., 1e6f64.ln(), 0.],
                [-700., -695., -697.],
                [700., 699., 696.],
                [-700., 0., 700.],
                [700., -700., -700.],
            ] {
                if f.max_abs() > 1e5 && log.iter().any(|s| s.abs() > 100.) {
                    continue; // would exceed the linear scale contract
                }
                let p = pose(q, log);
                let out = p.transformed(d).unwrap();
                for x in f
                    .transpose()
                    .cols
                    .into_iter()
                    .flatten()
                    .chain(p.rotation.as_array())
                    .chain(log)
                    .chain(out.rotation.as_array())
                    .chain(out.scale.as_log_array())
                {
                    write!(input, "{x:e} ").unwrap();
                }
                writeln!(input).unwrap();
            }
        }
    }
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn exact_orientation_precedes_rounding_and_invalid_data_fail_closed() {
    let p = pose(Q, [0.; 3]);
    let tiny = pose([1., 0., 0., 0.], [0.; 3])
        .transformed(jet(Mat3::from_diagonal([1., 1., 1e-200])))
        .unwrap();
    assert_eq!(tiny.scale.as_log_array(), [0., 0., 1e-200f64.ln()]);
    for scale in [1e-150, 1e150] {
        let d = jet(Mat3::IDENTITY.scale(scale));
        assert!(matches!(d.determinant, None | Some(0.)));
        assert!(p.transformed(d).is_ok());
        let folded = jet(Mat3::from_diagonal([scale, scale, -scale]));
        assert_eq!(
            p.transformed(folded),
            Err(Error::Orientation(Orientation::Folded))
        );
    }
    let f = Mat3::from_rows([[1., 2., 0.], [2., 1., 0.], [0., 0., 1.]]);
    for (t, expected) in [
        (0., Error::Orientation(Orientation::Singular)),
        (-f64::from_bits(1), Error::Orientation(Orientation::Folded)),
        (2f64.powi(-56), Error::IllConditioned),
    ] {
        let d = Field::Affine(Affine::new(f, [t, 0., 0.]).unwrap())
            .weighted(
                [0.; 3],
                Sample {
                    weight: 0.5,
                    gradient: [1., 0., 0.],
                    distance: None,
                },
            )
            .unwrap();
        assert_eq!(d.f.determinant(), 0.);
        assert_eq!(p.transformed(d), Err(expected));
    }
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let id = Differential::IDENTITY;
        for d in [
            Differential { v: [x; 3], ..id },
            Differential {
                f: Mat3::from_diagonal([x; 3]),
                ..id
            },
            Differential {
                determinant: Some(x),
                ..id
            },
        ] {
            assert_eq!(p.transformed(d), Err(Error::NonFinite));
        }
    }
    for (log, k) in [(709., 10.), (-744., 0.01)] {
        assert!(matches!(
            pose(Q, [log; 3]).transformed(jet(Mat3::IDENTITY.scale(k))),
            Err(Error::Attribute(_))
        ));
    }
}

#[test]
fn exact_axis_permutations_and_their_neighbours() {
    let t = std::f32::consts::FRAC_1_SQRT_2;
    let mut cases = 0;
    for i in 0..3 {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        for sign in [-1., 1.] {
            for half in [false, true] {
                let mut raw = [0.; 4];
                raw[0] = if half { 0. } else { t };
                raw[1 + i] = sign * if half { 1. } else { t };
                let p = pose(raw.map(f64::from), [0.; 3]);
                let r = p.rotation.to_rotation_matrix();
                let mut expected = Mat3::IDENTITY;
                if half {
                    expected.cols[j][j] = -1.;
                    expected.cols[k][k] = -1.;
                } else {
                    expected.cols[j][j] = 0.;
                    expected.cols[k][k] = 0.;
                    expected.cols[j][k] = f64::from(sign);
                    expected.cols[k][j] = -f64::from(sign);
                    let mut near = raw.map(f64::from);
                    near[0] = near[0].next_up();
                    let other = pose(near, [0.; 3]).rotation;
                    assert!(other.to_rotation_matrix().at(j, j) > 0.);
                    assert!(p.rotation.angular_error_deg(other) > 0.);
                    assert_eq!(p.rotation.angular_error_deg(p.rotation), 0.);
                }
                assert!(r.max_abs_diff(&expected) < 5e-16);
                let back = QuaternionWxyz::from_rotation_matrix(expected)
                    .unwrap()
                    .to_rotation_matrix();
                for (n, logs) in [(30, [21., -21.]), (40, [0., -28.]), (60, [0., -42.])] {
                    let mut stretch = [1.; 3];
                    stretch[j] = 2f64.powi(n);
                    if n == 30 {
                        stretch[k] = 2f64.powi(-30);
                    }
                    let mut log = [0f32; 3];
                    log[j] = logs[0];
                    log[k] = logs[1];
                    let d = jet(Mat3::from_diagonal(stretch));
                    let mut g = splats(1);
                    g.set_rotation_wxyz(0, raw).unwrap();
                    g.set_log_scale(0, log).unwrap();
                    let out = deform(&g, |_, _| Ok(d)).unwrap();
                    let reference =
                        stretch[j].powi(2) * (2. * f64::from(log[if half { j } else { k }])).exp();
                    for (pose, tol) in [
                        (stored(&g, 0).transformed(d).unwrap(), 5e-14),
                        (stored(&out, 0), 5e-6),
                    ] {
                        let c = covariance(pose);
                        assert_eq!(c.at(j, k), 0.);
                        assert!((c.at(j, j) / reference - 1.).abs() < tol);
                        if !half {
                            assert_eq!(
                                (
                                    r.at(j, j),
                                    back.at(j, j),
                                    pose.rotation.to_rotation_matrix().at(j, j)
                                ),
                                (0., 0., 0.)
                            );
                        }
                    }
                    cases += 1;
                }
            }
        }
    }
    for mask in 0..16 {
        let raw = from_fn(|i| if mask & (1 << i) == 0 { 0.5 } else { -0.5 });
        let p = pose(raw, [21., -21., 0.]);
        let d = jet(Mat3::from_diagonal([2f64.powi(30), 2f64.powi(-30), 1.]));
        let out = p.transformed(d).unwrap();
        assert_eq!(
            out.rotation.to_rotation_matrix(),
            p.rotation.to_rotation_matrix()
        );
        assert!(error(p, out, d.f) < 1e-14);
        let c = covariance(out);
        assert_eq!([c.at(0, 1), c.at(0, 2), c.at(1, 2)], [0.; 3]);
    }
    println!(
        "axis_stretches={cases} symmetric_signs=16 exact_off_diagonal=0 neighbours_preserved=true"
    );
}

#[test]
fn compressed_shears_preserve_the_smallest_axis_and_volume() {
    let mut g = splats(1);
    g.set_log_scale(0, [0.; 3]).unwrap();
    g.set_rotation_wxyz(0, [0.6, 0., 0., 0.8]).unwrap();
    for n in [40, 80] {
        let eps = 2f64.powi(-n);
        let d = jet(Mat3::from_rows([
            [1., 0., 0.],
            [0.75, eps, 0.],
            [0., 0., 1.],
        ]));
        let draft = deform(&g, |_, _| Ok(d)).unwrap();
        // Largest singular value differs from 5/4 by O(eps²), below
        // binary64 resolution. The third axis is exactly one.
        for (stage, p, tol) in [
            ("Pose", stored(&g, 0).transformed(d).unwrap(), 2e-14),
            ("f32", stored(&draft, 0), 3e-6),
        ] {
            let scales = p.scale.to_linear();
            let min = scales.into_iter().fold(f64::INFINITY, f64::min);
            let ratio = scales.iter().product::<f64>() / eps;
            assert!((min / (eps / 1.25) - 1.).abs() < tol && (ratio - 1.).abs() < tol);
            assert!(error(stored(&g, 0), p, d.f) < tol);
            println!("compression=2^-{n} stage={stage} sigma_min={min:e} volume_ratio={ratio}");
        }
    }
    // Both binary64 products round to one. The exact determinant is e².
    let e = f64::EPSILON;
    let f = Mat3::from_rows([[1., 1. - e, 0.], [1. + e, 1., 0.], [0., 0., 1.]]);
    assert_eq!(f.determinant(), 0.);
    // At -700 the compression puts the smallest log below -770.
    assert!(matches!(
        pose(Q, [-700., 0., 700.]).transformed(jet(f)),
        Err(Error::Attribute(
            energon_domain::ContractError::InvalidScale { .. }
        ))
    ));
    for log in [[0.; 3], [-650., 0., 700.], [400., -400., -400.]] {
        let out = pose(Q, log).transformed(jet(f)).unwrap();
        let gain = out.scale.as_log_array().iter().sum::<f64>() - log.iter().sum::<f64>();
        assert!((gain - 2. * e.ln()).abs() < 5e-13);
    }
}

#[test]
fn oblique_stretch_preserves_raw_ratios_and_one_ulp_neighbours() {
    let w = (4. / 41f64.sqrt()) as f32;
    let z = (5. / 41f64.sqrt()) as f32;
    assert_eq!(5. * f64::from(w), 4. * f64::from(z));
    let mut peak = [0f64; 2];
    let mut count = 0;
    for i in 0..3 {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        for (n, l) in [(25, 21.), (15, 14.), (10, 10.), (-5, 2.)] {
            let a = 2f64.powi(n);
            let b = 2f64.powi(-10 - n);
            let mut logs = [0f32; 3];
            logs[i] = l;
            logs[j] = -l;
            for sign in [-1., 1.] {
                let mut f = Mat3::IDENTITY;
                f.cols[i][i] = 40. * a;
                f.cols[j][i] = sign * 9. * a;
                f.cols[i][j] = -sign * 9. * b;
                f.cols[j][j] = 40. * b;
                let d = jet(f);
                assert_eq!(d.f, f);
                for v in [z.next_down(), z, z.next_up()] {
                    // Independent planar product. The cancellation-prone
                    // 40(w²-v²)+18wv factors exactly on the f32 inputs.
                    let (u, t) = (f64::from(w), f64::from(v));
                    let norm = u * u + t * t;
                    let h = (5. * u - 4. * t) * (8. * u + 10. * t) / norm;
                    let g = sign * (80. * u * t - 9. * (u * u - t * t)) / norm;
                    let s = f64::from(l).exp();
                    let mut m = Mat3::IDENTITY;
                    m.cols[i][i] = a * h * s;
                    m.cols[i][j] = b * g * s;
                    m.cols[j][i] = -a * g / s;
                    m.cols[j][j] = b * h / s;
                    let reference = m.mul_mat(&m.transpose());
                    let mut q = [w, 0., 0., 0.];
                    q[1 + k] = sign as f32 * v;
                    if a == b && v == z {
                        // Scale the last axis too. With a spherical input
                        // and a similarity the principal frame must follow F.
                        let mut similarity = f;
                        similarity.cols[k][k] = 41. * a;
                        let p = pose(q.map(f64::from), [0.; 3])
                            .transformed(jet(similarity))
                            .unwrap();
                        let r = p.rotation.to_rotation_matrix();
                        assert_eq!([r.at(i, i), r.at(j, j)], [0.; 2]);
                        assert!((r.at(j, i) - sign).abs() < 5e-16);
                        assert!((r.at(i, j) + sign).abs() < 5e-16);
                    }
                    for raw in [q, q.map(|x| -x)] {
                        let mut src = splats(1);
                        src.set_rotation_wxyz(0, raw).unwrap();
                        src.set_log_scale(0, logs).unwrap();
                        let p = stored(&src, 0).transformed(d).unwrap();
                        let out = deform(&src, |_, _| Ok(d)).unwrap();
                        for (stage, actual, unit, tol) in [
                            (0, p, p.rotation.as_array(), 1e-12),
                            (
                                1,
                                stored(&out, 0),
                                out.rotation_wxyz(0).unwrap().map(f64::from),
                                1e-5,
                            ),
                        ] {
                            let r = actual.rotation.to_rotation_matrix();
                            assert!((unit.iter().map(|x| x * x).sum::<f64>() - 1.).abs() < tol);
                            assert!(
                                r.orthogonality_error() < 4e-15
                                    && (r.determinant() - 1.).abs() < 4e-15
                            );
                            let sigma = actual.scale.to_linear();
                            assert!(sigma.iter().all(|x| x.is_finite() && *x > 0.));
                            assert!(
                                (sigma.into_iter().product::<f64>() / (1681. * a * b) - 1.).abs()
                                    < tol
                            );
                            let c = covariance(actual);
                            let rel = c.max_abs_diff(&reference) / reference.max_abs();
                            assert!(rel < tol, "{raw:?} {n} {stage} {rel:e}");
                            peak[stage] = peak[stage].max(rel);
                            if v == z {
                                assert_eq!(c.at(i, j), 0.);
                            } else {
                                assert!(
                                    (c.at(i, j) / reference.at(i, j) - 1.).abs() < tol,
                                    "{raw:?} {n} {stage} {} {}",
                                    c.at(i, j),
                                    reference.at(i, j)
                                );
                            }
                        }
                        count += 1;
                    }
                }
            }
        }
    }
    println!("oblique_cases={count} max_relative_covariance={peak:?}");
}
