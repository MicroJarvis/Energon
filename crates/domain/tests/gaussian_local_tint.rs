use energon_core::transaction::{
    Disposition, Failure, Fault, Metadata, Options, Outcome, Root, Step, UnchangedReason,
};
use energon_core::{Column, Handle, Object, PAGE_BYTES, PAGE_LEN, StorageError};
use energon_domain::{
    Field, GaussianColumns, Gaussians, LocalTintConfig, LocalTintError, LocalTintStats, Mesh,
    MeshColumns, Scene, SceneStore, commit_local_tint, preview_local_tint,
    selection::{Domain, FrozenSelection, SelectionError, SelectionIndex, View},
};
use std::sync::Arc;

fn columns(n: usize) -> GaussianColumns {
    GaussianColumns {
        centers: std::array::from_fn(|i| {
            Column::from_slice(&(0..n).map(|r| (r + i) as f32).collect::<Vec<_>>())
        }),
        log_scales: std::array::from_fn(|i| Column::filled(n, -1.0 - i as f32)),
        rotations_wxyz: [1.0, -0.0, 0.0, 0.0].map(|v| Column::filled(n, v)),
        sh_dc: [0.0, 0.5, 1.75].map(|v| Column::filled(n, v)),
        opacity_logits: Column::filled(n, -1.0),
        sh_rest: (0..45)
            .map(|i| Column::filled(n, i as f32 + 0.25))
            .collect(),
    }
}

fn store(scene: Scene, limit: usize) -> SceneStore {
    SceneStore::new(scene, 9, limit, |id| Metadata {
        name: id.into(),
        rev: 7,
    })
    .unwrap()
}

fn fixture(c: GaussianColumns) -> (SceneStore, Handle) {
    let mut scene = Scene::default();
    let id = scene
        .insert(Object::Gaussians(Gaussians::new(3, c).unwrap()))
        .unwrap();
    (store(scene, usize::MAX), id)
}

fn gs(root: &Root<Mesh, Gaussians>, id: Handle) -> &Gaussians {
    let Object::Gaussians(g) = root.state().objects().get(id).unwrap() else {
        panic!()
    };
    g
}

fn select(store: &SceneStore, id: Handle, rows: impl IntoIterator<Item = u32>) -> FrozenSelection {
    SelectionIndex::at(&store.snapshot(), id, Domain::Gaussian)
        .unwrap()
        .explicit(rows)
        .unwrap()
}

fn all_columns(c: &GaussianColumns) -> impl Iterator<Item = &Column<f32>> {
    c.sh_dc
        .iter()
        .chain([&c.opacity_logits])
        .chain(&c.centers)
        .chain(&c.log_scales)
        .chain(&c.rotations_wxyz)
        .chain(&c.sh_rest)
}

fn same_bits(a: &Gaussians, b: &Gaussians) {
    assert!(a.active().words().chunks().eq(b.active().words().chunks()));
    assert_eq!(a.sh_degree(), b.sh_degree());
    for (left, right) in all_columns(a.columns()).zip(all_columns(b.columns())) {
        let bits = |x: f32| x.to_bits();
        assert!(
            left.chunks()
                .flat_map(Result::unwrap)
                .map(bits)
                .eq(right.chunks().flat_map(Result::unwrap).map(bits))
        );
    }
}

