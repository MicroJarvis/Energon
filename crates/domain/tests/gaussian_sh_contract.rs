use energon_domain::{
    AxisConvention, ContractError, GaussianSample, LengthUnit, LogScale, Mat3, Mat4, OpacityLogit,
    QuaternionWxyz, SH_C0, ShDegree, ShRotation, SignedAxis, SourceTransform,
    dc_from_linear_base_color, eval_sh_basis, eval_sh_channel, eval_sh_raw_channel, eval_sh_rgb,
    linear_base_color_from_dc, logit, sigmoid,
};

fn vec3_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn mat_mul_sq<const N: usize>(a: &[[f64; N]; N], b: &[[f64; N]; N]) -> [[f64; N]; N] {
    let mut out = [[0.0; N]; N];
    for i in 0..N {
        for j in 0..N {
            let mut sum = 0.0;
            for k in 0..N {
                sum += a[i][k] * b[k][j];
            }
            out[i][j] = sum;
        }
    }
    out
}

fn mat_transpose_sq<const N: usize>(a: &[[f64; N]; N]) -> [[f64; N]; N] {
    let mut out = [[0.0; N]; N];
    for i in 0..N {
        for j in 0..N {
            out[i][j] = a[j][i];
        }
    }
    out
}

fn max_diff_identity<const N: usize>(a: &[[f64; N]; N]) -> f64 {
    let mut err = 0.0_f64;
    for (i, row) in a.iter().enumerate() {
        for (j, &val) in row.iter().enumerate() {
            let target = if i == j { 1.0 } else { 0.0 };
            err = err.max((val - target).abs());
        }
    }
    err
}

fn max_diff_sq<const N: usize>(a: &[[f64; N]; N], b: &[[f64; N]; N]) -> f64 {
    let mut err = 0.0_f64;
    for i in 0..N {
        for j in 0..N {
            err = err.max((a[i][j] - b[i][j]).abs());
        }
    }
    err
}

#[test]
fn quaternion_wxyz_normalization_canonical_sign_and_rejections() {
    let q_pos = QuaternionWxyz::from_raw([2.0, -2.0, 2.0, 2.0]).unwrap();
    let q_neg = QuaternionWxyz::from_raw([-2.0, 2.0, -2.0, -2.0]).unwrap();
    assert_eq!(q_pos, q_neg);
    assert!(q_pos.angular_error_deg(q_neg) < 1e-12);

    // Test all Shepperd matrix->quat branches including 180-degree rotations.
    let quats = [
        [0.9, 0.2, -0.3, 0.25],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.1, 0.8, -0.4, 0.4],
        [0.1, -0.3, 0.9, 0.2],
        [0.1, 0.2, -0.3, 0.9],
    ];
    for raw in quats {
        let q = QuaternionWxyz::from_raw(raw).unwrap();
        let m = q.to_rotation_matrix();
        assert!(m.orthogonality_error() < 1e-13);
        assert!((m.determinant() - 1.0).abs() < 1e-13);
        let q_back = QuaternionWxyz::from_rotation_matrix(m).unwrap();
        assert!(q.angular_error_deg(q_back) < 1e-10);
    }

    // Multiplication agrees with matrix composition.
    let q1 = QuaternionWxyz::from_raw([0.8, 0.2, -0.4, 0.4]).unwrap();
    let q2 = QuaternionWxyz::from_raw([0.5, -0.5, 0.5, 0.5]).unwrap();
    let m12 = q1.to_rotation_matrix().mul_mat(&q2.to_rotation_matrix());
    assert!((q1 * q2).to_rotation_matrix().max_abs_diff(&m12) < 1e-13);

    // Reject zero-norm, near-zero, NaN, and Inf.
    assert!(matches!(
        QuaternionWxyz::from_raw([0.0, 0.0, 0.0, 0.0]),
        Err(ContractError::ZeroNormQuaternion { .. })
    ));
    assert!(matches!(
        QuaternionWxyz::from_raw([1e-7, 0.0, 0.0, 0.0]),
        Err(ContractError::ZeroNormQuaternion { .. })
    ));
    assert!(matches!(
        QuaternionWxyz::from_raw([f64::NAN, 0.0, 0.0, 1.0]),
        Err(ContractError::NonFiniteValue { field: "rot", .. })
    ));
    assert!(matches!(
        QuaternionWxyz::from_raw([1.0, f64::INFINITY, 0.0, 0.0]),
        Err(ContractError::NonFiniteValue { field: "rot", .. })
    ));
}

