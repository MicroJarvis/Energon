use energon_core::Column;
use energon_domain::{
    GaussianColumns, Gaussians, SoftClipError, SoftClipExternalRelation, SoftClipHistory,
    SoftClipParams, SoftClipPlan,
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
        .flat_map(|page| page.iter().copied())
        .collect()
}

#[test]
fn preview_is_read_only_and_commit_matches_ids_and_attributes() {
    let mut source = fixture();
    let before_words = active_words(&source);
    let before_pages = source.clone();
    let before_row2 = (
        source.center(2).unwrap(),
        source.log_scale(2).unwrap(),
        source.rotation_wxyz(2).unwrap(),
        source.opacity_logit(2).unwrap(),
        source.sh_dc(2).unwrap(),
        (0..9)
            .map(|i| source.sh_rest(2, i).unwrap())
            .collect::<Vec<_>>(),
    );

    let plan = source.soft_clip_preview(params()).unwrap();
    let preview = plan.report();
    assert_eq!(active_words(&source), before_words);
    let row_ids = plan.rows().iter().map(|row| row.id).collect::<Vec<_>>();
    let active_ids = source.active().iter().collect::<Vec<_>>();
    assert_eq!(
        row_ids, active_ids,
        "preview must cover every active ID exactly once"
    );
    assert!(
        row_ids.windows(2).all(|pair| pair[0] < pair[1]),
        "preview IDs must be strictly increasing"
    );
    assert_eq!(preview.removed_ids().collect::<Vec<_>>(), [0, 3]);
    assert_eq!(preview.modified_ids().collect::<Vec<_>>(), [1]);
    assert_eq!(
        preview.rows[3].external_relation,
        Some(SoftClipExternalRelation::Intersects)
    );
    assert_eq!(preview.active_after, 2);
    assert_eq!(
        source.columns().centers[0].page_ids().collect::<Vec<_>>(),
        before_pages.columns().centers[0]
            .page_ids()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        source.columns().rotations_wxyz[0]
            .page_ids()
            .collect::<Vec<_>>(),
        before_pages.columns().rotations_wxyz[0]
            .page_ids()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        source
            .columns()
            .opacity_logits
            .page_ids()
            .collect::<Vec<_>>(),
        before_pages
            .columns()
            .opacity_logits
            .page_ids()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        source.columns().sh_dc[0].page_ids().collect::<Vec<_>>(),
        before_pages.columns().sh_dc[0]
            .page_ids()
            .collect::<Vec<_>>()
    );

    let committed = plan.apply(&mut source).unwrap();
    assert_eq!(preview, committed);
    assert_eq!(active_words(&source), vec![6]);
    assert_eq!(
        source.log_scale(1).unwrap(),
        committed.rows[1].after_log_scale
    );
    assert_eq!(
        (
            source.center(2).unwrap(),
            source.log_scale(2).unwrap(),
            source.rotation_wxyz(2).unwrap(),
            source.opacity_logit(2).unwrap(),
            source.sh_dc(2).unwrap(),
            (0..9)
                .map(|i| source.sh_rest(2, i).unwrap())
                .collect::<Vec<_>>(),
        ),
        before_row2
    );
    assert_eq!(
        source.columns().centers[0].page_ids().collect::<Vec<_>>(),
        before_pages.columns().centers[0]
            .page_ids()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        source.columns().rotations_wxyz[0]
            .page_ids()
            .collect::<Vec<_>>(),
        before_pages.columns().rotations_wxyz[0]
            .page_ids()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        source
            .columns()
            .opacity_logits
            .page_ids()
            .collect::<Vec<_>>(),
        before_pages
            .columns()
            .opacity_logits
            .page_ids()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        source.columns().sh_dc[0].page_ids().collect::<Vec<_>>(),
        before_pages.columns().sh_dc[0]
            .page_ids()
            .collect::<Vec<_>>()
    );
    assert_eq!(source.active().words().page_ids().count(), 1);
}

#[test]
fn history_restores_real_mask_and_shape_and_rejects_stale_branch() {
    let mut source = fixture();
    let plan = SoftClipPlan::preview(&source, params()).unwrap();
    let before_words = active_words(&source);
    let before_logs = source.log_scale(1).unwrap();
    let (mut history, committed) = SoftClipHistory::commit(&mut source, &plan).unwrap();
    assert_eq!(committed.removed_ids().collect::<Vec<_>>(), [0, 3]);
    assert_eq!(active_words(&source), vec![6]);
    assert_ne!(source.log_scale(1).unwrap(), before_logs);
    history.undo(&mut source).unwrap();
    assert_eq!(active_words(&source), before_words);
    assert_eq!(source.log_scale(1).unwrap(), before_logs);
    history.redo(&mut source).unwrap();
    assert_eq!(active_words(&source), vec![6]);
    assert_eq!(source.log_scale(1).unwrap(), plan.rows()[1].after_log_scale);

    source.set_center(1, [0.8, 0.0, 0.0]).unwrap();
    assert_eq!(history.undo(&mut source), Err(SoftClipError::StaleHistory));
}

#[test]
fn default_f5_crop_keeps_shape_while_explicit_mode_changes_only_cross_boundary() {
    let mut hard = fixture();
    let mut explicit = fixture();
    let before_cross = explicit.log_scale(1).unwrap();
    let removed = hard.crop_world_box([-1.0; 3], [1.0; 3]).unwrap();
    assert_eq!(removed, 2);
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
fn invalid_preview_is_atomic_and_rejects_invalid_data_before_commit() {
    let mut source = fixture();
    source.set_rotation_wxyz(1, [0.0; 4]).unwrap();
    let before = active_words(&source);
    assert!(matches!(
        source.soft_clip_preview(params()),
        Err(SoftClipError::InvalidGaussian { row: 1 })
    ));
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
