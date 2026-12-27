use energon_core::transaction::{Failure, Fault, Options, Step, UnchangedReason};
use energon_core::{
    Column, Object, PAGE_BYTES, PAGE_LEN, selection::Domain, transaction::Metadata,
};
use energon_domain::{
    Field, GaussianColumns, Gaussians, LocalTintConfig, LocalTintError, Scene, SceneStore,
    commit_local_tint, dc_from_linear_base_color, linear_base_color_from_dc, logit,
    preview_local_tint,
    selection::{SelectionError, SelectionIndex},
};
use std::sync::Arc;

const N: usize = PAGE_LEN * 2 + 8;

fn gaussian_columns() -> GaussianColumns {
    GaussianColumns {
        centers: std::array::from_fn(|axis| {
            Column::from_slice(
                &(0..N)
                    .map(|row| row as f32 + axis as f32)
                    .collect::<Vec<_>>(),
            )
        }),
        log_scales: std::array::from_fn(|axis| Column::filled(N, -(axis as f32 + 1.0))),
        rotations_wxyz: std::array::from_fn(|axis| {
            Column::filled(N, if axis == 0 { 1.0 } else { 0.0 })
        }),
        opacity_logits: Column::from_slice(
            &(0..N)
                .map(|row| if row == 1 { 0.0 } else { -1.0 })
                .collect::<Vec<_>>(),
        ),
        sh_dc: std::array::from_fn(|axis| {
            Column::from_slice(
                &(0..N)
                    .map(|row| {
                        let linear = match (row, axis) {
                            (0, 0) => 0.5,
                            (row, 0) if row == 1 || row == PAGE_LEN + 1 => 0.95,
                            (2, 0) => 0.1,
                            (_, 0) => 0.25,
                            (_, 1) => 0.4,
                            _ => 0.7,
                        };
                        dc_from_linear_base_color(std::array::from_fn(|channel| {
                            if channel == axis {
                                linear
                            } else {
                                0.3 + channel as f64 * 0.1
                            }
                        }))
                        .unwrap()[axis] as f32
                    })
                    .collect::<Vec<_>>(),
            )
        }),
        sh_rest: (0..45)
            .map(|component| Column::filled(N, component as f32 + 0.25))
            .collect(),
    }
}

fn fixture() -> (SceneStore, energon_core::Handle, energon_core::Handle) {
    let gs = Gaussians::new(3, gaussian_columns()).unwrap();
    let mut scene = Scene::default();
    let g1 = scene.insert(Object::Gaussians(gs.clone())).unwrap();
    let g2 = scene.insert(Object::Gaussians(gs)).unwrap();
    let store = SceneStore::new(scene, 9, 512 * PAGE_BYTES, |id| Metadata {
        name: id.to_owned(),
        rev: 7,
    })
    .unwrap();
    (store, g1, g2)
}

fn fixture_with_opacity(value: f32) -> (SceneStore, energon_core::Handle) {
    let mut columns = gaussian_columns();
    columns.opacity_logits.set(0, value).unwrap();
    let gs = Gaussians::new(3, columns).unwrap();
    let mut scene = Scene::default();
    let handle = scene.insert(Object::Gaussians(gs)).unwrap();
    let store = SceneStore::new(scene, 1, 512 * PAGE_BYTES, |id| Metadata {
        name: id.to_owned(),
        rev: 7,
    })
    .unwrap();
    (store, handle)
}

fn gaussian(
    root: &energon_core::transaction::Root<energon_domain::Mesh, Gaussians>,
    handle: energon_core::Handle,
) -> &Gaussians {
    let Object::Gaussians(gs) = root.state().objects().get(handle).unwrap() else {
        panic!()
    };
    gs
}

fn selected_preview(
    store: &SceneStore,
    handle: energon_core::Handle,
    rows: impl IntoIterator<Item = u32>,
) -> energon_domain::LocalTintPreview {
    let root = store.snapshot();
    let gs = gaussian(&root, handle);
    let mut index = SelectionIndex::at(&root, handle, Domain::Gaussian).unwrap();
    let selection = index.explicit(rows).unwrap();
    preview_local_tint(
        &mut index,
        gs,
        &selection,
        root.state().rev(),
        LocalTintConfig::default(),
    )
    .unwrap()
}