#[test]
fn opacity_sigmoid_logit_roundtrip_and_rejections() {
    for x in [-18.0, -4.0, -1.0, 0.0, 1.0, 6.0, 10.0] {
        let alpha = sigmoid(x).unwrap();
        assert!(alpha > 0.0 && alpha < 1.0);
        let back = logit(alpha).unwrap();
        assert!(
            (back - x).abs() < 1e-12,
            "x={x}, alpha={alpha}, back={back}"
        );
    }
    // Near alpha -> 1 (1 - alpha ~ e^-18 ~ 1.5e-8), IEEE-754 f64 quantization of alpha limits
    // round-trip precision to ~eps / (1 - alpha) ~ 1e-8.
    let alpha_18 = sigmoid(18.0).unwrap();
    assert!((logit(alpha_18).unwrap() - 18.0).abs() < 1e-8);
    // Extreme logits remain finite without overflow.
    assert_eq!(sigmoid(500.0).unwrap(), 1.0);
    assert!(sigmoid(-500.0).unwrap() >= 0.0);

    // Room probe exact alpha check (opacity logit = 1.0).
    let op = OpacityLogit::new(1.0).unwrap();
    assert!((op.to_alpha() - 0.731_058_578_630_004_9).abs() < 1e-15);

    // Strict rejections.
    assert!(matches!(
        sigmoid(f64::NAN),
        Err(ContractError::NonFiniteValue { .. })
    ));
    assert!(matches!(
        sigmoid(f64::INFINITY),
        Err(ContractError::NonFiniteValue { .. })
    ));
    assert!(matches!(
        logit(0.0),
        Err(ContractError::InvalidOpacityRange { .. })
    ));
    assert!(matches!(
        logit(1.0),
        Err(ContractError::InvalidOpacityRange { .. })
    ));
    assert!(matches!(
        logit(-0.1),
        Err(ContractError::InvalidOpacityRange { .. })
    ));
    assert!(matches!(
        logit(1.1),
        Err(ContractError::InvalidOpacityRange { .. })
    ));
    assert!(matches!(
        logit(f64::NAN),
        Err(ContractError::NonFiniteValue { .. })
    ));
}

#[test]
fn log_scale_roundtrip_and_rejections() {
    let s = LogScale::new([1.0, 0.0, -1.0]).unwrap();
    let scaled = s.scale_uniform(0.01).unwrap();
    let expected = [0.027_182_818_284_590_453, 0.01, 0.003_678_794_411_714_423_4];
    assert!(vec3_dist(scaled.to_linear(), expected) < 1e-15);

    let back = LogScale::from_linear(scaled.to_linear())
        .unwrap()
        .scale_uniform(100.0)
        .unwrap();
    assert!(vec3_dist(back.as_log_array(), [1.0, 0.0, -1.0]) < 1e-14);

    assert!(matches!(
        LogScale::new([f64::NAN, 0.0, 0.0]),
        Err(ContractError::NonFiniteValue { .. })
    ));
    assert!(matches!(
        LogScale::new([1000.0, 0.0, 0.0]),
        Err(ContractError::InvalidScale { .. })
    ));
    assert!(matches!(
        LogScale::from_linear([0.0, 1.0, 1.0]),
        Err(ContractError::InvalidScale { .. })
    ));
    assert!(matches!(
        LogScale::from_linear([-1.0, 1.0, 1.0]),
        Err(ContractError::InvalidScale { .. })
    ));
}

