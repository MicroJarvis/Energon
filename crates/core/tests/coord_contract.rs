use energon_core::coord::{
    AxisConvention, CANONICAL_FORWARD, CANONICAL_HANDEDNESS, CANONICAL_UNIT, CANONICAL_UP,
    FrameMetadata, Handedness, LengthUnit, Mat3, Mat4, SignedAxis, SourceTransform, cross3, dot3,
    norm3, normalize3,
};
use energon_core::error::{ContractError, ContractStage};

fn vec3_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    norm3([a[0] - b[0], a[1] - b[1], a[2] - b[2]])
}

#[test]
fn canonical_frame_constants_are_frozen() {
    assert_eq!(CANONICAL_HANDEDNESS, Handedness::RightHanded);
    assert_eq!(CANONICAL_UP, SignedAxis::PosY);
    assert_eq!(CANONICAL_FORWARD, SignedAxis::PosZ);
    assert_eq!(CANONICAL_UNIT, LengthUnit::Meter);
}

#[test]
fn length_unit_conversions_and_strict_parsing() {
    let units = [
        ("m", LengthUnit::Meter, 1.0),
        ("cm", LengthUnit::Centimeter, 0.01),
        ("mm", LengthUnit::Millimeter, 0.001),
        ("um", LengthUnit::Micrometer, 1e-6),
        ("km", LengthUnit::Kilometer, 1000.0),
        ("in", LengthUnit::Inch, 0.0254),
        ("ft", LengthUnit::Foot, 0.3048),
    ];
    for (sym, expected, meters) in units {
        let parsed = LengthUnit::from_str_strict(sym).unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(parsed.as_str(), sym);
        assert!((parsed.meters_per_unit() - meters).abs() < 1e-15);
        let to_m = parsed.convert_to(12.5, LengthUnit::Meter).unwrap();
        let back = LengthUnit::Meter.convert_to(to_m, parsed).unwrap();
        assert!((back - 12.5).abs() < 1e-12);
    }

    assert!(matches!(
        LengthUnit::from_str_strict(""),
        Err(ContractError::UnsupportedUnit { .. })
    ));
    assert!(matches!(
        LengthUnit::from_str_strict("yards"),
        Err(ContractError::UnsupportedUnit { .. })
    ));
    assert!(matches!(
        LengthUnit::Meter.convert_to(f64::NAN, LengthUnit::Millimeter),
        Err(ContractError::NonFiniteValue { .. })
    ));
}

#[test]
fn m0_room_golden_probe_transform_and_inverse() {
    // Exact columns from benchmarks/m0/manifest.json -> frames.room
    let room_fwd = Mat4::from_cols([
        [0.01, 0.0, 0.0, 0.0],
        [0.0, 0.0, -0.01, 0.0],
        [0.0, 0.01, 0.0, 0.0],
        [1.0, 0.0, 0.0, 1.0],
    ]);
    let room_inv = Mat4::from_cols([
        [100.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 100.0, 0.0],
        [0.0, -100.0, 0.0, 0.0],
        [-100.0, 0.0, 0.0, 1.0],
    ]);

    let tx_pair = SourceTransform::from_matrix_pair(
        room_fwd,
        room_inv,
        LengthUnit::Centimeter,
        SignedAxis::PosZ,
    )
    .unwrap();
    let tx_conv = SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Centimeter,
        [1.0, 0.0, 0.0],
    )
    .unwrap();
    assert!(
        tx_pair
            .source_to_canonical()
            .max_abs_diff(&tx_conv.source_to_canonical())
            < 1e-15
    );
    assert!(
        tx_pair
            .canonical_to_source()
            .max_abs_diff(&tx_conv.canonical_to_source())
            < 1e-12
    );
    assert!(!tx_pair.flips_handedness());
    assert_eq!(tx_pair.source_handedness(), Handedness::RightHanded);

    // benchmarks/m0/manifest.json -> C1.room_probe
    let src_pt = [-200.0, -100.0, 100.0];
    let world_pt = tx_pair.source_to_world_point(src_pt).unwrap();
    assert!(vec3_dist(world_pt, [-1.0, 1.0, 1.0]) < 1e-14);
    let back_pt = tx_pair.world_to_source_point(world_pt).unwrap();
    assert!(vec3_dist(back_pt, src_pt) < 1e-12);

    let src_n = [0.0, 0.0, 1.0];
    let world_n = tx_pair.source_to_world_normal(src_n).unwrap();
    assert!(vec3_dist(world_n, [0.0, 1.0, 0.0]) < 1e-14);
    let back_n = tx_pair.world_to_source_normal(world_n).unwrap();
    assert!(vec3_dist(back_n, src_n) < 1e-14);
}

