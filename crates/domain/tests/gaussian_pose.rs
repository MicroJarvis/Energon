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