#[test]
fn sh_golden_probes_axial_and_non_axial_with_nonzero_m() {
    // Verify DC <-> linear RGB round-trip
    let dc_g03_1_0 = [-1.0, 0.125, -0.25];
    let base = linear_base_color_from_dc(dc_g03_1_0).unwrap();
    assert!((base[0] - (0.5 - SH_C0)).abs() < 1e-15);
    let dc_back = dc_from_linear_base_color(base).unwrap();
    assert!(vec3_dist(dc_back, dc_g03_1_0) < 1e-14);

    // 1) benchmarks/m0/manifest.json -> C1.sh3_probe (G03-1 id 0, axial +Z)
    let rest_g03_1: Vec<f64> = (0..45).map(|i| (i as f64 - 22.0) / 1024.0).collect();
    let rgb_axial = eval_sh_rgb(dc_g03_1_0, &rest_g03_1, [0.0, 0.0, 1.0]).unwrap();
    assert!(
        vec3_dist(
            rgb_axial,
            [
                0.189_395_593_689_471_92,
                0.534_082_385_425_146_2,
                0.455_626_989_500_003_3
            ]
        ) < 1e-14
    );

    // 2) benchmarks/m0/manifest.json -> C1.sh3_non_axial_probe (G03-1 id 10000, d = [2/7, -3/7, 6/7])
    let d_non_axial = [2.0 / 7.0, -3.0 / 7.0, 6.0 / 7.0];
    let basis = eval_sh_basis(d_non_axial).unwrap();
    // Confirm EVERY SINGLE basis function (all non-zero m across l=1,2,3) is strictly active.
    assert!(basis.iter().all(|v| v.abs() > 0.01));

    let dc_g03_1_10000 = [0.5, 0.125, -0.25];
    let rgb_non_axial = eval_sh_rgb(dc_g03_1_10000, &rest_g03_1, d_non_axial).unwrap();
    assert!(
        vec3_dist(
            rgb_non_axial,
            [
                0.623_897_672_316_520_3,
                0.530_818_295_736_761_5,
                0.437_738_919_157_002_8
            ]
        ) < 1e-14
    );

    // 3) benchmarks/m0/manifest.json -> C1.sh3_non_axial_rotated_probe (G03-2 id 0)
    let dc_g03_2_0 = [-1.0, 0.25, -0.25];
    let rest_g03_2: Vec<f64> = (0..45).map(|i| (i as f64 - 21.0) / 1024.0).collect();
    let d2 = [-6.0 / 7.0, 2.0 / 7.0, -3.0 / 7.0];
    let q_rot =
        QuaternionWxyz::from_raw([10.0 / 11.0, 4.0 / 11.0, -2.0 / 11.0, 1.0 / 11.0]).unwrap();
    let d2_rot = q_rot.rotate_vec(d2);
    assert!(
        vec3_dist(
            d2_rot,
            [
                -0.757_969_303_423_848_8,
                0.474_616_292_798_110_96,
                -0.447_461_629_279_811_1
            ]
        ) < 1e-14
    );

    let expected_rgb = [
        0.222_153_191_456_354_23,
        0.572_577_302_864_009_8,
        0.429_335_528_667_378_73,
    ];
    let rgb_before = eval_sh_rgb(dc_g03_2_0, &rest_g03_2, d2).unwrap();
    assert!(vec3_dist(rgb_before, expected_rgb) < 1e-14);

    let sh_rot = ShRotation::from_quaternion(q_rot);
    let rest_rotated = sh_rot.rotate_rest_planar(&rest_g03_2).unwrap();
    let rgb_after = eval_sh_rgb(dc_g03_2_0, &rest_rotated, d2_rot).unwrap();
    assert!(vec3_dist(rgb_after, expected_rgb) < 1e-14);
}

