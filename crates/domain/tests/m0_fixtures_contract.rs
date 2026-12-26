use energon_domain::{
    ContractError, ContractStage, FrameMetadata, FrameRequirement, LengthUnit, PlyAssetKind,
    PlyElement, PlyFormat, PlyHeader, PlyProperty, PlyScalarType, PlyShPolicy, ShDegree,
    SignedAxis, classify_ply_header, parse_ply_header, validate_obj_indices, validate_ply_bytes,
};
use std::fs;
use std::path::PathBuf;

fn benchmarks_m0_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("benchmarks")
        .join("m0")
}

#[test]
fn all_12_m0_negative_fixtures_are_rejected_with_exact_stage_and_reason() {
    let root = benchmarks_m0_dir();
    let neg_dir = root.join("negative");

    // Verify we test every single file present in benchmarks/m0/negative/.
    let mut disk_files: Vec<String> = fs::read_dir(&neg_dir)
        .expect("benchmarks/m0/negative must exist")
        .map(|entry| {
            entry
                .expect("readable entry")
                .file_name()
                .into_string()
                .expect("utf-8 filename")
        })
        .collect();
    disk_files.sort();
    assert_eq!(disk_files.len(), 12);

    struct Expectation<'a> {
        file: &'a str,
        frame: FrameMetadata,
        requirement: FrameRequirement,
        expected_stage: ContractStage,
        expected_reason: &'a str,
    }

    let cases = [
        Expectation {
            file: "ambiguous.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Classify,
            expected_reason: "ply_kind",
        },
        Expectation {
            file: "bad_index.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Parse,
            expected_reason: "index",
        },
        Expectation {
            file: "illegal.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Parse,
            expected_reason: "magic",
        },
        Expectation {
            file: "infinite.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Import,
            expected_reason: "nonfinite_opacity",
        },
        Expectation {
            file: "invalid.obj",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Parse,
            expected_reason: "index",
        },
        Expectation {
            file: "missing_transform.ply",
            frame: FrameMetadata::transform_unspecified(LengthUnit::Centimeter, SignedAxis::PosZ),
            requirement: FrameRequirement::WorldSpaceOperation,
            expected_stage: ContractStage::WorldCrop,
            expected_reason: "transform",
        },
        Expectation {
            file: "nan.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Import,
            expected_reason: "nonfinite_x",
        },
        Expectation {
            file: "partial_sh.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Classify,
            expected_reason: "sh_layout",
        },
        Expectation {
            file: "truncated_gs.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Parse,
            expected_reason: "length",
        },
        Expectation {
            file: "truncated_mesh.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Parse,
            expected_reason: "length",
        },
        Expectation {
            file: "unknown_units.ply",
            frame: FrameMetadata::unit_unspecified(SignedAxis::PosY),
            requirement: FrameRequirement::AbsoluteEdit,
            expected_stage: ContractStage::AbsoluteEdit,
            expected_reason: "units",
        },
        Expectation {
            file: "zero_quaternion.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Import,
            expected_reason: "zero_norm",
        },
    ];

    let mut tested_files: Vec<String> = cases.iter().map(|c| c.file.to_string()).collect();
    tested_files.sort();
    assert_eq!(tested_files, disk_files);

    for case in &cases {
        let path = neg_dir.join(case.file);
        let bytes = fs::read(&path).expect("read fixture bytes");

        let err = if case.file.ends_with(".obj") {
            let text = std::str::from_utf8(&bytes).expect("utf-8 obj");
            validate_obj_indices(text).expect_err("invalid.obj must fail")
        } else {
            validate_ply_bytes(&bytes, &case.frame, case.requirement, PlyShPolicy::M0Strict)
                .expect_err("negative ply fixture must fail")
        };

        assert_eq!(
            err.stage(),
            case.expected_stage,
            "stage mismatch for {}: got {:?}",
            case.file,
            err
        );
        assert_eq!(
            err.manifest_reason(),
            case.expected_reason,
            "reason mismatch for {}: got {:?}",
            case.file,
            err
        );

        // Also assert exact structured error variant for each fixture.
        match case.file {
            "ambiguous.ply" => assert!(matches!(err, ContractError::AmbiguousPlyKind { .. })),
            "bad_index.ply" | "invalid.obj" => {
                assert!(matches!(err, ContractError::IndexOutOfBounds { .. }))
            }
            "illegal.ply" => assert!(matches!(err, ContractError::InvalidMagic { .. })),
            "infinite.ply" => assert!(matches!(
                err,
                ContractError::NonFiniteValue {
                    field: "opacity",
                    index: Some(0)
                }
            )),
            "missing_transform.ply" => {
                assert!(matches!(err, ContractError::MissingTransform { .. }))
            }
            "nan.ply" => assert!(matches!(
                err,
                ContractError::NonFiniteValue {
                    field: "x",
                    index: Some(0)
                }
            )),
            "partial_sh.ply" => assert!(matches!(
                err,
                ContractError::InvalidShLayout {
                    rest_property_count: 1,
                    ..
                }
            )),
            "truncated_gs.ply" | "truncated_mesh.ply" => {
                assert!(matches!(err, ContractError::TruncatedPayload { .. }))
            }
            "unknown_units.ply" => assert!(matches!(err, ContractError::UnknownUnits { .. })),
            "zero_quaternion.ply" => assert!(matches!(
                err,
                ContractError::ZeroNormQuaternion { index: Some(0), .. }
            )),
            other => panic!("unexpected fixture {other}"),
        }
    }
}