#[test]
fn all_48_signed_axis_permutations_roundtrip_and_winding_consistency() {
    let all_axes = [
        SignedAxis::PosX,
        SignedAxis::NegX,
        SignedAxis::PosY,
        SignedAxis::NegY,
        SignedAxis::PosZ,
        SignedAxis::NegZ,
    ];
    let mut valid_count = 0usize;
    let mut rh_count = 0usize;
    let mut lh_count = 0usize;

    let tri_src = [[12.0, -5.0, 3.0], [15.0, -1.0, 4.0], [11.0, -2.0, 9.0]];
    let e1 = [
        tri_src[1][0] - tri_src[0][0],
        tri_src[1][1] - tri_src[0][1],
        tri_src[1][2] - tri_src[0][2],
    ];
    let e2 = [
        tri_src[2][0] - tri_src[0][0],
        tri_src[2][1] - tri_src[0][1],
        tri_src[2][2] - tri_src[0][2],
    ];
    let n_src = normalize3(cross3(e1, e2)).unwrap();

    for &ax in &all_axes {
        for &ay in &all_axes {
            for &az in &all_axes {
                let Ok(conv) = AxisConvention::new(ax, ay, az) else {
                    continue;
                };
                valid_count += 1;
                if conv.is_reflection() {
                    lh_count += 1;
                } else {
                    rh_count += 1;
                }

                let tx = SourceTransform::from_convention(
                    conv,
                    LengthUnit::Millimeter,
                    [2.5, -1.25, 0.75],
                )
                .unwrap();
                assert_eq!(tx.flips_handedness(), conv.is_reflection());

                // Point round-trip
                let tri_world: [[f64; 3]; 3] = [
                    tx.source_to_world_point(tri_src[0]).unwrap(),
                    tx.source_to_world_point(tri_src[1]).unwrap(),
                    tx.source_to_world_point(tri_src[2]).unwrap(),
                ];
                for i in 0..3 {
                    let back = tx.world_to_source_point(tri_world[i]).unwrap();
                    assert!(vec3_dist(back, tri_src[i]) < 1e-11);
                }

                // Covariant normal matches wound triangle normal in canonical right-handed frame
                let n_world = tx.source_to_world_normal(n_src).unwrap();
                let n_back = tx.world_to_source_normal(n_world).unwrap();
                assert!(vec3_dist(n_back, n_src) < 1e-13);

                let idx = tx.transform_triangle_winding([0, 1, 2]);
                let p0 = tri_world[idx[0] as usize];
                let p1 = tri_world[idx[1] as usize];
                let p2 = tri_world[idx[2] as usize];
                let geometric_n = normalize3(cross3(
                    [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]],
                    [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]],
                ))
                .unwrap();
                assert!(
                    vec3_dist(geometric_n, n_world) < 1e-13,
                    "winding/normal mismatch for {conv:?}: geom={geometric_n:?} cov={n_world:?}"
                );

                // Frame conjugation round-trip
                let local_frame = Mat4::from_linear_translation(
                    Mat3::from_cols([[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]),
                    [3.0, -4.0, 5.0],
                );
                let world_frame = tx.transform_frame_to_world(local_frame).unwrap();
                let back_frame = tx.transform_frame_to_source(world_frame).unwrap();
                assert!(local_frame.max_abs_diff(&back_frame) < 1e-11);
            }
        }
    }

    assert_eq!(valid_count, 48);
    assert_eq!(rh_count, 24);
    assert_eq!(lh_count, 24);
}

#[test]
fn non_uniform_and_sheared_affine_covariant_normal_orthogonality() {
    let linear = Mat3::from_cols([[2.0, 0.3, -0.1], [0.0, 0.5, 0.4], [0.25, -0.2, 3.0]]);
    let tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(linear, [10.0, -20.0, 30.0]),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();

    let t1 = [1.0, 2.0, -0.5];
    let t2 = [-0.7, 0.4, 1.3];
    let n_src = normalize3(cross3(t1, t2)).unwrap();

    let t1_w = tx.source_to_world_vector(t1).unwrap();
    let t2_w = tx.source_to_world_vector(t2).unwrap();
    let n_w = tx.source_to_world_normal(n_src).unwrap();

    assert!(dot3(t1_w, n_w).abs() < 1e-13);
    assert!(dot3(t2_w, n_w).abs() < 1e-13);

    let n_back = tx.world_to_source_normal(n_w).unwrap();
    assert!(vec3_dist(n_back, n_src) < 1e-13);
}

