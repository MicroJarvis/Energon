//! Replay from the repository root with Rust 1.99.0 and Python 3.11.
//! The ignored F3 and C4 tests together need four A3 files (about 528 MB).
//!
//! ```sh
//! export RUSTUP_TOOLCHAIN=1.99.0 CARGO_NET_OFFLINE=true
//! cargo fmt --all --check
//! cargo clippy --locked --offline -p energon-domain --all-targets -- -D warnings
//! cargo test --locked --offline -p energon-domain
//! cargo test --locked --offline --release -p energon-domain
//! python3 -B tools/license_audit.py workspace > target/f3-audit.json
//! export ENERGON_M0_CORPUS_DIR=$(mktemp -d "$PWD/target/f3.XXXXXX")
//! python3 -B benchmarks/m0/generate.py "$ENERGON_M0_CORPUS_DIR" --case G01-1 --case G02-1 --case G03-1 --case G03-2
//! python3 -B benchmarks/m0/verify.py "$ENERGON_M0_CORPUS_DIR" --case G01-1 --case G02-1 --case G03-1 --case G03-2
//! cargo test --locked --offline -p energon-domain --test gaussian_diagnostics --test gaussian_ply_io -- --ignored --nocapture
//! cargo test --locked --offline --release -p energon-domain --test gaussian_diagnostics --test gaussian_ply_io -- --ignored --nocapture
//! ```

use energon_core::{Column, PAGE_LEN};
use energon_domain::{
    AxisConvention, FrameMetadata, GaussianColumns, GaussianPlyImportOptions, Gaussians,
    LengthUnit, SourceTransform,
    gaussian_diagnostics::{
        Binning, Distribution, InvalidParameters, Parameter, Statistics, diagnose,
    },
    parse_ply_header, read_gaussian_ply_path,
};
use std::{array, path::PathBuf, time::Instant};

fn scene(n: usize, degree: u8) -> Gaussians {
    let column = |v| Column::filled(n, v);
    Gaussians::new(
        degree,
        GaussianColumns {
            centers: array::from_fn(|_| column(0.0)),
            log_scales: array::from_fn(|_| column(0.0)),
            rotations_wxyz: [1.0, 0.0, 0.0, 0.0].map(column),
            opacity_logits: column(0.0),
            sh_dc: array::from_fn(|_| column(0.0)),
            sh_rest: vec![column(0.0); 3 * ((degree as usize + 1).pow(2) - 1)],
        },
    )
    .unwrap()
}

fn check_bins(d: &Distribution, expected: &[(usize, usize)]) {
    let mut bins = [0; 64];
    for &(i, n) in expected {
        bins[i] = n;
    }
    assert_eq!(d.histogram, bins);
    assert_eq!(d.count, bins.iter().sum::<usize>());
    assert_eq!(d.statistics.is_none(), d.count == 0);
}

#[test]
fn empty_deleted_and_constant_samples_have_distinct_results() {
    let empty = diagnose(&scene(0, 0)).unwrap();
    for d in [
        &empty.alpha,
        &empty.scale_max,
        &empty.scale_mid,
        &empty.scale_min,
        &empty.anisotropy,
    ] {
        check_bins(d, &[]);
    }
    let mut g = scene(3, 0);
    for row in 0..3 {
        g.set_log_scale(row, [0., -2., 2.]).unwrap();
    }
    let report = diagnose(&g).unwrap();
    assert_eq!(report.alpha.binning, Binning::UnitInterval);
    check_bins(&report.alpha, &[(32, 3)]);
    for (d, expected) in [
        (&report.scale_max, 2.0_f64.exp()),
        (&report.scale_mid, 1.0),
        (&report.scale_min, (-2.0_f64).exp()),
        (&report.anisotropy, 4.0_f64.exp()),
    ] {
        assert_eq!(d.binning, Binning::Logarithmic);
        check_bins(d, &[(0, 3)]);
        let stats = d.statistics.unwrap();
        assert_eq!(stats.min, stats.max);
        assert!((stats.p50 - expected).abs() < 1e-12);
    }
    assert_eq!(report.warnings.giant, None);
    for row in 0..3 {
        g.delete(row).unwrap();
    }
    assert_eq!(diagnose(&g).unwrap(), empty);
}

