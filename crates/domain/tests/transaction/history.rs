use super::*;
use energon_core::transaction::{
    Direction::*,
    HistoryError::{self, *},
    HistoryReceipt, TxId,
};
use std::{sync::Barrier, thread};

const ZERO: Options = Options {
    reserve_bytes: 0,
    budget_bytes: 0,
    if_rev: None,
};

fn aborted_history(error: HistoryError) -> Failure {
    Failure {
        fault: Fault::History(error),
        step: 1,
        object: None,
        disposition: Aborted,
    }
}

fn rename(store: &SceneStore, id: Handle, name: &str) -> TxId {
    let rev = store.snapshot().state().metadata(id).unwrap().rev;
    let mut tx = store.begin(ZERO, &[On(id, rev)]).unwrap();
    tx.step(|e| {
        e.rename(name);
        Ok(())
    })
    .unwrap();
    tx.commit_with_id().unwrap().1.unwrap()
}

fn move_x(store: &SceneStore, id: Handle, x: f32) -> TxId {
    let rev = store.snapshot().state().metadata(id).unwrap().rev;
    let mut tx = store.begin(ONE, &[On(id, rev)]).unwrap();
    tx.step(|e| e.write(X, 0, x)).unwrap();
    tx.commit_with_id().unwrap().1.unwrap()
}

// Warm the sequence on m2 so the real ninth edit has PV5's exact scene,
// m1 and g1 revisions, transaction ID and vertex values.
fn pv5() -> (SceneStore, Handle, TxId) {
    let (scene, m, _) = objects(2);
    let other = scene.resolve("m2").unwrap();
    let store = SceneStore::new(scene, 0, 39 * PAGE_BYTES, |id| Metadata {
        name: id.into(),
        rev: if id == "g1" { 7 } else { 3 },
    })
    .unwrap();
    for i in 1..9 {
        assert_eq!(
            rename(&store, other, &format!("name{i}")).to_string(),
            format!("t{i}")
        );
    }
    let head = move_x(&store, m, 1.);
    check_pv5(&store, 9, 4, 1.);
    (store, m, head)
}

fn check_pv5(store: &SceneStore, rev: u64, mesh_rev: u64, x: f32) {
    let root = store.snapshot();
    let s = root.state();
    assert_eq!(root.tx_id().unwrap().to_string(), format!("t{rev}"));
    assert_eq!(s.rev(), rev);
    assert_eq!(
        s.metadata(s.objects().resolve("m1").unwrap()).unwrap().rev,
        mesh_rev
    );
    assert_eq!(
        s.metadata(s.objects().resolve("g1").unwrap()).unwrap().rev,
        7
    );
    assert_eq!(
        mesh(s).position(0).unwrap().map(f32::to_bits),
        [x.to_bits(), 0, 0]
    );
}

fn undo_ninth(store: &SceneStore, m: Handle, head: TxId) -> HistoryReceipt {
    let receipt = store.tx("k1", Undo, Some(head)).unwrap();
    check_pv5(store, 10, 5, 0.);
    assert_eq!(receipt.tx_id.to_string(), "t10");
    assert_eq!(receipt.rev, 10);
    assert_eq!(receipt.edit, head);
    assert_eq!(receipt.revisions, HashMap::from([(m, 5)]));
    receipt
}

#[test]
fn pv5_undo() {
    let (store, m, head) = pv5();
    let old = store.snapshot();
    undo_ninth(&store, m, head);
    assert_eq!(mesh(old.state()).position(0).unwrap()[0], 1.);
    assert_eq!((old.undo_len(), old.redo_len()), (9, 0));
    let now = store.snapshot();
    assert_eq!((now.undo_len(), now.redo_len()), (8, 1));
}

#[test]
fn pv5_undo_retry() {
    let (store, m, head) = pv5();
    let receipt = undo_ninth(&store, m, head);
    let now = store.snapshot();
    assert_eq!(store.tx("k1", Undo, Some(head)), Ok(receipt.clone()));
    assert_eq!(
        store.tx("k1", Redo, Some(head)),
        Err(aborted_history(KeyConflict))
    );
    assert_eq!(
        store.tx("k1", Undo, now.tx_id()),
        Err(aborted_history(KeyConflict))
    );
    assert!(Arc::ptr_eq(&now, &store.snapshot()));
    check_pv5(&store, 10, 5, 0.);
    store.redo(now.tx_id()).unwrap();
    assert_eq!(store.tx("k1", Undo, Some(head)), Ok(receipt));
    check_pv5(&store, 11, 6, 1.);
}

