use energon_core::{Column, PAGE_LEN};
use energon_domain::{
    FrameMetadata, FrameRequirement, GaussianColumns, GaussianPlyExportOptions,
    GaussianPlyImportOptions, Gaussians, SoftClipClass, SoftClipError, SoftClipExternalRelation,
    SoftClipHistory, SoftClipParams, SoftClipPlan, SourceTransform, read_gaussian_ply_bytes,
    write_gaussian_ply_bytes,
};

fn fixture() -> Gaussians {
    let centers = [
        [-2.0, 0.0, 0.0],
        [0.9, 0.0, 0.0],
        [0.0, 0.0, 0.0],
        [1.2, 0.0, 0.0],
    ];
    let logs = [
        [-4.0, -4.0, -4.0],
        [-2.0, -3.0, -4.0],
        [-4.0, -4.0, -4.0],
        [-1.609_438, -1.609_438, -1.609_438],
    ];
    Gaussians::new(
        1,
        GaussianColumns {
            centers: std::array::from_fn(|axis| {
                Column::from_slice(&centers.iter().map(|p| p[axis]).collect::<Vec<_>>())
            }),
            log_scales: std::array::from_fn(|axis| {
                Column::from_slice(&logs.iter().map(|row| row[axis]).collect::<Vec<_>>())
            }),
            rotations_wxyz: std::array::from_fn(|axis| {
                Column::filled(centers.len(), if axis == 0 { 1.0 } else { 0.0 })
            }),
            opacity_logits: Column::from_slice(&[-1.0, -0.5, 0.5, 1.0]),
            sh_dc: std::array::from_fn(|axis| {
                Column::from_slice(&[axis as f32, 1.0 + axis as f32, 2.0 + axis as f32, 3.0])
            }),
            sh_rest: (0..9)
                .map(|component| Column::filled(centers.len(), component as f32 + 0.25))
                .collect(),
        },
    )
    .unwrap()
}

fn params() -> SoftClipParams {
    SoftClipParams::new([-1.0; 3], [1.0; 3])
}

fn active_words(source: &Gaussians) -> Vec<u32> {
    source
        .active()
        .words()
        .chunks()
        .flat_map(Result::unwrap)
        .collect()
}

fn constant_rows(n: usize) -> Gaussians {
    Gaussians::new(
        0,
        GaussianColumns {
            centers: std::array::from_fn(|_| Column::filled(n, 0.0)),
            log_scales: std::array::from_fn(|_| Column::filled(n, -4.0)),
            rotations_wxyz: std::array::from_fn(|i| {
                Column::filled(n, if i == 0 { 1.0 } else { 0.0 })
            }),
            opacity_logits: Column::filled(n, -0.0),
            sh_dc: std::array::from_fn(|_| Column::filled(n, 0.5)),
            sh_rest: vec![],
        },
    )
    .unwrap()
}

fn fixed_columns(g: &Gaussians) -> impl Iterator<Item = &Column<f32>> {
    let c = g.columns();
    c.centers
        .iter()
        .chain(&c.rotations_wxyz)
        .chain([&c.opacity_logits])
        .chain(&c.sh_dc)
        .chain(&c.sh_rest)
}

// Compare physical columns, including tombstones, signed zeros and SH tails.
fn assert_shared(a: &Gaussians, b: &Gaussians, scales: bool) {
    assert_eq!(a.sh_degree(), b.sh_degree());
    let columns = |g: &Gaussians| g.columns().opacity_logits.len();
    assert_eq!(columns(a), columns(b));
    let left = fixed_columns(a).chain(a.columns().log_scales.iter().filter(|_| scales));
    let right = fixed_columns(b).chain(b.columns().log_scales.iter().filter(|_| scales));
    for (x, y) in left.zip(right) {
        assert!(x.page_ids().eq(y.page_ids()));
        assert!(
            x.chunks()
                .flat_map(Result::unwrap)
                .map(|v| v.to_bits())
                .eq(y.chunks().flat_map(Result::unwrap).map(|v| v.to_bits()))
        );
    }
}

fn assert_snapshot(a: &Gaussians, b: &Gaussians) {
    assert_eq!(active_words(a), active_words(b));
    assert!(
        a.active()
            .words()
            .page_ids()
            .eq(b.active().words().page_ids())
    );
    assert_shared(a, b, true);
}

