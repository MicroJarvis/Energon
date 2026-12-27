//! Reproducible full-size G02 soft-clip probe.
//!
//! Run from the workspace root in an optimized build with five generated
//! benchmark inputs:
//! `cargo run --release -p energon-domain --example soft_clip_g02_release -- DIR/G02-1.ply ... DIR/G02-5.ply`

use energon_domain::{
    AxisConvention, FrameMetadata, GaussianPlyImportOptions, LengthUnit, SoftClipParams,
    SourceTransform, read_gaussian_ply_path,
};
use std::{env, path::Path};

fn room_frame() -> FrameMetadata {
    let transform = SourceTransform::from_convention(
        AxisConvention::Z_UP_RH,
        LengthUnit::Centimeter,
        [1.0, 0.0, 0.0],
    )
    .expect("room transform");
    FrameMetadata {
        unit: Some(transform.unit()),
        source_up: Some(transform.source_up()),
        source_to_canonical: Some(transform.source_to_canonical()),
        canonical_to_source: Some(transform.canonical_to_source()),
        origin_shift: [0.0; 3],
    }
}

fn main() {
    let paths: Vec<_> = env::args().skip(1).collect();
    assert_eq!(paths.len(), 5, "expected exactly five G02 PLY paths");
    let frame = room_frame();
    let options = GaussianPlyImportOptions::default().with_frame(frame);
    let params = SoftClipParams::new([-1.0; 3], [1.0; 3]);
    for path in paths {
        let start = std::time::Instant::now();
        let mut document = read_gaussian_ply_path(Path::new(&path), &options)
            .unwrap_or_else(|error| panic!("read {path}: {error:?}"));
        let mut hard = document.gaussians.clone();
        let hard_removed = hard
            .crop_world_box([-1.0; 3], [1.0; 3])
            .unwrap_or_else(|error| panic!("hard crop {path}: {error:?}"));
        assert_eq!(hard.active_count(), 300_777, "G02 hard baseline for {path}");
        let plan = document
            .gaussians
            .soft_clip_preview(params)
            .unwrap_or_else(|error| panic!("preview {path}: {error:?}"));
        let preview = plan.report();
        let committed = plan
            .apply(&mut document.gaussians)
            .unwrap_or_else(|error| panic!("commit {path}: {error:?}"));
        assert_eq!(preview, committed, "preview/commit mismatch for {path}");
        println!(
            "{} active={} hard_removed={} hard_kept={} unchanged={} cross_boundary={} external={} changed={} max_half_axis_before={:.9e} max_half_axis_after={:.9e} max_shape_change={:.9e} max_support_change={:.9e} tolerance={:.9e} elapsed_ms={}",
            Path::new(&path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("G02"),
            committed.active,
            hard_removed,
            hard.active_count(),
            committed.unchanged,
            committed.cross_boundary,
            committed.external,
            committed.changed,
            committed.max_half_axis_before,
            committed.max_half_axis_after,
            committed.max_shape_change,
            committed.max_support_change,
            committed.tolerance,
            start.elapsed().as_millis(),
        );
    }
}