#[test]
fn origin_shift_preserves_large_coordinate_precision() {
    let origin_shift = [12_345_678.0, -9_876_543.0, 4_567_890.0];
    let tx = SourceTransform::from_convention(
        AxisConvention::OPENCV_Y_DOWN_Z_FWD_RH,
        LengthUnit::Meter,
        [0.0, 0.0, 0.0],
    )
    .unwrap()
    .with_origin_shift(origin_shift)
    .unwrap();

    // Point near origin_shift in canonical world meters
    let p_src = [12_345_678.125, 9_876_542.75, -4_567_890.5];
    let p_shifted = tx.source_to_shifted_point(p_src).unwrap();
    assert!(vec3_dist(p_shifted, [0.125, 0.25, 0.5]) < 1e-9);

    // Storing shifted point in f32 keeps exact 1/8 m increments without jitter
    let p_f32 = [
        p_shifted[0] as f32,
        p_shifted[1] as f32,
        p_shifted[2] as f32,
    ];
    let restored = tx
        .shifted_to_source_point([
            f64::from(p_f32[0]),
            f64::from(p_f32[1]),
            f64::from(p_f32[2]),
        ])
        .unwrap();
    assert!(vec3_dist(restored, p_src) < 1e-9);
}

#[test]
fn frame_metadata_refuses_to_guess_missing_units_or_transform() {
    let no_units = FrameMetadata::unit_unspecified(SignedAxis::PosY);
    let err = no_units.require_unit("absolute_edit").unwrap_err();
    assert_eq!(err.stage(), ContractStage::AbsoluteEdit);
    assert_eq!(err.code(), "unit_unknown");
    assert_eq!(err.manifest_reason(), "units");

    let no_tx = FrameMetadata::transform_unspecified(LengthUnit::Centimeter, SignedAxis::PosZ);
    assert_eq!(
        no_tx.require_unit("absolute_edit").unwrap(),
        LengthUnit::Centimeter
    );
    let err = no_tx.require_source_transform("world_crop").unwrap_err();
    assert_eq!(err.stage(), ContractStage::WorldCrop);
    assert_eq!(err.code(), "missing_transform");
    assert_eq!(err.manifest_reason(), "transform");
}

#[test]
fn invalid_matrices_and_conventions_are_rejected() {
    // Singular matrix
    let singular = Mat4::from_linear_translation(
        Mat3::from_cols([[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 0.0, 1.0]]),
        [0.0; 3],
    );
    assert!(matches!(
        SourceTransform::from_matrix(singular, LengthUnit::Meter, SignedAxis::PosY),
        Err(ContractError::SingularTransform { .. })
    ));

    // Non-affine matrix (perspective bottom row)
    let mut non_affine = Mat4::IDENTITY;
    non_affine.cols[0][3] = 0.5;
    assert!(matches!(
        SourceTransform::from_matrix(non_affine, LengthUnit::Meter, SignedAxis::PosY),
        Err(ContractError::NonAffineMatrix)
    ));

    // Mismatched inverse pair
    let mismatched = Mat4::from_linear_translation(Mat3::IDENTITY, [1.0, 0.0, 0.0]);
    assert!(matches!(
        SourceTransform::from_matrix_pair(
            Mat4::IDENTITY,
            mismatched,
            LengthUnit::Meter,
            SignedAxis::PosY
        ),
        Err(ContractError::InverseTransformMismatch { .. })
    ));

    // Duplicate axes in AxisConvention
    assert!(matches!(
        AxisConvention::new(SignedAxis::PosX, SignedAxis::NegX, SignedAxis::PosZ),
        Err(ContractError::InvalidAxisConvention { .. })
    ));

    // Zero normal vector
    let id = SourceTransform::identity();
    assert!(matches!(
        id.source_to_world_normal([0.0, 0.0, 0.0]),
        Err(ContractError::ZeroDirectionVector { .. })
    ));
}

#[test]
fn mat3_svd_and_polar_decomposition_accuracy() {
    let cases = [
        // Proper positive-det non-uniform + shear
        Mat3::from_cols([[1.8, -0.4, 0.7], [0.2, 0.9, -0.5], [-0.3, 0.6, 2.2]]),
        // Improper negative-det (reflection + shear)
        Mat3::from_cols([[-1.5, 0.3, -0.2], [0.4, 2.1, 0.5], [0.1, -0.7, 0.8]]),
        // Isotropic scaling
        Mat3::from_diagonal([3.0, 3.0, 3.0]),
    ];

    for a in cases {
        let (u, sigma, v) = a.svd_3x3().unwrap();
        assert!(u.orthogonality_error() < 1e-12);
        assert!(v.orthogonality_error() < 1e-12);
        assert!(v.determinant() > 0.0);
        let reconstructed = u
            .mul_mat(&Mat3::from_diagonal(sigma))
            .mul_mat(&v.transpose());
        assert!(a.max_abs_diff(&reconstructed) < 1e-12);

        let (q, s) = a.polar_decomposition().unwrap();
        assert!(q.orthogonality_error() < 1e-12);
        assert_eq!(q.determinant().signum(), a.determinant().signum());
        assert!(s.max_abs_diff(&s.transpose()) < 1e-12);
        assert!(a.max_abs_diff(&q.mul_mat(&s)) < 1e-12);
    }
}