#[test]
fn frozen_sparse_preview_and_commit_isolate_exact_pages_and_restore_every_bit() {
    assert_eq!(PAGE_BYTES, 16 * 1024);
    let n = 2 * PAGE_LEN + 8;
    let last = n as u32 - 1;
    let mut c = columns(n);
    c.sh_dc[0].set(last as usize, 1.75).unwrap();
    c.sh_dc[1].set(0, 4.0).unwrap(); // Untargeted, even outside display gamut.
    let mut asset = Gaussians::new(3, c).unwrap();
    asset.delete(1).unwrap();
    let mut scene = Scene::default();
    let id = scene.insert(Object::Gaussians(asset)).unwrap();
    let store = store(scene, usize::MAX);
    let before = store.snapshot();
    let usage = store.usage();
    let index = SelectionIndex::at(&before, id, Domain::Gaussian).unwrap();
    assert!(matches!(
        index.explicit([0, 1]),
        Err(SelectionError::Storage(StorageError::InactiveRow))
    ));
    let selection = index.explicit([last, 0, last, 0]).unwrap();
    let preview = preview_local_tint(&store, id, &selection, LocalTintConfig::default()).unwrap();
    assert!(preview.edits().iter().map(|e| e.row).eq([last, 0]));
    assert_eq!(
        preview.stats(),
        LocalTintStats {
            selected: 2,
            changed: 2,
            clamped: 1,
            clamped_rgba: [1, 0, 0, 0]
        }
    );
    assert_eq!(preview.source_scene_rev(), 9);
    assert_eq!(store.usage(), usage);
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!((before.undo_len(), before.redo_len()), (0, 0));

    let commit = commit_local_tint(&store, id, &preview).unwrap();
    assert_eq!(commit.stats, preview.stats());
    assert!(matches!(commit.outcome, Outcome::Committed { rev: 10, .. }));
    let after = store.snapshot();
    assert_eq!(after.state().metadata(id).unwrap().rev, 8);
    assert_eq!((after.undo_len(), after.redo_len()), (1, 0));
    assert_eq!(store.usage(), (usage.0 + 4 * PAGE_BYTES, 0));
    let (a, b) = (gs(&before, id), gs(&after, id));
    assert!(
        a.active()
            .words()
            .page_ids()
            .eq(b.active().words().page_ids())
    );
    assert_eq!(b.active_count().unwrap(), n - 1);
    let mut shared = 0;
    for (i, (left, right)) in all_columns(a.columns())
        .zip(all_columns(b.columns()))
        .enumerate()
    {
        let writable = i == 0 || i == 3;
        assert_eq!(left.page_ids().len(), 3);
        assert_eq!(right.page_ids().len(), 3);
        for (page, (old, new)) in left.page_ids().zip(right.page_ids()).enumerate() {
            assert_eq!(old == new, !writable || page == 1);
            shared += usize::from(old == new);
        }
        for row in 0..n {
            let changed = left.get(row).unwrap().to_bits() != right.get(row).unwrap().to_bits();
            assert_eq!(changed, writable && (row == 0 || row == last as usize));
        }
    }
    assert_eq!(shared, 59 * 3 - 4);
    eprintln!(
        "scalar_pages_shared={shared}/177 mask_shared=true page_bytes={PAGE_BYTES} resident_delta={}",
        store.usage().0 - usage.0
    );
    for edit in preview.edits() {
        let dc = b.sh_dc(edit.row).unwrap()[0];
        let logit = b.opacity_logit(edit.row).unwrap();
        assert_eq!(edit.sh_dc[0].unwrap().to_bits(), dc.to_bits());
        assert_eq!(edit.opacity_logit.unwrap().to_bits(), logit.to_bits());
        let red = 0.5 + f64::from(dc) / (4.0 * std::f64::consts::PI).sqrt();
        let expected = if edit.row == last { 1.0 } else { 0.55 };
        assert!((red - expected).abs() < 1e-7);
        let alpha = 1.0 / (1.0 + (-f64::from(logit)).exp());
        assert!((alpha - 0.8 / (1.0 + 1.0_f64.exp())).abs() < 1e-7);
    }
    store.undo(after.tx_id()).unwrap();
    let undone = store.snapshot();
    same_bits(a, gs(&undone, id));
    assert_eq!((undone.undo_len(), undone.redo_len()), (0, 1));
    store.redo(undone.tx_id()).unwrap();
    same_bits(b, gs(&store.snapshot(), id));
}

#[test]
fn green_and_blue_gains_count_overlapping_clips_once_per_member() {
    let mut c = columns(2);
    c.sh_dc[0].set(0, 1.75).unwrap();
    c.sh_dc[1].set(1, -1.0).unwrap();
    let (store, id) = fixture(c);
    let config = LocalTintConfig {
        linear_rgb_gain: [1.1, 2.0, 1.2],
        alpha_gain: 1.0,
    };
    let preview = preview_local_tint(&store, id, &select(&store, id, [0, 1, 0]), config).unwrap();
    assert_eq!(
        preview.stats(),
        LocalTintStats {
            selected: 2,
            changed: 2,
            clamped: 2,
            clamped_rgba: [1, 1, 2, 0]
        }
    );
    assert_eq!(preview.edits()[0].clamped_rgb, [true; 3]);
    assert_eq!(preview.edits()[1].clamped_rgb, [false, false, true]);
    assert_eq!(
        commit_local_tint(&store, id, &preview).unwrap().stats,
        preview.stats()
    );
    let root = store.snapshot();
    let g = gs(&root, id);
    let norm = (4.0 * std::f64::consts::PI).sqrt();
    for (row, expected) in [(0, [1.0; 3]), (1, [0.55, 1.0 - 2.0 / norm, 1.0])] {
        for (dc, want) in g.sh_dc(row).unwrap().into_iter().zip(expected) {
            assert!((0.5 + f64::from(dc) / norm - want).abs() < 1e-7);
        }
        assert_eq!(
            g.opacity_logit(row).unwrap().to_bits(),
            (-1.0_f32).to_bits()
        );
    }
}