#[test]
fn preview_is_read_only_and_commit_matches_ids_and_attributes() {
    let mut source = fixture();
    source.set_sh_rest(2, 8, -0.0).unwrap();
    let original = source.clone();
    let plan = source.soft_clip_preview(params()).unwrap();
    let preview = plan.report();
    assert_snapshot(&source, &original);
    assert!(
        plan.rows()
            .iter()
            .map(|r| r.id)
            .eq(original.active().iter().unwrap())
    );
    assert_eq!(preview.removed_ids().collect::<Vec<_>>(), [0, 3]);
    assert_eq!(preview.modified_ids().collect::<Vec<_>>(), [1]);
    assert_eq!(
        preview.rows[3].external_relation,
        Some(SoftClipExternalRelation::Intersects)
    );
    assert_eq!(preview.active_after, 2);
    let (_, committed) = SoftClipHistory::commit(&mut source, &plan).unwrap();
    assert_eq!(preview, committed);
    assert_eq!(active_words(&source), vec![6]);
    assert_shared(&source, &original, false);
    for row in &preview.rows {
        assert_eq!(source.active().is_active(row.id).unwrap(), !row.removed);
        let bits = |g: &Gaussians| {
            g.columns()
                .log_scales
                .each_ref()
                .map(|c| c.get(row.id as usize).unwrap().to_bits())
        };
        assert_eq!(bits(&source), row.after_log_scale.map(f32::to_bits));
        assert_eq!(bits(&source) != bits(&original), row.changed);
    }
}

#[test]
fn only_touched_log_and_mask_pages_detach() {
    let mut source = constant_rows(32 * PAGE_LEN + 1);
    source.set_center(1, [2., 0., 0.]).unwrap();
    source.set_center(2, [1., 0., 0.]).unwrap();
    let original = source.clone();
    let plan = source.soft_clip_preview(params()).unwrap();
    let (_, report) = SoftClipHistory::commit(&mut source, &plan).unwrap();
    assert!(report.removed_ids().eq([1]));
    assert!(report.modified_ids().eq([2]));
    assert_shared(&source, &original, false);
    for (a, b) in source
        .columns()
        .log_scales
        .iter()
        .zip(&original.columns().log_scales)
    {
        assert_ne!(a.page_ids().next(), b.page_ids().next());
        assert!(a.page_ids().skip(1).eq(b.page_ids().skip(1)));
    }
    let mask = source.active().words();
    let old = original.active().words();
    assert_eq!(mask.page_ids().len(), 2);
    assert_ne!(mask.page_ids().next(), old.page_ids().next());
    assert!(mask.page_ids().skip(1).eq(old.page_ids().skip(1)));
}

#[test]
fn history_restores_real_mask_and_shape_and_rejects_stale_branch() {
    let mut source = fixture();
    let plan = SoftClipPlan::preview(&source, params()).unwrap();
    let original = source.clone();
    let before_words = active_words(&source);
    let before_logs = source.log_scale(1).unwrap();
    let (mut history, committed) = SoftClipHistory::commit(&mut source, &plan).unwrap();
    assert_eq!(committed.removed_ids().collect::<Vec<_>>(), [0, 3]);
    assert_eq!(active_words(&source), vec![6]);
    assert_ne!(source.log_scale(1).unwrap(), before_logs);
    let after = source.clone();
    history.undo(&mut source).unwrap();
    assert_snapshot(&source, &original);
    assert_eq!(plan.apply(&mut source), Err(SoftClipError::StalePlan));
    assert_eq!(active_words(&source), before_words);
    assert_eq!(source.log_scale(1).unwrap(), before_logs);
    history.redo(&mut source).unwrap();
    assert_snapshot(&source, &after);
    assert_eq!(active_words(&source), vec![6]);
    assert_eq!(source.log_scale(1).unwrap(), plan.rows()[1].after_log_scale);

    source.set_center(1, [0.8, 0.0, 0.0]).unwrap();
    assert_eq!(history.undo(&mut source), Err(SoftClipError::StaleHistory));
}

#[test]
fn default_f5_crop_keeps_shape_while_explicit_mode_changes_only_cross_boundary() {
    let mut hard = fixture();
    let original = hard.clone();
    let mut explicit = original.clone();
    let before_cross = explicit.log_scale(1).unwrap();
    let removed = hard.crop_world_box([-1.0; 3], [1.0; 3]).unwrap();
    assert_eq!(removed, 2);
    assert!(hard.active().iter().unwrap().eq([1, 2]));
    assert_shared(&original, &hard, true);
    let report = explicit.soft_clip_world_box(params()).unwrap();
    assert_eq!(
        hard.active().words().chunks().collect::<Vec<_>>(),
        explicit.active().words().chunks().collect::<Vec<_>>()
    );
    assert_eq!(hard.log_scale(1).unwrap(), before_cross);
    assert_ne!(explicit.log_scale(1).unwrap(), before_cross);
    assert_eq!(report.removed_ids().collect::<Vec<_>>(), [0, 3]);
}