#[test]
fn no_finite_logits_still_preserves_narrow_scale_distributions() {
    let mut g = scene(3, 0);
    for (row, log_scale) in [0., 1e-12, 2.5e-12].into_iter().enumerate() {
        g.set_log_scale(row as u32, [log_scale; 3]).unwrap();
        g.set_opacity_logit(row as u32, f32::NAN).unwrap();
    }
    let report = diagnose(&g).unwrap();
    assert_eq!(report.invalid.rows, [0, 1, 2]);
    check_bins(&report.alpha, &[]);
    for d in [&report.scale_max, &report.scale_mid, &report.scale_min] {
        check_bins(d, &[(0, 1), (25, 1), (63, 1)]);
    }
    check_bins(&report.anisotropy, &[(0, 3)]);
}

#[test]
fn exact_log_midpoint_and_its_neighbors_stay_on_the_correct_side() {
    // The review case has a log span below ln(2). Dividing two ln_1p
    // distances rounds the middle coordinate to 31.999999999999996.
    let mid = -7.28125_f32;
    let mut g = scene(6, 2);
    for (i, x) in [
        -1951.0 / 256.0,
        mid.next_down(),
        mid,
        mid,
        mid.next_up(),
        -1777.0 / 256.0,
    ]
    .into_iter()
    .enumerate()
    {
        g.set_log_scale(i as u32, [x; 3]).unwrap();
    }
    let report = diagnose(&g).unwrap();
    for d in [&report.scale_max, &report.scale_mid, &report.scale_min] {
        check_bins(d, &[(0, 1), (31, 1), (32, 3), (63, 1)]);
    }
}

#[test]
fn adjacent_linear_samples_across_a_wide_log_span_are_distinct() {
    // The values next to 1 are distinct in f64, but adding 64 to their
    // logarithms rounds both to 64. The lower neighbor belongs to bin 31.
    let mut g = scene(5, 0);
    let step = f64::EPSILON as f32;
    for (i, x) in [-64., -step / 2., 0., step, 64.].into_iter().enumerate() {
        g.set_log_scale(i as u32, [x; 3]).unwrap();
    }
    let report = diagnose(&g).unwrap();
    check_bins(&report.scale_max, &[(0, 1), (31, 1), (32, 2), (63, 1)]);
}

#[test]
fn narrow_log_cuts_rounding_to_one_can_lie_on_either_side_of_it() {
    // In both cases exp(midpoint) rounds to 1. The exact product of the
    // measured endpoints tells which side of the geometric mean 1 lies on.
    for (span, bin) in [(1e-12_f32, 31), (1e-10_f32, 32)] {
        let mut g = scene(3, 0);
        for (row, x) in [-span, 0., span].into_iter().enumerate() {
            g.set_log_scale(row as u32, [x; 3]).unwrap();
        }
        let d = diagnose(&g).unwrap().scale_max;
        let s = d.statistics.unwrap();
        assert_eq!(s.p50, 1.0);
        assert_eq!(s.min.mul_add(s.max, -1.0) > 0., bin == 31);
        check_bins(&d, &[(0, 1), (bin, 1), (63, 1)]);
    }
}

