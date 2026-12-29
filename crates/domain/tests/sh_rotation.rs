//! Independent polar and spherical-coordinate checks on the stored f32 planes.
use energon_core::{Column, PAGE_LEN};
use energon_domain::{
    GaussianColumns, Gaussians, Mat3, QuaternionWxyz,
    deform::{
        Affine, Differential, Field, LocalField, Orientation,
        sh_rotation::{Error, PolarError, right_polar, rotate_sh},
    },
    weight_field::{Constraints, Mode, Sample, WeightField},
};
use std::{array::from_fn, f64::consts::PI};

#[path = "sh_rotation/scale.rs"]
mod scale;

fn gradient(f: Mat3) -> Differential {
    Differential {
        f,
        ..Differential::IDENTITY
    }
}

fn turn(q: [f64; 4]) -> Mat3 {
    QuaternionWxyz::from_raw(q).unwrap().to_rotation_matrix()
}

#[test]
fn polar_witnesses() {
    let v = turn([1., -2., -4., 3.]);
    let mut worst = [0_f64; 4];
    let mut count = 0;
    for i in 0..128 {
        let a = i as f64;
        let expected = match i {
            0 => Mat3::IDENTITY,
            1 => turn([1., 1e-14, 0., 0.]),
            2 => turn([1., 1., 0., 0.]),
            3 => turn([0., 0., 1., 0.]),
            _ => turn([a.cos(), a.sin(), (a * 17.).sin(), (a * 23.).cos()]),
        };
        for axes in [
            [1.; 3],
            [1., 0.3, 1e-10],
            [3e4, 1., 0.01],
            [1., 1. + 1e-13, 2.],
        ] {
            let stretch = v
                .mul_mat(&Mat3::from_diagonal(axes))
                .mul_mat(&v.transpose());
            for size in [1., 1e-250, 1e250] {
                let f = expected.mul_mat(&stretch).scale(size);
                let (r, s) = right_polar(&gradient(f)).unwrap();
                let h = s.scale(1. / size);
                assert_eq!(s, s.transpose());
                // Sylvester criterion, independent of the production Cholesky.
                assert!(
                    h.at(0, 0) > 0.
                        && h.at(0, 0) * h.at(1, 1) > h.at(0, 1).powi(2)
                        && h.determinant() > 0.
                );
                let errors = [
                    r.orthogonality_error(),
                    (r.determinant() - 1.).abs(),
                    r.mul_mat(&s).max_abs_diff(&f) / f.max_abs(),
                    r.max_abs_diff(&expected),
                ];
                for (w, e) in worst.iter_mut().zip(errors) {
                    *w = w.max(e);
                }
                count += 1;
            }
        }
    }
    println!("polar n={count} worst orth det recon rotation {worst:?}");
    assert!(worst[..3].iter().all(|&x| x < 1e-13) && worst[3] < 1e-10);
    // Upper triangular shear has polar angle -atan(k/2).
    for k in [-100., -2., 1e-12, 0.75, 8.] {
        let f = Mat3::from_rows([[1., k, 0.], [0., 1., 0.], [0., 0., 1.]]);
        let (s, c) = (-k / 2.).atan().sin_cos();
        let expected = Mat3::from_rows([[c, -s, 0.], [s, c, 0.], [0., 0., 1.]]);
        assert!(right_polar(&gradient(f)).unwrap().0.max_abs_diff(&expected) < 1e-13);
    }
}

#[test]
fn refuse_bad_gradients_even_if_the_rounded_matrix_looks_safe() {
    for (x, e) in [
        (0., PolarError::Singular),
        (-1., PolarError::Folded),
        (1e-14, PolarError::IllConditioned),
        (f64::NAN, PolarError::NonFinite),
        (f64::INFINITY, PolarError::NonFinite),
    ] {
        assert_eq!(
            right_polar(&gradient(Mat3::from_diagonal([1., x, 1.]))),
            Err(e)
        );
    }
    for orientation in [Orientation::Folded, Orientation::Singular] {
        assert!(
            right_polar(&Differential {
                orientation,
                ..Differential::IDENTITY
            })
            .is_err()
        );
    }
    let bad = Mat3::from_rows([[1., 2., 3.], [1., 2., 3.], [4., 1., 6.]]);
    assert!(right_polar(&gradient(bad)).is_err());
}

fn cloud(n: usize, degree: u8) -> Gaussians {
    let count = 3 * ((degree as usize + 1).pow(2) - 1);
    Gaussians::new(
        degree,
        GaussianColumns {
            centers: from_fn(|_| Column::filled(n, 0.)),
            log_scales: from_fn(|_| Column::filled(n, -5.)),
            rotations_wxyz: [1., 0., 0., 0.].map(|x| Column::filled(n, x)),
            opacity_logits: Column::filled(n, 2.),
            sh_dc: [0., -0., 0.23].map(|x| Column::filled(n, x)),
            sh_rest: (0..count).map(|_| Column::filled(n, -0.)).collect(),
        },
    )
    .unwrap()
}

