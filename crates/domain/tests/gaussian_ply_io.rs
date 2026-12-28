use energon_core::{Column, PAGE_LEN};
use energon_domain::{
    AxisConvention, ContractError, ContractStage, FrameMetadata, FrameRequirement, GaussianColumns,
    GaussianPlyExportOptions, GaussianPlyImportOptions, GaussianSample, Gaussians, LengthUnit,
    LogScale, Mat3, Mat4, OpacityLogit, PlyShPolicy, QuaternionWxyz, SH3_REST_TOTAL_RGB,
    STREAM_READ_BUFFER_MAX_BYTES, ShDegree, SignedAxis, SourceTransform, eval_sh_rgb,
    parse_ply_header, read_gaussian_ply_bytes, read_gaussian_ply_path, read_gaussian_ply_reader,
    sigmoid, validate_ply_bytes, write_gaussian_ply_bytes, write_gaussian_ply_document_bytes,
    write_gaussian_ply_path, write_gaussian_ply_writer,
};
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "gaussian_ply_io/world_box.rs"]
mod world_box;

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
    world_aabb_diag_m: f64,
    world_eps_m: f64,
    max_world_center_err_m: f64,
    max_center_abs: f64,
    max_center_rel: f64,
    max_quat_deg: f64,
    max_scale_abs: f64,
    max_linear_scale_rel: f64,
    max_opacity_abs: f64,
    max_alpha_abs: f64,
    max_dc_abs: f64,
    max_dc_rel: f64,
    max_rest_abs: f64,
    max_rest_rel: f64,
}

fn compare_raw_records_in_world(
    expected: &[RawGaussian],
    actual: &[RawGaussian],
    tx: &SourceTransform,
) -> RoundTripMetrics {
    assert_eq!(expected.len(), actual.len());
    let mut m = RoundTripMetrics::default();
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];

    for (a, b) in expected.iter().zip(actual.iter()) {
        let wa = tx.source_to_world_point(a.pos.map(f64::from)).unwrap();
        let wb = tx.source_to_world_point(b.pos.map(f64::from)).unwrap();
        for axis in 0..3 {
            lo[axis] = lo[axis].min(wa[axis]);
            hi[axis] = hi[axis].max(wa[axis]);
        }
        m.max_world_center_err_m = m.max_world_center_err_m.max(vec3_dist(wa, wb));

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
            let sa = f64::from(a.scale[i]);
            let sb = f64::from(b.scale[i]);
            m.max_scale_abs = m.max_scale_abs.max((sa - sb).abs());
            let lin_a = sa.exp();
            let lin_b = sb.exp();
            m.max_linear_scale_rel = m.max_linear_scale_rel.max((lin_a - lin_b).abs() / lin_a);

            let dca = f64::from(a.dc[i]);
            let dcb = f64::from(b.dc[i]);
            let dc_err = (dca - dcb).abs();
            m.max_dc_abs = m.max_dc_abs.max(dc_err);
            m.max_dc_rel = m.max_dc_rel.max(dc_err / dca.abs().max(1.0));
        }
        let opa = f64::from(a.opacity);
        let opb = f64::from(b.opacity);
        m.max_opacity_abs = m.max_opacity_abs.max((opa - opb).abs());
        m.max_alpha_abs = m
            .max_alpha_abs
            .max((sigmoid(opa).unwrap() - sigmoid(opb).unwrap()).abs());

        assert_eq!(a.rest.len(), b.rest.len());
        for (&ra, &rb) in a.rest.iter().zip(b.rest.iter()) {
            let fa = f64::from(ra);
            let fb = f64::from(rb);
            let err = (fa - fb).abs();
            m.max_rest_abs = m.max_rest_abs.max(err);
            m.max_rest_rel = m.max_rest_rel.max(err / fa.abs().max(1.0));
        }
    }

    if !expected.is_empty() {
        m.world_aabb_diag_m = vec3_dist(lo, hi);
        // Frozen PRD P0 contract (docs/02-prd-v1.md, benchmarks/m0/README.md): eps = 1e-6 * D.
        m.world_eps_m = 1e-6 * m.world_aabb_diag_m;
    }
    m
}