#[test]
fn pv5_redo() {
    let (store, m, head) = pv5();
    let receipt = undo_ninth(&store, m, head);
    let redo = store.tx("k2", Redo, Some(receipt.tx_id)).unwrap();
    assert_eq!(redo.edit, head);
    assert_eq!(redo.tx_id.to_string(), "t11");
    assert_eq!(redo.revisions, HashMap::from([(m, 6)]));
    check_pv5(&store, 11, 6, 1.);
}

#[test]
fn pv5_foreign() {
    let (store, m, head) = pv5();
    thread::scope(|scope| {
        scope.spawn(|| move_x(&store, m, 2.));
    });
    let external = store.snapshot();
    assert_eq!(
        store.tx("k1", Undo, Some(head)),
        Err(aborted_history(HeadConflict))
    );
    assert_eq!(HeadConflict.code(), "tx_head_conflict");
    assert_eq!(HeadConflict.protocol_code(), "history_conflict");
    assert!(Arc::ptr_eq(&external, &store.snapshot()));
    check_pv5(&store, 10, 5, 2.);
    let (other, _, other_head) = pv5();
    assert_eq!(head.to_string(), other_head.to_string());
    assert_eq!(other.undo(Some(head)), Err(aborted_history(HeadConflict)));
}

#[test]
fn pv5_old_head() {
    let (store, m, head) = pv5();
    undo_ninth(&store, m, head);
    let now = store.snapshot();
    assert_eq!(
        store.tx("k2", Undo, Some(head)),
        Err(aborted_history(HeadConflict))
    );
    assert_eq!(store.redo(Some(head)), Err(aborted_history(HeadConflict)));
    assert!(Arc::ptr_eq(&now, &store.snapshot()));
    check_pv5(&store, 10, 5, 0.);
}

#[test]
fn same_head_has_one_winner_under_contention() {
    let (store, _, head) = pv5();
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        let run = || {
            barrier.wait();
            store.undo(Some(head))
        };
        let other = scope.spawn(run);
        let results = [run(), other.join().unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(results.contains(&Err(aborted_history(HeadConflict))));
    });
    check_pv5(&store, 10, 5, 0.);
}

#[test]
fn empty_stacks_and_exhausted_revisions_are_atomic() {
    for (scene_rev, object_rev) in [(0, 0), (u64::MAX - 1, 0), (0, u64::MAX - 1)] {
        let (scene, m, _) = objects(2);
        let store = SceneStore::new(scene, scene_rev, 37 * PAGE_BYTES, |id| Metadata {
            name: id.into(),
            rev: object_rev,
        })
        .unwrap();
        let initial = store.snapshot();
        assert_eq!(store.undo(None), Err(aborted_history(EmptyUndo)));
        assert_eq!(store.redo(None), Err(aborted_history(EmptyRedo)));
        assert!(Arc::ptr_eq(&initial, &store.snapshot()));
        let head = rename(&store, m, "changed");
        let current = store.snapshot();
        assert_eq!(head.to_string(), format!("t{}", scene_rev + 1));
        assert_eq!(store.undo(None), Err(aborted_history(HeadConflict)));
        assert_eq!(store.redo(Some(head)), Err(aborted_history(EmptyRedo)));
        assert!(Arc::ptr_eq(&current, &store.snapshot()));
        if scene_rev == 0 && object_rev == 0 {
            let undo = store.undo(Some(head)).unwrap();
            assert_eq!(
                store.undo(Some(undo.tx_id)),
                Err(aborted_history(EmptyUndo))
            );
            assert_eq!(store.undo(Some(head)), Err(aborted_history(HeadConflict)));
            assert_eq!(
                store.redo(Some(undo.tx_id)).unwrap().tx_id.to_string(),
                "t3"
            );
        } else {
            assert_eq!(
                store.undo(Some(head)),
                Err(Failure {
                    fault: Fault::Storage(StorageError::IdExhausted),
                    step: 1,
                    disposition: Aborted,
                    object: (object_rev != 0).then_some(m),
                })
            );
            assert!(Arc::ptr_eq(&current, &store.snapshot()));
        }
        assert_eq!(store.usage(), (37 * PAGE_BYTES, 0));
    }
}