#[test]
fn preview_uses_linear_red_and_actual_alpha_with_frozen_order_and_clamp_count() {
    let (store, handle, _) = fixture();
    let root = store.snapshot();
    let gs = gaussian(&root, handle);
    let mut index = SelectionIndex::at(&root, handle, Domain::Gaussian).unwrap();
    let selection = index
        .explicit([PAGE_LEN as u32 + 1, 0, PAGE_LEN as u32 + 1])
        .unwrap();
    let before_rev = root.state().rev();
    let preview = preview_local_tint(
        &mut index,
        gs,
        &selection,
        before_rev,
        LocalTintConfig::default(),
    )
    .unwrap();

    assert_eq!(
        preview.members().collect::<Vec<_>>(),
        [PAGE_LEN as u32 + 1, 0]
    );
    assert_eq!(preview.selected(), 2);
    assert_eq!(preview.changed(), 2);
    assert_eq!(preview.red_clamped(), 1);
    assert_eq!(preview.edits()[0].row, PAGE_LEN as u32 + 1);
    assert!(preview.edits()[0].red_clamped);
    assert!(!preview.edits()[1].red_clamped);
    let original = gs.sh_dc(0).unwrap();
    let expected_red =
        (linear_base_color_from_dc(original.map(f64::from)).unwrap()[0] * 1.1).min(1.0);
    let expected_dc = dc_from_linear_base_color([expected_red, 0.4, 0.5]).unwrap()[0] as f32;
    assert_eq!(
        preview.edits()[1].sh_dc_red.to_bits(),
        expected_dc.to_bits()
    );
    let expected_alpha_logit = logit(energon_domain::sigmoid(-1.0).unwrap() * 0.8).unwrap() as f32;
    assert_eq!(
        preview.edits()[1].opacity_logit.to_bits(),
        expected_alpha_logit.to_bits()
    );
    assert_eq!(store.snapshot().state().rev(), before_rev);
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
}

#[test]
fn commit_changes_only_dc_red_and_opacity_and_preserves_sparse_pages() {
    let (store, handle, _) = fixture();
    let preview = selected_preview(&store, handle, [0, PAGE_LEN as u32 + 1]);
    let before = store.snapshot();
    let before_gs = gaussian(&before, handle);
    let before_positions: Vec<_> = before_gs.columns().centers[0].page_ids().collect();
    let before_rest: Vec<_> = before_gs.columns().sh_rest[44].page_ids().collect();
    let before_green: Vec<_> = before_gs.columns().sh_dc[1].page_ids().collect();
    let before_opacity: Vec<_> = before_gs.columns().opacity_logits.page_ids().collect();
    let commit = commit_local_tint(&store, handle, &preview).unwrap();
    assert_eq!(commit.changed, 2);
    assert_eq!(commit.red_clamped, 1);
    assert!(matches!(
        commit.outcome,
        energon_core::transaction::Outcome::Committed { .. }
    ));

    let after = store.snapshot();
    let after_gs = gaussian(&after, handle);
    assert_eq!(
        after_gs.columns().centers[0].page_ids().collect::<Vec<_>>(),
        before_positions
    );
    assert_eq!(
        after_gs.columns().sh_rest[44]
            .page_ids()
            .collect::<Vec<_>>(),
        before_rest
    );
    assert_eq!(
        after_gs.columns().sh_dc[1].page_ids().collect::<Vec<_>>(),
        before_green
    );
    assert_ne!(
        after_gs.columns().sh_dc[0].page_ids().collect::<Vec<_>>(),
        before_gs.columns().sh_dc[0].page_ids().collect::<Vec<_>>()
    );
    assert_ne!(
        after_gs
            .columns()
            .opacity_logits
            .page_ids()
            .collect::<Vec<_>>(),
        before_opacity
    );
    for row in 0..N as u32 {
        let changed = row == 0 || row == PAGE_LEN as u32 + 1;
        let before_dc = before_gs.sh_dc(row).unwrap();
        let after_dc = after_gs.sh_dc(row).unwrap();
        let before_logit = before_gs.opacity_logit(row).unwrap();
        let after_logit = after_gs.opacity_logit(row).unwrap();
        if !changed {
            assert_eq!(before_dc.map(f32::to_bits), after_dc.map(f32::to_bits));
            assert_eq!(before_logit.to_bits(), after_logit.to_bits());
        }
        assert_eq!(
            before_gs.center(row).unwrap(),
            after_gs.center(row).unwrap()
        );
        assert_eq!(
            before_gs.log_scale(row).unwrap(),
            after_gs.log_scale(row).unwrap()
        );
        assert_eq!(
            before_gs.rotation_wxyz(row).unwrap(),
            after_gs.rotation_wxyz(row).unwrap()
        );
        for component in 0..45 {
            assert_eq!(
                before_gs.sh_rest(row, component).unwrap().to_bits(),
                after_gs.sh_rest(row, component).unwrap().to_bits()
            );
        }
    }
    let head = after.tx_id();
    store.undo(head).unwrap();
    let undone = store.snapshot();
    assert_eq!(
        gaussian(&undone, handle).sh_dc(0).unwrap(),
        before_gs.sh_dc(0).unwrap()
    );
    let undo_head = undone.tx_id();
    store.redo(undo_head).unwrap();
    assert_eq!(
        gaussian(&store.snapshot(), handle).sh_dc(0).unwrap(),
        after_gs.sh_dc(0).unwrap()
    );
}