fn compare_raw_records(expected: &[RawGaussian], actual: &[RawGaussian]) -> RoundTripMetrics {
    compare_raw_records_in_world(expected, actual, &SourceTransform::identity())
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
    assert_eq!(doc.active_count().unwrap(), 5000);
    // Verify 16 KiB paging boundary crossing (4096 + 904).
    assert_eq!(
        doc.gaussians.columns().centers[0]
            .chunks()
            .map(|chunk| chunk.unwrap().len())
            .collect::<Vec<_>>(),
        vec![PAGE_LEN, 5000 - PAGE_LEN]
    );

    // Check C1.room_probe (id 9) directly in canonical world meters (origin-shifted + origin_shift).
    let c9 = doc.world_center(9).unwrap();
    assert!(vec3_dist(c9, [-1.0, 1.0, 1.0]) < 1e-6);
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
    assert_eq!(reimported.active_count().unwrap(), 5000);

    let raw_exported = parse_raw_standard_records(&exported_bytes, 0);
    let sh0_metrics = compare_raw_records_in_world(
        &room_records,
        &raw_exported,
        doc.source_transform().unwrap(),
    );
    eprintln!(
        "[M0 SYNTH] G02-1_5000 (SH0 room): world_err={:.3e} m <= eps={:.3e} m (D={:.3} m), quat_deg={:.3e}, scale_abs={:.3e}, opacity_abs={:.3e}, dc_abs={:.3e}",
        sh0_metrics.max_world_center_err_m,
        sh0_metrics.world_eps_m,
        sh0_metrics.world_aabb_diag_m,
        sh0_metrics.max_quat_deg,
        sh0_metrics.max_scale_abs,
        sh0_metrics.max_opacity_abs,
        sh0_metrics.max_dc_abs
    );
    assert!(
        sh0_metrics.max_world_center_err_m <= sh0_metrics.world_eps_m,
        "SH0 room world_err={} > eps={}",
        sh0_metrics.max_world_center_err_m,
        sh0_metrics.world_eps_m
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
        assert_eq!(doc.active_count().unwrap(), 5000);
        assert_eq!(doc.gaussians.columns().sh_rest.len(), 45);
        assert_eq!(
            doc.gaussians.columns().sh_rest[44]
                .chunks()
                .map(|chunk| chunk.unwrap().len())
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
        assert_eq!(reimported.active_count().unwrap(), 5000);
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
            "opencv_y_down_mm_no_explicit_shift",
            SourceTransform::from_convention(
                AxisConvention::OPENCV_Y_DOWN_Z_FWD_RH,
                LengthUnit::Millimeter,
                [-0.5, 1.25, -3.5],
            )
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

        // Cross-check canonical row 0 against C1's GaussianSample reference implementation
        // using the document's resolved (auto-anchored) SourceTransform!
        let doc_tx = doc.source_transform().unwrap();
        let ref_sample = GaussianSample::new(
            records[0].pos.map(f64::from),
            records[0].dc.map(f64::from),
            records[0].rest.iter().map(|&v| f64::from(v)).collect(),
            OpacityLogit::new(f64::from(records[0].opacity)).unwrap(),
            LogScale::new(records[0].scale.map(f64::from)).unwrap(),
            QuaternionWxyz::from_raw(records[0].rot.map(f64::from)).unwrap(),
        )
        .unwrap()
        .transform_to_canonical(doc_tx)
        .unwrap();

        assert!(
            vec3_dist(doc.world_center(0).unwrap(), ref_sample.position) < 1e-6,
            "{label}: canonical world position mismatch"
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
        assert_eq!(reimported.frame, doc.frame, "{label}");
        assert_eq!(reimported.source_transform, doc.source_transform, "{label}");
        assert_eq!(reimported.active_count().unwrap(), records.len());
        assert_eq!(reimported.sh_degree(), ShDegree::Sh3);

        let raw_out = parse_raw_standard_records(&exported, 45);
        let m = compare_raw_records_in_world(&records, &raw_out, doc_tx);
        eprintln!(
            "[TX] {label}: world_err={:.3e} m <= eps={:.3e} m (D={:.6} m), quat_deg={:.3e}, lin_scale_rel={:.3e}, alpha_abs={:.3e}, dc_rel={:.3e}, rest_rel={:.3e}",
            m.max_world_center_err_m,
            m.world_eps_m,
            m.world_aabb_diag_m,
            m.max_quat_deg,
            m.max_linear_scale_rel,
            m.max_alpha_abs,
            m.max_dc_rel,
            m.max_rest_rel
        );
        assert!(
            m.max_world_center_err_m <= m.world_eps_m,
            "{label}: world_err={} > eps={} (D={})",
            m.max_world_center_err_m,
            m.world_eps_m,
            m.world_aabb_diag_m
        );
        assert!(
            m.max_quat_deg <= 0.01,
            "{label}: quat_deg={}",
            m.max_quat_deg
        );
        assert!(
            m.max_linear_scale_rel <= 1e-5,
            "{label}: lin_scale_rel={}",
            m.max_linear_scale_rel
        );
        assert!(
            m.max_alpha_abs <= 1e-5,
            "{label}: alpha_abs={}",
            m.max_alpha_abs
        );
        assert!(m.max_dc_rel <= 1e-5, "{label}: dc_rel={}", m.max_dc_rel);
        assert!(
            m.max_rest_rel <= 1e-5,
            "{label}: rest_rel={}",
            m.max_rest_rel
        );
    }

    // 33-row Z-up cm control fixture (translation [1, -2, 3], no explicit origin_shift)
    // verifying both bytes and streaming reader pass world AABB eps = 1e-6 * D on every row!
    let records_33: Vec<RawGaussian> = (0..33)
        .map(|i| {
            let t = i as f32;
            let q = QuaternionWxyz::from_raw([
                0.65 + 0.01 * f64::from(t),
                -0.25 + 0.02 * f64::from(t),
                0.35 - 0.01 * f64::from(t),
                -0.45 + 0.015 * f64::from(t),
            ])
            .unwrap()
            .as_array()
            .map(|v| v as f32);
            RawGaussian {
                pos: [1.1 + 0.08 * t, -2.3 + 0.06 * t, 3.6 - 0.075 * t],
                dc: [0.2 - 0.01 * t, -0.1 + 0.015 * t, 0.4 - 0.005 * t],
                rest: (0..45)
                    .map(|k| {
                        ((k as f32 - 22.0) * 0.025 + t * 0.003)
                            * if k % 2 == 0 { 1.0 } else { -1.0 }
                    })
                    .collect(),
                opacity: -2.5 + 0.2 * t,
                scale: [-2.0 - 0.05 * t, -3.5 + 0.04 * t, -5.0 + 0.03 * t],
                rot: q,
            }
        })
        .collect();
    let ply_33 = build_standard_gaussian_ply(&records_33, 45);
    let tx_zup_cm = SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Centimeter,
        [1.0, -2.0, 3.0],
    )
    .unwrap();
    let frame_zup_cm = FrameMetadata {
        unit: Some(LengthUnit::Centimeter),
        source_up: Some(SignedAxis::PosZ),
        source_to_canonical: Some(tx_zup_cm.source_to_canonical()),
        canonical_to_source: Some(tx_zup_cm.canonical_to_source()),
        origin_shift: [0.0; 3],
    };
    let doc_33 = read_gaussian_ply_reader(
        Cursor::new(&ply_33),
        &GaussianPlyImportOptions::default().with_frame(frame_zup_cm),
    )
    .unwrap();
    let exp_33 =
        write_gaussian_ply_document_bytes(&doc_33, &GaussianPlyExportOptions::default()).unwrap();
    let re_33 = read_gaussian_ply_bytes(&exp_33, &GaussianPlyImportOptions::default()).unwrap();
    assert_eq!(re_33.frame, doc_33.frame);
    let m33 = compare_raw_records_in_world(
        &records_33,
        &parse_raw_standard_records(&exp_33, 45),
        doc_33.source_transform().unwrap(),
    );
    eprintln!(
        "[TX] z_up_rh_cm_33rows: world_err={:.3e} m <= eps={:.3e} m (D={:.6} m), quat_deg={:.3e}, lin_scale_rel={:.3e}",
        m33.max_world_center_err_m,
        m33.world_eps_m,
        m33.world_aabb_diag_m,
        m33.max_quat_deg,
        m33.max_linear_scale_rel
    );
    assert!(m33.max_world_center_err_m <= m33.world_eps_m);
    assert!(m33.max_quat_deg <= 0.01);
    assert!(m33.max_linear_scale_rel <= 1e-5);

    // General non-uniform affine shear transform: verify ALL 32 rows (including unsorted scales on row 31).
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
    // Verify canonical covariance matches A * Sigma * A^T on EVERY row!
    for (row_i, rec) in records.iter().enumerate() {
        let src_s = GaussianSample::new(
            rec.pos.map(f64::from),
            rec.dc.map(f64::from),
            rec.rest.iter().map(|&v| f64::from(v)).collect(),
            OpacityLogit::new(f64::from(rec.opacity)).unwrap(),
            LogScale::new(rec.scale.map(f64::from)).unwrap(),
            QuaternionWxyz::from_raw(rec.rot.map(f64::from)).unwrap(),
        )
        .unwrap();
        let r_u32 = row_i as u32;
        let can_s = GaussianSample::new(
            doc_shear.world_center(r_u32).unwrap(),
            doc_shear.gaussians.sh_dc(r_u32).unwrap().map(f64::from),
            (0..45)
                .map(|k| f64::from(doc_shear.gaussians.sh_rest(r_u32, k).unwrap()))
                .collect(),
            OpacityLogit::new(f64::from(doc_shear.gaussians.opacity_logit(r_u32).unwrap()))
                .unwrap(),
            LogScale::new(doc_shear.gaussians.log_scale(r_u32).unwrap().map(f64::from)).unwrap(),
            QuaternionWxyz::from_raw(
                doc_shear
                    .gaussians
                    .rotation_wxyz(r_u32)
                    .unwrap()
                    .map(f64::from),
            )
            .unwrap(),
        )
        .unwrap();
        let expected_cov = shear
            .mul_mat(&src_s.covariance())
            .mul_mat(&shear.transpose());
        assert!(
            can_s.covariance().max_abs_diff(&expected_cov) < 1e-6,
            "shear canonical covariance mismatch at row {row_i}"
        );
    }

    // Export + independent re-import and assert EVERY SINGLE ROW (all 32 rows!) meets PRD P0 bars!
    let exported_shear =
        write_gaussian_ply_document_bytes(&doc_shear, &GaussianPlyExportOptions::default())
            .unwrap();
    let reimported_shear =
        read_gaussian_ply_bytes(&exported_shear, &GaussianPlyImportOptions::default()).unwrap();
    assert_eq!(reimported_shear.frame, doc_shear.frame);
    let raw_shear = parse_raw_standard_records(&exported_shear, 45);
    let m_shear =
        compare_raw_records_in_world(&records, &raw_shear, doc_shear.source_transform().unwrap());
    eprintln!(
        "[SHEAR-32] world_err={:.3e} m <= eps={:.3e} m, quat_deg={:.3e}, lin_scale_rel={:.3e}, scale_abs={:.3e}, alpha_abs={:.3e}, dc_rel={:.3e}, rest_rel={:.3e}",
        m_shear.max_world_center_err_m,
        m_shear.world_eps_m,
        m_shear.max_quat_deg,
        m_shear.max_linear_scale_rel,
        m_shear.max_scale_abs,
        m_shear.max_alpha_abs,
        m_shear.max_dc_rel,
        m_shear.max_rest_rel
    );
    assert!(m_shear.max_world_center_err_m <= m_shear.world_eps_m);
    assert!(
        m_shear.max_quat_deg <= 0.01,
        "shear quat_deg={}",
        m_shear.max_quat_deg
    );
    assert!(
        m_shear.max_linear_scale_rel <= 1e-5,
        "shear lin_scale_rel={}",
        m_shear.max_linear_scale_rel
    );
    assert!(m_shear.max_scale_abs <= 1e-5);
    assert!(m_shear.max_alpha_abs <= 1e-5);
    assert!(m_shear.max_dc_rel <= 1e-5);
    assert!(m_shear.max_rest_rel <= 1e-5);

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
    assert_eq!(doc.active_count().unwrap(), 2);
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
    assert_eq!(doc.active_count().unwrap(), expected_remaining);

    let exported =
        write_gaussian_ply_document_bytes(&doc, &GaussianPlyExportOptions::default()).unwrap();
    let exported_header = parse_ply_header(&exported).unwrap();
    assert_eq!(
        exported_header.element("vertex").unwrap().count,
        expected_remaining
    );

    let reimported =
        read_gaussian_ply_bytes(&exported, &GaussianPlyImportOptions::default()).unwrap();
    assert_eq!(reimported.active_count().unwrap(), expected_remaining);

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
        assert_eq!(reimported.active_count().unwrap(), 0);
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
    assert_eq!(re_zero.active_count().unwrap(), 0);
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
    assert_eq!(re.active_count().unwrap(), 2);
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
    assert_eq!(crlf_doc.active_count().unwrap(), 0);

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
        assert_eq!(doc.active_count().unwrap(), expected_count, "{filename}");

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
        assert_eq!(
            reimported.active_count().unwrap(),
            expected_count,
            "{filename}"
        );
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

#[test]
fn shear_roundtrip_preserves_axis_order_scales_orientation_and_degenerate_frames() {
    // 33-row SH3 fixture covering EVERY R2 Jeff probe with ZERO skipped rows:
    // - rows 0..7: isotropic sphere (0) + oblate disks (1..4) + prolate cigars (4..7)
    // - row 7: near-degenerate [-2.0, -2.0001, -3.0]
    // - row 8: small-axis distinct [1.0, -9.0, -9.2]
    // - row 9: exact R2 near-equal-trace tie probe [0.21754226, -0.5, -5.5] with identity quat [1, 0, 0, 0]
    // - row 31: R1 unsorted [-3.5500002, -2.26, -4.07]
    // - row 32: cyclic [-3.1, -4.8, -1.9]
    // - remaining rows: all 6 distinct unsorted scale permutations
    let mut records: Vec<RawGaussian> = Vec::with_capacity(33);
    for i in 0..33 {
        let t = i as f32;
        let q = if i == 9 {
            [1.0, 0.0, 0.0, 0.0]
        } else {
            QuaternionWxyz::from_raw([
                0.7 + 0.02 * f64::from(t),
                -0.3 + 0.01 * f64::from(t),
                0.4 - 0.015 * f64::from(t),
                -0.5 + 0.025 * f64::from(t),
            ])
            .unwrap()
            .as_array()
            .map(|v| v as f32)
        };
        let scale = match i {
            // Degenerate 3-fold (isotropic sphere)
            0 => [-3.0, -3.0, -3.0],
            // Degenerate 2-fold (oblate disk on XY, YZ, XZ)
            1 => [-2.0, -2.0, -5.0],
            2 => [-5.0, -2.0, -2.0],
            3 => [-2.0, -5.0, -2.0],
            // Degenerate 2-fold (prolate cigar along X, Y, Z)
            4 => [-1.5, -4.5, -4.5],
            5 => [-4.5, -1.5, -4.5],
            6 => [-4.5, -4.5, -1.5],
            // R2 near-degenerate probe
            7 => [-2.0, -2.0001, -3.0],
            // R2 small-axis distinct probe (must never be falsely merged!)
            8 => [1.0, -9.0, -9.2],
            // R2 near-equal-trace tie probe
            9 => [0.21754226, -0.5, -5.5],
            // Explicit R1 failing row (unsorted: s1 > s0 > s2)
            31 => [-3.5500002, -2.26, -4.07],
            // Explicit cyclic permutation (s2 > s0 > s1)
            32 => [-3.1, -4.8, -1.9],
            // Remaining rows cycle through all 6 distinct non-degenerate scale orderings
            _ => {
                let a = -1.8 - 0.02 * t;
                let b = -3.2 - 0.01 * t;
                let c = -4.8 + 0.01 * t;
                match i % 6 {
                    0 => [a, b, c],
                    1 => [b, a, c],
                    2 => [c, a, b],
                    3 => [a, c, b],
                    4 => [b, c, a],
                    _ => [c, b, a],
                }
            }
        };
        records.push(RawGaussian {
            pos: [1.25 + 0.1 * t, -2.5 + 0.07 * t, 3.75 - 0.09 * t],
            dc: [0.3 - 0.01 * t, -0.2 + 0.02 * t, 0.5 - 0.005 * t],
            rest: (0..45)
                .map(|k| {
                    ((k as f32 - 22.0) * 0.03 + t * 0.004) * if k % 2 == 0 { 1.0 } else { -1.0 }
                })
                .collect(),
            opacity: -3.0 + 0.2 * t,
            scale,
            rot: q,
        });
    }
    let ply_bytes = build_standard_gaussian_ply(&records, 45);

    // All 4 Jeff shear probes: tie, moderate_shear_m, strong_shear_m, reflected_shear_cm!
    let shear_cases: [(&str, Mat3, [f64; 3], LengthUnit); 4] = [
        (
            "tie_shear_m",
            Mat3::from_cols([[1.0, 0.25, 0.0], [0.25, 2.0, 0.0], [0.0, 0.0, 1.0]]),
            [0.5, -1.0, 2.0],
            LengthUnit::Meter,
        ),
        (
            "moderate_shear_m",
            Mat3::from_cols([[1.5, 0.2, 0.0], [0.0, 0.7, -0.3], [0.1, 0.0, 2.0]]),
            [0.5, -1.0, 2.0],
            LengthUnit::Meter,
        ),
        (
            "strong_shear_m",
            Mat3::from_cols([[1.0, 1.2, 0.4], [-0.3, 1.4, 0.8], [0.2, -0.5, 0.9]]),
            [-3.0, 4.0, -5.0],
            LengthUnit::Meter,
        ),
        (
            "reflected_shear_cm",
            Mat3::from_diagonal([1.0, 1.0, -1.0])
                .mul_mat(&Mat3::from_cols([
                    [1.5, 0.2, 0.0],
                    [0.0, 0.7, -0.3],
                    [0.1, 0.0, 2.0],
                ]))
                .scale(0.01),
            [1.0, -2.0, 3.0],
            LengthUnit::Centimeter,
        ),
    ];

    for (label, linear, translation, unit) in shear_cases {
        let tx = SourceTransform::from_matrix(
            Mat4::from_linear_translation(linear, translation),
            unit,
            SignedAxis::PosY,
        )
        .unwrap();
        let frame = FrameMetadata {
            unit: Some(unit),
            source_up: Some(SignedAxis::PosY),
            source_to_canonical: Some(tx.source_to_canonical()),
            canonical_to_source: Some(tx.canonical_to_source()),
            origin_shift: [0.0; 3],
        };

        // Hop 1: import -> export -> independent re-import (no frame override!).
        let doc1 = read_gaussian_ply_bytes(
            &ply_bytes,
            &GaussianPlyImportOptions::default().with_frame(frame),
        )
        .unwrap();
        let exported1 =
            write_gaussian_ply_document_bytes(&doc1, &GaussianPlyExportOptions::default()).unwrap();
        let doc2 =
            read_gaussian_ply_bytes(&exported1, &GaussianPlyImportOptions::default()).unwrap();
        assert_eq!(doc2.frame, doc1.frame, "{label} hop1 frame");
        assert_eq!(
            doc2.active_count().unwrap(),
            records.len(),
            "{label} hop1 count"
        );
        assert_eq!(doc2.sh_degree(), ShDegree::Sh3, "{label} hop1 sh");

        // Hop 2: export2 -> independent re-import2 (verify 2-hop stability across ALL 33 rows!).
        let exported2 =
            write_gaussian_ply_document_bytes(&doc2, &GaussianPlyExportOptions::default()).unwrap();
        let doc3 = read_gaussian_ply_reader(
            Cursor::new(&exported2),
            &GaussianPlyImportOptions::default(),
        )
        .unwrap();
        assert_eq!(doc3.frame, doc1.frame, "{label} hop2 frame");
        assert_eq!(
            doc3.active_count().unwrap(),
            records.len(),
            "{label} hop2 count"
        );
        assert_eq!(doc3.sh_degree(), ShDegree::Sh3, "{label} hop2 sh");

        for (hop_tag, exp_bytes) in [("hop1", &exported1), ("hop2", &exported2)] {
            let raw_out = parse_raw_standard_records(exp_bytes, 45);
            // Assert EVERY SINGLE ROW (0..33, ZERO skipped rows!) with genuine per-row failure counting!
            let tx_ref = doc1.source_transform().unwrap();
            let m = compare_raw_records_in_world(&records, &raw_out, tx_ref);
            let mut bad = 0usize;
            for (row_i, (a, b)) in records.iter().zip(raw_out.iter()).enumerate() {
                let row_m = compare_raw_records_in_world(
                    std::slice::from_ref(a),
                    std::slice::from_ref(b),
                    tx_ref,
                );
                let row_failed = row_m.max_world_center_err_m > m.world_eps_m
                    || row_m.max_quat_deg > 0.01
                    || row_m.max_linear_scale_rel > 1e-5
                    || row_m.max_scale_abs > 1e-5
                    || row_m.max_alpha_abs > 1e-5
                    || row_m.max_dc_rel > 1e-5
                    || row_m.max_rest_rel > 1e-5;
                if row_failed {
                    bad += 1;
                    eprintln!(
                        "[SHEAR-33-{hop_tag}] {label} FAIL row {row_i}: world_err={:.3e}, quat_deg={:.3e}, lin_scale_rel={:.3e}",
                        row_m.max_world_center_err_m,
                        row_m.max_quat_deg,
                        row_m.max_linear_scale_rel
                    );
                }
            }
            eprintln!(
                "[SHEAR-33-{hop_tag}] {label}: rows=0..{} bad={bad} world_err={:.3e} m <= eps={:.3e} m, quat_deg={:.3e}, lin_scale_rel={:.3e}, scale_abs={:.3e}, alpha_abs={:.3e}, dc_rel={:.3e}, rest_rel={:.3e}",
                records.len(),
                m.max_world_center_err_m,
                m.world_eps_m,
                m.max_quat_deg,
                m.max_linear_scale_rel,
                m.max_scale_abs,
                m.max_alpha_abs,
                m.max_dc_rel,
                m.max_rest_rel
            );
            assert_eq!(bad, 0, "{label} {hop_tag}: {bad} rows failed PRD P0 gates");
            assert!(
                m.max_world_center_err_m <= m.world_eps_m,
                "{label} {hop_tag}: world_err={} > eps={}",
                m.max_world_center_err_m,
                m.world_eps_m
            );
            assert!(
                m.max_quat_deg <= 0.01,
                "{label} {hop_tag}: quat_deg={}",
                m.max_quat_deg
            );
            assert!(
                m.max_linear_scale_rel <= 1e-5,
                "{label} {hop_tag}: lin_scale_rel={}",
                m.max_linear_scale_rel
            );
            assert!(
                m.max_scale_abs <= 1e-5,
                "{label} {hop_tag}: scale_abs={}",
                m.max_scale_abs
            );
            assert!(
                m.max_alpha_abs <= 1e-5,
                "{label} {hop_tag}: alpha_abs={}",
                m.max_alpha_abs
            );
            assert!(
                m.max_dc_rel <= 1e-5,
                "{label} {hop_tag}: dc_rel={}",
                m.max_dc_rel
            );
            assert!(
                m.max_rest_rel <= 1e-5,
                "{label} {hop_tag}: rest_rel={}",
                m.max_rest_rel
            );
        }
    }
}

#[test]
fn affine_source_cache_signed_zero_neg_quat_and_one_ulp_bypass() {
    // --- Fixture 1: R2/R3 `tie_shear_m` row 9 (near-equal-trace shear) ---
    let tie_linear = Mat3::from_cols([[1.0, 0.25, 0.0], [0.25, 2.0, 0.0], [0.0, 0.0, 1.0]]);
    let tie_tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(tie_linear, [0.5, -1.0, 2.0]),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let tie_frame = FrameMetadata {
        unit: Some(LengthUnit::Meter),
        source_up: Some(SignedAxis::PosY),
        source_to_canonical: Some(tie_tx.source_to_canonical()),
        canonical_to_source: Some(tie_tx.canonical_to_source()),
        origin_shift: [0.0; 3],
    };
    let tie_rec = RawGaussian {
        pos: [2.15, -1.87, 2.94],
        dc: [0.21, -0.02, 0.455],
        rest: Vec::new(),
        opacity: -1.2,
        scale: [0.21754226, -0.5, -5.5],
        rot: [1.0, 0.0, 0.0, 0.0],
    };
    let tie_ply = build_standard_gaussian_ply(std::slice::from_ref(&tie_rec), 0);
    let tie_opts = GaussianPlyImportOptions::default().with_frame(tie_frame);

    // Category A1: `tie_shear_m` row 9 changing canonical `q[1]` from `+0.0` to `-0.0` -> CACHE HIT!
    let mut doc_tie_negzero = read_gaussian_ply_bytes(&tie_ply, &tie_opts).unwrap();
    let mut can_q = doc_tie_negzero.gaussians.rotation_wxyz(0).unwrap();
    assert_eq!(can_q[1], 0.0);
    can_q[1] = -0.0_f32;
    assert!(can_q[1].is_sign_negative());
    doc_tie_negzero
        .gaussians
        .set_rotation_wxyz(0, can_q)
        .unwrap();

    let exp_tie_negzero =
        write_gaussian_ply_document_bytes(&doc_tie_negzero, &GaussianPlyExportOptions::default())
            .unwrap();
    let out_tie_negzero = parse_raw_standard_records(&exp_tie_negzero, 0);
    let m_tie_negzero = compare_raw_records_in_world(
        std::slice::from_ref(&tie_rec),
        &out_tie_negzero,
        doc_tie_negzero.source_transform().unwrap(),
    );
    eprintln!(
        "[R4 Cat-A1] tie q[1]=-0.0: scale={:?}, quat_deg={:.3e}, lin_scale_rel={:.3e}",
        out_tie_negzero[0].scale, m_tie_negzero.max_quat_deg, m_tie_negzero.max_linear_scale_rel
    );
    assert!(m_tie_negzero.max_quat_deg <= 0.01);
    assert_eq!(out_tie_negzero[0].scale, tie_rec.scale);
    assert_eq!(m_tie_negzero.max_linear_scale_rel, 0.0);

    // Category B1: `tie_shear_m` row 9 negating full canonical quaternion `q = -q` -> CACHE HIT!
    let mut doc_tie_negq = read_gaussian_ply_bytes(&tie_ply, &tie_opts).unwrap();
    let orig_can_q = doc_tie_negq.gaussians.rotation_wxyz(0).unwrap();
    let neg_can_q = orig_can_q.map(|x| -x);
    doc_tie_negq
        .gaussians
        .set_rotation_wxyz(0, neg_can_q)
        .unwrap();

    let exp_tie_negq =
        write_gaussian_ply_document_bytes(&doc_tie_negq, &GaussianPlyExportOptions::default())
            .unwrap();
    let out_tie_negq = parse_raw_standard_records(&exp_tie_negq, 0);
    let m_tie_negq = compare_raw_records_in_world(
        std::slice::from_ref(&tie_rec),
        &out_tie_negq,
        doc_tie_negq.source_transform().unwrap(),
    );
    eprintln!(
        "[R4 Cat-B1] tie q=-q: scale={:?}, quat_deg={:.3e}, lin_scale_rel={:.3e}",
        out_tie_negq[0].scale, m_tie_negq.max_quat_deg, m_tie_negq.max_linear_scale_rel
    );
    assert!(m_tie_negq.max_quat_deg <= 0.01);
    assert_eq!(out_tie_negq[0].scale, tie_rec.scale);
    assert_eq!(m_tie_negq.max_linear_scale_rel, 0.0);

    // --- Fixture 2: `diag(1, 2, 3)` source sphere (`log = [0, 0, 0]`, `q = [0.8, 0.6, 0, 0]`) ---
    let diag_tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(Mat3::from_diagonal([1.0, 2.0, 3.0]), [0.0; 3]),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let diag_frame = FrameMetadata {
        unit: Some(LengthUnit::Meter),
        source_up: Some(SignedAxis::PosY),
        source_to_canonical: Some(diag_tx.source_to_canonical()),
        canonical_to_source: Some(diag_tx.canonical_to_source()),
        origin_shift: [0.0; 3],
    };
    let sphere_rec = RawGaussian {
        pos: [0.5, -0.25, 0.75],
        dc: [0.1, 0.2, 0.3],
        rest: Vec::new(),
        opacity: 0.5,
        scale: [0.0, 0.0, 0.0],
        rot: [0.8, 0.6, 0.0, 0.0],
    };
    let sphere_ply = build_standard_gaussian_ply(std::slice::from_ref(&sphere_rec), 0);
    let diag_opts = GaussianPlyImportOptions::default().with_frame(diag_frame);

    // Category A2: `diag(1, 2, 3)` sphere setting canonical `log_scale[0] = -0.0` -> CACHE HIT!
    let mut doc_sphere_negzero = read_gaussian_ply_bytes(&sphere_ply, &diag_opts).unwrap();
    let mut can_s = doc_sphere_negzero.gaussians.log_scale(0).unwrap();
    assert_eq!(can_s[0], 0.0);
    can_s[0] = -0.0_f32;
    assert!(can_s[0].is_sign_negative());
    doc_sphere_negzero
        .gaussians
        .set_log_scale(0, can_s)
        .unwrap();

    let exp_sphere_negzero = write_gaussian_ply_document_bytes(
        &doc_sphere_negzero,
        &GaussianPlyExportOptions::default(),
    )
    .unwrap();
    let out_sphere_negzero = parse_raw_standard_records(&exp_sphere_negzero, 0);
    let m_sphere_negzero = compare_raw_records_in_world(
        std::slice::from_ref(&sphere_rec),
        &out_sphere_negzero,
        doc_sphere_negzero.source_transform().unwrap(),
    );
    eprintln!(
        "[R4 Cat-A2] diag(1,2,3) sphere log[0]=-0.0: scale={:?}, quat_deg={:.3e}, lin_scale_rel={:.3e}",
        out_sphere_negzero[0].scale,
        m_sphere_negzero.max_quat_deg,
        m_sphere_negzero.max_linear_scale_rel
    );
    assert!(m_sphere_negzero.max_quat_deg <= 0.01);
    assert_eq!(out_sphere_negzero[0].scale, sphere_rec.scale);
    assert_eq!(m_sphere_negzero.max_linear_scale_rel, 0.0);

    // Category B2: `diag(1, 2, 3)` sphere full `-q` negation -> CACHE HIT!
    let mut doc_sphere_negq = read_gaussian_ply_bytes(&sphere_ply, &diag_opts).unwrap();
    let sphere_can_q = doc_sphere_negq.gaussians.rotation_wxyz(0).unwrap();
    doc_sphere_negq
        .gaussians
        .set_rotation_wxyz(0, sphere_can_q.map(|x| -x))
        .unwrap();
    let exp_sphere_negq =
        write_gaussian_ply_document_bytes(&doc_sphere_negq, &GaussianPlyExportOptions::default())
            .unwrap();
    let out_sphere_negq = parse_raw_standard_records(&exp_sphere_negq, 0);
    let m_sphere_negq = compare_raw_records_in_world(
        std::slice::from_ref(&sphere_rec),
        &out_sphere_negq,
        doc_sphere_negq.source_transform().unwrap(),
    );
    eprintln!(
        "[R4 Cat-B2] diag(1,2,3) sphere q=-q: scale={:?}, quat_deg={:.3e}",
        out_sphere_negq[0].scale, m_sphere_negq.max_quat_deg
    );
    assert!(m_sphere_negq.max_quat_deg <= 0.01);
    assert_eq!(out_sphere_negq[0].scale, sphere_rec.scale);

    // Category B3: Partial sign flip on non-zero canonical component (`q != ±q_orig`) -> CACHE MISS!
    let mod_linear = Mat3::from_cols([[1.5, 0.2, 0.0], [0.0, 0.7, -0.3], [0.1, 0.0, 2.0]]);
    let mod_tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(mod_linear, [0.5, -1.0, 2.0]),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let mod_frame = FrameMetadata {
        unit: Some(LengthUnit::Meter),
        source_up: Some(SignedAxis::PosY),
        source_to_canonical: Some(mod_tx.source_to_canonical()),
        canonical_to_source: Some(mod_tx.canonical_to_source()),
        origin_shift: [0.0; 3],
    };
    let partial_rec = RawGaussian {
        pos: [1.0, 2.0, 3.0],
        dc: [0.1, 0.2, 0.3],
        rest: Vec::new(),
        opacity: 0.5,
        scale: [-2.0, -3.5, -5.0],
        rot: [0.6, 0.4, -0.5, 0.479_583_14],
    };
    let partial_ply = build_standard_gaussian_ply(std::slice::from_ref(&partial_rec), 0);
    let mut doc_partial = read_gaussian_ply_bytes(
        &partial_ply,
        &GaussianPlyImportOptions::default().with_frame(mod_frame),
    )
    .unwrap();
    let mut partial_can_q = doc_partial.gaussians.rotation_wxyz(0).unwrap();
    assert!(partial_can_q[0].abs() > 0.1 && partial_can_q[1].abs() > 0.1);
    partial_can_q[1] = -partial_can_q[1]; // flip ONLY component 1, NOT full -q!
    doc_partial
        .gaussians
        .set_rotation_wxyz(0, partial_can_q)
        .unwrap();
    let exp_partial_doc =
        write_gaussian_ply_document_bytes(&doc_partial, &GaussianPlyExportOptions::default())
            .unwrap();
    let exp_partial_raw = write_gaussian_ply_bytes(
        &doc_partial.gaussians,
        doc_partial.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        exp_partial_doc, exp_partial_raw,
        "partial sign flip must bypass AffineSourceCache and run live inverse SVD"
    );

    // Category C1: Real 1 ULP edit on canonical `log_scale` -> CACHE MISS (exact match to raw SVD)!
    let mut doc_ulp_scale = read_gaussian_ply_bytes(&sphere_ply, &diag_opts).unwrap();
    let mut s_ulp = doc_ulp_scale.gaussians.log_scale(0).unwrap();
    s_ulp[1] = s_ulp[1].next_up();
    doc_ulp_scale.gaussians.set_log_scale(0, s_ulp).unwrap();
    let exp_ulp_scale_doc =
        write_gaussian_ply_document_bytes(&doc_ulp_scale, &GaussianPlyExportOptions::default())
            .unwrap();
    let exp_ulp_scale_raw = write_gaussian_ply_bytes(
        &doc_ulp_scale.gaussians,
        doc_ulp_scale.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap();
    let out_ulp_scale = parse_raw_standard_records(&exp_ulp_scale_doc, 0);
    eprintln!(
        "[R4 Cat-C1] 1-ULP log_scale edit: doc==raw_svd ({}), exported_scale={:?}, stale_scale={:?}",
        exp_ulp_scale_doc == exp_ulp_scale_raw,
        out_ulp_scale[0].scale,
        sphere_rec.scale
    );
    assert_eq!(
        exp_ulp_scale_doc, exp_ulp_scale_raw,
        "1-ULP log_scale edit must bypass cache and run live inverse SVD"
    );
    assert_ne!(
        out_ulp_scale[0].scale, sphere_rec.scale,
        "1-ULP log_scale edit must not emit stale cached scale"
    );

    // Category C2: Real 1 ULP edit on canonical `rotation_wxyz` -> CACHE MISS (exact match to raw SVD)!
    let mut doc_ulp_rot = read_gaussian_ply_bytes(&tie_ply, &tie_opts).unwrap();
    let mut q_ulp = doc_ulp_rot.gaussians.rotation_wxyz(0).unwrap();
    q_ulp[0] = q_ulp[0].next_up();
    doc_ulp_rot.gaussians.set_rotation_wxyz(0, q_ulp).unwrap();
    let exp_ulp_rot_doc =
        write_gaussian_ply_document_bytes(&doc_ulp_rot, &GaussianPlyExportOptions::default())
            .unwrap();
    let exp_ulp_rot_raw = write_gaussian_ply_bytes(
        &doc_ulp_rot.gaussians,
        doc_ulp_rot.source_transform().unwrap(),
        &GaussianPlyExportOptions::default(),
    )
    .unwrap();
    let out_ulp_rot = parse_raw_standard_records(&exp_ulp_rot_doc, 0);
    eprintln!(
        "[R4 Cat-C2] 1-ULP rotation edit: doc==raw_svd ({}), exported_scale={:?}, stale_scale={:?}",
        exp_ulp_rot_doc == exp_ulp_rot_raw,
        out_ulp_rot[0].scale,
        tie_rec.scale
    );
    assert_eq!(
        exp_ulp_rot_doc, exp_ulp_rot_raw,
        "1-ULP rotation edit must bypass cache and run live inverse SVD"
    );
    assert_ne!(
        exp_ulp_rot_doc, exp_tie_negzero,
        "1-ULP rotation edit must not return stale cached tie source record"
    );
}

#[test]
fn shear_anti_stale_cache_edited_rows_and_small_axis_raw_svd() {
    let shear = Mat3::from_cols([[1.5, 0.2, 0.0], [0.0, 0.7, -0.3], [0.1, 0.0, 2.0]]);
    let tx = SourceTransform::from_matrix(
        Mat4::from_linear_translation(shear, [0.5, -1.0, 2.0]),
        LengthUnit::Meter,
        SignedAxis::PosY,
    )
    .unwrap();
    let frame = FrameMetadata {
        unit: Some(LengthUnit::Meter),
        source_up: Some(SignedAxis::PosY),
        source_to_canonical: Some(tx.source_to_canonical()),
        canonical_to_source: Some(tx.canonical_to_source()),
        origin_shift: [0.0; 3],
    };

    let records = vec![
        // Row 0: will have canonical rotation_wxyz mutated
        RawGaussian {
            pos: [1.0, 2.0, 3.0],
            dc: [0.1, 0.2, 0.3],
            rest: Vec::new(),
            opacity: 0.5,
            scale: [-2.0, -3.5, -5.0],
            rot: [1.0, 0.0, 0.0, 0.0],
        },
        // Row 1: will have canonical log_scale mutated
        RawGaussian {
            pos: [1.5, 2.5, 3.5],
            dc: [-0.2, 0.1, 0.4],
            rest: Vec::new(),
            opacity: -0.5,
            scale: [-2.2, -3.2, -4.2],
            rot: [0.5, -0.5, 0.5, 0.5],
        },
        // Row 2: will be deleted via ActiveRows
        RawGaussian {
            pos: [2.0, 3.0, 4.0],
            dc: [0.3, -0.3, 0.1],
            rest: Vec::new(),
            opacity: 1.0,
            scale: [-3.0, -3.0, -3.0],
            rot: [1.0, 0.0, 0.0, 0.0],
        },
        // Row 3: will have ONLY center + opacity mutated (scale/rot unedited -> exact sidecar hit!)
        RawGaussian {
            pos: [2.5, 3.5, 4.5],
            dc: [0.0, 0.25, -0.25],
            rest: Vec::new(),
            opacity: 0.25,
            scale: [-3.0, -3.0, -3.0], // sphere (would drift if sidecar weren't used!)
            rot: [0.5, 0.5, -0.5, 0.5],
        },
        // Row 4: completely unedited sphere + distinct scales after deleted row 2 (index shift check!)
        RawGaussian {
            pos: [3.0, 4.0, 5.0],
            dc: [0.2, 0.2, 0.2],
            rest: Vec::new(),
            opacity: 1.5,
            scale: [1.0, -9.0, -9.2],
            rot: [0.6, -0.4, 0.5, 0.479_583_14],
        },
    ];
    let ply_bytes = build_standard_gaussian_ply(&records, 0);
    let mut doc = read_gaussian_ply_bytes(
        &ply_bytes,
        &GaussianPlyImportOptions::default().with_frame(frame),
    )
    .unwrap();
    let doc_tx = doc.source_transform().unwrap().clone();

    // 1) Mutate row 0's canonical rotation (90 deg around +X) -> must bypass sidecar!
    let new_can_rot0 = [
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
        0.0,
        0.0,
    ];
    let old_can_scale0 = doc.gaussians.log_scale(0).unwrap();
    doc.gaussians.set_rotation_wxyz(0, new_can_rot0).unwrap();

    // 2) Mutate row 1's canonical log_scale -> must bypass sidecar!
    let new_can_scale1 = [-1.0_f32, -2.5_f32, -4.5_f32];
    let old_can_rot1 = doc.gaussians.rotation_wxyz(1).unwrap();
    doc.gaussians.set_log_scale(1, new_can_scale1).unwrap();

    // 3) Delete row 2 via ActiveRows.
    assert_eq!(doc.gaussians.delete(2), Ok(true));

    // 4) Mutate row 3's canonical center & opacity only (keep canonical scale/rot untouched!).
    let orig_c3 = doc.gaussians.center(3).unwrap();
    doc.gaussians
        .set_center(3, [orig_c3[0] + 0.5, orig_c3[1] - 0.25, orig_c3[2] + 0.125])
        .unwrap();
    doc.gaussians.set_opacity_logit(3, 2.75).unwrap();

    // Export via document API (uses sidecar for unedited rows, live SVD inverse for edited rows).
    let exported =
        write_gaussian_ply_document_bytes(&doc, &GaussianPlyExportOptions::default()).unwrap();
    let reimported =
        read_gaussian_ply_bytes(&exported, &GaussianPlyImportOptions::default()).unwrap();
    assert_eq!(reimported.active_count().unwrap(), 4);
    let raw_out = parse_raw_standard_records(&exported, 0);
    assert_eq!(raw_out.len(), 4);

    // Check edited row 0: exported source covariance MUST match F^-1 * Sigma_new_can0 * F^-T
    // (and NOT equal the stale original source rotation!).
    let expected_can0 = GaussianSample::new(
        doc.world_center(0).unwrap(),
        records[0].dc.map(f64::from),
        Vec::new(),
        OpacityLogit::new(f64::from(records[0].opacity)).unwrap(),
        LogScale::new(old_can_scale0.map(f64::from)).unwrap(),
        QuaternionWxyz::from_raw(new_can_rot0.map(f64::from)).unwrap(),
    )
    .unwrap();
    let expected_src0 = expected_can0.transform_to_source(&doc_tx).unwrap();
    let got_src0 = GaussianSample::new(
        raw_out[0].pos.map(f64::from),
        raw_out[0].dc.map(f64::from),
        Vec::new(),
        OpacityLogit::new(f64::from(raw_out[0].opacity)).unwrap(),
        LogScale::new(raw_out[0].scale.map(f64::from)).unwrap(),
        QuaternionWxyz::from_raw(raw_out[0].rot.map(f64::from)).unwrap(),
    )
    .unwrap();
    assert!(
        got_src0
            .covariance()
            .max_abs_diff(&expected_src0.covariance())
            < 1e-6,
        "edited row 0 must reflect mutated canonical rotation"
    );
    let stale_q0 = QuaternionWxyz::from_raw(records[0].rot.map(f64::from)).unwrap();
    assert!(
        got_src0.rotation.angular_error_deg(stale_q0) > 10.0,
        "edited row 0 must NOT emit stale cached rotation"
    );

    // Check edited row 1: exported source covariance MUST match F^-1 * Sigma_new_can1 * F^-T
    // (and NOT equal the stale original source scale!).
    let expected_can1 = GaussianSample::new(
        doc.world_center(1).unwrap(),
        records[1].dc.map(f64::from),
        Vec::new(),
        OpacityLogit::new(f64::from(records[1].opacity)).unwrap(),
        LogScale::new(new_can_scale1.map(f64::from)).unwrap(),
        QuaternionWxyz::from_raw(old_can_rot1.map(f64::from)).unwrap(),
    )
    .unwrap();
    let expected_src1 = expected_can1.transform_to_source(&doc_tx).unwrap();
    let got_src1 = GaussianSample::new(
        raw_out[1].pos.map(f64::from),
        raw_out[1].dc.map(f64::from),
        Vec::new(),
        OpacityLogit::new(f64::from(raw_out[1].opacity)).unwrap(),
        LogScale::new(raw_out[1].scale.map(f64::from)).unwrap(),
        QuaternionWxyz::from_raw(raw_out[1].rot.map(f64::from)).unwrap(),
    )
    .unwrap();
    assert!(
        got_src1
            .covariance()
            .max_abs_diff(&expected_src1.covariance())
            < 1e-5,
        "edited row 1 must reflect mutated canonical log_scale"
    );
    assert!(
        (raw_out[1].scale[0] - records[1].scale[0]).abs() > 0.5,
        "edited row 1 must NOT emit stale cached log_scale"
    );

    // Check row 3 (exported at index 2 after row 2 deletion): center & opacity updated, while
    // unedited sphere scale/rotation preserved with 0 deg / 0 scale error!
    assert_eq!(raw_out[2].opacity, 2.75);
    assert_eq!(raw_out[2].scale, records[3].scale);
    let q3_orig = QuaternionWxyz::from_raw(records[3].rot.map(f64::from)).unwrap();
    let q3_got = QuaternionWxyz::from_raw(raw_out[2].rot.map(f64::from)).unwrap();
    assert!(q3_orig.angular_error_deg(q3_got) < 1e-5);
    let expected_w3 = doc.world_center(3).unwrap();
    let got_w3 = doc_tx
        .source_to_world_point(raw_out[2].pos.map(f64::from))
        .unwrap();
    assert!(vec3_dist(expected_w3, got_w3) < 1e-5);

    // Check unedited row 4 (exported at index 3 after row 2 deletion): exact source geometry!
    assert_eq!(raw_out[3].scale, records[4].scale);
    let q4_orig = QuaternionWxyz::from_raw(records[4].rot.map(f64::from)).unwrap();
    let q4_got = QuaternionWxyz::from_raw(raw_out[3].rot.map(f64::from)).unwrap();
    assert!(q4_orig.angular_error_deg(q4_got) < 1e-5);

    // 5) Direct raw SVD inverse path (NO sidecar via `write_gaussian_ply_bytes`) on row 4 [1, -9, -9.2]:
    // Pairwise relative degeneracy check must NOT falsely merge -9.0 and -9.2 into -9.095!
    let raw_no_cache = write_gaussian_ply_bytes(
        &doc.gaussians,
        &doc_tx,
        &GaussianPlyExportOptions::default(),
    )
    .unwrap();
    let raw_no_cache_recs = parse_raw_standard_records(&raw_no_cache, 0);
    let row4_raw_svd = &raw_no_cache_recs[3];
    let q4_raw_svd = QuaternionWxyz::from_raw(row4_raw_svd.rot.map(f64::from)).unwrap();
    let raw_svd_angle_deg = q4_orig.angular_error_deg(q4_raw_svd);
    let raw_svd_scale_diff = [
        (row4_raw_svd.scale[0] - 1.0).abs(),
        (row4_raw_svd.scale[1] - (-9.0)).abs(),
        (row4_raw_svd.scale[2] - (-9.2)).abs(),
    ];
    eprintln!(
        "[RAW-SVD small-axis] [1, -9, -9.2] -> {:?}, scale_diff={:?}, quat_deg={:.3e}",
        row4_raw_svd.scale, raw_svd_scale_diff, raw_svd_angle_deg
    );
    // Axes -9.0 and -9.2 must remain cleanly distinct (never merged to ~-9.095) and well aligned!
    assert!(
        (row4_raw_svd.scale[1] - row4_raw_svd.scale[2]).abs() > 0.19,
        "small axes [-9.0, -9.2] were falsely merged: {:?}",
        row4_raw_svd.scale
    );
    assert!(
        raw_svd_scale_diff.iter().all(|&d| d < 1e-3),
        "raw SVD small-axis scale error too large: {:?} -> {:?}",
        row4_raw_svd.scale,
        raw_svd_scale_diff
    );
    assert!(
        raw_svd_angle_deg < 0.01,
        "raw SVD small-axis quat error too large: {raw_svd_angle_deg} deg"
    );
}

/// Custom reader that records the maximum buffer slice length ever passed to `Read::read`
/// and fails the test immediately if any single read asks for `> STREAM_READ_BUFFER_MAX_BYTES`.
struct BoundedReadSpy<'a> {
    inner: Cursor<&'a [u8]>,
    max_buf_len: usize,
}

impl<'a> BoundedReadSpy<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            inner: Cursor::new(data),
            max_buf_len: 0,
        }
    }
}