#[test]
fn empty_and_identity_are_unchanged_without_allocating_pages_or_history() {
    let mut c = columns(2);
    c.sh_dc[0].set(0, -0.0).unwrap();
    c.opacity_logits.set(1, 1000.0).unwrap();
    let (store, id) = fixture(c);
    let before = store.snapshot();
    let usage = store.usage();
    let identity = LocalTintConfig {
        linear_rgb_gain: [1.0; 3],
        alpha_gain: 1.0,
    };
    for (rows, config) in [(vec![], LocalTintConfig::default()), (vec![0, 1], identity)] {
        let preview =
            preview_local_tint(&store, id, &select(&store, id, rows.clone()), config).unwrap();
        assert_eq!(
            preview.stats(),
            LocalTintStats {
                selected: rows.len(),
                ..Default::default()
            }
        );
        let result = commit_local_tint(&store, id, &preview).unwrap();
        assert_eq!(result.stats, preview.stats());
        assert_eq!(
            result.outcome,
            Outcome::Unchanged(UnchangedReason::NoWrites)
        );
        assert!(Arc::ptr_eq(&before, &store.snapshot()));
        assert_eq!(store.usage(), usage);
        assert_eq!(
            (before.state().rev(), before.undo_len(), before.redo_len()),
            (9, 0, 0)
        );
    }
}

#[test]
fn invalid_gains_storage_and_late_alpha_error_never_write() {
    let mut c = columns(2);
    c.opacity_logits.set(1, 0.0).unwrap();
    let (store, id) = fixture(c);
    let before = store.snapshot();
    let selection = select(&store, id, [0, 1]);
    for bad in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for i in 0..4 {
            let mut config = LocalTintConfig::default();
            if i == 3 {
                config.alpha_gain = bad;
            } else {
                config.linear_rgb_gain[i] = bad;
            }
            assert_eq!(
                preview_local_tint(&store, id, &selection, config).unwrap_err(),
                LocalTintError::InvalidGain
            );
        }
    }
    let config = LocalTintConfig {
        alpha_gain: 2.1,
        ..Default::default()
    };
    assert!(matches!(
        preview_local_tint(&store, id, &selection, config),
        Err(LocalTintError::InvalidAlpha { row: 1, .. })
    ));
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    for bad in [f32::INFINITY, f32::NAN] {
        for i in 0..4 {
            let mut c = columns(2);
            if i == 3 {
                c.opacity_logits.set(1, bad).unwrap();
            } else {
                c.sh_dc[i].set(1, bad).unwrap();
            }
            let (store, id) = fixture(c);
            let root = store.snapshot();
            assert!(matches!(
                preview_local_tint(
                    &store,
                    id,
                    &select(&store, id, [0, 1]),
                    LocalTintConfig::default()
                ),
                Err(LocalTintError::InvalidValue { row: 1, .. })
            ));
            assert!(Arc::ptr_eq(&root, &store.snapshot()));
        }
    }
}

#[test]
fn wrong_object_domain_session_view_and_stale_scene_object_topology_fail_closed() {
    let mut scene = Scene::default();
    let g = Gaussians::new(3, columns(2)).unwrap();
    let id = scene.insert(Object::Gaussians(g.clone())).unwrap();
    let other = scene.insert(Object::Gaussians(g)).unwrap();
    let mesh = scene
        .insert(Object::Mesh(Mesh::new(MeshColumns::default()).unwrap()))
        .unwrap();
    let foreign = store(scene.clone(), usize::MAX);
    let store = store(scene, usize::MAX);
    let root = store.snapshot();
    let selection = select(&store, id, [0]);
    let config = LocalTintConfig::default();
    let preview = preview_local_tint(&store, id, &selection, config).unwrap();
    for (s, h, error) in [
        (&store, other, SelectionError::StaleSelection),
        (&foreign, id, SelectionError::StaleSelection),
        (&store, mesh, SelectionError::InvalidDomain),
    ] {
        assert_eq!(
            preview_local_tint(s, h, &selection, config).unwrap_err(),
            LocalTintError::Selection(error)
        );
        assert_eq!(
            commit_local_tint(s, h, &preview).unwrap_err(),
            LocalTintError::Selection(error)
        );
    }
    let screen = SelectionIndex::at(&root, id, Domain::Gaussian)
        .unwrap()
        .with_view(
            View {
                camera: 1,
                view_rev: 1,
                layer: 1,
                depth_policy: 1,
            },
            &[],
        )
        .unwrap()
        .explicit([0])
        .unwrap();
    assert_eq!(
        preview_local_tint(&store, id, &screen, config).unwrap_err(),
        LocalTintError::Selection(SelectionError::StaleView)
    );
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
    let other_preview =
        preview_local_tint(&store, other, &select(&store, other, [1]), config).unwrap();
    commit_local_tint(&store, other, &other_preview).unwrap();
    let changed_scene = store.snapshot();
    assert!(matches!(
        commit_local_tint(&store, id, &preview),
        Err(LocalTintError::Transaction(Failure {
            fault: Fault::StaleRev,
            ..
        }))
    ));
    assert!(Arc::ptr_eq(&changed_scene, &store.snapshot()));
    let refreshed = preview_local_tint(&store, id, &selection, config).unwrap();
    commit_local_tint(&store, id, &refreshed).unwrap();
    let changed_object = store.snapshot();
    assert_eq!(
        commit_local_tint(&store, id, &refreshed).unwrap_err(),
        LocalTintError::Selection(SelectionError::StaleSelection)
    );
    assert_eq!(
        preview_local_tint(&store, id, &selection, config).unwrap_err(),
        LocalTintError::Selection(SelectionError::StaleSelection)
    );
    assert!(Arc::ptr_eq(&changed_object, &store.snapshot()));
    let pending = preview_local_tint(&store, id, &select(&store, id, [0]), config).unwrap();
    let mut tx = store
        .begin(
            Options {
                if_rev: None,
                reserve_bytes: 0,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(id, 8)],
        )
        .unwrap();
    tx.step(|editor| editor.delete_splat(0)).unwrap();
    tx.commit().unwrap();
    let deleted = store.snapshot();
    assert_eq!(
        commit_local_tint(&store, id, &pending).unwrap_err(),
        LocalTintError::Selection(SelectionError::StaleTopology)
    );
    assert!(Arc::ptr_eq(&deleted, &store.snapshot()));
}