#[test]
fn empty_selection_is_explicit_unchanged_and_does_not_advance_history() {
    let (store, handle, _) = fixture();
    let root = store.snapshot();
    let mut index = SelectionIndex::at(&root, handle, Domain::Gaussian).unwrap();
    let selection = index.explicit([]).unwrap();
    let preview = preview_local_tint(
        &mut index,
        gaussian(&root, handle),
        &selection,
        root.state().rev(),
        LocalTintConfig::default(),
    )
    .unwrap();
    assert_eq!(preview.selected(), 0);
    assert_eq!(preview.changed(), 0);
    let before = store.snapshot();
    let commit = commit_local_tint(&store, handle, &preview).unwrap();
    assert_eq!(commit.changed, 0);
    assert_eq!(
        commit.outcome,
        energon_core::transaction::Outcome::Unchanged(UnchangedReason::NoWrites)
    );
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!(store.snapshot().history().len(), 0);
}

#[test]
fn invalid_parameters_and_stale_inputs_leave_state_untouched() {
    let (store, handle, other) = fixture();
    let root = store.snapshot();
    let mut index = SelectionIndex::at(&root, handle, Domain::Gaussian).unwrap();
    let selection = index.explicit([0]).unwrap();
    for config in [
        LocalTintConfig {
            linear_red_gain: f64::NAN,
            alpha_gain: 0.8,
        },
        LocalTintConfig {
            linear_red_gain: 1.1,
            alpha_gain: f64::INFINITY,
        },
        LocalTintConfig {
            linear_red_gain: 0.0,
            alpha_gain: 0.8,
        },
    ] {
        assert!(matches!(
            preview_local_tint(
                &mut index,
                gaussian(&root, handle),
                &selection,
                root.state().rev(),
                config
            ),
            Err(LocalTintError::InvalidGain)
        ));
    }
    assert!(matches!(
        preview_local_tint(
            &mut index,
            gaussian(&root, other),
            &selection,
            root.state().rev(),
            LocalTintConfig::default()
        ),
        Err(LocalTintError::Selection(SelectionError::StaleSelection))
    ));
    let alpha_overflow = LocalTintConfig {
        linear_red_gain: 1.1,
        alpha_gain: 4.0,
    };
    let row_one = index.explicit([1]).unwrap();
    assert!(matches!(
        preview_local_tint(
            &mut index,
            gaussian(&root, handle),
            &row_one,
            root.state().rev(),
            alpha_overflow
        ),
        Err(LocalTintError::InvalidAlpha { .. })
    ));
    let (bad_store, bad_handle) = fixture_with_opacity(f32::INFINITY);
    let bad_root = bad_store.snapshot();
    let mut bad_index = SelectionIndex::at(&bad_root, bad_handle, Domain::Gaussian).unwrap();
    let bad_selection = bad_index.explicit([0]).unwrap();
    assert!(matches!(
        preview_local_tint(
            &mut bad_index,
            gaussian(&bad_root, bad_handle),
            &bad_selection,
            bad_root.state().rev(),
            LocalTintConfig::default()
        ),
        Err(LocalTintError::InvalidValue {
            field: "opacity",
            ..
        })
    ));
    let preview = preview_local_tint(
        &mut index,
        gaussian(&root, handle),
        &selection,
        root.state().rev(),
        LocalTintConfig::default(),
    )
    .unwrap();
    let mut changed = store
        .begin(
            Options {
                if_rev: None,
                reserve_bytes: 0,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(handle, 7), Step::Action],
        )
        .unwrap();
    changed
        .step(|editor| editor.write(Field::OpacityLogit, 0, 0.25))
        .unwrap();
    changed.step(|_| Ok(())).unwrap();
    changed.commit().unwrap();
    let before_failed_commit = store.snapshot();
    assert!(matches!(
        commit_local_tint(&store, handle, &preview),
        Err(LocalTintError::Selection(SelectionError::StaleSelection))
            | Err(LocalTintError::Transaction(Failure {
                fault: Fault::StaleRev,
                ..
            }))
    ));
    assert!(Arc::ptr_eq(&before_failed_commit, &store.snapshot()));
}