#[test]
fn adjacent_anisotropies_with_identical_rounded_logs_keep_their_order() {
    let mut g = scene(5, 0);
    let step = f64::EPSILON as f32;
    for (i, (hi, lo)) in [(4., 0.), (8., step), (8., 0.), (8., -step / 2.), (12., 0.)]
        .into_iter()
        .enumerate()
    {
        g.set_log_scale(i as u32, [hi, 1., lo]).unwrap();
    }
    // All three central ratios have ln(r) == 8 in f64. The first one
    // is the representable value immediately below exp(8).
    check_bins(
        &diagnose(&g).unwrap().anisotropy,
        &[(0, 1), (31, 1), (32, 2), (63, 1)],
    );

    g.delete(0).unwrap();
    g.delete(4).unwrap();
    let narrow = diagnose(&g).unwrap().anisotropy;
    let s = narrow.statistics.unwrap();
    assert_eq!(s.min, s.p50.next_down());
    assert_eq!(s.max, s.p50.next_up());
    assert_eq!([s.min, s.p50, s.max].map(f64::ln), [8.; 3]);
    check_bins(&narrow, &[(0, 1), (32, 1), (63, 1)]);
}

#[test]
fn all_64_bins_include_left_edges_and_the_final_maximum() {
    let mut g = scene(65, 0);
    for row in 0..65 {
        let k = (row * 17) % 65;
        // Independent midpoints for alpha and exact integer log-scale edges.
        let a = (k as f64 + 0.5) / 64.0;
        let logit = if k == 64 {
            f32::MAX
        } else {
            (a / (1.0 - a)).ln() as f32
        };
        g.set_opacity_logit(row, logit).unwrap();
        let mut logs = [k as f32, 0.0, (2 * k) as f32];
        logs.rotate_left(row as usize % 3);
        g.set_log_scale(row, logs).unwrap();
    }
    let report = diagnose(&g).unwrap();
    let mut expected = [1; 64];
    expected[63] = 2;
    for d in [
        &report.alpha,
        &report.scale_max,
        &report.scale_mid,
        &report.anisotropy,
    ] {
        assert_eq!(d.histogram, expected);
        assert_eq!(d.count, 65);
    }
    check_bins(&report.scale_min, &[(0, 65)]);
    let stats = report.scale_mid.statistics.unwrap();
    assert_eq!(stats.min, 1.0);
    assert_eq!(stats.max, 64.0_f64.exp());
    assert_eq!(stats.p50, 32.0_f64.exp());
    assert!((stats.p05 - (0.8 * 3.0_f64.exp() + 0.2 * 4.0_f64.exp())).abs() < 1e-12);
}

#[test]
fn percentiles_use_exact_order_statistics_and_interpolate_in_linear_units() {
    let mut g = scene(101, 0);
    for row in 0..101 {
        let k = (row * 23) % 101;
        g.set_log_scale(row, [0., k as f32, 0.]).unwrap();
    }
    let report = diagnose(&g).unwrap();
    let s = report.anisotropy.statistics.unwrap();
    assert_eq!(
        [s.min, s.p01, s.p05, s.p50, s.p95, s.p99, s.max],
        [0., 1., 5., 50., 95., 99., 100.].map(f64::exp)
    );

    let mut pair = scene(2, 0);
    pair.set_opacity_logit(0, f32::MAX).unwrap();
    pair.set_opacity_logit(1, f32::MIN).unwrap();
    let report = diagnose(&pair).unwrap();
    check_bins(&report.alpha, &[(0, 1), (63, 1)]);
    assert_eq!((report.near_transparent, report.saturated), (1, 1));
    assert_eq!(
        report.alpha.statistics.unwrap(),
        Statistics {
            min: 0.,
            p01: 0.01,
            p05: 0.05,
            p50: 0.5,
            p95: 0.95,
            p99: 0.99,
            max: 1.,
        }
    );
}

