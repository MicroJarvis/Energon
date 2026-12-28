use energon_core::transaction::{Metadata, Options, Step};
use energon_core::{Column, Object, PAGE_BYTES, selection::Domain};
use energon_domain::selection::SelectionIndex;
use energon_domain::{
    Field, FloaterCleanupConfig, FloaterError, GaussianColumns, Gaussians, Object as DomainObject,
    Scene, SceneStore, commit_floating_cleanup, preview_floating_cleanup_at,
};
use std::sync::Arc;

fn fixture() -> (SceneStore, energon_core::Handle, energon_core::Handle) {
    fixture_with_protected_nan(false)
}

fn fixture_with_protected_nan(
    protected_nan: bool,
) -> (SceneStore, energon_core::Handle, energon_core::Handle) {
    let mut centers = Vec::new();
    for z in 0..3 {
        for y in 0..3 {
            for x in 0..3 {
                centers.push([x as f32 * 0.01, y as f32 * 0.01, z as f32 * 0.01]);
            }
        }
    }
    centers.push([20.0, 20.0, 20.0]);
    centers.push([20.1, 20.1, 20.1]);
    let n = centers.len();
    let mut columns = GaussianColumns {
        centers: std::array::from_fn(|axis| {
            Column::from_slice(&centers.iter().map(|p| p[axis]).collect::<Vec<_>>())
        }),
        log_scales: std::array::from_fn(|_| Column::filled(n, -4.0)),
        rotations_wxyz: std::array::from_fn(|axis| {
            Column::filled(n, if axis == 0 { 1.0 } else { 0.0 })
        }),
        opacity_logits: Column::from_slice(&[1.0; 29]),
        sh_dc: std::array::from_fn(|_| Column::filled(n, 0.0)),
        sh_rest: Vec::new(),
    };
    if protected_nan {
        columns.opacity_logits.set(28, f32::NAN).unwrap();
    }
    let gs = Gaussians::new(0, columns).unwrap();
    let mut scene = Scene::default();
    let handle = scene.insert(DomainObject::Gaussians(gs.clone())).unwrap();
    let peer = scene.insert(DomainObject::Gaussians(gs)).unwrap();
    let store = SceneStore::new(scene, 1, 64 * PAGE_BYTES, |id| Metadata {
        name: id.to_owned(),
        rev: 1,
    })
    .unwrap();
    (store, handle, peer)
}

fn preview(
    store: &SceneStore,
    handle: energon_core::Handle,
    config: FloaterCleanupConfig,
) -> Result<energon_domain::FloaterPreview, FloaterError> {
    let root = store.snapshot();
    let Object::Gaussians(gs) = root.state().objects().get(handle).unwrap() else {
        panic!()
    };
    let mut index = SelectionIndex::at(&root, handle, Domain::Gaussian).unwrap();
    let protected = index.explicit([28]).unwrap();
    preview_floating_cleanup_at(&mut index, gs, Some(&protected), root.state().rev(), config)
}

#[test]
fn preview_is_read_only_deterministic_and_protects_rows() {
    let (store, handle, _) = fixture();
    let before = store.snapshot();
    let config = FloaterCleanupConfig::default();
    let a = preview(&store, handle, config).unwrap();
    let b = preview(&store, handle, config).unwrap();
    assert_eq!(
        a.members().collect::<Vec<_>>(),
        b.members().collect::<Vec<_>>()
    );
    assert_eq!(a.members().collect::<Vec<_>>(), [27]);
    assert_eq!(a.statistics().protected_rows, 1);
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!(store.snapshot().state().rev(), 1);
}

#[test]
fn over_limit_rejects_before_any_write() {
    let (store, handle, _) = fixture();
    let before = store.snapshot();
    let error = preview(
        &store,
        handle,
        FloaterCleanupConfig {
            max_delete_ratio: 0.0,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(error, FloaterError::DeleteLimitExceeded { .. }));
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
}

#[test]
fn strict_preview_rejects_protected_nan_before_deleting_normal_candidate() {
    let (store, handle, _) = fixture_with_protected_nan(true);
    let before = store.snapshot();
    let before_rev = before.state().rev();
    let before_object_rev = before.state().metadata(handle).unwrap().rev;
    let error = preview(&store, handle, FloaterCleanupConfig::default()).unwrap_err();
    assert_eq!(error, FloaterError::InvalidValue);
    let after = store.snapshot();
    assert!(std::sync::Arc::ptr_eq(&before, &after));
    assert_eq!(after.state().rev(), before_rev);
    assert_eq!(
        after.state().metadata(handle).unwrap().rev,
        before_object_rev
    );
    assert_eq!(after.state().active_count(handle).unwrap(), Some(29));
    assert_eq!(after.tx_id(), before.tx_id());
}

#[test]
fn commit_deletes_exact_ids_and_undo_redo_restores_them() {
    let (store, handle, _) = fixture();
    let preview = preview(&store, handle, FloaterCleanupConfig::default()).unwrap();
    let committed = commit_floating_cleanup(&store, handle, &preview).unwrap();
    assert_eq!(committed.deleted, [27]);
    let after = store.snapshot();
    assert_eq!(after.state().active_count(handle).unwrap(), Some(28));
    let head = after.tx_id();
    store.undo(head).unwrap();
    assert_eq!(
        store.snapshot().state().active_count(handle).unwrap(),
        Some(29)
    );
    let undo_head = store.snapshot().tx_id();
    store.redo(undo_head).unwrap();
    assert_eq!(
        store.snapshot().state().active_count(handle).unwrap(),
        Some(28)
    );
}

#[test]
fn stale_preview_is_rejected_without_deleting_any_row() {
    let (store, handle, _) = fixture();
    let preview = preview(&store, handle, FloaterCleanupConfig::default()).unwrap();
    let root = store.snapshot();
    let rev = root.state().metadata(handle).unwrap().rev;
    let mut tx = store
        .begin(
            Options {
                if_rev: None,
                reserve_bytes: 0,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(handle, rev), Step::Action],
        )
        .unwrap();
    tx.step(|_| Ok(())).unwrap();
    tx.step(|e| e.write(Field::OpacityLogit, 0, 2.0)).unwrap();
    tx.commit().unwrap();
    let before = store.snapshot();
    let error = commit_floating_cleanup(&store, handle, &preview).unwrap_err();
    assert!(matches!(error, FloaterError::Selection(_)));
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!(
        store.snapshot().state().active_count(handle).unwrap(),
        Some(29)
    );
}

#[test]
fn scene_revision_change_is_rejected_without_deleting_any_row() {
    let (store, handle, peer) = fixture();
    let preview = preview(&store, handle, FloaterCleanupConfig::default()).unwrap();
    let root = store.snapshot();
    let peer_rev = root.state().metadata(peer).unwrap().rev;
    let mut tx = store
        .begin(
            Options {
                if_rev: None,
                reserve_bytes: 0,
                budget_bytes: PAGE_BYTES,
            },
            &[Step::On(peer, peer_rev), Step::Action],
        )
        .unwrap();
    tx.step(|_| Ok(())).unwrap();
    tx.step(|editor| editor.write(Field::OpacityLogit, 0, 2.0))
        .unwrap();
    tx.commit().unwrap();

    let before = store.snapshot();
    let error = commit_floating_cleanup(&store, handle, &preview).unwrap_err();
    assert!(matches!(
        error,
        FloaterError::Transaction(energon_core::transaction::Failure {
            fault: energon_core::transaction::Fault::StaleRev,
            ..
        })
    ));
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!(
        store.snapshot().state().active_count(handle).unwrap(),
        Some(29)
    );
}