#[test]
fn no_change_soft_clip_does_not_create_history_or_refresh_stamp() {
    let mut source = constant_rows(1);
    let plan = source.soft_clip_preview(params()).unwrap();
    assert_eq!(plan.report().changed, 0);
    assert_eq!(plan.report().removed, 0);
    let original = source.clone();
    let (mut history, report) = SoftClipHistory::commit(&mut source, &plan).unwrap();
    assert_eq!(report.changed, 0);
    assert_eq!(report.removed, 0);
    assert_eq!(source.active_count().unwrap(), 1);
    assert_snapshot(&source, &original);
    assert_eq!(history.undo(&mut source), Err(SoftClipError::StaleHistory));
    assert_eq!(plan.apply(&mut source).unwrap(), report);
    assert_snapshot(&source, &original);
}

#[test]
fn invalid_preview_is_atomic_and_rejects_invalid_data_before_commit() {
    let mut source = fixture();
    source.set_rotation_wxyz(1, [0.0; 4]).unwrap();
    let original = source.clone();
    let before = active_words(&source);
    assert!(matches!(
        source.soft_clip_preview(params()),
        Err(SoftClipError::InvalidGaussian { row: 1 })
    ));
    assert_eq!(
        source.soft_clip_world_box(params()),
        Err(SoftClipError::InvalidGaussian { row: 1 })
    );
    assert_snapshot(&source, &original);
    assert_eq!(active_words(&source), before);
    assert_eq!(source.log_scale(1).unwrap(), [-2.0, -3.0, -4.0]);
    assert!(matches!(
        source.soft_clip_preview(SoftClipParams {
            min: [1.0, 0.0, 0.0],
            max: [1.0, 1.0, 1.0],
            sigma: 3.0,
            tolerance: 1.0e-6,
        }),
        Err(SoftClipError::InvalidBox)
    ));
}

fn encoded_rows() -> Vec<u8> {
    write_gaussian_ply_bytes(
        &constant_rows(3),
        &SourceTransform::identity(),
        &GaussianPlyExportOptions::default().with_frame_comments(false),
    )
    .unwrap()
}

#[test]
fn empty_input_is_rejected_but_empty_result_is_valid() {
    let mut empty = Gaussians::new(0, GaussianColumns::default()).unwrap();
    let mut all_outside = fixture();
    let box_outside = SoftClipParams::new([4.; 3], [5.; 3]);
    let plan = all_outside.soft_clip_preview(box_outside).unwrap();
    let (mut history, report) = SoftClipHistory::commit(&mut all_outside, &plan).unwrap();
    assert_eq!(
        (
            report.removed,
            report.active_after,
            all_outside.active_count().unwrap()
        ),
        (4, 0, 0)
    );
    for source in [&mut empty, &mut all_outside] {
        let before = source.clone();
        assert_eq!(
            source.soft_clip_preview(params()).unwrap_err(),
            SoftClipError::EmptyInput
        );
        assert_eq!(
            source.soft_clip_world_box(params()),
            Err(SoftClipError::EmptyInput)
        );
        assert_snapshot(source, &before);
    }
    history.undo(&mut all_outside).unwrap();
    assert_eq!(all_outside.active_count().unwrap(), 4);
}

#[test]
fn unresolved_import_rejects_world_clip_without_writes() {
    let bytes = encoded_rows();
    assert!(read_gaussian_ply_bytes(&bytes, &Default::default()).is_err());
    let mut source = read_gaussian_ply_bytes(
        &bytes,
        &GaussianPlyImportOptions::default().with_requirement(FrameRequirement::ImportOnly),
    )
    .unwrap()
    .gaussians;
    assert_eq!(source.origin_shift(), None);
    let before = source.clone();
    assert_eq!(
        source.soft_clip_preview(params()).unwrap_err(),
        SoftClipError::MissingWorldFrame
    );
    assert_eq!(
        source.soft_clip_world_box(params()),
        Err(SoftClipError::MissingWorldFrame)
    );
    assert_snapshot(&source, &before);
}