#[test]
fn dense_and_masked_sh_checks_report_the_same_active_faults() {
    let last = PAGE_LEN as u32;
    let mut g = scene(PAGE_LEN + 1, 3);
    g.set_sh_rest(0, 44, f32::NAN).unwrap();
    g.set_sh_rest(last, 7, f32::NEG_INFINITY).unwrap();
    g.set_sh_rest(last, 44, f32::INFINITY).unwrap();
    let dense = diagnose(&g).unwrap();
    assert_eq!(dense.invalid.rows, [0, last]);
    assert_eq!(
        dense.invalid.non_finite,
        [
            (0, Parameter::ShRest(44)),
            (last, Parameter::ShRest(7)),
            (last, Parameter::ShRest(44)),
        ]
    );
    g.set_sh_rest(1, 1, f32::NAN).unwrap();
    g.delete(1).unwrap();
    assert_eq!(diagnose(&g).unwrap().invalid, dense.invalid);
}

#[test]
fn faults_keep_physical_rows_and_components_across_pages_without_double_counting() {
    use Parameter::*;
    let last = PAGE_LEN as u32;
    let mut g = scene(PAGE_LEN + 1, 3);
    g.set_center(0, [f32::NAN, 0., f32::INFINITY]).unwrap();
    g.set_rotation_wxyz(0, [0.; 4]).unwrap();
    g.set_opacity_logit(1, f32::NEG_INFINITY).unwrap();
    g.set_rotation_wxyz(1, [0.; 4]).unwrap();
    g.delete(1).unwrap();
    g.set_rotation_wxyz(2, [0., 0., 0., f32::NAN]).unwrap();
    g.set_log_scale(2, [0., f32::INFINITY, 0.]).unwrap();
    g.set_opacity_logit(3, f32::NEG_INFINITY).unwrap();
    g.set_sh_dc(3, [0., f32::NAN, 0.]).unwrap();
    g.set_rotation_wxyz(4, [4e-7; 4]).unwrap();
    g.set_rotation_wxyz(5, [6e-7; 4]).unwrap();
    g.set_rotation_wxyz(6, [f32::MAX; 4]).unwrap();
    g.set_sh_rest(last, 0, f32::NEG_INFINITY).unwrap();
    g.set_sh_rest(last, 44, f32::NAN).unwrap();
    let report = diagnose(&g).unwrap();
    assert_eq!(report.active_count, PAGE_LEN);
    assert_eq!(report.invalid.rows, [0, 2, 3, 4, last]);
    assert_eq!(report.invalid.zero_quaternion, [0, 4]);
    assert_eq!(
        report.invalid.non_finite,
        [
            (0, Center(0)),
            (0, Center(2)),
            (2, LogScale(1)),
            (2, RotationWxyz(3)),
            (3, OpacityLogit),
            (3, ShDc(1)),
            (last, ShRest(0)),
            (last, ShRest(44)),
        ]
    );
    assert!(report.invalid.scale_out_of_range.is_empty());
    check_bins(&report.alpha, &[(32, PAGE_LEN - 1)]);
    for d in [
        &report.scale_max,
        &report.scale_mid,
        &report.scale_min,
        &report.anisotropy,
    ] {
        check_bins(d, &[(0, PAGE_LEN - 1)]);
    }
    assert!(g.sh_rest(last, 44).unwrap().is_nan());
    assert_eq!(g.rotation_wxyz(0).unwrap(), [0.; 4]);
    assert_eq!(diagnose(&g).unwrap(), report);
}

#[test]
fn shape_warnings_use_unfloored_condition_and_only_live_centers() {
    let mut g = scene(5, 0);
    g.set_center(1, [3., 4., 0.]).unwrap();
    g.set_center(4, [1000., 0., 0.]).unwrap();
    g.delete(4).unwrap();
    g.set_log_scale(1, [-25., 2., 0.]).unwrap();
    g.set_log_scale(2, [-11., -30., -20.]).unwrap();
    g.set_log_scale(3, [-25.; 3]).unwrap();
    let report = diagnose(&g).unwrap();
    assert_eq!(report.invalid, InvalidParameters::default());
    assert_eq!(report.warnings.giant, Some(vec![1])); // s1 == 1 at row 0 is on the boundary.
    assert_eq!(report.warnings.tiny, [1, 2, 3]);
    assert_eq!(report.warnings.ill_conditioned, [1, 2]);
    let r = report.anisotropy.statistics.unwrap();
    assert_eq!(r.max, 2.0_f64.exp() / 1e-8);
    assert_eq!(r.min, (-25.0_f64).exp() / 1e-8);
}

