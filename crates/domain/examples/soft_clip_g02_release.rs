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

fn preserved_equal(
    left: &energon_domain::Gaussians,
    right: &energon_domain::Gaussians,
    id: u32,
) -> bool {
    left.center(id).unwrap().map(f32::to_bits) == right.center(id).unwrap().map(f32::to_bits)
        && left.rotation_wxyz(id).unwrap().map(f32::to_bits)
            == right.rotation_wxyz(id).unwrap().map(f32::to_bits)
        && left.opacity_logit(id).unwrap().to_bits() == right.opacity_logit(id).unwrap().to_bits()
        && left.sh_dc(id).unwrap().map(f32::to_bits) == right.sh_dc(id).unwrap().map(f32::to_bits)
        && (0..(3 * ((usize::from(left.sh_degree()) + 1).pow(2) - 1))).all(|component| {
            left.sh_rest(id, component).unwrap().to_bits()
                == right.sh_rest(id, component).unwrap().to_bits()
        })
}

fn all_equal(left: &energon_domain::Gaussians, right: &energon_domain::Gaussians, id: u32) -> bool {
    preserved_equal(left, right, id)
        && left.log_scale(id).unwrap().map(f32::to_bits)
            == right.log_scale(id).unwrap().map(f32::to_bits)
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
        let original = document.gaussians.clone();
        let mut hard = original.clone();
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
        assert_eq!(
            hard.active().words().chunks().collect::<Vec<_>>(),
            document
                .gaussians
                .active()
                .words()
                .chunks()
                .collect::<Vec<_>>(),
            "explicit active mask must equal F5 hard crop for {path}"
        );
        assert_eq!(committed.active_after, hard.active_count());
        let mut active_ids = original.active().iter();
        let mut rows = committed.rows.iter();
        let mut previous_id = None;
        loop {
            let (id, row) = match (active_ids.next(), rows.next()) {
                (Some(id), Some(row)) => (id, row),
                (None, None) => break,
                (Some(id), None) => panic!("missing preview row for original active ID {id}"),
                (None, Some(row)) => panic!("extra preview row for ID {}", row.id),
            };
            assert!(
                previous_id.is_none_or(|previous| previous < id),
                "original active IDs must be strictly increasing at {id}"
            );
            assert!(
                row.id == id,
                "preview row is out of order or mismatched: expected {id}, got {}",
                row.id
            );
            previous_id = Some(id);
            let kept = hard.active().is_active(id).unwrap();
            assert_eq!(!kept, row.removed, "remove set mismatch for row {id}");
            if kept {
                assert!(preserved_equal(&original, &document.gaussians, id));
                if row.changed {
                    assert_ne!(
                        original.log_scale(id).unwrap().map(f32::to_bits),
                        document.gaussians.log_scale(id).unwrap().map(f32::to_bits),
                        "cross-boundary row {id} must change shape"
                    );
                    assert!(row.support_after <= row.support_before + committed.tolerance);
                    assert!(row.max_half_axis_after <= row.max_half_axis_before);
                } else {
                    assert!(all_equal(&original, &document.gaussians, id));
                }
            }
        }
        println!(
            "{} active={} active_after={} hard_removed={} hard_kept={} unchanged={} cross_boundary={} external={} external_intersects={} external_disjoint={} removed={} changed={} max_half_axis_before={:.9e} max_half_axis_after={:.9e} max_shape_change={:.9e} max_support_change={:.9e} tolerance={:.9e} elapsed_ms={}",
            Path::new(&path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("G02"),
            committed.active,
            committed.active_after,
            hard_removed,
            hard.active_count(),
            committed.unchanged,
            committed.cross_boundary,
            committed.external,
            committed.external_intersects,
            committed.external_disjoint,
            committed.removed,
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