// Associated Legendre recurrence including Condon-Shortley phase. Does not
// use the Cartesian SH evaluator or the Ivanic-Ruedenberg implementation.
fn basis([x, y, z]: [f64; 3]) -> [f64; 15] {
    let phi = y.atan2(x);
    let mut out = [0.; 15];
    for l in 1_i32..=3 {
        for m in -l..=l {
            let k = m.abs();
            let mut p = 1.;
            for j in 1..=k {
                p *= -(2 * j - 1) as f64 * x.hypot(y);
            }
            let mut prev = 0.;
            for j in k + 1..=l {
                (prev, p) = (
                    p,
                    ((2 * j - 1) as f64 * z * p - (j + k - 1) as f64 * prev) / (j - k) as f64,
                );
            }
            let norm = (l - k + 1..=l + k).product::<i32>() as f64;
            let trig = match m.cmp(&0) {
                std::cmp::Ordering::Equal => 1.,
                std::cmp::Ordering::Less => 2f64.sqrt() * (k as f64 * phi).sin(),
                std::cmp::Ordering::Greater => 2f64.sqrt() * (k as f64 * phi).cos(),
            };
            out[(l * l + l + m - 1) as usize] =
                p * trig * ((2 * l + 1) as f64 / (4. * PI * norm)).sqrt();
        }
    }
    out
}

fn bits(g: &Gaussians, row: u32) -> Vec<u32> {
    let cols = g.columns();
    cols.sh_dc
        .iter()
        .chain(&cols.sh_rest)
        .map(|c| c.get(row as usize).unwrap().to_bits())
        .collect()
}

#[test]
fn every_band_channel_basis_and_group_law() {
    let mut worst = [0_f64; 4];
    let mut checks = 0;
    for degree in 0..=3 {
        let stride = (degree as usize + 1).pow(2) - 1;
        let n = 3 * stride + 1;
        let mut g = cloud(n, degree);
        for k in 0..3 * stride {
            g.set_sh_rest(k as u32, k, 1.).unwrap();
            g.set_sh_rest((n - 1) as u32, k, 0.).unwrap();
        }
        let t = Field::Affine(Affine::rigid(Mat3::IDENTITY, [2., -4., 1.]).unwrap());
        let translated = rotate_sh(&g, |_| {
            t.weighted(
                [1.; 3],
                Sample {
                    weight: 1.,
                    gradient: [0.; 3],
                    distance: None,
                },
            )
        })
        .unwrap();
        for row in 0..n as u32 {
            assert_eq!(bits(&g, row), bits(&translated, row));
        }
        let b = turn([3., 4., -2., 5.]);
        for r in [
            Mat3::IDENTITY,
            turn([1., 0., 0., 1.]),
            turn([0., 1., 0., 0.]),
            turn([0.04, -1., 2., -3.]),
        ] {
            let apply = |src: &Gaussians, f| rotate_sh(src, |_| Ok(gradient(f))).unwrap();
            let out = apply(&g, r);
            let back = apply(&out, r.transpose());
            let composed = apply(&out, b);
            let direct = apply(&g, b.mul_mat(&r));
            for row in 0..n as u32 {
                assert_eq!(bits(&g, row)[..3], bits(&out, row)[..3]);
                if row as usize == n - 1 {
                    continue;
                }
                let channel = row as usize / stride;
                let k = row as usize % stride;
                let band = match k {
                    0..=2 => 0..3,
                    3..=7 => 3..8,
                    _ => 8..15,
                };
                let mut coeff = [0.; 15];
                for j in 0..3 * stride {
                    let read = |gs: &Gaussians| f64::from(gs.sh_rest(row, j).unwrap());
                    if j / stride == channel && band.contains(&(j % stride)) {
                        coeff[j % stride] = read(&out);
                    } else {
                        assert_eq!(read(&out), 0.);
                    }
                    worst[2] = worst[2].max((read(&back) - read(&g)).abs());
                    worst[3] = worst[3].max((read(&composed) - read(&direct)).abs());
                }
                worst[1] = worst[1].max((coeff.iter().map(|x| x * x).sum::<f64>() - 1.).abs());
                for i in 0..=64 {
                    let z = i as f64 / 32. - 1.;
                    let rho = (1. - z * z).sqrt();
                    let (s, c) = (i as f64 * 2.399963229728653).sin_cos();
                    let d = [rho * c, rho * s, z];
                    let actual = coeff.iter().zip(basis(d)).map(|(x, y)| x * y).sum::<f64>();
                    worst[0] = worst[0].max((actual - basis(r.transpose().mul_vec3(d))[k]).abs());
                    checks += 1;
                }
            }
        }
    }
    println!("SH probes={checks} worst eval energy inverse composition {worst:?}");
    assert!(worst.iter().all(|&x| x < 2e-7));
}