#[test]
fn extreme_scales_keep_finite_statistics_and_separate_ratio_overflow() {
    let mut g = scene(5, 0);
    g.set_log_scale(0, [-745.; 3]).unwrap();
    g.set_log_scale(1, [709.; 3]).unwrap();
    g.set_log_scale(2, [709., 0., -745.]).unwrap();
    g.set_log_scale(3, [f32::MAX, 0., f32::MIN]).unwrap();
    g.set_log_scale(4, [0., -1000., f32::NAN]).unwrap();
    let report = diagnose(&g).unwrap();
    assert_eq!(report.invalid.rows, [3, 4]);
    assert_eq!(report.invalid.non_finite, [(4, Parameter::LogScale(2))]);
    assert_eq!(report.invalid.scale_out_of_range, [3, 4]);
    assert_eq!(report.warnings.anisotropy_overflow, [2]);
    check_bins(&report.alpha, &[(32, 5)]);
    check_bins(&report.scale_max, &[(0, 1), (63, 2)]);
    check_bins(&report.scale_min, &[(0, 2), (63, 1)]);
    check_bins(&report.scale_mid, &[(0, 1), (32, 1), (63, 1)]);
    check_bins(&report.anisotropy, &[(0, 1), (63, 1)]);
    for d in [
        &report.scale_max,
        &report.scale_mid,
        &report.scale_min,
        &report.anisotropy,
    ] {
        let s = d.statistics.unwrap();
        assert!(
            [s.min, s.p01, s.p05, s.p50, s.p95, s.p99, s.max]
                .iter()
                .all(|x| x.is_finite() && *x > 0.)
        );
    }
}

#[test]
fn a3_negative_payloads_locate_nan_infinity_and_zero_norm() {
    // C4 rightly rejects these files on import. Copy their single raw SH0
    // records into distinct rows to exercise post-edit diagnostics.
    let mut g = scene(3, 0);
    let files: [&[u8]; 3] = [
        include_bytes!("../../../benchmarks/m0/negative/nan.ply"),
        include_bytes!("../../../benchmarks/m0/negative/infinite.ply"),
        include_bytes!("../../../benchmarks/m0/negative/zero_quaternion.ply"),
    ];
    for (row, bytes) in files.into_iter().enumerate() {
        let data = &bytes[parse_ply_header(bytes).unwrap().payload_offset..];
        assert_eq!(data.len(), 14 * 4);
        let values: [f32; 14] =
            array::from_fn(|i| f32::from_le_bytes(data[4 * i..4 * i + 4].try_into().unwrap()));
        let row = row as u32;
        g.set_center(row, values[..3].try_into().unwrap()).unwrap();
        g.set_sh_dc(row, values[3..6].try_into().unwrap()).unwrap();
        g.set_opacity_logit(row, values[6]).unwrap();
        g.set_log_scale(row, values[7..10].try_into().unwrap())
            .unwrap();
        g.set_rotation_wxyz(row, values[10..].try_into().unwrap())
            .unwrap();
    }
    let report = diagnose(&g).unwrap();
    assert_eq!(report.invalid.rows, [0, 1, 2]);
    assert_eq!(
        report.invalid.non_finite,
        [(0, Parameter::Center(0)), (1, Parameter::OpacityLogit)]
    );
    assert_eq!(report.invalid.zero_quaternion, [2]);
    check_bins(&report.alpha, &[(46, 2)]);
    check_bins(&report.anisotropy, &[(0, 3)]);
}