#[test]
fn edited_shifted_centers_match_f5_even_below_a_world_ulp() {
    let frame = FrameMetadata {
        origin_shift: [-1., 0., 0.],
        ..FrameMetadata::canonical_world()
    };
    let mut source = read_gaussian_ply_bytes(
        &encoded_rows(),
        &GaussianPlyImportOptions::default().with_frame(frame),
    )
    .unwrap()
    .gaussians;
    let tiny = f32::from_bits(1);
    for (id, x) in [-tiny, 0., tiny].into_iter().enumerate() {
        source.set_center(id as u32, [x, 0., 0.]).unwrap();
    }
    let mut hard = source.clone();
    hard.crop_world_box(params().min, params().max).unwrap();
    assert!(hard.active().iter().unwrap().eq([1, 2]));
    let report = source.soft_clip_world_box(params()).unwrap();
    assert_eq!(active_words(&source), active_words(&hard));
    assert!(report.modified_ids().eq([1, 2]));
    assert_eq!(report.rows[1].center, [-1., 0., 0.]);
}

#[test]
fn failed_commit_rejects_foreign_mask_changed_repeated_and_branched_plans() {
    let mut source = fixture();
    let plan = source.soft_clip_preview(params()).unwrap();
    let mut masked = source.clone();
    masked.delete(2).unwrap();
    let (mut history, _) = SoftClipHistory::commit(&mut source, &plan).unwrap();
    for target in [&mut fixture(), &mut masked, &mut source] {
        let before = target.clone();
        assert!(matches!(
            SoftClipHistory::commit(target, &plan),
            Err(SoftClipError::StalePlan)
        ));
        assert_snapshot(target, &before);
    }
    history.undo(&mut source).unwrap();
    source.set_opacity_logit(2, 0.25).unwrap();
    let branch = source.clone();
    assert_eq!(history.redo(&mut source), Err(SoftClipError::StaleHistory));
    assert_snapshot(&source, &branch);
}

#[test]
fn rotated_face_and_edge_intersections_differ_from_aabb_overlap() {
    // A long axis along (1,1,0) reaches both upper faces together but
    // cannot reach opposite faces near the (1,-1,0) edge. At the last
    // corner each projection overlaps but (sqrt(2)*0.2/exp(-1.5))² +
    // (0.145/exp(-3))² > 9.
    let mut g = constant_rows(4);
    for (id, center) in [
        [1.2, 0., 0.],
        [1.2, 1.2, 0.],
        [1.2, -1.2, 0.],
        [1.2, 1.2, 1.145],
    ]
    .into_iter()
    .enumerate()
    {
        g.set_center(id as u32, center).unwrap();
        g.set_rotation_wxyz(id as u32, [0.9238795, 0., 0., 0.3826834])
            .unwrap();
        g.set_log_scale(id as u32, [-1.5, -6., -3.]).unwrap();
    }
    let r = g.soft_clip_world_box(params()).unwrap();
    assert_eq!(r.removed, 4);
    use SoftClipExternalRelation::{Disjoint, Intersects};
    assert_eq!(
        r.rows
            .iter()
            .map(|row| row.external_relation.unwrap())
            .collect::<Vec<_>>(),
        [Intersects, Intersects, Disjoint, Disjoint]
    );
}

#[test]
fn exact_tangency_and_on_face_with_zero_or_positive_allowance() {
    let mut g = constant_rows(3);
    for (id, x) in [0., 6., 3.].into_iter().enumerate() {
        g.set_center(id as u32, [x, 0., 0.]).unwrap();
        g.set_log_scale(id as u32, [0., -1., -2.]).unwrap();
    }
    let mut p = SoftClipParams::new([-3.; 3], [3.; 3]);
    let before = g.clone();
    p.tolerance = 0.;
    // A positive-definite ellipsoid cannot fit on the face at zero tolerance.
    assert!(g.soft_clip_world_box(p).is_err());
    assert_snapshot(&g, &before);
    p.tolerance = 1e-6;
    let report = g.soft_clip_world_box(p).unwrap();
    assert_eq!(report.rows[0].class, SoftClipClass::Unchanged);
    assert_eq!(
        report.rows[1].external_relation,
        Some(SoftClipExternalRelation::Intersects)
    );
    assert!(report.removed_ids().eq([1]));
    assert!(report.modified_ids().eq([2]));
    assert!(3.0 * f64::from(g.log_scale(2).unwrap()[0]).exp() <= p.tolerance);
}