#[test]
fn all_48_signed_axis_permutations_in_micrometers_and_singular_controls() {
    let all_axes = [
        SignedAxis::PosX,
        SignedAxis::NegX,
        SignedAxis::PosY,
        SignedAxis::NegY,
        SignedAxis::PosZ,
        SignedAxis::NegZ,
    ];

    for unit in [LengthUnit::Micrometer, LengthUnit::Kilometer] {
        let mut accepted = 0usize;
        for &ax in &all_axes {
            for &ay in &all_axes {
                for &az in &all_axes {
                    let Ok(conv) = AxisConvention::new(ax, ay, az) else {
                        continue;
                    };
                    let tx = SourceTransform::from_convention(conv, unit, [0.5, -0.25, 1.25])
                        .expect("orthogonal signed permutation must be invertible at any unit");
                    accepted += 1;

                    let src_pt = [1_000_000.0, -500_000.0, 250_000.0];
                    let world_pt = tx.source_to_world_point(src_pt).unwrap();
                    let back_pt = tx.world_to_source_point(world_pt).unwrap();
                    assert!(
                        vec3_dist(back_pt, src_pt) < 1e-6,
                        "unit={unit:?} conv={conv:?} back={back_pt:?}"
                    );

                    let src_n = normalize3([2.0, -3.0, 6.0]).unwrap();
                    let world_n = tx.source_to_world_normal(src_n).unwrap();
                    let back_n = tx.world_to_source_normal(world_n).unwrap();
                    assert!(vec3_dist(back_n, src_n) < 1e-12);
                }
            }
        }
        assert_eq!(accepted, 48);
    }

    // Specific micrometer sanity check: 1e6 um == 1.0 m.
    let tx_um = SourceTransform::from_convention(
        AxisConvention::CANONICAL_Y_UP_RH,
        LengthUnit::Micrometer,
        [0.0; 3],
    )
    .unwrap();
    let world = tx_um.source_to_world_point([1e6, 0.0, 0.0]).unwrap();
    assert!(vec3_dist(world, [1.0, 0.0, 0.0]) < 1e-15);

    // True singular and genuinely ill-conditioned matrices remain strictly rejected.
    let singular_cases = [
        // Zero matrix
        Mat3::from_cols([[0.0; 3]; 3]),
        // Zero column (rank-2)
        Mat3::from_cols([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.0]]),
        // Zero row (rank-2)
        Mat3::from_rows([[1.0, 2.0, 3.0], [0.0, 0.0, 0.0], [4.0, 5.0, 6.0]]),
        // Rank-1
        Mat3::from_cols([[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [-1.0, -2.0, -3.0]]),
        // Genuinely ill-conditioned (relative det = 1e-16 <= 1e-15)
        Mat3::from_diagonal([1.0, 1.0, 1e-16]),
    ];
    for m in singular_cases {
        assert!(
            matches!(
                m.try_inverse(),
                Err(ContractError::SingularTransform { .. })
            ),
            "expected SingularTransform for {m:?}"
        );
    }
}

#[test]
fn svd_3x3_is_scale_invariant_under_shear() {
    let shear = Mat3::from_rows([[1.0, 1.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    let phi = 0.5 * (1.0 + 5.0_f64.sqrt());
    let expected_angle_deg = 0.5 * 2.0_f64.atan().to_degrees();

    for scale in [1e-30, 1e-8, 1.0, 1e8, 1e30] {
        let m = shear.scale(scale);
        let (u, sigma, v) = m.svd_3x3().unwrap();
        assert!(u.orthogonality_error() < 1e-13);
        assert!(v.orthogonality_error() < 1e-13);

        let norm_sigma = [sigma[0] / scale, sigma[1] / scale, sigma[2] / scale];
        assert!((norm_sigma[0] - phi).abs() < 1e-12);
        assert!((norm_sigma[1] - 1.0).abs() < 1e-12);
        assert!((norm_sigma[2] - 1.0 / phi).abs() < 1e-12);

        // Principal axis u_0 direction up to sign (u_0 and -u_0 define the same axis).
        let mut u0 = u.col(0);
        if u0[0] < 0.0 {
            u0 = [-u0[0], -u0[1], -u0[2]];
        }
        let angle_deg = u0[1].atan2(u0[0]).to_degrees();
        assert!(
            (angle_deg - expected_angle_deg).abs() < 1e-10,
            "scale={scale:e}: angle={angle_deg}, expected={expected_angle_deg}"
        );

        let reconstructed = u
            .mul_mat(&Mat3::from_diagonal(norm_sigma))
            .mul_mat(&v.transpose());
        assert!(shear.max_abs_diff(&reconstructed) < 1e-12);
    }
}