#[test]
fn valid_mesh_and_gaussian_ply_headers_and_refuse_to_guess_edge_cases() {
    // 1) Valid bytes of unknown_units.ply succeed under canonical_world frame.
    let valid_mesh_bytes =
        fs::read(benchmarks_m0_dir().join("negative/unknown_units.ply")).unwrap();
    let summary = validate_ply_bytes(
        &valid_mesh_bytes,
        &FrameMetadata::canonical_world(),
        FrameRequirement::WorldSpaceOperation,
        PlyShPolicy::M0Strict,
    )
    .unwrap();
    assert_eq!(summary.kind, PlyAssetKind::Mesh);
    assert_eq!(summary.vertex_count, 3);
    assert_eq!(summary.face_count, 1);

    // 2) Valid bytes of missing_transform.ply succeed under canonical_world frame as SH0 Gaussian.
    let valid_gs_bytes =
        fs::read(benchmarks_m0_dir().join("negative/missing_transform.ply")).unwrap();
    let summary = validate_ply_bytes(
        &valid_gs_bytes,
        &FrameMetadata::canonical_world(),
        FrameRequirement::WorldSpaceOperation,
        PlyShPolicy::M0Strict,
    )
    .unwrap();
    assert_eq!(
        summary.kind,
        PlyAssetKind::Gaussian {
            sh_degree: ShDegree::Sh0
        }
    );
    assert_eq!(summary.vertex_count, 1);
    assert_eq!(summary.face_count, 0);

    // 3) Hybrid face + Gaussian header is rejected as ambiguous (refuse to guess).
    let hybrid = b"ply\nformat binary_little_endian 1.0\nelement vertex 1\n\
property float x\nproperty float y\nproperty float z\nproperty float opacity\n\
element face 1\nproperty list uchar int vertex_indices\nend_header\n";
    let hdr = parse_ply_header(hybrid).unwrap();
    assert!(matches!(
        classify_ply_header(&hdr, PlyShPolicy::M0Strict),
        Err(ContractError::AmbiguousPlyKind {
            has_faces: true,
            ..
        })
    ));

    // 4) Non-sequential f_rest indices are rejected as invalid SH layout.
    let non_seq = b"ply\nformat binary_little_endian 1.0\nelement vertex 1\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float f_rest_0\nproperty float f_rest_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
end_header\n";
    let hdr = parse_ply_header(non_seq).unwrap();
    assert!(matches!(
        classify_ply_header(&hdr, PlyShPolicy::CompleteSh0ToSh3),
        Err(ContractError::InvalidShLayout { .. })
    ));

    // 5) Complete SH1 (9 rest props) accepted under CompleteSh0ToSh3, rejected under M0Strict.
    let mut sh1_header = String::from(
        "ply\nformat binary_little_endian 1.0\nelement vertex 1\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n",
    );
    for i in 0..9 {
        sh1_header.push_str(&format!("property float f_rest_{i}\n"));
    }
    sh1_header.push_str(
        "property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\nend_header\n",
    );
    let hdr = parse_ply_header(sh1_header.as_bytes()).unwrap();
    assert!(matches!(
        classify_ply_header(&hdr, PlyShPolicy::M0Strict),
        Err(ContractError::InvalidShLayout {
            rest_property_count: 9,
            ..
        })
    ));
    assert_eq!(
        classify_ply_header(&hdr, PlyShPolicy::CompleteSh0ToSh3).unwrap(),
        PlyAssetKind::Gaussian {
            sh_degree: ShDegree::Sh1
        }
    );
}

