//! Reproducible full-size G02 soft-clip probe.
//!
//! Run from the workspace root in an optimized build with one or more generated
//! benchmark inputs:
//! `cargo run --release -p energon-domain --example soft_clip_g02_release -- DIR/G02-1.ply ... DIR/G02-5.ply`

use energon_domain::{
    AxisConvention, FrameMetadata, GaussianPlyImportOptions, Gaussians, LengthUnit, QuaternionWxyz,
    SoftClipParams, SourceTransform, read_gaussian_ply_path,
};
use std::{env, path::Path, time::Instant};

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

// Inspect even newly inactive physical rows. Active-only getters would
// skip tombstones, so also verify sharing for every untouched column.
fn check_fixed_columns(original: &Gaussians, result: &Gaussians) {
    fn fixed(g: &Gaussians) -> impl Iterator<Item = &energon_core::Column<f32>> {
        let c = g.columns();
        c.centers
            .iter()
            .chain(&c.rotations_wxyz)
            .chain([&c.opacity_logits])
            .chain(&c.sh_dc)
            .chain(&c.sh_rest)
    }
    assert_eq!(original.sh_degree(), result.sh_degree());
    for (a, b) in fixed(original).zip(fixed(result)) {
        assert!(a.page_ids().eq(b.page_ids()));
        assert!(
            a.chunks()
                .flat_map(Result::unwrap)
                .map(|x| x.to_bits())
                .eq(b.chunks().flat_map(Result::unwrap).map(|x| x.to_bits()))
        );
    }
}

// ActiveRows yields increasing physical IDs. Preview appends exactly one
// row per active ID in that order. Accept only simultaneous exhaustion.
fn check_rows<T>(
    mut active: impl Iterator<Item = u32>,
    mut rows: impl Iterator<Item = (u32, T)>,
    mut check: impl FnMut(u32, T),
) -> Result<(), &'static str> {
    let mut previous = None;
    loop {
        match (active.next(), rows.next()) {
            (None, None) => return Ok(()),
            (Some(_), None) => return Err("missing row"),
            (None, Some(_)) => return Err("extra row"),
            (Some(id), Some((actual, row))) => {
                if previous.is_some_and(|last| id <= last) {
                    return Err("non-increasing ID");
                }
                if id != actual {
                    return Err("mismatched ID");
                }
                check(id, row);
                previous = Some(id);
            }
        }
    }
}

// Recompute the support from the stored columns via the norm of each
// row of R diag(s), independently of the plan's covariance and summary.
fn overflow(g: &Gaussians, id: u32, p: SoftClipParams) -> f64 {
    let (point, shift) = g.world_parts(id).unwrap();
    let rotation = QuaternionWxyz::from_raw(g.rotation_wxyz(id).unwrap().map(f64::from))
        .unwrap()
        .to_rotation_matrix();
    let scales = g.log_scale(id).unwrap().map(|v| f64::from(v).exp());
    let mut worst = 0.0_f64;
    for i in 0..3 {
        let radius = p.sigma
            * (0..3)
                .map(|j| (rotation.at(i, j) * scales[j]).powi(2))
                .sum::<f64>()
                .sqrt();
        let world = point[i] + shift[i];
        worst = worst
            .max(radius - (world - p.min[i]))
            .max(radius - (p.max[i] - world));
    }
    worst
}