#[test]
fn mesh_and_splats_restore_exact_tables_and_invalidate_only_changed_caches() {
    let (store, m, g) = fixture(4 * PAGE_BYTES);
    let start = store.snapshot();
    let other = start.state().objects().resolve("m2").unwrap();
    for (id, n) in [(m, 3), (g, 2), (other, 3)] {
        assert_eq!(start.state().active_count(id).unwrap(), Some(n));
    }
    let mut stale = store.begin(ZERO, &[On(m, 4)]).unwrap();
    stale
        .step(|e| {
            e.rename("obsolete");
            Ok(())
        })
        .unwrap();
    let mut tx = store
        .begin(
            Options {
                budget_bytes: 3 * PAGE_BYTES,
                ..ONE
            },
            &[On(m, 4), On(g, 7), On(m, 4)],
        )
        .unwrap();
    tx.step(|e| {
        e.rename("edited");
        e.write(X, 0, f32::from_bits(1))
    })
    .unwrap();
    tx.step(|e| {
        e.write(Y, 0, -1.25)?;
        e.delete_splat(1)?;
        Ok(())
    })
    .unwrap();
    tx.step(|e| e.write(X, 1, 2.)).unwrap();
    let both = tx.commit_with_id().unwrap().1.unwrap();
    let middle = store.snapshot();
    assert_eq!(middle.state().cached_active_count(m), None);
    assert_eq!(middle.state().cached_active_count(g), None);
    assert_eq!(middle.state().active_count(m).unwrap(), Some(3));
    assert_eq!(middle.state().active_count(g).unwrap(), Some(1));
    let mut tx = store.begin(ONE, &[On(g, 8)]).unwrap();
    tx.step(|e| {
        e.rename("cloud");
        e.write(OpacityLogit, 0, 0.125)
    })
    .unwrap();
    let single = tx.commit_with_id().unwrap().1.unwrap();
    let end = store.snapshot();
    assert_eq!(end.state().cached_active_count(m), Some(3));
    assert_eq!(end.state().cached_active_count(g), None);
    assert_eq!(end.state().active_count(g).unwrap(), Some(1));
    let mut head = single;
    for (i, (direction, edit, target, mr, gr, count)) in [
        (Undo, single, &middle, 5, 10, 1),
        (Undo, both, &start, 6, 11, 2),
        (Redo, both, &middle, 7, 12, 1),
        (Redo, single, &end, 7, 13, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let receipt = match direction {
            Undo => store.undo(Some(head)),
            Redo => store.redo(Some(head)),
        }
        .unwrap();
        head = receipt.tx_id;
        assert_eq!(receipt.edit, edit);
        assert_eq!(head.to_string(), format!("t{}", 12 + i));
        let now = store.snapshot();
        let s = now.state();
        let old = target.state();
        assert_eq!(now.tx_id(), Some(head));
        assert_eq!(s.rev(), 12 + i as u64);
        assert_eq!(s.metadata(m).unwrap().rev, mr);
        assert_eq!(s.metadata(g).unwrap().rev, gr);
        assert_eq!(s.metadata(other).unwrap().rev, 3);
        for id in [m, g, other] {
            assert_eq!(s.metadata(id).unwrap().name, old.metadata(id).unwrap().name);
        }
        // Stronger than comparing decoded floats: all columns, including
        // masks, UVs, SH and untouched payload bits are the same allocations.
        assert!(std::ptr::eq(s.objects(), old.objects()));
        assert!(
            mesh(s).columns().positions[0]
                .page_ids()
                .eq(mesh(old).columns().positions[0].page_ids())
        );
        assert!(
            splats(s)
                .active()
                .words()
                .page_ids()
                .eq(splats(old).active().words().page_ids())
        );
        assert_eq!(s.cached_active_count(other), Some(3));
        assert_eq!(s.cached_active_count(g), None);
        assert_eq!(s.cached_active_count(m), (edit == single).then_some(3));
        assert_eq!(s.active_count(g).unwrap(), Some(count));
        assert_eq!(s.active_count(m).unwrap(), Some(3));
        assert_eq!(store.usage(), (41 * PAGE_BYTES, 0));
        if i == 1 {
            assert_eq!(
                store.begin(ZERO, &[On(m, 4)]).err().unwrap().fault,
                Fault::StaleRev
            );
        }
    }
    assert_eq!(stale.commit().unwrap_err().fault, Fault::StaleRev);
    assert_eq!(start.state().rev(), 9);
    assert_eq!(start.state().metadata(m).unwrap().rev, 4);
    assert_eq!(start.state().cached_active_count(g), Some(2));
    assert_eq!(mesh(start.state()).position(0).unwrap()[0].to_bits(), 0);
    assert_eq!(mesh(middle.state()).position(0).unwrap()[0].to_bits(), 1);
    assert_eq!(splats(middle.state()).center(0).unwrap()[1], -1.25);
    assert_eq!(
        splats(end.state()).columns().opacity_logits.get(0),
        Ok(0.125)
    );
}

#[test]
fn only_net_edits_fork_and_old_readers_keep_individual_pages_charged() {
    let (store, m, g) = fixture(3 * PAGE_BYTES);
    let first = move_x(&store, m, 1.);
    let pinned = store.snapshot();
    let second = move_x(&store, m, 2.);
    let branch = store.snapshot();
    let column = mesh(branch.state()).columns().positions[0].clone();
    let mut reader = store.begin(ZERO, &[On(g, 7)]).unwrap();
    reader.step(|_| Ok(())).unwrap();
    let undo = store.tx("undo2", Undo, Some(second)).unwrap();
    assert_eq!(
        store.tx("undo1", Undo, Some(undo.tx_id)).unwrap().edit,
        first
    );
    let fork = store.snapshot();
    assert_eq!(fork.redo_len(), 2);
    let rev = fork.state().metadata(m).unwrap().rev;
    let mut failed = store.begin(ONE, &[On(m, rev)]).unwrap();
    failed.step(|e| e.write(X, 0, 3.)).unwrap();
    assert_eq!(failed.cancel().disposition, RolledBack);
    drop(failed);
    let mut reverted = store.begin(ONE, &[On(m, rev)]).unwrap();
    reverted
        .step(|e| {
            e.write(X, 0, 3.)?;
            e.write(X, 0, 0.)
        })
        .unwrap();
    assert_eq!(
        reverted.commit_with_id(),
        Ok((Outcome::Unchanged(UnchangedReason::Reverted), None))
    );
    assert!(Arc::ptr_eq(&fork, &store.snapshot()));
    assert_eq!(store.usage(), (39 * PAGE_BYTES, 0));
    let new = move_x(&store, m, 3.);
    assert_eq!(new.to_string(), "t14");
    let now = store.snapshot();
    assert_eq!((now.undo_len(), now.redo_len()), (2, 0));
    assert_eq!(now.history().len(), 2);
    assert!(std::ptr::eq(now.history()[1].as_ref(), fork.state()));
    assert_eq!(store.redo(Some(new)), Err(aborted_history(EmptyRedo)));
    assert_eq!(store.tx("undo2", Undo, Some(second)), Ok(undo));
    assert_eq!(store.usage(), (40 * PAGE_BYTES, 0));
    assert_eq!(
        store.begin(ONE, &[On(g, 7)]).err().unwrap().fault,
        Fault::ResourceLimit
    );
    assert_eq!(mesh(branch.state()).position(0).unwrap()[0], 2.);
    drop(branch);
    drop(pinned);
    // The old open batch pins the entire discarded prefix.
    assert_eq!(store.usage(), (40 * PAGE_BYTES, 0));
    drop(reader);
    assert_eq!(store.usage(), (39 * PAGE_BYTES, 0));
    assert_eq!(column.get(0), Ok(2.));
    let copy = column.clone();
    drop(column);
    assert_eq!(store.usage(), (39 * PAGE_BYTES, 0));
    drop(copy);
    assert_eq!(store.usage(), (38 * PAGE_BYTES, 0));
    assert_eq!(fork.redo_len(), 2);
    assert_eq!(mesh(fork.state()).position(0).unwrap()[0], 0.);
    assert_eq!(mesh(now.state()).position(0).unwrap()[0], 3.);
    let next = store
        .begin(
            Options {
                reserve_bytes: 2 * PAGE_BYTES,
                ..TWO
            },
            &[On(g, 7)],
        )
        .unwrap();
    assert_eq!(store.usage(), (38 * PAGE_BYTES, 2 * PAGE_BYTES));
    drop(next);
}

#[test]
fn full_budget_never_spends_a_future_refund_and_metadata_fork_releases_masks() {
    let (store, m, g) = fixture(2 * PAGE_BYTES);
    let mut tx = store.begin(TWO, &[On(m, 4), On(g, 7)]).unwrap();
    tx.step(|e| e.write(X, 0, 5.)).unwrap();
    tx.step(|e| e.delete_splat(1)).unwrap();
    let id = tx.commit_with_id().unwrap().1;
    let undo = store.undo(id).unwrap();
    let before = store.snapshot();
    assert_eq!(
        store.begin(ONE, &[On(m, 6)]).err().unwrap().fault,
        Fault::ResourceLimit
    );
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    let redo = store.redo(Some(undo.tx_id)).unwrap();
    store.undo(Some(redo.tx_id)).unwrap();
    rename(&store, m, "new branch");
    assert_eq!(store.usage(), (37 * PAGE_BYTES, 0));
    assert_eq!(store.snapshot().redo_len(), 0);
    assert_eq!(store.snapshot().state().active_count(g).unwrap(), Some(2));
}

#[test]
fn thousand_edits_walk_both_directions_at_the_page_limit() {
    const N: usize = 1000;
    let (store, m, _) = fixture(N * PAGE_BYTES);
    for n in 1..=N {
        move_x(&store, m, n as f32);
    }
    let used = ((37 + N) * PAGE_BYTES, 0);
    for step in 1..=2 * N {
        let head = store.snapshot().tx_id();
        if step <= N {
            store.undo(head).unwrap();
        } else {
            store.redo(head).unwrap();
        }
        let now = store.snapshot();
        let x = step.abs_diff(N);
        assert_eq!(
            mesh(now.state()).position(0).unwrap()[0].to_bits(),
            (x as f32).to_bits()
        );
        assert_eq!(now.undo_len(), 1 + x);
        assert_eq!(now.redo_len(), N - x);
        assert_eq!(now.state().metadata(m).unwrap().rev, (4 + N + step) as u64);
        assert_eq!(now.state().rev(), (9 + N + step) as u64);
        assert_eq!(store.usage(), used);
    }
    for _ in 0..N {
        store.undo(store.snapshot().tx_id()).unwrap();
    }
    rename(&store, m, "fork");
    assert_eq!(store.usage(), (37 * PAGE_BYTES, 0));
}

#[test]
fn redo_overflow_keeps_the_whole_cross_asset_cursor_and_cache() {
    let (scene, m, g) = objects(2);
    let store = SceneStore::new(scene, 0, 39 * PAGE_BYTES, |id| Metadata {
        name: id.into(),
        rev: if id == "g1" { u64::MAX - 2 } else { 0 },
    })
    .unwrap();
    let mut tx = store.begin(TWO, &[On(m, 0), On(g, u64::MAX - 2)]).unwrap();
    tx.step(|e| e.write(X, 0, 1.)).unwrap();
    tx.step(|e| e.delete_splat(1)).unwrap();
    let head = tx.commit_with_id().unwrap().1;
    store.undo(head).unwrap();
    let before = store.snapshot();
    assert_eq!(before.state().active_count(g).unwrap(), Some(2));
    assert_eq!(
        store.redo(before.tx_id()),
        Err(Failure {
            fault: Fault::Storage(StorageError::IdExhausted),
            step: 1,
            object: Some(g),
            disposition: Aborted,
        })
    );
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!(before.state().cached_active_count(g), Some(2));
    assert_eq!(before.state().metadata(m).unwrap().rev, 2);
    assert_eq!(before.redo_len(), 1);
    assert_eq!(store.usage(), (39 * PAGE_BYTES, 0));
}