#[test]
fn manifest_contains_all_c1_axial_and_non_axial_probes() {
    let manifest_text =
        fs::read_to_string(benchmarks_m0_dir().join("manifest.json")).expect("read manifest.json");
    for key in [
        "\"room_probe\"",
        "\"sh3_probe\"",
        "\"sh3_non_axial_probe\"",
        "\"sh3_non_axial_rotated_probe\"",
        "\"unit_unspecified\"",
        "\"transform_unspecified\"",
    ] {
        assert!(
            manifest_text.contains(key),
            "manifest.json missing expected C1 contract entry {key}"
        );
    }
}

fn build_ply(header_body: &str, payload: &[u8]) -> Vec<u8> {
    let mut out =
        format!("ply\nformat binary_little_endian 1.0\n{header_body}end_header\n").into_bytes();
    out.extend_from_slice(payload);
    out
}

fn valid_sh0_record(scales: [f32; 3], rot: [f32; 4]) -> [u8; 56] {
    let mut vals = [0.0f32; 14];
    vals[7] = scales[0];
    vals[8] = scales[1];
    vals[9] = scales[2];
    vals[10] = rot[0];
    vals[11] = rot[1];
    vals[12] = rot[2];
    vals[13] = rot[3];
    let mut bytes = [0u8; 56];
    for (i, v) in vals.iter().enumerate() {
        bytes[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
    }
    bytes
}

#[test]
fn ply_rejects_duplicate_elements_and_properties_in_bytes_and_direct_headers() {
    let gs_props = "property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n";
    let face = "element face 0\nproperty list uchar int vertex_indices\n";
    let valid_rec = valid_sh0_record([0.0; 3], [1.0, 0.0, 0.0, 0.0]);

    // 1) Duplicate vertex elements (Mesh + GS)
    let dup_vertex = build_ply(
        &format!(
            "element vertex 3\nproperty float x\nproperty float y\nproperty float z\n\
element vertex 1\n{gs_props}element face 1\nproperty list uchar int vertex_indices\n"
        ),
        &[0u8; 49],
    );
    let err = parse_ply_header(&dup_vertex).unwrap_err();
    assert!(matches!(err, ContractError::MalformedHeader { .. }));
    assert_eq!(err.code(), "malformed_header");
    assert_eq!(
        validate_ply_bytes(
            &dup_vertex,
            &FrameMetadata::canonical_world(),
            FrameRequirement::ImportOnly,
            PlyShPolicy::M0Strict
        )
        .unwrap_err(),
        err
    );

    // 2) Duplicate face element
    let dup_face = build_ply(
        &format!(
            "element vertex 1\nproperty float x\nproperty float y\nproperty float z\n\
{face}element face 1\nproperty list uchar int vertex_indices\n"
        ),
        &[0u8; 12],
    );
    assert!(matches!(
        parse_ply_header(&dup_face),
        Err(ContractError::MalformedHeader { .. })
    ));

    // 3) Duplicate rot_0 property: rejected deterministically regardless of payload order.
    let mut dup_first_valid = valid_rec.to_vec();
    dup_first_valid.extend_from_slice(&0.0f32.to_le_bytes());
    let mut dup_first_zero = valid_sh0_record([0.0; 3], [0.0, 0.0, 0.0, 0.0]).to_vec();
    dup_first_zero.extend_from_slice(&1.0f32.to_le_bytes());

    let h_dup_rot = format!("element vertex 1\n{gs_props}property float rot_0\n");
    let e1 = validate_ply_bytes(
        &build_ply(&h_dup_rot, &dup_first_valid),
        &FrameMetadata::canonical_world(),
        FrameRequirement::ImportOnly,
        PlyShPolicy::M0Strict,
    )
    .unwrap_err();
    let e2 = validate_ply_bytes(
        &build_ply(&h_dup_rot, &dup_first_zero),
        &FrameMetadata::canonical_world(),
        FrameRequirement::ImportOnly,
        PlyShPolicy::M0Strict,
    )
    .unwrap_err();
    assert_eq!(e1, e2);
    assert!(matches!(e1, ContractError::MalformedHeader { .. }));

    // 4) Direct PlyHeader (bypassing parse_ply_header) still rejects duplicate elements and properties.
    let direct_dup_elem = PlyHeader {
        format: PlyFormat::BinaryLittleEndian1_0,
        elements: vec![
            PlyElement {
                name: "vertex".to_string(),
                count: 1,
                properties: vec![
                    PlyProperty::Scalar {
                        ty: PlyScalarType::Float,
                        name: "x".to_string(),
                    },
                    PlyProperty::Scalar {
                        ty: PlyScalarType::Float,
                        name: "y".to_string(),
                    },
                    PlyProperty::Scalar {
                        ty: PlyScalarType::Float,
                        name: "z".to_string(),
                    },
                ],
            },
            PlyElement {
                name: "vertex".to_string(),
                count: 0,
                properties: Vec::new(),
            },
        ],
        payload_offset: 0,
    };
    assert!(matches!(
        classify_ply_header(&direct_dup_elem, PlyShPolicy::M0Strict),
        Err(ContractError::MalformedHeader { .. })
    ));

    let direct_dup_prop = PlyHeader {
        format: PlyFormat::BinaryLittleEndian1_0,
        elements: vec![PlyElement {
            name: "vertex".to_string(),
            count: 1,
            properties: vec![
                PlyProperty::Scalar {
                    ty: PlyScalarType::Float,
                    name: "x".to_string(),
                },
                PlyProperty::Scalar {
                    ty: PlyScalarType::Float,
                    name: "x".to_string(),
                },
            ],
        }],
        payload_offset: 0,
    };
    assert!(matches!(
        classify_ply_header(&direct_dup_prop, PlyShPolicy::M0Strict),
        Err(ContractError::MalformedHeader { .. })
    ));

    // 5) Valid swapped property order (rot_* before x/y/z) classifies and validates cleanly.
    let swapped_header = "element vertex 1\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
property float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float opacity\nproperty float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float x\nproperty float y\nproperty float z\n";
    let mut swapped_payload = [0u8; 56];
    swapped_payload[0..4].copy_from_slice(&1.0f32.to_le_bytes()); // rot_0 = 1
    let summary = validate_ply_bytes(
        &build_ply(swapped_header, &swapped_payload),
        &FrameMetadata::canonical_world(),
        FrameRequirement::ImportOnly,
        PlyShPolicy::M0Strict,
    )
    .unwrap();
    assert_eq!(
        summary.kind,
        PlyAssetKind::Gaussian {
            sh_degree: ShDegree::Sh0
        }
    );
}

#[test]
fn ply_comment_end_header_and_crlf_line_scanning() {
    let gs = "element vertex 1\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n";
    let face = "element face 0\nproperty list uchar int vertex_indices\n";
    let rec = valid_sh0_record([0.0; 3], [1.0, 0.0, 0.0, 0.0]);

    // (a) Valid header containing `comment end_header` before the real `end_header` (LF).
    let valid_lf = build_ply(&format!("comment end_header\n{gs}"), &rec);
    let summary = validate_ply_bytes(
        &valid_lf,
        &FrameMetadata::canonical_world(),
        FrameRequirement::ImportOnly,
        PlyShPolicy::M0Strict,
    )
    .unwrap();
    assert_eq!(
        summary.kind,
        PlyAssetKind::Gaussian {
            sh_degree: ShDegree::Sh0
        }
    );

    // (a-crlf) Valid header with CRLF line endings, blank lines, and `comment end_header`.
    let crlf_header = format!(
        "ply\r\nformat binary_little_endian 1.0\r\n\r\ncomment end_header\r\ncomment note\r\n{}end_header\r\n",
        gs.replace('\n', "\r\n")
    );
    let mut valid_crlf = crlf_header.into_bytes();
    valid_crlf.extend_from_slice(&rec);
    let summary_crlf = validate_ply_bytes(
        &valid_crlf,
        &FrameMetadata::canonical_world(),
        FrameRequirement::ImportOnly,
        PlyShPolicy::M0Strict,
    )
    .unwrap();
    assert_eq!(
        summary_crlf.kind,
        PlyAssetKind::Gaussian {
            sh_degree: ShDegree::Sh0
        }
    );

    // (b) Header with `comment end_header` and NO standalone `end_header` -> malformed_header.
    let mut missing_end =
        format!("ply\nformat binary_little_endian 1.0\n{gs}comment end_header\n").into_bytes();
    missing_end.extend_from_slice(&rec);
    let err = validate_ply_bytes(
        &missing_end,
        &FrameMetadata::canonical_world(),
        FrameRequirement::ImportOnly,
        PlyShPolicy::M0Strict,
    )
    .unwrap_err();
    assert!(matches!(err, ContractError::MalformedHeader { .. }));
    assert_eq!(err.code(), "malformed_header");
    assert_eq!(err.stage(), ContractStage::Parse);

    // (c) `comment end_header` before `element face` does not hide `face` -> AmbiguousPlyKind.
    let hides_face = build_ply(&format!("{gs}comment end_header\n{face}"), &rec);
    let err_face = validate_ply_bytes(
        &hides_face,
        &FrameMetadata::canonical_world(),
        FrameRequirement::ImportOnly,
        PlyShPolicy::M0Strict,
    )
    .unwrap_err();
    assert!(matches!(
        err_face,
        ContractError::AmbiguousPlyKind {
            has_faces: true,
            ..
        }
    ));

    // (d) `end_header trailing` is NOT a standalone `end_header` terminator -> malformed_header.
    let mut trailing =
        format!("ply\nformat binary_little_endian 1.0\n{gs}end_header trailing\n").into_bytes();
    trailing.extend_from_slice(&rec);
    assert!(matches!(
        parse_ply_header(&trailing),
        Err(ContractError::MalformedHeader { .. })
    ));
}

#[test]
fn ply_gaussian_scale_overflow_and_underflow_rejected_on_all_axes_with_record_index() {
    let header_two = "element vertex 2\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n";
    let ok_rec = valid_sh0_record([-4.0, -5.0, -6.0], [1.0, 0.0, 0.0, 0.0]);

    // Normal scales pass cleanly.
    let mut good_payload = Vec::with_capacity(112);
    good_payload.extend_from_slice(&ok_rec);
    good_payload.extend_from_slice(&ok_rec);
    assert!(
        validate_ply_bytes(
            &build_ply(header_two, &good_payload),
            &FrameMetadata::canonical_world(),
            FrameRequirement::ImportOnly,
            PlyShPolicy::M0Strict
        )
        .is_ok()
    );

    // Overflow (+1000) and underflow (-1000) rejected on every axis with exact record index & stage.
    for axis in 0..3 {
        for bad_val in [1000.0f32, -1000.0f32] {
            let mut bad_scales = [-4.0f32, -5.0f32, -6.0f32];
            bad_scales[axis] = bad_val;
            let bad_rec = valid_sh0_record(bad_scales, [1.0, 0.0, 0.0, 0.0]);

            // Record 1 fails while record 0 is valid.
            let mut payload = Vec::with_capacity(112);
            payload.extend_from_slice(&ok_rec);
            payload.extend_from_slice(&bad_rec);

            let err = validate_ply_bytes(
                &build_ply(header_two, &payload),
                &FrameMetadata::canonical_world(),
                FrameRequirement::ImportOnly,
                PlyShPolicy::M0Strict,
            )
            .unwrap_err();
            assert_eq!(err.stage(), ContractStage::Import);
            assert_eq!(err.code(), "invalid_scale");
            assert!(
                matches!(
                    err,
                    ContractError::InvalidScale {
                        value,
                        index: Some(1),
                        ..
                    } if (value - f64::from(bad_val)).abs() == 0.0
                ),
                "axis={axis} bad_val={bad_val} got={err:?}"
            );
        }
    }
}