fn main() {
    let paths: Vec<_> = env::args().skip(1).collect();
    assert!(!paths.is_empty(), "expected G02 PLY paths");
    let frame = room_frame();
    let options = GaussianPlyImportOptions::default().with_frame(frame);
    let params = SoftClipParams::new([-1.0; 3], [1.0; 3]);
    for path in paths {
        let start = Instant::now();
        let mut document = read_gaussian_ply_path(Path::new(&path), &options)
            .unwrap_or_else(|error| panic!("read {path}: {error:?}"));
        let original = document.gaussians.clone();
        let mut hard = original.clone();
        let hard_start = Instant::now();
        let hard_removed = hard
            .crop_world_box([-1.0; 3], [1.0; 3])
            .unwrap_or_else(|error| panic!("hard crop {path}: {error:?}"));
        let hard_us = hard_start.elapsed().as_micros();
        let preview_start = Instant::now();
        let plan = document
            .gaussians
            .soft_clip_preview(params)
            .unwrap_or_else(|error| panic!("preview {path}: {error:?}"));
        let preview = plan.report();
        let preview_us = preview_start.elapsed().as_micros();
        let commit_start = Instant::now();
        let committed = plan
            .apply(&mut document.gaussians)
            .unwrap_or_else(|error| panic!("commit {path}: {error:?}"));
        let commit_us = commit_start.elapsed().as_micros();
        let check_start = Instant::now();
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
        assert_eq!(committed.active_after, hard.active_count().unwrap());
        assert_eq!(committed.active, original.active_count().unwrap());
        assert_eq!(committed.removed, hard_removed);
        assert_eq!(committed.external, hard_removed);
        assert_eq!(
            committed.external_intersects + committed.external_disjoint,
            hard_removed
        );
        assert_eq!(
            committed.unchanged + committed.cross_boundary,
            hard.active_count().unwrap()
        );
        let actual = &document.gaussians;
        check_fixed_columns(&original, &hard);
        check_fixed_columns(&original, actual);
        let mut modified = 0;
        let mut max_overflow = 0.0_f64;
        check_rows(
            original.active().iter().unwrap(),
            committed.rows.iter().map(|r| (r.id, r)),
            |id, row| {
                let (point, shift) = original.world_parts(id).unwrap();
                let center = std::array::from_fn::<_, 3, _>(|i| point[i] + shift[i]);
                assert_eq!(center, row.center);
                let kept = (0..3).all(|i| params.min[i] <= center[i] && center[i] <= params.max[i]);
                assert_eq!(hard.active().is_active(id).unwrap(), kept, "F5 ID {id}");
                assert_eq!(actual.active().is_active(id).unwrap(), kept);
                assert_eq!(!kept, row.removed, "remove set mismatch for row {id}");
                let bits = |g: &Gaussians| {
                    g.columns()
                        .log_scales
                        .each_ref()
                        .map(|c| c.get(id as usize).unwrap().to_bits())
                };
                let before = bits(&original);
                let after = bits(actual);
                assert_eq!(bits(&hard), before);
                assert_eq!(row.before_log_scale.map(f32::to_bits), before);
                assert_eq!(row.after_log_scale.map(f32::to_bits), after);
                assert_eq!(row.changed, before != after);
                if kept {
                    assert_eq!(
                        row.changed,
                        overflow(&original, id, params) > params.tolerance
                    );
                    max_overflow = max_overflow.max(overflow(actual, id, params));
                    if row.changed {
                        modified += 1;
                        assert!(row.support_after <= row.support_before + committed.tolerance);
                        assert!(row.max_half_axis_after <= row.max_half_axis_before);
                        assert!((0..3).all(|i| row.after_log_scale[i] <= row.before_log_scale[i]));
                    }
                } else {
                    assert!(!row.changed);
                }
            },
        )
        .expect("complete ordered preview");
        assert_eq!(modified, committed.changed);
        assert_eq!(modified, committed.cross_boundary);
        assert!(max_overflow <= params.tolerance);
        let check_us = check_start.elapsed().as_micros();
        println!(
            "{} active={} active_after={} hard_removed={} hard_kept={} unchanged={} cross_boundary={} external={} external_intersects={} external_disjoint={} removed={} changed={} max_half_axis_before={:.9e} max_half_axis_after={:.9e} max_shape_change={:.9e} max_support_change={:.9e} tolerance={:.9e} max_face_overflow={max_overflow:.12e} hard_us={hard_us} preview_us={preview_us} commit_us={commit_us} check_us={check_us} elapsed_ms={}",
            Path::new(&path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("G02"),
            committed.active,
            committed.active_after,
            hard_removed,
            hard.active_count().unwrap(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_cursor_checks_every_sparse_id_and_rejects_corruption() {
        let ids = [1, 4, 8];
        let verify = |expected: &[u32], actual: &[u32]| {
            let mut visited = Vec::new();
            check_rows(
                expected.iter().copied(),
                actual.iter().map(|&id| (id, id)),
                |id, row| {
                    assert_eq!(id, row);
                    visited.push(id);
                },
            )
            .map(|()| visited)
        };
        assert_eq!(verify(&ids, &ids), Ok(ids.to_vec()));
        assert_eq!(verify(&ids, &[1, 4]), Err("missing row"));
        assert_eq!(verify(&ids, &[1, 4, 4]), Err("mismatched ID"));
        assert_eq!(verify(&ids, &[4, 1, 8]), Err("mismatched ID"));
        assert_eq!(verify(&ids, &[1, 4, 8, 9]), Err("extra row"));
        assert_eq!(verify(&[1, 1], &[1, 1]), Err("non-increasing ID"));
    }
}
