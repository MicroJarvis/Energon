use energon_core::{Column, PAGE_LEN};
use energon_domain::{
    AxisConvention, ContractError, ContractStage, FrameMetadata, FrameRequirement, GaussianColumns,
    GaussianPlyExportOptions, GaussianPlyImportOptions, GaussianSample, Gaussians, LengthUnit,
    LogScale, Mat3, Mat4, OpacityLogit, PlyShPolicy, QuaternionWxyz, SH3_REST_TOTAL_RGB, ShDegree,
    SignedAxis, SourceTransform, eval_sh_rgb, parse_ply_header, read_gaussian_ply_bytes,
    read_gaussian_ply_path, read_gaussian_ply_reader, validate_ply_bytes, write_gaussian_ply_bytes,
    write_gaussian_ply_document_bytes, write_gaussian_ply_path, write_gaussian_ply_writer,
};
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn benchmarks_m0_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("benchmarks")
        .join("m0")
}

fn temp_test_file(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "energon_c4_{tag}_{}_{nanos}.ply",
        std::process::id()
    ))
}

#[derive(Clone, Debug)]
struct RawGaussian {
    pos: [f32; 3],
    dc: [f32; 3],
    rest: Vec<f32>,
    opacity: f32,
    scale: [f32; 3],
    rot: [f32; 4],
}