#[test]
fn wigner_d_invariance_orthogonality_composition_and_reflections_for_all_nonzero_m() {
    // Rich non-zero coefficients across EVERY (l, m) for l = 0..=3 (all 16 components active).
    let dc = 0.37;
    let rest: [f64; 15] = [
        -0.41, 0.29, 0.63, // l=1: m = -1, 0, +1
        0.52, -0.33, 0.19, -0.47, 0.71, // l=2: m = -2, -1, 0, +1, +2
        -0.23, 0.58, -0.61, 0.17, 0.44, -0.39, 0.67, // l=3: m = -3..+3
    ];

    // Non-axial unit directions with all 3 coordinates non-zero and distinct signs.
    let directions = [
        [2.0 / 7.0, -3.0 / 7.0, 6.0 / 7.0],
        [-6.0 / 7.0, 2.0 / 7.0, -3.0 / 7.0],
        [3.0 / 7.0, 6.0 / 7.0, -2.0 / 7.0],
        [-1.0 / 3.0, -2.0 / 3.0, 2.0 / 3.0],
        [0.41, -0.73, -0.54],
    ];

    // Mix of arbitrary non-axial proper rotations (SO(3)) and reflections (O(3), det = -1).
    let proper_rots = [
        QuaternionWxyz::from_raw([10.0, 4.0, -2.0, 1.0])
            .unwrap()
            .to_rotation_matrix(),
        QuaternionWxyz::from_raw([0.5, -0.6, 0.3, -0.55])
            .unwrap()
            .to_rotation_matrix(),
        QuaternionWxyz::from_raw([0.2, 0.7, 0.4, -0.55])
            .unwrap()
            .to_rotation_matrix(),
        AxisConvention::Z_UP_RH.rotation_matrix(),
        AxisConvention::OPENCV_Y_DOWN_Z_FWD_RH.rotation_matrix(),
    ];
    let reflect_z = Mat3::from_diagonal([1.0, 1.0, -1.0]);
    let reflect_x = Mat3::from_diagonal([-1.0, 1.0, 1.0]);
    let orthogonal_ops: Vec<Mat3> = proper_rots
        .iter()
        .copied()
        .chain(proper_rots.iter().map(|r| reflect_z.mul_mat(r)))
        .chain([
            AxisConvention::Y_UP_LH.rotation_matrix(),
            AxisConvention::Z_UP_LH.rotation_matrix(),
            reflect_x.mul_mat(&proper_rots[0]),
        ])
        .collect();

    for &q in &orthogonal_ops {
        let sh_rot = ShRotation::from_orthogonal(q).unwrap();

        // 1) Orthogonality: D^T D = I for l = 1, 2, 3
        let d1t_d1 = mat_mul_sq(&mat_transpose_sq(sh_rot.d1()), sh_rot.d1());
        let d2t_d2 = mat_mul_sq(&mat_transpose_sq(sh_rot.d2()), sh_rot.d2());
        let d3t_d3 = mat_mul_sq(&mat_transpose_sq(sh_rot.d3()), sh_rot.d3());
        assert!(max_diff_identity(&d1t_d1) < 1e-13);
        assert!(max_diff_identity(&d2t_d2) < 1e-13);
        assert!(max_diff_identity(&d3t_d3) < 1e-13);

        // 2) Rotation invariance per band AND combined: eval_sh(D(Q) c, Q d) == eval_sh(c, d)
        let rot_rest = sh_rot.rotate_rest_channel(&rest).unwrap();
        for &d in &directions {
            let qd = q.mul_vec3(d);
            // Full SH3 (including raw and +0.5 forms)
            let v_before = eval_sh_channel(dc, &rest, d).unwrap();
            let v_after = eval_sh_channel(dc, &rot_rest, qd).unwrap();
            assert!((v_before - v_after).abs() < 1e-12);

            // Isolate each degree l = 1, 2, 3 individually to verify no cross-band cancellation hides a bug.
            for (band_start, band_end) in [(0, 3), (3, 8), (8, 15)] {
                let mut solo = [0.0; 15];
                solo[band_start..band_end].copy_from_slice(&rest[band_start..band_end]);
                let solo_rot = sh_rot.rotate_rest_channel(&solo).unwrap();
                let before_band = eval_sh_raw_channel(0.0, &solo, d).unwrap();
                let after_band = eval_sh_raw_channel(0.0, &solo_rot, qd).unwrap();
                assert!(
                    (before_band - after_band).abs() < 1e-12,
                    "band [{band_start}..{band_end}] mismatch: {before_band} vs {after_band}"
                );
            }
        }
    }

    // 3) Composition: D(R1 * R2) == D(R1) * D(R2) across proper/reflection combinations.
    for &r1 in &orthogonal_ops[..8] {
        let d_r1 = ShRotation::from_orthogonal(r1).unwrap();
        for &r2 in &orthogonal_ops[3..9] {
            let d_r2 = ShRotation::from_orthogonal(r2).unwrap();
            let d_r12 = ShRotation::from_orthogonal(r1.mul_mat(&r2)).unwrap();
            assert!(max_diff_sq(&mat_mul_sq(d_r1.d1(), d_r2.d1()), d_r12.d1()) < 1e-13);
            assert!(max_diff_sq(&mat_mul_sq(d_r1.d2(), d_r2.d2()), d_r12.d2()) < 1e-13);
            assert!(max_diff_sq(&mat_mul_sq(d_r1.d3(), d_r2.d3()), d_r12.d3()) < 1e-13);
        }
    }
}