#[test]
fn a3_g03_glass_alpha_matches_the_three_equal_label_ranges_before_gain() {
    let mut g = scene(3, 3);
    for (row, logit) in [-2., 0., 6.].into_iter().enumerate() {
        g.set_opacity_logit(row as u32, logit).unwrap();
    }
    let report = diagnose(&g).unwrap();
    check_bins(&report.alpha, &[(7, 1), (32, 1), (63, 1)]);
    let s = report.alpha.statistics.unwrap();
    // A3 v1.0.0 G03-1 labels.edited after A4.G03.alpha_gain.
    let labels = [0.09536233761769405, 0.4, 0.7980219014746923];
    for (alpha, target) in [s.min, s.p50, s.max].into_iter().zip(labels) {
        assert!((alpha * 0.8 - target).abs() < 1e-14);
    }
    assert_eq!(report.saturated, 1);
}

#[test]
#[ignore = "requires generated A3 cases G01-1, G02-1 and G03-1, see the replay commands above"]
fn generated_a3_histograms_match_label_populations_and_world_scales() {
    let dir = PathBuf::from(std::env::var_os("ENERGON_M0_CORPUS_DIR").unwrap());
    let room = SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Centimeter,
        [1., 0., 0.],
    )
    .unwrap();
    let room_frame = FrameMetadata {
        unit: Some(room.unit()),
        source_up: Some(room.source_up()),
        source_to_canonical: Some(room.source_to_canonical()),
        canonical_to_source: Some(room.canonical_to_source()),
        origin_shift: [0.; 3],
    };
    let read = |name: &str, frame| {
        let opts = GaussianPlyImportOptions::default().with_frame(frame);
        let doc = read_gaussian_ply_path(&dir.join(name), &opts).unwrap();
        let start = Instant::now();
        let report = diagnose(&doc.gaussians).unwrap();
        eprintln!("{name} diagnostics only, single run {:?}", start.elapsed());
        assert_eq!(report.invalid, InvalidParameters::default());
        assert_eq!(report.warnings.giant, Some(vec![]));
        assert!(report.warnings.tiny.is_empty());
        assert!(report.warnings.ill_conditioned.is_empty());
        assert!(report.warnings.anisotropy_overflow.is_empty());
        for d in [
            &report.scale_max,
            &report.scale_mid,
            &report.scale_min,
            &report.anisotropy,
        ] {
            check_bins(d, &[(0, report.active_count)]);
        }
        assert!((report.anisotropy.statistics.unwrap().p50 - 2.0_f64.exp()).abs() < 1e-5);
        report
    };

    // A3 G01-1 dim canopy + tips + noise, leaf, remaining canopy.
    let foliage = read("G01-1.ply", FrameMetadata::canonical_world());
    assert_eq!(foliage.active_count, 1_000_000);
    check_bins(
        &foliage.alpha,
        &[(1, 10_000 + 100 + 10_000), (7, 9_900), (56, 970_000)],
    );

    let room = read("G02-1.ply", room_frame);
    assert_eq!(room.active_count, 1_000_000);
    check_bins(&room.alpha, &[(46, 1_000_000)]);
    // A3 C1.room_probe, converted from source centimeters by C4.
    assert!((room.alpha.statistics.unwrap().p50 - 0.7310585786300049).abs() < 1e-14);
    for (d, meters) in [
        (&room.scale_max, 0.027182818284590453),
        (&room.scale_mid, 0.01),
        (&room.scale_min, 0.0036787944117144234),
    ] {
        assert!((d.statistics.unwrap().p50 - meters).abs() < 1e-8);
    }

    // A3 G03-1 three glass regions and the background.
    let glass = read("G03-1.ply", FrameMetadata::canonical_world());
    assert_eq!(glass.active_count, 500_000);
    check_bins(
        &glass.alpha,
        &[(7, 10_000), (32, 10_000), (46, 470_000), (63, 10_000)],
    );
    assert_eq!(glass.saturated, 10_000);
}