#[test]
fn second_page_budget_failure_rolls_back_and_preserves_redo() {
    let mut scene = Scene::default();
    let id = scene
        .insert(Object::Gaussians(Gaussians::new(3, columns(2)).unwrap()))
        .unwrap();
    let initial = store(scene.clone(), usize::MAX).usage().0;
    let store = store(scene, initial + 2 * PAGE_BYTES);
    let mut tx = store
        .begin(
            Options {
                if_rev: None,
                reserve_bytes: 0,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(id, 7)],
        )
        .unwrap();
    tx.step(|editor| editor.write(Field::OpacityLogit, 1, 0.25))
        .unwrap();
    tx.commit().unwrap();
    let edited = store.snapshot();
    store.undo(edited.tx_id()).unwrap();
    let before = store.snapshot();
    let usage = store.usage();
    assert_eq!(usage, (initial + PAGE_BYTES, 0));
    assert_eq!((before.undo_len(), before.redo_len()), (0, 1));
    let preview = preview_local_tint(
        &store,
        id,
        &select(&store, id, [0]),
        LocalTintConfig::default(),
    )
    .unwrap();
    assert_eq!(preview.stats().clamped, 0);
    assert_eq!(
        commit_local_tint(&store, id, &preview).unwrap_err(),
        LocalTintError::Transaction(Failure {
            fault: Fault::ResourceLimit,
            step: 2,
            object: Some(id),
            disposition: Disposition::RolledBack
        })
    );
    assert_eq!(store.usage(), usage);
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    store.redo(before.tx_id()).unwrap();
    same_bits(gs(&edited, id), gs(&store.snapshot(), id));
}

#[test]
fn clipped_but_already_saturated_is_not_a_write() {
    let mut c = columns(1);
    c.sh_dc[0]
        .set(0, std::f64::consts::PI.sqrt() as f32)
        .unwrap();
    let (store, id) = fixture(c);
    let before = store.snapshot();
    let config = LocalTintConfig {
        linear_rgb_gain: [2.0, 1.0, 1.0],
        alpha_gain: 1.0,
    };
    let preview = preview_local_tint(&store, id, &select(&store, id, [0, 0]), config).unwrap();
    let result = commit_local_tint(&store, id, &preview).unwrap();
    assert_eq!(
        result.stats,
        LocalTintStats {
            selected: 1,
            changed: 0,
            clamped: 1,
            clamped_rgba: [1, 0, 0, 0]
        }
    );
    assert_eq!(
        result.outcome,
        Outcome::Unchanged(UnchangedReason::NoWrites)
    );
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
}

#[test]
fn mesh_rejects_dc_transaction_field_without_writing_a_position() {
    let mut scene = Scene::default();
    let mesh = Mesh::new(MeshColumns {
        positions: std::array::from_fn(|_| Column::filled(1, 0.0)),
        ..Default::default()
    })
    .unwrap();
    let id = scene.insert(Object::Mesh(mesh)).unwrap();
    let store = store(scene, usize::MAX);
    let before = store.snapshot();
    let mut tx = store
        .begin(
            Options {
                if_rev: Some(9),
                reserve_bytes: 0,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(id, 7)],
        )
        .unwrap();
    let error = tx
        .step(|editor| editor.write(Field::ShDc(energon_core::Axis::X), 0, 1.0))
        .unwrap_err();
    assert_eq!(error.fault, Fault::InvalidField);
    assert_eq!(tx.commit().unwrap_err(), error);
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
}