#[test]
fn sh_rejects_partial_band_counts_and_invalid_inputs() {
    for bad in [1, 2, 4, 5, 7, 9, 14, 16] {
        assert!(matches!(
            ShDegree::from_rest_per_channel(bad),
            Err(ContractError::InvalidShLayout { .. })
        ));
    }
    for bad in [1, 3, 6, 12, 15, 30, 44, 46] {
        assert!(matches!(
            ShDegree::from_rest_total_rgb(bad),
            Err(ContractError::InvalidShLayout { .. })
        ));
    }
    assert!(matches!(
        eval_sh_basis([0.0, 0.0, 0.0]),
        Err(ContractError::ZeroDirectionVector { .. })
    ));
    assert!(matches!(
        eval_sh_basis([f64::NAN, 0.0, 1.0]),
        Err(ContractError::NonFiniteValue { .. })
    ));
    let non_orth = Mat3::from_diagonal([2.0, 1.0, 1.0]);
    assert!(matches!(
        ShRotation::from_orthogonal(non_orth),
        Err(ContractError::NonOrthogonalMatrix { .. })
    ));
}

#[test]
fn gaussian_sample_room_probe_and_reflection_roundtrip() {
    // 1) Exact match against benchmarks/m0/manifest.json -> C1.room_probe
    let room_tx = SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Centimeter,
        [1.0, 0.0, 0.0],
    )
    .unwrap();
    let sample_src = GaussianSample::new(
        [-200.0, -100.0, 100.0],
        [0.0, 0.125, -0.25],
        Vec::new(),
        OpacityLogit::new(1.0).unwrap(),
        LogScale::new([1.0, 0.0, -1.0]).unwrap(),
        QuaternionWxyz::IDENTITY,
    )
    .unwrap();

    let sample_world = sample_src.transform_to_canonical(&room_tx).unwrap();
    assert!(vec3_dist(sample_world.position, [-1.0, 1.0, 1.0]) < 1e-14);
    assert!(
        vec3_dist(
            sample_world.log_scale.to_linear(),
            [0.027_182_818_284_590_453, 0.01, 0.003_678_794_411_714_423_4]
        ) < 1e-15
    );
    let expected_q = QuaternionWxyz::from_raw([
        std::f64::consts::FRAC_1_SQRT_2,
        -std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        0.0,
    ])
    .unwrap();
    assert!(sample_world.rotation.angular_error_deg(expected_q) < 1e-12);
    assert!((sample_world.opacity.to_alpha() - 0.731_058_578_630_004_9).abs() < 1e-15);

    let sample_back = sample_world.transform_to_source(&room_tx).unwrap();
    assert!(vec3_dist(sample_back.position, sample_src.position) < 1e-12);
    assert!(
        vec3_dist(
            sample_back.log_scale.as_log_array(),
            sample_src.log_scale.as_log_array()
        ) < 1e-14
    );
    assert!(sample_back.rotation.angular_error_deg(sample_src.rotation) < 1e-12);

    // 2) Full SH3 Gaussian under left-handed reflection frame (Y_UP_LH, mm, with origin_shift)
    let lh_tx = SourceTransform::from_convention(
        AxisConvention::Y_UP_LH,
        LengthUnit::Millimeter,
        [1000.0, -500.0, 250.0],
    )
    .unwrap()
    .with_origin_shift([1000.0, -500.0, 250.0])
    .unwrap();
    let sh_rest: Vec<f64> = (0..45).map(|i| ((i as f64) * 0.13 - 2.7) * 0.05).collect();
    let gs_lh = GaussianSample::new(
        [150.0, -220.0, 340.0],
        [0.4, -0.2, 0.6],
        sh_rest,
        OpacityLogit::new(0.75).unwrap(),
        LogScale::new([-2.0, -3.5, -5.0]).unwrap(),
        QuaternionWxyz::from_raw([0.6, -0.3, 0.5, 0.55]).unwrap(),
    )
    .unwrap();

    let gs_can = gs_lh.transform_to_canonical(&lh_tx).unwrap();
    // Exact covariance preservation: Sigma' = A * Sigma * A^T
    let a = lh_tx.linear();
    let expected_cov = a.mul_mat(&gs_lh.covariance()).mul_mat(&a.transpose());
    assert!(gs_can.covariance().max_abs_diff(&expected_cov) < 1e-13);

    // Exact view-dependent SH color preservation under reflection!
    let (_, q_refl) = lh_tx.similarity_decomposition().unwrap();
    let d_src = [2.0 / 7.0, -3.0 / 7.0, 6.0 / 7.0];
    let d_can = q_refl.mul_vec3(d_src);
    assert!(
        vec3_dist(
            gs_lh.eval_color(d_src).unwrap(),
            gs_can.eval_color(d_can).unwrap()
        ) < 1e-12
    );

    // Exact round-trip through shifted canonical frame
    let gs_shifted = gs_lh.transform_to_shifted_canonical(&lh_tx).unwrap();
    let gs_restored = gs_shifted.transform_from_shifted_canonical(&lh_tx).unwrap();
    assert!(vec3_dist(gs_restored.position, gs_lh.position) < 1e-11);
    assert!(gs_restored.rotation.angular_error_deg(gs_lh.rotation) < 1e-10);
    assert!(
        vec3_dist(
            gs_restored.log_scale.as_log_array(),
            gs_lh.log_scale.as_log_array()
        ) < 1e-12
    );
    for (a_c, b_c) in gs_restored.sh_rest.iter().zip(gs_lh.sh_rest.iter()) {
        assert!((a_c - b_c).abs() < 1e-12);
    }

    // 3) General non-uniform affine transform: verify covariance Sigma' = A * Sigma * A^T via 3x3 SVD
    let shear = Mat3::from_cols([[1.5, 0.2, 0.0], [0.0, 0.7, -0.3], [0.1, 0.0, 2.0]]);
    let affine_tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(shear, [0.5, -1.0, 2.0]),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let gs_aff = gs_lh.transform_to_canonical(&affine_tx).unwrap();
    let expected_aff_cov = shear
        .mul_mat(&gs_lh.covariance())
        .mul_mat(&shear.transpose());
    assert!(gs_aff.covariance().max_abs_diff(&expected_aff_cov) < 1e-12);
}

