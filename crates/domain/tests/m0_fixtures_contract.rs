use energon_domain::{
    ContractError, ContractStage, FrameMetadata, FrameRequirement, LengthUnit, PlyAssetKind,
    PlyShPolicy, ShDegree, SignedAxis, classify_ply_header, parse_ply_header, validate_obj_indices,
    validate_ply_bytes,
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