impl Read for BoundedReadSpy<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        assert!(
            buf.len() <= STREAM_READ_BUFFER_MAX_BYTES,
            "streaming read requested {} bytes > cap {} bytes",
            buf.len(),
            STREAM_READ_BUFFER_MAX_BYTES
        );
        self.max_buf_len = self.max_buf_len.max(buf.len());
        self.inner.read(buf)
    }
}

#[test]
fn wide_row_over_64kib_streams_within_64kib_buffer_cap() {
    // Construct SH0 (14 floats = 56 B) + 9,000 extra `double` properties (72,000 B) = 72,056 B/row!
    // Place x/y/z/f_dc before the 9,000 doubles and opacity/scale/rot AFTER them so the Gaussian
    // payload spans both sides of the 64 KiB (65,536 B) streaming boundary!
    const EXTRA_DOUBLES: usize = 9_000;
    const EXPECTED_STRIDE: usize = 14 * 4 + EXTRA_DOUBLES * 8;
    assert_eq!(EXPECTED_STRIDE, 72_056);
    const { assert!(EXPECTED_STRIDE > STREAM_READ_BUFFER_MAX_BYTES) };

    let build_wide_header = |count: usize| -> String {
        let mut h = format!(
            "ply\nformat binary_little_endian 1.0\nelement vertex {count}\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n"
        );
        for i in 0..EXTRA_DOUBLES {
            h.push_str(&format!("property double extra_{i}\n"));
        }
        h.push_str(
            "property float opacity\n\
property float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
end_header\n",
        );
        h
    };

    let build_wide_row = |idx: usize, bad_double_idx: Option<usize>| -> Vec<u8> {
        let f = idx as f32;
        let mut row = Vec::with_capacity(EXPECTED_STRIDE);
        for v in [1.0 + f, -2.0 + f, 3.0 + f, 0.25, -0.5, 0.75] {
            row.extend_from_slice(&v.to_le_bytes());
        }
        for k in 0..EXTRA_DOUBLES {
            let d = if bad_double_idx == Some(k) {
                f64::NAN
            } else {
                (k as f64) * 0.125
            };
            row.extend_from_slice(&d.to_le_bytes());
        }
        for v in [1.5 + f, -2.0, -3.0, -4.0, 0.5, -0.5, 0.5, 0.5] {
            row.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(row.len(), EXPECTED_STRIDE);
        row
    };

    let world_opts =
        GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world());

    // 1) Valid 2-row wide PLY (144,112 B payload): streams cleanly with every read <= 64 KiB!
    let mut valid_wide = build_wide_header(2).into_bytes();
    valid_wide.extend_from_slice(&build_wide_row(0, None));
    valid_wide.extend_from_slice(&build_wide_row(1, None));

    let mut spy = BoundedReadSpy::new(&valid_wide);
    let doc_stream = read_gaussian_ply_reader(&mut spy, &world_opts).unwrap();
    assert!(spy.max_buf_len <= STREAM_READ_BUFFER_MAX_BYTES);
    assert_eq!(doc_stream.active_count().unwrap(), 2);
    assert_eq!(doc_stream.sh_degree(), ShDegree::Sh0);
    assert_eq!(doc_stream.gaussians.center(0).unwrap(), [1.0, -2.0, 3.0]);
    assert_eq!(doc_stream.gaussians.center(1).unwrap(), [2.0, -1.0, 4.0]);
    assert_eq!(doc_stream.gaussians.sh_dc(1).unwrap(), [0.25, -0.5, 0.75]);
    assert_eq!(doc_stream.gaussians.opacity_logit(1).unwrap(), 2.5);
    assert_eq!(
        doc_stream.gaussians.log_scale(1).unwrap(),
        [-2.0, -3.0, -4.0]
    );
    assert_eq!(
        doc_stream.gaussians.rotation_wxyz(1).unwrap(),
        [0.5, -0.5, 0.5, 0.5]
    );

    // Bytes reader produces identical canonical storage.
    let doc_bytes = read_gaussian_ply_bytes(&valid_wide, &world_opts).unwrap();
    assert_eq!(
        doc_bytes.gaussians.center(0),
        doc_stream.gaussians.center(0)
    );
    assert_eq!(
        doc_bytes.gaussians.center(1),
        doc_stream.gaussians.center(1)
    );
    assert_eq!(
        doc_bytes.gaussians.rotation_wxyz(1),
        doc_stream.gaussians.rotation_wxyz(1)
    );

    // 2) NaN in a `double` straddling the 65,536-byte chunk boundary (1-byte uchar prefix shifts
    // every double to offset 25 + 8k, so double #8188 occupies bytes [65529..65537], straddling 65536!).
    let mut straddle_header = String::from(
        "ply\nformat binary_little_endian 1.0\nelement vertex 2\n\
property uchar pad\n\
property float x\nproperty float y\nproperty float z\n\
property float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n",
    );
    for i in 0..EXTRA_DOUBLES {
        straddle_header.push_str(&format!("property double extra_{i}\n"));
    }
    straddle_header.push_str(
        "property float opacity\n\
property float scale_0\nproperty float scale_1\nproperty float scale_2\n\
property float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\n\
end_header\n",
    );
    let mut straddle_bad = straddle_header.into_bytes();
    straddle_bad.push(0u8);
    straddle_bad.extend_from_slice(&build_wide_row(0, None));
    straddle_bad.push(0u8);
    straddle_bad.extend_from_slice(&build_wide_row(1, Some(8188)));
    let mut spy_straddle = BoundedReadSpy::new(&straddle_bad);
    let err_nan = read_gaussian_ply_reader(&mut spy_straddle, &world_opts).unwrap_err();
    assert!(spy_straddle.max_buf_len <= STREAM_READ_BUFFER_MAX_BYTES);
    assert!(matches!(
        err_nan.contract_error(),
        Some(ContractError::NonFiniteValue { index: Some(1), .. })
    ));

    // Also test fragmented 4093-byte chunks on the wide row with NaN.
    let mut bad_wide = build_wide_header(2).into_bytes();
    bad_wide.extend_from_slice(&build_wide_row(0, None));
    bad_wide.extend_from_slice(&build_wide_row(1, Some(8189)));
    let err_nan_frag =
        read_gaussian_ply_reader(TinyChunkReader::new(&bad_wide, 4093), &world_opts).unwrap_err();
    assert!(matches!(
        err_nan_frag.contract_error(),
        Some(ContractError::NonFiniteValue { index: Some(1), .. })
    ));

    // 3) Truncated wide row (72,056 B declared, 70,000 B provided) fails cleanly <= 64 KiB cap!
    let mut trunc_wide = build_wide_header(1).into_bytes();
    trunc_wide.extend_from_slice(&build_wide_row(0, None)[..70_000]);
    let mut spy_trunc = BoundedReadSpy::new(&trunc_wide);
    let err_trunc = read_gaussian_ply_reader(&mut spy_trunc, &world_opts).unwrap_err();
    assert!(spy_trunc.max_buf_len <= STREAM_READ_BUFFER_MAX_BYTES);
    assert!(matches!(
        err_trunc.contract_error(),
        Some(ContractError::TruncatedPayload {
            expected_bytes: 72_056,
            actual_bytes: 70_000,
        })
    ));

    // 4) Crafted wide-row OOM attack: 1,000,000 vertices x 72,056 B on 100-byte stream fails fast!
    let mut oom_wide = build_wide_header(1_000_000).into_bytes();
    oom_wide.extend_from_slice(&[0u8; 100]);
    let mut spy_oom = BoundedReadSpy::new(&oom_wide);
    let err_oom = read_gaussian_ply_reader(&mut spy_oom, &world_opts).unwrap_err();
    assert!(spy_oom.max_buf_len <= STREAM_READ_BUFFER_MAX_BYTES);
    assert!(matches!(
        err_oom.contract_error(),
        Some(ContractError::TruncatedPayload {
            expected_bytes: 72_056_000_000,
            actual_bytes: 100,
        })
    ));
}