#[test]
fn gaussian_affine_shear_svd_is_scale_invariant_across_scales() {
    let a = Mat3::from_rows([[1.0, 1.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    let tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(a, [0.0; 3]),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let expected_cov_norm = a.mul_mat(&a.transpose());
    let phi = 0.5 * (1.0 + 5.0_f64.sqrt());
    let expected_angle_deg = 0.5 * 2.0_f64.atan().to_degrees();

    for s in [1e-8, 1.0, 1e8] {
        let sample = GaussianSample::new(
            [0.0; 3],
            [0.0; 3],
            Vec::new(),
            OpacityLogit::new(0.0).unwrap(),
            LogScale::from_linear([s, s, s]).unwrap(),
            QuaternionWxyz::IDENTITY,
        )
        .unwrap();

        let out = sample.transform_to_canonical(&tx).unwrap();
        let norm_sigma = out.log_scale.to_linear().map(|v| v / s);
        assert!(
            (norm_sigma[0] - phi).abs() < 1e-12,
            "s={s:e} sigma={norm_sigma:?}"
        );
        assert!(
            (norm_sigma[1] - 1.0).abs() < 1e-12,
            "s={s:e} sigma={norm_sigma:?}"
        );
        assert!(
            (norm_sigma[2] - 1.0 / phi).abs() < 1e-12,
            "s={s:e} sigma={norm_sigma:?}"
        );

        let norm_cov = out.covariance().scale(1.0 / (s * s));
        assert!(
            norm_cov.max_abs_diff(&expected_cov_norm) < 1e-11,
            "s={s:e} cov={:?}",
            norm_cov.cols
        );

        let r = out.rotation.to_rotation_matrix();
        let mut axis = r.col(0);
        if axis[0] < 0.0 {
            axis = [-axis[0], -axis[1], -axis[2]];
        }
        let theta_deg = axis[1].atan2(axis[0]).to_degrees();
        assert!(
            (theta_deg - expected_angle_deg).abs() < 1e-6,
            "s={s:e} theta={theta_deg} expected={expected_angle_deg}"
        );
    }
}