#[test]
fn extreme_rotated_covariance_is_positive_and_bounded_after_f32_storage() {
    let mut g = constant_rows(1);
    let logs = [80., 68., 74.];
    let rotation = [0.8, 0., 0., 0.6];
    g.set_log_scale(0, logs).unwrap();
    g.set_rotation_wxyz(0, rotation).unwrap();
    g.set_center(0, [0.1, -0.9, 0.25]).unwrap();
    let p = params();
    let plan = g.soft_clip_preview(p).unwrap();
    let (_, report) = SoftClipHistory::commit(&mut g, &plan).unwrap();
    assert!(report.modified_ids().eq([0]));
    let stored = g.log_scale(0).unwrap();
    assert!(stored[1] < stored[2] && stored[2] < stored[0]);
    assert!((0..3).all(|i| stored[i].is_finite() && stored[i] < logs[i]));
    assert_eq!(g.rotation_wxyz(0).unwrap(), rotation);
    let [w, _, _, z] = rotation.map(f64::from);
    let norm = w * w + z * z;
    assert!((norm - 1.).abs() < 1e-6);
    // Independent planar rotation and Sylvester's criterion for the block
    // diagonal covariance. No production covariance or support helper.
    let (c, s) = ((w * w - z * z) / norm, 2. * w * z / norm);
    assert!((c * c + s * s - 1.).abs() < 1e-14 && c * s != 0.);
    let [a, b, d] = stored.map(|v| (2. * f64::from(v)).exp());
    let xx = c * c * a + s * s * b;
    let yy = s * s * a + c * c * b;
    let xy = c * s * (a - b);
    let minor = xx * yy - xy * xy;
    assert!(xx > 0. && minor > 0. && minor * d > 0.);
    let center = g.center(0).unwrap().map(f64::from);
    for (axis, var) in [xx, yy, d].into_iter().enumerate() {
        let radius = 3. * var.sqrt();
        assert!(radius <= center[axis] - p.min[axis] + p.tolerance);
        assert!(radius <= p.max[axis] - center[axis] + p.tolerance);
    }
    assert!((3. * yy.sqrt() - (1. + center[1])).abs() <= p.tolerance);
}

#[test]
fn external_relation_handles_large_and_tiny_rotated_scales() {
    let mut g = constant_rows(2);
    g.set_center(0, [1.2, 0., 0.]).unwrap();
    g.set_log_scale(0, [80., 68., 74.]).unwrap();
    g.set_rotation_wxyz(0, [0.8, 0., 0., 0.6]).unwrap();
    // Both projections reach zero, but the narrow diagonal cannot bridge the gap.
    g.set_center(1, [1e-8, -1e-8, 0.]).unwrap();
    g.set_log_scale(1, [-18., -25., -21.]).unwrap();
    g.set_rotation_wxyz(1, [0.9238795, 0., 0., 0.3826834])
        .unwrap();
    let p = SoftClipParams {
        min: [-1., 0., -1.],
        max: [0., 1., 1.],
        tolerance: 0.,
        ..params()
    };
    let r = g.soft_clip_world_box(p).unwrap();
    assert_eq!(
        r.rows[0].external_relation,
        Some(SoftClipExternalRelation::Intersects)
    );
    assert_eq!(
        r.rows[1].external_relation,
        Some(SoftClipExternalRelation::Disjoint)
    );
}

#[test]
fn narrow_allowance_rounds_inward_at_large_negative_logs() {
    let mut g = constant_rows(1);
    g.set_center(0, [1., 0., 0.]).unwrap();
    let p = SoftClipParams {
        tolerance: 3. * (-70.000_001_f64).exp(),
        ..params()
    };
    let plan = g.soft_clip_preview(p).unwrap();
    assert!(3. * f64::from(plan.rows()[0].after_log_scale[0]).exp() <= p.tolerance);
    plan.apply(&mut g).unwrap();
}

#[test]
fn nonfinite_preserved_attributes_fail_before_any_write() {
    let mut g = fixture();
    g.set_opacity_logit(2, f32::INFINITY).unwrap();
    assert_eq!(
        g.soft_clip_world_box(params()).unwrap_err(),
        SoftClipError::InvalidGaussian { row: 2 }
    );
    g.set_opacity_logit(2, 0.0).unwrap();
    g.set_sh_dc(2, [0., f32::NAN, 0.]).unwrap();
    assert_eq!(
        g.soft_clip_world_box(params()).unwrap_err(),
        SoftClipError::InvalidGaussian { row: 2 }
    );
    g.set_sh_dc(2, [0.; 3]).unwrap();
    g.set_sh_rest(2, 8, f32::NAN).unwrap();
    let before = g.clone();
    assert_eq!(
        g.soft_clip_world_box(params()).unwrap_err(),
        SoftClipError::InvalidGaussian { row: 2 }
    );
    assert_snapshot(&g, &before);
}