#[test]
fn local_translation_gradient_rotates_only_the_transition() {
    let mut g = cloud(3, 3);
    for row in 0..3 {
        g.set_center(row, [row as f32 / 2., 0., 0.]).unwrap();
        g.set_sh_rest(row, 0, 1.).unwrap();
    }
    let w = WeightField::gaussians(
        &g,
        Constraints {
            mode: Mode::Euclidean,
            radius_m: 1.,
            controls: &[0],
            fixed: &[2],
        },
    )
    .unwrap();
    let field = LocalField {
        field: Field::Affine(Affine::rigid(Mat3::IDENTITY, [0., 0.5, 0.]).unwrap()),
        weights: &w,
    };
    let result = field.rotate_sh(&g, |_| None).unwrap();
    for row in [0, 2] {
        assert_eq!(bits(&g, row), bits(&result, row));
    }
    // F = I + t grad(w)^T has only a lower shear k. Its angle is atan(k/2).
    let k = 0.5 * w.sample(1).unwrap().gradient[0];
    assert!(k.abs() > 0.1);
    let (s, c) = (k / 2.).atan().sin_cos();
    assert!((result.sh_rest(1, 0).unwrap() as f64 - c).abs() < 1e-7);
    assert!((result.sh_rest(1, 2).unwrap() as f64 + s).abs() < 1e-7);
}

#[test]
fn late_errors_and_tombstones() {
    let last = PAGE_LEN as u32 + 1;
    let mut g = cloud(last as usize + 1, 1);
    g.set_sh_rest(0, 0, 1.).unwrap();
    g.set_sh_rest(1, 0, f32::NAN).unwrap();
    g.delete(1).unwrap();
    let d = gradient(turn([1., 0., 0., 0.4]));
    let before = bits(&g, 0);
    let fault = rotate_sh(&g, |row| {
        if row == last {
            Err(energon_domain::deform::Error::NonFinite)
        } else {
            Ok(d)
        }
    });
    assert!(matches!(fault,Err(Error::Field(row,_)) if row==last));
    assert_eq!(bits(&g, 0), before);
    let fault = rotate_sh(&g, |row| {
        Ok(if row == last {
            gradient(Mat3::from_diagonal([-1., 1., 1.]))
        } else {
            d
        })
    });
    assert!(matches!(fault,Err(Error::Polar(row,PolarError::Folded)) if row==last));
    for value in [f32::MAX, f32::NAN] {
        for j in [0, 2] {
            g.set_sh_rest(last, j, value).unwrap();
        }
        assert!(matches!(rotate_sh(&g,|_|Ok(d)),Err(Error::InvalidSh(row)) if row==last));
        assert_eq!(bits(&g, 0), before);
    }
    for j in [0, 2] {
        g.set_sh_rest(last, j, 0.).unwrap();
    }
    let out = rotate_sh(&g, |_| Ok(d)).unwrap();
    assert_ne!(bits(&out, 0), before);
    assert_eq!(bits(&out, 1), bits(&g, 1));
    assert!(!out.active().is_active(1).unwrap());
}

#[test]
fn spectral_cutoff_uses_the_exact_binary_input() {
    // The left block is five times an orthogonal matrix. The exact
    // singular values are therefore (x,5,5) times a common power of two.
    for power in [-970, 0, 950] {
        let scale = 2_f64.powi(power);
        let edge = 5e12_f64;
        for x in [edge.next_down(), edge, edge.next_up()] {
            let f = Mat3::from_rows([[3., 4., 0.], [-4., 3., 0.], [0., 0., x]]).scale(scale);
            for matrix in [
                f,
                f.transpose(),
                Mat3::from_cols([f.col(2), f.col(0), f.col(1)]),
            ] {
                let result = right_polar(&gradient(matrix));
                if x < edge {
                    let (r, s) = result.unwrap();
                    assert!(r.is_orthogonal(1e-13));
                    assert!(r.mul_mat(&s).max_abs_diff(&matrix) / matrix.max_abs() < 1e-13);
                } else {
                    assert_eq!(result, Err(PolarError::IllConditioned));
                }
            }
        }
        // For the SPD block the exact ratio is λmax²/(b-t²).
        // Decimal evaluation at 80 digits gives 1000015392276.73 and
        // 999980940254.25 respectively. Rounded Jacobi norms reversed both.
        for (t, b, above) in [
            (0.7314453125, 0.5350122451805789, true),
            (0.7138671875, 0.5096063613914391, false),
        ] {
            let f = Mat3::from_rows([[1., t, 0.], [t, b, 0.], [0., 0., 1.]]).scale(scale);
            let d = Field::Affine(Affine::new(f, [0.; 3]).unwrap())
                .weighted(
                    [0.; 3],
                    Sample {
                        weight: 1.,
                        gradient: [0.; 3],
                        distance: None,
                    },
                )
                .unwrap();
            assert_eq!(d.orientation, Orientation::Positive);
            assert_eq!(d.f, f);
            if above {
                assert_eq!(right_polar(&d), Err(PolarError::IllConditioned));
            } else {
                assert!(right_polar(&d).unwrap().0.max_abs_diff(&Mat3::IDENTITY) < 1e-13);
            }
        }
    }
}