fn build_standard_gaussian_ply(records: &[RawGaussian], rest_count: usize) -> Vec<u8> {
    let mut header = format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {}\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n",
        records.len()
    );
    for i in 0..rest_count {
        header.push_str(&format!("property float f_rest_{i}\n"));
    }
    header.push_str(
        "property float opacity\n\
property float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
end_header\n",
    );
    let mut out = header.into_bytes();
    for r in records {
        assert_eq!(r.rest.len(), rest_count);
        for v in r.pos {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in r.dc {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &r.rest {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&r.opacity.to_le_bytes());
        for v in r.scale {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in r.rot {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

fn parse_raw_standard_records(bytes: &[u8], rest_count: usize) -> Vec<RawGaussian> {
    let header = parse_ply_header(bytes).expect("valid exported ply header");
    let vertex = header.element("vertex").expect("vertex element");
    let payload = &bytes[header.payload_offset..];
    let floats_per_row = 14 + rest_count;
    let stride = floats_per_row * 4;
    assert_eq!(payload.len(), vertex.count * stride);

    let read_f32 = |off: usize| f32::from_le_bytes(payload[off..off + 4].try_into().unwrap());
    let mut out = Vec::with_capacity(vertex.count);
    for i in 0..vertex.count {
        let base = i * stride;
        let pos = [read_f32(base), read_f32(base + 4), read_f32(base + 8)];
        let dc = [
            read_f32(base + 12),
            read_f32(base + 16),
            read_f32(base + 20),
        ];
        let mut rest = Vec::with_capacity(rest_count);
        for k in 0..rest_count {
            rest.push(read_f32(base + 24 + k * 4));
        }
        let tail = base + 24 + rest_count * 4;
        let opacity = read_f32(tail);
        let scale = [read_f32(tail + 4), read_f32(tail + 8), read_f32(tail + 12)];
        let rot = [
            read_f32(tail + 16),
            read_f32(tail + 20),
            read_f32(tail + 24),
            read_f32(tail + 28),
        ];
        out.push(RawGaussian {
            pos,
            dc,
            rest,
            opacity,
            scale,
            rot,
        });
    }
    out
}

#[derive(Debug, Default)]
struct RoundTripMetrics {
    max_center_abs: f64,
    max_center_rel: f64,
    max_quat_deg: f64,
    max_scale_abs: f64,
    max_opacity_abs: f64,
    max_dc_abs: f64,
    max_rest_abs: f64,
}

fn compare_raw_records(expected: &[RawGaussian], actual: &[RawGaussian]) -> RoundTripMetrics {
    assert_eq!(expected.len(), actual.len());
    let mut m = RoundTripMetrics::default();
    for (a, b) in expected.iter().zip(actual.iter()) {
        let dx = f64::from(a.pos[0]) - f64::from(b.pos[0]);
        let dy = f64::from(a.pos[1]) - f64::from(b.pos[1]);
        let dz = f64::from(a.pos[2]) - f64::from(b.pos[2]);
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        let mag = (f64::from(a.pos[0]).powi(2)
            + f64::from(a.pos[1]).powi(2)
            + f64::from(a.pos[2]).powi(2))
        .sqrt()
        .max(1.0);
        m.max_center_abs = m.max_center_abs.max(dist);
        m.max_center_rel = m.max_center_rel.max(dist / mag);

        let qa = QuaternionWxyz::from_raw([
            f64::from(a.rot[0]),
            f64::from(a.rot[1]),
            f64::from(a.rot[2]),
            f64::from(a.rot[3]),
        ])
        .unwrap();
        let qb = QuaternionWxyz::from_raw([
            f64::from(b.rot[0]),
            f64::from(b.rot[1]),
            f64::from(b.rot[2]),
            f64::from(b.rot[3]),
        ])
        .unwrap();
        m.max_quat_deg = m.max_quat_deg.max(qa.angular_error_deg(qb));

        for i in 0..3 {
            m.max_scale_abs = m
                .max_scale_abs
                .max((f64::from(a.scale[i]) - f64::from(b.scale[i])).abs());
            m.max_dc_abs = m
                .max_dc_abs
                .max((f64::from(a.dc[i]) - f64::from(b.dc[i])).abs());
        }
        m.max_opacity_abs = m
            .max_opacity_abs
            .max((f64::from(a.opacity) - f64::from(b.opacity)).abs());

        assert_eq!(a.rest.len(), b.rest.len());
        for (&ra, &rb) in a.rest.iter().zip(b.rest.iter()) {
            m.max_rest_abs = m.max_rest_abs.max((f64::from(ra) - f64::from(rb)).abs());
        }
    }
    m
}

fn vec3_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn room_frame() -> FrameMetadata {
    let tx = SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Centimeter,
        [1.0, 0.0, 0.0],
    )
    .unwrap();
    FrameMetadata {
        unit: Some(tx.unit()),
        source_up: Some(tx.source_up()),
        source_to_canonical: Some(tx.source_to_canonical()),
        canonical_to_source: Some(tx.canonical_to_source()),
        origin_shift: [0.0; 3],
    }
}

fn m0_g02_1_records(count: usize) -> Vec<RawGaussian> {
    // Matches benchmarks/m0/generate.py `room(s=1)`: SH0 in source cm, Z-up RH.
    let probes: [[f32; 3]; 16] = [
        [-200.0, 0.0, 0.0],
        [0.0, 0.0, 0.0],
        [-100.0, -100.0, 0.0],
        [-100.0, 100.0, 0.0],
        [-100.0, 0.0, -100.0],
        [-100.0, 0.0, 100.0],
        [1.0, 0.0, 0.0],
        [-201.0, 0.0, 0.0],
        [-200.0, -100.0, -100.0],
        [-200.0, -100.0, 100.0], // C1.room_probe (id 9)
        [-200.0, 100.0, -100.0],
        [-200.0, 100.0, 100.0],
        [0.0, -100.0, -100.0],
        [0.0, -100.0, 100.0],
        [0.0, 100.0, -100.0],
        [0.0, 100.0, 100.0],
    ];
    let mut out = Vec::with_capacity(count);
    for (idx, pos) in probes.into_iter().enumerate() {
        if idx >= count {
            break;
        }
        out.push(RawGaussian {
            pos,
            dc: [0.0, 0.125, -0.25],
            rest: Vec::new(),
            opacity: 1.0,
            scale: [1.0, 0.0, -1.0],
            rot: [1.0, 0.0, 0.0, 0.0],
        });
    }
    for i in 0..count.saturating_sub(16) {
        let row = i / 100;
        let col = i % 100;
        out.push(RawGaussian {
            pos: [
                -243.0 + (col as f32) * 3.0,
                -150.0 + ((row % 100) as f32) * 3.0,
                -150.0 + ((row / 100) as f32) * 3.0,
            ],
            dc: [0.0, 0.125, -0.25],
            rest: Vec::new(),
            opacity: 1.0,
            scale: [1.0, 0.0, -1.0],
            rot: [1.0, 0.0, 0.0, 0.0],
        });
    }
    out
}

fn m0_sh3_records(s: usize, count: usize) -> Vec<RawGaussian> {
    // Matches benchmarks/m0/generate.py `attributes(s, red, opacity, sh3=True)` for G01 / G03.
    let rest: Vec<f32> = (0..45)
        .map(|i| ((i as f32) - 23.0 + (s as f32)) / 1024.0)
        .collect();
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let (red, opacity) = match i % 3 {
            0 => (-1.0, -2.0),
            1 => (0.5, 0.0),
            _ => (1.75, 6.0),
        };
        let row = i / 100;
        let col = i % 100;
        out.push(RawGaussian {
            pos: [
                (col as f32) / 128.0,
                ((row % 100) as f32) / 128.0,
                ((row / 100) as f32) / 128.0,
            ],
            dc: [red, (s as f32) / 8.0, -0.25],
            rest: rest.clone(),
            opacity,
            scale: [-4.0, -5.0, -6.0],
            rot: [0.5, -0.5, 0.5, 0.5],
        });
    }
    out
}

#[test]
fn roundtrip_m0_sh0_room_and_sh3_multipage_with_golden_c1_probes() {
    // 1) SH0 multi-page (> 4096 rows = 5000 splats) in M0 `room` frame (cm, +Z up, +1m X shift).
    let room_records = m0_g02_1_records(5000);
    let room_ply = build_standard_gaussian_ply(&room_records, 0);
    let room_opts = GaussianPlyImportOptions::default().with_frame(room_frame());

    let doc = read_gaussian_ply_bytes(&room_ply, &room_opts).unwrap();
    assert_eq!(doc.sh_degree(), ShDegree::Sh0);
    assert_eq!(doc.active_count(), 5000);
    // Verify 16 KiB paging boundary crossing (4096 + 904).
    assert_eq!(
        doc.gaussians.columns().centers[0]
            .chunks()
            .map(<[_]>::len)
            .collect::<Vec<_>>(),
        vec![PAGE_LEN, 5000 - PAGE_LEN]
    );

    // Check C1.room_probe (id 9) directly in canonical Gaussians SoA storage.
    let c9 = doc.gaussians.center(9).unwrap();
    assert!(vec3_dist(c9.map(f64::from), [-1.0, 1.0, 1.0]) < 1e-6);
    let s9 = doc.gaussians.log_scale(9).unwrap();
    let expected_sigma = [0.027_182_818_284_590_453, 0.01, 0.003_678_794_411_714_423_4];
    assert!(vec3_dist(s9.map(|v| f64::from(v).exp()), expected_sigma) < 1e-7);
    let q9 =
        QuaternionWxyz::from_raw(doc.gaussians.rotation_wxyz(9).unwrap().map(f64::from)).unwrap();
    let expected_q9 = QuaternionWxyz::from_raw([
        std::f64::consts::FRAC_1_SQRT_2,
        -std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        0.0,
    ])
    .unwrap();
    assert!(q9.angular_error_deg(expected_q9) < 1e-4);

    // Export via bytes, writer, and path, then independently re-import WITHOUT passing frame metadata!
    let exported_bytes =
        write_gaussian_ply_document_bytes(&doc, &GaussianPlyExportOptions::default()).unwrap();
    let mut writer_buf = Vec::new();
    let write_summary = write_gaussian_ply_writer(
        &mut writer_buf,
        &doc.gaussians,
        doc.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap();
    assert_eq!(write_summary.vertex_count, 5000);
    assert_eq!(write_summary.sh_degree, ShDegree::Sh0);
    assert_eq!(write_summary.bytes_written, exported_bytes.len());
    assert_eq!(writer_buf, exported_bytes);

    let tmp_path = temp_test_file("room_sh0_5000");
    let path_summary = write_gaussian_ply_path(
        &tmp_path,
        &doc.gaussians,
        doc.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap();
    assert_eq!(path_summary, write_summary);

    // Independent re-import with default options (`frame: None`, `WorldSpaceOperation`):
    // must recover exact `room` frame from header comments without guessing!
    let reimported = read_gaussian_ply_path(&tmp_path, &GaussianPlyImportOptions::default())
        .expect("independent re-import must recover frame from comments");
    let _ = fs::remove_file(&tmp_path);

    assert_eq!(reimported.frame, doc.frame);
    assert_eq!(reimported.source_transform, doc.source_transform);
    assert_eq!(reimported.sh_degree(), ShDegree::Sh0);
    assert_eq!(reimported.active_count(), 5000);

    let raw_exported = parse_raw_standard_records(&exported_bytes, 0);
    let sh0_metrics = compare_raw_records(&room_records, &raw_exported);
    eprintln!(
        "[M0 SYNTH] G02-1_5000 (SH0 room): center_rel={:.3e}, quat_deg={:.3e}, scale_abs={:.3e}, opacity_abs={:.3e}, dc_abs={:.3e}",
        sh0_metrics.max_center_rel,
        sh0_metrics.max_quat_deg,
        sh0_metrics.max_scale_abs,
        sh0_metrics.max_opacity_abs,
        sh0_metrics.max_dc_abs
    );
    assert!(
        sh0_metrics.max_center_rel <= 1e-5,
        "SH0 room center_rel={}",
        sh0_metrics.max_center_rel
    );
    assert!(
        sh0_metrics.max_quat_deg <= 0.01,
        "SH0 room quat_deg={}",
        sh0_metrics.max_quat_deg
    );
    assert!(
        sh0_metrics.max_scale_abs <= 1e-5,
        "SH0 room scale_abs={}",
        sh0_metrics.max_scale_abs
    );
    assert!(
        sh0_metrics.max_opacity_abs <= 1e-6,
        "SH0 room opacity_abs={}",
        sh0_metrics.max_opacity_abs
    );
    assert!(
        sh0_metrics.max_dc_abs <= 1e-6,
        "SH0 room dc_abs={}",
        sh0_metrics.max_dc_abs
    );

    // 2) SH3 multi-page (5000 splats) matching M0 G03-1 & G03-2 formulas + C1 golden SH3 probes.
    for (variant, probe_dir, expected_rgb) in [
        (
            1usize,
            [0.0, 0.0, 1.0],
            [
                0.189_395_593_689_471_92,
                0.534_082_385_425_146_2,
                0.455_626_989_500_003_3,
            ],
        ),
        (
            2usize,
            [-6.0 / 7.0, 2.0 / 7.0, -3.0 / 7.0],
            [
                0.222_153_191_456_354_23,
                0.572_577_302_864_009_8,
                0.429_335_528_667_378_73,
            ],
        ),
    ] {
        let sh3_records = m0_sh3_records(variant, 5000);
        let sh3_ply = build_standard_gaussian_ply(&sh3_records, SH3_REST_TOTAL_RGB);
        let world_opts =
            GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());

        let doc = read_gaussian_ply_reader(Cursor::new(&sh3_ply), &world_opts).unwrap();
        assert_eq!(doc.sh_degree(), ShDegree::Sh3);
        assert_eq!(doc.active_count(), 5000);
        assert_eq!(doc.gaussians.columns().sh_rest.len(), 45);
        assert_eq!(
            doc.gaussians.columns().sh_rest[44]
                .chunks()
                .map(<[_]>::len)
                .collect::<Vec<_>>(),
            vec![PAGE_LEN, 5000 - PAGE_LEN]
        );

        // Verify C1 SH3 golden probe directly from imported columnar storage.
        let dc0 = doc.gaussians.sh_dc(0).unwrap().map(f64::from);
        let rest0: Vec<f64> = (0..45)
            .map(|k| f64::from(doc.gaussians.sh_rest(0, k).unwrap()))
            .collect();
        let eval_rgb = eval_sh_rgb(dc0, &rest0, probe_dir).unwrap();
        assert!(vec3_dist(eval_rgb, expected_rgb) < 1e-6);

        // Export & independently re-import.
        let exported =
            write_gaussian_ply_document_bytes(&doc, &GaussianPlyExportOptions::default()).unwrap();
        let reimported =
            read_gaussian_ply_bytes(&exported, &GaussianPlyImportOptions::default()).unwrap();
        assert_eq!(reimported.sh_degree(), ShDegree::Sh3);
        assert_eq!(reimported.active_count(), 5000);
        assert_eq!(reimported.frame, FrameMetadata::canonical_world());

        let raw_out = parse_raw_standard_records(&exported, 45);
        let metrics = compare_raw_records(&sh3_records, &raw_out);
        eprintln!(
            "[M0 SYNTH] G03-{variant}_5000 (SH3 world): center_abs={:.3e}, quat_deg={:.3e}, scale_abs={:.3e}, opacity_abs={:.3e}, dc_abs={:.3e}, rest_abs={:.3e}",
            metrics.max_center_abs,
            metrics.max_quat_deg,
            metrics.max_scale_abs,
            metrics.max_opacity_abs,
            metrics.max_dc_abs,
            metrics.max_rest_abs
        );
        assert!(metrics.max_center_abs <= 1e-6);
        assert!(metrics.max_quat_deg <= 1e-4);
        assert!(metrics.max_scale_abs <= 1e-6);
        assert!(metrics.max_opacity_abs <= 1e-6);
        assert!(metrics.max_dc_abs <= 1e-6);
        assert!(metrics.max_rest_abs <= 1e-6);
    }
}

#[test]
fn roundtrip_non_identity_reflections_rotations_units_and_large_origin_shift() {
    // Rich non-zero SH3 test set across all 45 rest components and diverse rotations.
    let records: Vec<RawGaussian> = (0..32)
        .map(|i| {
            let t = i as f32;
            let q = QuaternionWxyz::from_raw([
                0.7 + 0.02 * f64::from(t),
                -0.3 + 0.01 * f64::from(t),
                0.4 - 0.015 * f64::from(t),
                -0.5 + 0.025 * f64::from(t),
            ])
            .unwrap()
            .as_array()
            .map(|v| v as f32);
            RawGaussian {
                pos: [1.25 + 0.1 * t, -2.5 + 0.07 * t, 3.75 - 0.09 * t],
                dc: [0.3 - 0.01 * t, -0.2 + 0.02 * t, 0.5 - 0.005 * t],
                rest: (0..45)
                    .map(|k| {
                        ((k as f32 - 22.0) * 0.03 + t * 0.004) * if k % 2 == 0 { 1.0 } else { -1.0 }
                    })
                    .collect(),
                opacity: -3.0 + 0.25 * t,
                scale: [-2.0 - 0.05 * t, -3.5 + 0.04 * t, -5.0 + 0.03 * t],
                rot: q,
            }
        })
        .collect();
    let ply_bytes = build_standard_gaussian_ply(&records, 45);

    let arbitrary_rot = QuaternionWxyz::from_raw([10.0, 4.0, -2.0, 1.0])
        .unwrap()
        .to_rotation_matrix();

    let transforms: Vec<(&str, SourceTransform)> = vec![
        (
            "z_up_rh_cm",
            SourceTransform::from_convention(
                AxisConvention::Z_UP_RH,
                LengthUnit::Centimeter,
                [1.0, -2.0, 3.0],
            )
            .unwrap(),
        ),
        (
            "opencv_y_down_mm",
            SourceTransform::from_convention(
                AxisConvention::OPENCV_Y_DOWN_Z_FWD_RH,
                LengthUnit::Millimeter,
                [-0.5, 1.25, -3.5],
            )
            .unwrap()
            .with_origin_shift([-0.5, 1.25, -3.5])
            .unwrap(),
        ),
        (
            "y_up_lh_reflection_in",
            SourceTransform::from_convention(
                AxisConvention::Y_UP_LH,
                LengthUnit::Inch,
                [0.25, 0.5, -0.75],
            )
            .unwrap(),
        ),
        (
            "z_up_lh_reflection_ft",
            SourceTransform::from_convention(
                AxisConvention::Z_UP_LH,
                LengthUnit::Foot,
                [-1.5, 2.0, 0.5],
            )
            .unwrap(),
        ),
        (
            "micrometer_um",
            SourceTransform::from_convention(
                AxisConvention::CANONICAL_Y_UP_RH,
                LengthUnit::Micrometer,
                [0.0, 0.0, 0.0],
            )
            .unwrap(),
        ),
        (
            "non_axial_3d_rotation_m",
            SourceTransform::from_matrix(
                Mat4::from_linear_translation(arbitrary_rot, [2.0, -1.5, 0.75]),
                LengthUnit::Meter,
                SignedAxis::PosY,
            )
            .unwrap(),
        ),
        (
            "reflected_non_axial_rotation_cm",
            SourceTransform::from_matrix(
                Mat4::from_linear_translation(
                    Mat3::from_diagonal([1.0, 1.0, -1.0])
                        .mul_mat(&arbitrary_rot)
                        .scale(0.01),
                    [-3.0, 4.0, -5.0],
                ),
                LengthUnit::Centimeter,
                SignedAxis::PosZ,
            )
            .unwrap(),
        ),
    ];

    for (label, tx) in transforms {
        let frame = FrameMetadata {
            unit: Some(tx.unit()),
            source_up: Some(tx.source_up()),
            source_to_canonical: Some(tx.source_to_canonical()),
            canonical_to_source: Some(tx.canonical_to_source()),
            origin_shift: tx.origin_shift(),
        };
        let opts = GaussianPlyImportOptions::default().with_frame(frame);
        let doc = read_gaussian_ply_bytes(&ply_bytes, &opts).unwrap();

        // Cross-check canonical row 0 against C1's GaussianSample reference implementation!
        let ref_sample = GaussianSample::new(
            records[0].pos.map(f64::from),
            records[0].dc.map(f64::from),
            records[0].rest.iter().map(|&v| f64::from(v)).collect(),
            OpacityLogit::new(f64::from(records[0].opacity)).unwrap(),
            LogScale::new(records[0].scale.map(f64::from)).unwrap(),
            QuaternionWxyz::from_raw(records[0].rot.map(f64::from)).unwrap(),
        )
        .unwrap()
        .transform_to_shifted_canonical(&tx)
        .unwrap();

        assert!(
            vec3_dist(
                doc.gaussians.center(0).unwrap().map(f64::from),
                ref_sample.position
            ) < 1e-5,
            "{label}: canonical position mismatch"
        );
        let got_q0 =
            QuaternionWxyz::from_raw(doc.gaussians.rotation_wxyz(0).unwrap().map(f64::from))
                .unwrap();
        assert!(
            got_q0.angular_error_deg(ref_sample.rotation) < 1e-4,
            "{label}: canonical rotation mismatch"
        );
        for k in 0..45 {
            let got = f64::from(doc.gaussians.sh_rest(0, k).unwrap());
            assert!(
                (got - ref_sample.sh_rest[k]).abs() < 1e-5,
                "{label}: canonical sh_rest[{k}] mismatch: {got} vs {}",
                ref_sample.sh_rest[k]
            );
        }

        // Export and independently re-import (no frame override!).
        let exported =
            write_gaussian_ply_document_bytes(&doc, &GaussianPlyExportOptions::default()).unwrap();
        let reimported =
            read_gaussian_ply_bytes(&exported, &GaussianPlyImportOptions::default()).unwrap();
        assert_eq!(reimported.source_transform.as_ref(), Some(&tx), "{label}");
        assert_eq!(reimported.active_count(), records.len());
        assert_eq!(reimported.sh_degree(), ShDegree::Sh3);

        let raw_out = parse_raw_standard_records(&exported, 45);
        let m = compare_raw_records(&records, &raw_out);
        eprintln!(
            "[TX] {label}: center_rel={:.3e}, quat_deg={:.3e}, scale_abs={:.3e}, opacity_abs={:.3e}, dc_abs={:.3e}, rest_abs={:.3e}",
            m.max_center_rel,
            m.max_quat_deg,
            m.max_scale_abs,
            m.max_opacity_abs,
            m.max_dc_abs,
            m.max_rest_abs
        );
        assert!(
            m.max_center_rel <= 1e-5,
            "{label}: center_rel={}",
            m.max_center_rel
        );
        assert!(
            m.max_quat_deg <= 0.01,
            "{label}: quat_deg={}",
            m.max_quat_deg
        );
        assert!(
            m.max_scale_abs <= 1e-5,
            "{label}: scale_abs={}",
            m.max_scale_abs
        );
        assert!(
            m.max_opacity_abs <= 1e-6,
            "{label}: opacity_abs={}",
            m.max_opacity_abs
        );
        assert!(m.max_dc_abs <= 1e-6, "{label}: dc_abs={}", m.max_dc_abs);
        assert!(
            m.max_rest_abs <= 1e-5,
            "{label}: rest_abs={}",
            m.max_rest_abs
        );
    }

    // General non-uniform affine shear transform (exercises SVD + polar SH path on import & export).
    let shear = Mat3::from_cols([[1.5, 0.2, 0.0], [0.0, 0.7, -0.3], [0.1, 0.0, 2.0]]);
    let tx_shear = SourceTransform::from_matrix(
        Mat4::from_linear_translation(shear, [0.5, -1.0, 2.0]),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let frame_shear = FrameMetadata {
        unit: Some(LengthUnit::Meter),
        source_up: Some(SignedAxis::PosY),
        source_to_canonical: Some(tx_shear.source_to_canonical()),
        canonical_to_source: Some(tx_shear.canonical_to_source()),
        origin_shift: [0.0; 3],
    };
    let doc_shear = read_gaussian_ply_bytes(
        &ply_bytes,
        &GaussianPlyImportOptions::default().with_frame(frame_shear),
    )
    .unwrap();
    // Verify canonical covariance matches A * Sigma * A^T on row 0.
    let src0 = GaussianSample::new(
        records[0].pos.map(f64::from),
        records[0].dc.map(f64::from),
        records[0].rest.iter().map(|&v| f64::from(v)).collect(),
        OpacityLogit::new(f64::from(records[0].opacity)).unwrap(),
        LogScale::new(records[0].scale.map(f64::from)).unwrap(),
        QuaternionWxyz::from_raw(records[0].rot.map(f64::from)).unwrap(),
    )
    .unwrap();
    let can0 = GaussianSample::new(
        doc_shear.gaussians.center(0).unwrap().map(f64::from),
        doc_shear.gaussians.sh_dc(0).unwrap().map(f64::from),
        (0..45)
            .map(|k| f64::from(doc_shear.gaussians.sh_rest(0, k).unwrap()))
            .collect(),
        OpacityLogit::new(f64::from(doc_shear.gaussians.opacity_logit(0).unwrap())).unwrap(),
        LogScale::new(doc_shear.gaussians.log_scale(0).unwrap().map(f64::from)).unwrap(),
        QuaternionWxyz::from_raw(doc_shear.gaussians.rotation_wxyz(0).unwrap().map(f64::from))
            .unwrap(),
    )
    .unwrap();
    let expected_cov = shear
        .mul_mat(&src0.covariance())
        .mul_mat(&shear.transpose());
    assert!(can0.covariance().max_abs_diff(&expected_cov) < 1e-6);

    // Export and check recovered source covariance + centers + SH colors.
    let exported_shear =
        write_gaussian_ply_document_bytes(&doc_shear, &GaussianPlyExportOptions::default())
            .unwrap();
    let raw_shear = parse_raw_standard_records(&exported_shear, 45);
    let rec0_back = GaussianSample::new(
        raw_shear[0].pos.map(f64::from),
        raw_shear[0].dc.map(f64::from),
        raw_shear[0].rest.iter().map(|&v| f64::from(v)).collect(),
        OpacityLogit::new(f64::from(raw_shear[0].opacity)).unwrap(),
        LogScale::new(raw_shear[0].scale.map(f64::from)).unwrap(),
        QuaternionWxyz::from_raw(raw_shear[0].rot.map(f64::from)).unwrap(),
    )
    .unwrap();
    assert!(vec3_dist(rec0_back.position, src0.position) < 1e-5);
    assert!(rec0_back.covariance().max_abs_diff(&src0.covariance()) < 1e-6);
    assert!(
        vec3_dist(
            rec0_back
                .eval_color([2.0 / 7.0, -3.0 / 7.0, 6.0 / 7.0])
                .unwrap(),
            src0.eval_color([2.0 / 7.0, -3.0 / 7.0, 6.0 / 7.0]).unwrap()
        ) < 1e-5
    );

    // Large world-coordinate `origin_shift` (1e5 m): verify shifted f32 storage stays near zero
    // AND exact source coordinates recover cleanly on export + independent re-import!
    let large_origin = [100_000.0_f64, -200_000.0_f64, 50_000.0_f64];
    let large_records = vec![
        RawGaussian {
            pos: [100_000.125, -199_999.75, 50_000.5],
            dc: [0.1, 0.2, 0.3],
            rest: (0..45).map(|k| (k as f32) * 0.01 - 0.2).collect(),
            opacity: 1.5,
            scale: [-2.0, -3.0, -4.0],
            rot: [0.5, 0.5, -0.5, 0.5],
        },
        RawGaussian {
            pos: [99_999.875, -200_000.25, 49_999.25],
            dc: [-0.4, 0.0, 0.6],
            rest: (0..45).map(|k| -(k as f32) * 0.005).collect(),
            opacity: -1.25,
            scale: [-1.5, -2.5, -3.5],
            rot: [1.0, 0.0, 0.0, 0.0],
        },
    ];
    let large_ply = build_standard_gaussian_ply(&large_records, 45);
    let tx_large = SourceTransform::from_convention(
        AxisConvention::CANONICAL_Y_UP_RH,
        LengthUnit::Meter,
        [0.0; 3],
    )
    .unwrap()
    .with_origin_shift(large_origin)
    .unwrap();
    let frame_large = FrameMetadata {
        unit: Some(LengthUnit::Meter),
        source_up: Some(SignedAxis::PosY),
        source_to_canonical: Some(tx_large.source_to_canonical()),
        canonical_to_source: Some(tx_large.canonical_to_source()),
        origin_shift: large_origin,
    };

    let doc_large = read_gaussian_ply_bytes(
        &large_ply,
        &GaussianPlyImportOptions::default().with_frame(frame_large),
    )
    .unwrap();
    // Stored centers are origin-shifted close to 0 (preserving f32 precision!).
    assert_eq!(doc_large.gaussians.center(0).unwrap(), [0.125, 0.25, 0.5]);
    assert_eq!(
        doc_large.gaussians.center(1).unwrap(),
        [-0.125, -0.25, -0.75]
    );

    let exported_large =
        write_gaussian_ply_document_bytes(&doc_large, &GaussianPlyExportOptions::default())
            .unwrap();
    let reimported_large =
        read_gaussian_ply_bytes(&exported_large, &GaussianPlyImportOptions::default()).unwrap();
    assert_eq!(reimported_large.frame.origin_shift, large_origin);
    assert_eq!(
        reimported_large.gaussians.center(0).unwrap(),
        [0.125, 0.25, 0.5]
    );
    let raw_large = parse_raw_standard_records(&exported_large, 45);
    let m_large = compare_raw_records(&large_records, &raw_large);
    assert_eq!(m_large.max_center_abs, 0.0);
    assert!(m_large.max_quat_deg <= 1e-5);
}

#[test]
fn arbitrary_property_order_and_extra_scalar_properties_import_cleanly() {
    // Reversed/permuted property order with extra nx/ny/nz (float), flags (uchar), id (int),
    // and weight (double) scalar properties.
    let header = "ply\n\
format binary_little_endian 1.0\n\
element vertex 2\n\
property uchar flags\n\
property float rot_3\n\
property float rot_2\n\
property float rot_1\n\
property float rot_0\n\
property double weight\n\
property float nx\n\
property float ny\n\
property float nz\n\
property float scale_2\n\
property float scale_1\n\
property float scale_0\n\
property int label\n\
property float opacity\n\
property float f_dc_2\n\
property float f_dc_1\n\
property float f_dc_0\n\
property float z\n\
property float y\n\
property float x\n\
end_header\n";

    let mut payload = Vec::new();
    for i in 0..2 {
        let f = i as f32;
        payload.push(7u8); // flags
        for v in [0.5f32, -0.5, 0.5, 0.5] {
            payload.extend_from_slice(&v.to_le_bytes()); // rot_3..rot_0
        }
        payload.extend_from_slice(&(1.5f64 + f64::from(f)).to_le_bytes()); // weight
        for v in [0.0f32, 1.0, 0.0] {
            payload.extend_from_slice(&v.to_le_bytes()); // nx, ny, nz
        }
        for v in [-6.0f32, -5.0, -4.0] {
            payload.extend_from_slice(&v.to_le_bytes()); // scale_2..scale_0
        }
        payload.extend_from_slice(&(42i32 + i).to_le_bytes()); // label
        payload.extend_from_slice(&(1.25f32 + f).to_le_bytes()); // opacity
        for v in [-0.25f32, 0.125, 0.5 + f] {
            payload.extend_from_slice(&v.to_le_bytes()); // f_dc_2..f_dc_0
        }
        for v in [3.0f32 + f, 2.0 + f, 1.0 + f] {
            payload.extend_from_slice(&v.to_le_bytes()); // z, y, x
        }
    }

    let mut bytes = header.as_bytes().to_vec();
    bytes.extend_from_slice(&payload);

    let opts = GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());
    let doc = read_gaussian_ply_bytes(&bytes, &opts).unwrap();
    assert_eq!(doc.active_count(), 2);
    assert_eq!(doc.gaussians.center(0).unwrap(), [1.0, 2.0, 3.0]);
    assert_eq!(doc.gaussians.center(1).unwrap(), [2.0, 3.0, 4.0]);
    assert_eq!(doc.gaussians.sh_dc(0).unwrap(), [0.5, 0.125, -0.25]);
    assert_eq!(doc.gaussians.log_scale(0).unwrap(), [-4.0, -5.0, -6.0]);
    assert_eq!(doc.gaussians.opacity_logit(0).unwrap(), 1.25);
    assert_eq!(
        doc.gaussians.rotation_wxyz(0).unwrap(),
        [0.5, 0.5, -0.5, 0.5]
    );

    // Non-finite extra double property is rejected with exact record index!
    let mut bad_double = bytes.clone();
    let double_offset_rec0 = header.len() + 1 + 16; // after uchar + 4 floats
    bad_double[double_offset_rec0..double_offset_rec0 + 8].copy_from_slice(&f64::NAN.to_le_bytes());
    let err = read_gaussian_ply_bytes(&bad_double, &opts).unwrap_err();
    assert_eq!(err.stage(), ContractStage::Import);
    assert!(matches!(
        err,
        ContractError::NonFiniteValue { index: Some(0), .. }
    ));
}

#[test]
fn active_rows_tombstones_zero_rows_and_multipage_deletions() {
    // 1) Multi-page (4105 rows) with deletions across page boundaries (0, 31, 32, 4095, 4096, 4104).
    let n = PAGE_LEN + 9;
    let records = m0_g02_1_records(n);
    let ply_bytes = build_standard_gaussian_ply(&records, 0);
    let mut doc = read_gaussian_ply_bytes(
        &ply_bytes,
        &GaussianPlyImportOptions::default().with_frame(room_frame()),
    )
    .unwrap();

    let deleted = [
        0u32,
        31,
        32,
        (PAGE_LEN - 1) as u32,
        PAGE_LEN as u32,
        (n - 1) as u32,
    ];
    for &row in &deleted {
        assert_eq!(doc.gaussians.delete(row), Ok(true));
    }
    let expected_remaining = n - deleted.len();
    assert_eq!(doc.active_count(), expected_remaining);

    let exported =
        write_gaussian_ply_document_bytes(&doc, &GaussianPlyExportOptions::default()).unwrap();
    let exported_header = parse_ply_header(&exported).unwrap();
    assert_eq!(
        exported_header.element("vertex").unwrap().count,
        expected_remaining
    );

    let reimported =
        read_gaussian_ply_bytes(&exported, &GaussianPlyImportOptions::default()).unwrap();
    assert_eq!(reimported.active_count(), expected_remaining);

    let expected_surviving: Vec<RawGaussian> = records
        .iter()
        .enumerate()
        .filter(|(i, _)| !deleted.contains(&(*i as u32)))
        .map(|(_, r)| r.clone())
        .collect();
    let raw_out = parse_raw_standard_records(&exported, 0);
    let m = compare_raw_records(&expected_surviving, &raw_out);
    assert!(m.max_center_rel <= 1e-5);
    assert!(m.max_quat_deg <= 0.01);

    // 2) Zero-row SH0 and SH3 round-trips (empty Gaussians AND all-rows-deleted Gaussians).
    for (deg, rest) in [(ShDegree::Sh0, 0usize), (ShDegree::Sh3, 45usize)] {
        let empty = Gaussians::new(
            deg.degree() as u8,
            GaussianColumns {
                sh_rest: (0..rest).map(|_| Column::default()).collect(),
                ..GaussianColumns::default()
            },
        )
        .unwrap();
        let tx = SourceTransform::identity();
        let exported =
            write_gaussian_ply_bytes(&empty, &tx, &GaussianPlyExportOptions::default()).unwrap();
        let reimported =
            read_gaussian_ply_reader(Cursor::new(&exported), &GaussianPlyImportOptions::default())
                .unwrap();
        assert_eq!(reimported.active_count(), 0);
        assert_eq!(reimported.sh_degree(), deg);
        assert_eq!(reimported.source_transform, Some(tx));
    }

    // All-deleted Gaussians export as 0 active rows cleanly!
    let one_rec = m0_sh3_records(1, 2);
    let mut all_del = read_gaussian_ply_bytes(
        &build_standard_gaussian_ply(&one_rec, 45),
        &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
    )
    .unwrap();
    all_del.gaussians.delete(0).unwrap();
    all_del.gaussians.delete(1).unwrap();
    let exported_zero =
        write_gaussian_ply_document_bytes(&all_del, &GaussianPlyExportOptions::default()).unwrap();
    let re_zero =
        read_gaussian_ply_bytes(&exported_zero, &GaussianPlyImportOptions::default()).unwrap();
    assert_eq!(re_zero.active_count(), 0);
    assert_eq!(re_zero.sh_degree(), ShDegree::Sh3);

    // 3) Corrupted TOMBSTONED row does NOT break export of remaining active rows!
    let mut cols = GaussianColumns {
        centers: std::array::from_fn(|_| Column::from_slice(&[0.0, f32::NAN, 2.0])),
        log_scales: std::array::from_fn(|_| Column::from_slice(&[-2.0, 1000.0, -3.0])),
        rotations_wxyz: [
            Column::from_slice(&[1.0, 0.0, 1.0]),
            Column::from_slice(&[0.0, 0.0, 0.0]),
            Column::from_slice(&[0.0, 0.0, 0.0]),
            Column::from_slice(&[0.0, 0.0, 0.0]),
        ],
        opacity_logits: Column::from_slice(&[0.5, f32::INFINITY, -0.5]),
        sh_dc: std::array::from_fn(|_| Column::from_slice(&[0.1, f32::NAN, 0.2])),
        sh_rest: Vec::new(),
    };
    let mut gs = Gaussians::new(0, cols.clone()).unwrap();
    // Before deleting row 1, export MUST fail with row index 1!
    let err = write_gaussian_ply_bytes(
        &gs,
        &SourceTransform::identity(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ContractError::NonFiniteValue {
            field: "x",
            index: Some(1)
        }
    ));
    // After deleting row 1, export succeeds with the 2 clean active rows!
    gs.delete(1).unwrap();
    let clean_bytes = write_gaussian_ply_bytes(
        &gs,
        &SourceTransform::identity(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap();
    let re = read_gaussian_ply_bytes(&clean_bytes, &GaussianPlyImportOptions::default()).unwrap();
    assert_eq!(re.active_count(), 2);
    assert_eq!(re.gaussians.center(0).unwrap(), [0.0, 0.0, 0.0]);
    assert_eq!(re.gaussians.center(1).unwrap(), [2.0, 2.0, 2.0]);
    let _ = &mut cols;
}

#[test]
fn export_rejects_corrupted_buffers_without_writing_any_bytes_or_creating_files() {
    let base_good = || {
        let recs = m0_sh3_records(1, 3);
        read_gaussian_ply_bytes(
            &build_standard_gaussian_ply(&recs, 45),
            &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
        )
        .unwrap()
    };

    // NaN center
    let mut bad_nan = base_good();
    bad_nan
        .gaussians
        .set_center(2, [0.0, f32::NAN, 0.0])
        .unwrap();
    let mut sink = Vec::new();
    let err = write_gaussian_ply_writer(
        &mut sink,
        &bad_nan.gaussians,
        bad_nan.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap_err();
    assert!(sink.is_empty(), "must write zero bytes on validation error");
    assert!(matches!(
        err.contract_error(),
        Some(ContractError::NonFiniteValue {
            field: "y",
            index: Some(2)
        })
    ));

    // Infinite opacity
    let mut bad_inf = base_good();
    bad_inf
        .gaussians
        .set_opacity_logit(1, f32::NEG_INFINITY)
        .unwrap();
    let tmp_path = temp_test_file("must_not_exist_inf");
    let _ = fs::remove_file(&tmp_path);
    let err = write_gaussian_ply_path(
        &tmp_path,
        &bad_inf.gaussians,
        bad_inf.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap_err();
    assert!(
        !tmp_path.exists(),
        "must not create file on validation error"
    );
    assert!(matches!(
        err.contract_error(),
        Some(ContractError::NonFiniteValue {
            field: "opacity",
            index: Some(1)
        })
    ));

    // Zero quaternion
    let mut bad_quat = base_good();
    bad_quat
        .gaussians
        .set_rotation_wxyz(1, [0.0, 0.0, 0.0, 0.0])
        .unwrap();
    let err = write_gaussian_ply_bytes(
        &bad_quat.gaussians,
        bad_quat.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ContractError::ZeroNormQuaternion { index: Some(1), .. }
    ));

    // Overflow/underflow log-scale (±1000)
    for bad_s in [1000.0f32, -1000.0f32] {
        let mut bad_scale = base_good();
        bad_scale
            .gaussians
            .set_log_scale(2, [-2.0, bad_s, -3.0])
            .unwrap();
        let err = write_gaussian_ply_bytes(
            &bad_scale.gaussians,
            bad_scale.source_transform().unwrap(),
            &GaussianPlyExportOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ContractError::InvalidScale { index: Some(2), .. }
        ));
    }

    // NaN in sh_rest
    let mut bad_sh = base_good();
    bad_sh.gaussians.set_sh_rest(0, 44, f32::NAN).unwrap();
    let err = write_gaussian_ply_bytes(
        &bad_sh.gaussians,
        bad_sh.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ContractError::NonFiniteValue {
            field: "f_rest",
            index: Some(0)
        }
    ));
}

#[test]
fn sh1_and_sh2_policy_enforcement_on_import_and_export() {
    for (degree, rest_count) in [(ShDegree::Sh1, 9usize), (ShDegree::Sh2, 24usize)] {
        let rec = vec![RawGaussian {
            pos: [1.0, -2.0, 3.0],
            dc: [0.2, 0.3, 0.4],
            rest: (0..rest_count).map(|i| (i as f32 - 5.0) * 0.02).collect(),
            opacity: 0.5,
            scale: [-2.0, -3.0, -4.0],
            rot: [0.5, 0.5, 0.5, 0.5],
        }];
        let ply = build_standard_gaussian_ply(&rec, rest_count);

        // M0Strict rejects SH1/SH2 import
        let strict_opts =
            GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());
        let err = read_gaussian_ply_bytes(&ply, &strict_opts).unwrap_err();
        assert!(matches!(
            err,
            ContractError::InvalidShLayout {
                rest_property_count,
                ..
            } if rest_property_count == rest_count
        ));

        // CompleteSh0ToSh3 accepts import
        let full_opts = strict_opts.with_sh_policy(PlyShPolicy::CompleteSh0ToSh3);
        let doc = read_gaussian_ply_bytes(&ply, &full_opts).unwrap();
        assert_eq!(doc.sh_degree(), degree);

        // M0Strict rejects SH1/SH2 export
        let err_exp = write_gaussian_ply_document_bytes(&doc, &GaussianPlyExportOptions::default())
            .unwrap_err();
        assert!(matches!(
            err_exp,
            ContractError::InvalidShLayout {
                rest_property_count,
                ..
            } if rest_property_count == rest_count
        ));

        // CompleteSh0ToSh3 exports and re-imports cleanly
        let exported = write_gaussian_ply_document_bytes(
            &doc,
            &GaussianPlyExportOptions::default().with_sh_policy(PlyShPolicy::CompleteSh0ToSh3),
        )
        .unwrap();
        let reimported = read_gaussian_ply_bytes(
            &exported,
            &GaussianPlyImportOptions::default().with_sh_policy(PlyShPolicy::CompleteSh0ToSh3),
        )
        .unwrap();
        assert_eq!(reimported.sh_degree(), degree);
        let raw_out = parse_raw_standard_records(&exported, rest_count);
        let m = compare_raw_records(&rec, &raw_out);
        assert!(m.max_center_abs <= 1e-6);
        assert!(m.max_rest_abs <= 1e-6);
    }
}

/// Custom adversarial reader yielding at most `chunk_size` bytes per `read()` call
/// (tests fragmented streaming header + payload parsing and mid-record EOF).
struct TinyChunkReader<'a> {
    data: &'a [u8],
    pos: usize,
    chunk_size: usize,
}

impl<'a> TinyChunkReader<'a> {
    fn new(data: &'a [u8], chunk_size: usize) -> Self {
        Self {
            data,
            pos: 0,
            chunk_size,
        }
    }
}

impl Read for TinyChunkReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let n = buf
            .len()
            .min(self.chunk_size)
            .min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[test]
fn all_m0_negative_fixtures_and_streaming_security_cases_are_rejected() {
    let neg_dir = benchmarks_m0_dir().join("negative");

    struct NegCase<'a> {
        file: &'a str,
        frame: FrameMetadata,
        requirement: FrameRequirement,
        expected_stage: ContractStage,
        expected_reason: &'a str,
    }

    // Every 3DGS-relevant negative fixture in benchmarks/m0/negative/.
    let gs_negatives = [
        NegCase {
            file: "illegal.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Parse,
            expected_reason: "magic",
        },
        NegCase {
            file: "truncated_gs.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Parse,
            expected_reason: "length",
        },
        NegCase {
            file: "partial_sh.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Classify,
            expected_reason: "sh_layout",
        },
        NegCase {
            file: "ambiguous.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Classify,
            expected_reason: "ply_kind",
        },
        NegCase {
            file: "nan.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Import,
            expected_reason: "nonfinite_x",
        },
        NegCase {
            file: "infinite.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Import,
            expected_reason: "nonfinite_opacity",
        },
        NegCase {
            file: "zero_quaternion.ply",
            frame: FrameMetadata::canonical_world(),
            requirement: FrameRequirement::ImportOnly,
            expected_stage: ContractStage::Import,
            expected_reason: "zero_norm",
        },
        NegCase {
            file: "missing_transform.ply",
            frame: FrameMetadata::transform_unspecified(LengthUnit::Centimeter, SignedAxis::PosZ),
            requirement: FrameRequirement::WorldSpaceOperation,
            expected_stage: ContractStage::WorldCrop,
            expected_reason: "transform",
        },
    ];

    for case in &gs_negatives {
        let path = neg_dir.join(case.file);
        let bytes = fs::read(&path).unwrap();
        let opts = GaussianPlyImportOptions {
            frame: Some(case.frame.clone()),
            requirement: case.requirement,
            sh_policy: PlyShPolicy::M0Strict,
        };

        let err_bytes = read_gaussian_ply_bytes(&bytes, &opts).unwrap_err();
        assert_eq!(err_bytes.stage(), case.expected_stage, "{}", case.file);
        assert_eq!(
            err_bytes.manifest_reason(),
            case.expected_reason,
            "{}",
            case.file
        );

        // Also test via streaming reader with 7-byte fragmented chunks and via path.
        let err_reader =
            read_gaussian_ply_reader(TinyChunkReader::new(&bytes, 7), &opts).unwrap_err();
        let c_reader = err_reader.contract_error().expect("contract error");
        assert_eq!(c_reader.stage(), case.expected_stage, "{}", case.file);
        assert_eq!(
            c_reader.manifest_reason(),
            case.expected_reason,
            "{}",
            case.file
        );

        let err_path = read_gaussian_ply_path(&path, &opts).unwrap_err();
        assert_eq!(err_path.contract_error(), Some(&err_bytes));
    }

    // `unknown_units.ply` is a Mesh PLY: rejected by validate_ply_bytes as UnknownUnits,
    // AND rejected by Gaussian PLY importer as Mesh/AmbiguousPlyKind.
    let unknown_units_mesh = fs::read(neg_dir.join("unknown_units.ply")).unwrap();
    let err_val = validate_ply_bytes(
        &unknown_units_mesh,
        &FrameMetadata::unit_unspecified(SignedAxis::PosY),
        FrameRequirement::AbsoluteEdit,
        PlyShPolicy::M0Strict,
    )
    .unwrap_err();
    assert_eq!(err_val.stage(), ContractStage::AbsoluteEdit);
    assert_eq!(err_val.manifest_reason(), "units");

    let err_gs_mesh = read_gaussian_ply_bytes(
        &unknown_units_mesh,
        &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
    )
    .unwrap_err();
    assert!(matches!(
        err_gs_mesh,
        ContractError::AmbiguousPlyKind {
            has_faces: true,
            ..
        }
    ));

    // Valid Gaussian PLY with missing units is rejected as UnknownUnits on AbsoluteEdit and WorldSpaceOperation!
    let valid_gs_bytes = fs::read(neg_dir.join("missing_transform.ply")).unwrap();
    for (req, expected_stage) in [
        (FrameRequirement::AbsoluteEdit, ContractStage::AbsoluteEdit),
        (
            FrameRequirement::WorldSpaceOperation,
            ContractStage::AbsoluteEdit,
        ),
    ] {
        let err = read_gaussian_ply_bytes(
            &valid_gs_bytes,
            &GaussianPlyImportOptions {
                frame: Some(FrameMetadata::unit_unspecified(SignedAxis::PosY)),
                requirement: req,
                sh_policy: PlyShPolicy::M0Strict,
            },
        )
        .unwrap_err();
        assert_eq!(err.stage(), expected_stage);
        assert_eq!(err.manifest_reason(), "units");
        assert!(matches!(err, ContractError::UnknownUnits { .. }));
    }

    // Bare Gaussian PLY imported with NO caller frame and default WorldSpaceOperation refuses to guess!
    let err_bare =
        read_gaussian_ply_bytes(&valid_gs_bytes, &GaussianPlyImportOptions::default()).unwrap_err();
    assert!(matches!(err_bare, ContractError::UnknownUnits { .. }));

    // Bare Gaussian PLY imported with ImportOnly succeeds with source_transform == None,
    // and exporting as document refuses to guess!
    let bare_doc = read_gaussian_ply_bytes(
        &valid_gs_bytes,
        &GaussianPlyImportOptions::default().with_requirement(FrameRequirement::ImportOnly),
    )
    .unwrap();
    assert!(bare_doc.source_transform().is_none());
    assert!(matches!(
        write_gaussian_ply_document_bytes(&bare_doc, &GaussianPlyExportOptions::default()),
        Err(ContractError::UnknownUnits { .. })
    ));

    // OOM security: crafted header claiming 1,000,000,000 vertices on a 100-byte stream fails fast with ZERO OOM!
    let huge_header = "ply\nformat binary_little_endian 1.0\nelement vertex 1000000000\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
end_header\n";
    let mut crafted = huge_header.as_bytes().to_vec();
    crafted.extend_from_slice(&[0u8; 100]);

    let world_opts =
        GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());
    let err_huge_bytes = read_gaussian_ply_bytes(&crafted, &world_opts).unwrap_err();
    assert!(matches!(
        err_huge_bytes,
        ContractError::TruncatedPayload {
            expected_bytes: 56_000_000_000,
            actual_bytes: 100,
        }
    ));
    let err_huge_stream =
        read_gaussian_ply_reader(TinyChunkReader::new(&crafted, 13), &world_opts).unwrap_err();
    assert!(matches!(
        err_huge_stream.contract_error(),
        Some(ContractError::TruncatedPayload {
            expected_bytes: 56_000_000_000,
            actual_bytes: 100,
        })
    ));

    // Vertex count exceeding u32::MAX fails immediately as MalformedHeader.
    let overflow_header = huge_header.replace("1000000000", "5000000000");
    let err_u32 =
        read_gaussian_ply_reader(Cursor::new(overflow_header.as_bytes()), &world_opts).unwrap_err();
    assert!(matches!(
        err_u32.contract_error(),
        Some(ContractError::MalformedHeader { .. })
    ));

    // Mid-record streaming EOF (2 records declared, 1.5 records present) via 1-byte chunks.
    let two_recs = m0_g02_1_records(2);
    let full_two = build_standard_gaussian_ply(&two_recs, 0);
    let mid_eof = &full_two[..full_two.len() - 28]; // half of record 1 missing
    let err_mid =
        read_gaussian_ply_reader(TinyChunkReader::new(mid_eof, 1), &world_opts).unwrap_err();
    assert!(matches!(
        err_mid.contract_error(),
        Some(ContractError::TruncatedPayload {
            expected_bytes: 112,
            actual_bytes: 84,
        })
    ));

    // Trailing unexpected bytes after declared payload rejected deterministically.
    let mut with_trailing = full_two.clone();
    with_trailing.extend_from_slice(&[1, 2, 3, 4]);
    assert!(matches!(
        read_gaussian_ply_bytes(&with_trailing, &world_opts),
        Err(ContractError::TruncatedPayload {
            expected_bytes: 112,
            actual_bytes: 116
        })
    ));
    assert!(matches!(
        read_gaussian_ply_reader(Cursor::new(&with_trailing), &world_opts)
            .unwrap_err()
            .contract_error(),
        Some(ContractError::TruncatedPayload {
            expected_bytes: 112,
            actual_bytes: 116
        })
    ));

    // Extra non-vertex element rejected deterministically.
    let extra_elem = "ply\nformat binary_little_endian 1.0\nelement vertex 0\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
element chunk 1\nproperty float min_x\nend_header\n\0\0\0\0";
    assert!(matches!(
        read_gaussian_ply_bytes(extra_elem.as_bytes(), &world_opts),
        Err(ContractError::MalformedHeader { .. })
    ));

    // Duplicate element & duplicate property rejected.
    let dup_prop = "ply\nformat binary_little_endian 1.0\nelement vertex 0\n\
property float x\nproperty float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
end_header\n";
    assert!(matches!(
        read_gaussian_ply_bytes(dup_prop.as_bytes(), &world_opts),
        Err(ContractError::MalformedHeader { .. })
    ));

    // Non-LE formats rejected (ascii 1.0, binary_big_endian 1.0).
    for fmt in ["format ascii 1.0", "format binary_big_endian 1.0"] {
        let bad_fmt = format!("ply\n{fmt}\nelement vertex 0\nend_header\n");
        assert!(matches!(
            read_gaussian_ply_reader(Cursor::new(bad_fmt.as_bytes()), &world_opts)
                .unwrap_err()
                .contract_error(),
            Some(ContractError::MalformedHeader { .. })
        ));
    }

    // List property in vertex element rejected.
    let list_vertex = "ply\nformat binary_little_endian 1.0\nelement vertex 0\n\
property float x\nproperty float y\nproperty float z\n\
property list uchar int extra_list\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
end_header\n";
    assert!(matches!(
        read_gaussian_ply_bytes(list_vertex.as_bytes(), &world_opts),
        Err(ContractError::MalformedHeader { .. })
    ));

    // `comment end_header` without real `end_header` rejected; valid CRLF + `comment end_header` accepted.
    let fake_end = "ply\nformat binary_little_endian 1.0\nelement vertex 0\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n\
property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
comment end_header\n";
    assert!(matches!(
        read_gaussian_ply_reader(Cursor::new(fake_end.as_bytes()), &world_opts)
            .unwrap_err()
            .contract_error(),
        Some(ContractError::MalformedHeader { .. })
    ));

    let valid_crlf = format!("{fake_end}end_header\n").replace('\n', "\r\n");
    let crlf_doc =
        read_gaussian_ply_reader(TinyChunkReader::new(valid_crlf.as_bytes(), 5), &world_opts)
            .unwrap();
    assert_eq!(crlf_doc.active_count(), 0);

    // Scale ±1000 rejected on all 3 axes with exact record index & Import stage!
    for axis in 0..3 {
        for bad_val in [1000.0f32, -1000.0f32] {
            let mut recs = m0_g02_1_records(2);
            recs[1].scale[axis] = bad_val;
            let ply = build_standard_gaussian_ply(&recs, 0);
            let err = read_gaussian_ply_reader(Cursor::new(&ply), &world_opts).unwrap_err();
            let cerr = err.contract_error().expect("contract error");
            assert_eq!(cerr.stage(), ContractStage::Import);
            assert_eq!(cerr.code(), "invalid_scale");
            assert!(matches!(
                cerr,
                ContractError::InvalidScale { index: Some(1), .. }
            ));
        }
    }

    // Oversized header > MAX_PLY_HEADER_BYTES rejected without OOM.
    let mut giant_header = b"ply\nformat binary_little_endian 1.0\n".to_vec();
    giant_header.resize(energon_domain::MAX_PLY_HEADER_BYTES + 64, b'a');
    let err_giant = read_gaussian_ply_reader(Cursor::new(&giant_header), &world_opts).unwrap_err();
    assert!(matches!(
        err_giant.contract_error(),
        Some(ContractError::MalformedHeader { .. })
    ));
}

#[test]
#[ignore = "Requires generated full-size M0 corpus directory via ENERGON_M0_CORPUS_DIR"]
fn roundtrip_real_generated_m0_corpus_when_env_set() {
    let dir =
        PathBuf::from(std::env::var("ENERGON_M0_CORPUS_DIR").expect(
            "set ENERGON_M0_CORPUS_DIR to directory generated by benchmarks/m0/generate.py",
        ));

    let cases: [(&str, FrameMetadata, ShDegree, usize); 4] = [
        (
            "G01-1.ply",
            FrameMetadata::canonical_world(),
            ShDegree::Sh3,
            1_000_000,
        ),
        ("G02-1.ply", room_frame(), ShDegree::Sh0, 1_000_000),
        (
            "G03-1.ply",
            FrameMetadata::canonical_world(),
            ShDegree::Sh3,
            500_000,
        ),
        (
            "G03-2.ply",
            FrameMetadata::canonical_world(),
            ShDegree::Sh3,
            500_000,
        ),
    ];

    for (filename, frame, expected_deg, expected_count) in cases {
        let path = dir.join(filename);
        let opts = GaussianPlyImportOptions::default().with_frame(frame);
        let doc = read_gaussian_ply_path(&path, &opts)
            .unwrap_or_else(|e| panic!("import {filename} failed: {e}"));
        assert_eq!(doc.sh_degree(), expected_deg, "{filename}");
        assert_eq!(doc.active_count(), expected_count, "{filename}");

        let out_path = temp_test_file(&format!("m0_rt_{filename}"));
        let summary = write_gaussian_ply_path(
            &out_path,
            &doc.gaussians,
            doc.source_transform().unwrap(),
            &GaussianPlyExportOptions::default(),
        )
        .unwrap();
        assert_eq!(summary.vertex_count, expected_count, "{filename}");
        assert_eq!(summary.sh_degree, expected_deg, "{filename}");

        // Independent re-import with NO frame override!
        let reimported =
            read_gaussian_ply_path(&out_path, &GaussianPlyImportOptions::default()).unwrap();
        assert_eq!(reimported.frame, doc.frame, "{filename}");
        assert_eq!(reimported.active_count(), expected_count, "{filename}");
        assert_eq!(reimported.sh_degree(), expected_deg, "{filename}");

        // Compare raw source-space records of original vs exported PLY!
        let orig_bytes = fs::read(&path).unwrap();
        let exp_bytes = fs::read(&out_path).unwrap();
        let _ = fs::remove_file(&out_path);

        let orig_hdr = parse_ply_header(&orig_bytes).unwrap();
        let exp_hdr = parse_ply_header(&exp_bytes).unwrap();
        let orig_payload = &orig_bytes[orig_hdr.payload_offset..];
        let exp_payload = &exp_bytes[exp_hdr.payload_offset..];
        assert_eq!(orig_payload.len(), exp_payload.len(), "{filename}");

        let rest_count = expected_deg.rest_total_rgb();
        let stride = (14 + rest_count) * 4;
        let mut max_center_rel = 0.0_f64;
        let mut max_quat_deg = 0.0_f64;
        let mut max_scale_abs = 0.0_f64;
        let mut max_opacity_abs = 0.0_f64;
        let mut max_dc_abs = 0.0_f64;
        let mut max_rest_abs = 0.0_f64;

        let rf = |buf: &[u8], off: usize| f32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        for i in 0..expected_count {
            let base = i * stride;
            let p0 = [
                rf(orig_payload, base),
                rf(orig_payload, base + 4),
                rf(orig_payload, base + 8),
            ];
            let p1 = [
                rf(exp_payload, base),
                rf(exp_payload, base + 4),
                rf(exp_payload, base + 8),
            ];
            let dist = vec3_dist(p0.map(f64::from), p1.map(f64::from));
            let mag =
                (f64::from(p0[0]).powi(2) + f64::from(p0[1]).powi(2) + f64::from(p0[2]).powi(2))
                    .sqrt()
                    .max(1.0);
            max_center_rel = max_center_rel.max(dist / mag);

            for c in 0..3 {
                let d0 = f64::from(rf(orig_payload, base + 12 + c * 4));
                let d1 = f64::from(rf(exp_payload, base + 12 + c * 4));
                max_dc_abs = max_dc_abs.max((d0 - d1).abs());
            }
            for k in 0..rest_count {
                let r0 = f64::from(rf(orig_payload, base + 24 + k * 4));
                let r1 = f64::from(rf(exp_payload, base + 24 + k * 4));
                max_rest_abs = max_rest_abs.max((r0 - r1).abs());
            }
            let tail = base + 24 + rest_count * 4;
            max_opacity_abs = max_opacity_abs
                .max((f64::from(rf(orig_payload, tail)) - f64::from(rf(exp_payload, tail))).abs());
            for s in 0..3 {
                let s0 = f64::from(rf(orig_payload, tail + 4 + s * 4));
                let s1 = f64::from(rf(exp_payload, tail + 4 + s * 4));
                max_scale_abs = max_scale_abs.max((s0 - s1).abs());
            }
            let q0 = QuaternionWxyz::from_raw([
                f64::from(rf(orig_payload, tail + 16)),
                f64::from(rf(orig_payload, tail + 20)),
                f64::from(rf(orig_payload, tail + 24)),
                f64::from(rf(orig_payload, tail + 28)),
            ])
            .unwrap();
            let q1 = QuaternionWxyz::from_raw([
                f64::from(rf(exp_payload, tail + 16)),
                f64::from(rf(exp_payload, tail + 20)),
                f64::from(rf(exp_payload, tail + 24)),
                f64::from(rf(exp_payload, tail + 28)),
            ])
            .unwrap();
            max_quat_deg = max_quat_deg.max(q0.angular_error_deg(q1));
        }

        eprintln!(
            "[M0 CORPUS] {filename} ({expected_count} splats, {expected_deg:?}): \
center_rel={max_center_rel:.3e}, quat_deg={max_quat_deg:.3e}, \
scale_abs={max_scale_abs:.3e}, opacity_abs={max_opacity_abs:.3e}, \
dc_abs={max_dc_abs:.3e}, rest_abs={max_rest_abs:.3e}"
        );
        assert!(
            max_center_rel <= 1e-5,
            "{filename}: center_rel={max_center_rel}"
        );
        assert!(max_quat_deg <= 0.01, "{filename}: quat_deg={max_quat_deg}");
        assert!(
            max_scale_abs <= 1e-5,
            "{filename}: scale_abs={max_scale_abs}"
        );
        assert!(
            max_opacity_abs <= 1e-6,
            "{filename}: opacity_abs={max_opacity_abs}"
        );
        assert!(max_dc_abs <= 1e-6, "{filename}: dc_abs={max_dc_abs}");
        assert!(max_rest_abs <= 1e-5, "{filename}: rest_abs={max_rest_abs}");
    }
}
