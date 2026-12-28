use energon_core::{
    ActiveRows, Axis, Column, Handle, PAGE_BYTES, PageId,
    idempotency::{CanonicalPlan, Interrupt, RequestBatch, Status},
    transaction::{
        Asset, Disposition::*, Failure, Fault, Metadata, Options, PagePatch, Step::*, Store,
        UnchangedReason,
    },
};
use energon_domain::{
    Field, GaussianColumns, Gaussians, Mesh, MeshColumns, Object, Scene, SceneStore,
};
use std::{
    collections::{HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Barrier, mpsc},
    thread,
    time::Duration,
};

const X: Field = Field::Position(Axis::X);
const WAIT: Duration = Duration::from_secs(5);
const ONE: Options = Options {
    if_rev: Some(9),
    reserve_bytes: PAGE_BYTES,
    budget_bytes: PAGE_BYTES,
};

fn mesh() -> Mesh {
    Mesh::new(MeshColumns {
        positions: std::array::from_fn(|_| Column::filled(1, 0.)),
        ..MeshColumns::default()
    })
    .unwrap()
}

fn fixture() -> (SceneStore, Handle) {
    let mut scene = Scene::default();
    let id = scene.insert(Object::Mesh(mesh())).unwrap();
    let store = SceneStore::new(scene, 9, 6 * PAGE_BYTES, |name| Metadata {
        name: name.into(),
        rev: 4,
    })
    .unwrap();
    assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));
    (store, id)
}

fn plan(id: Handle) -> CanonicalPlan {
    CanonicalPlan {
        tool: "eval".into(),
        parameters: br#"[["on","m1",4],["move_x","1m"]]"#.to_vec(),
        steps: vec![On(id, 4), Action],
        options: ONE,
    }
}

fn stage<'a>(
    store: &'a SceneStore,
    key: &str,
    plan: CanonicalPlan,
) -> RequestBatch<'a, Mesh, Gaussians> {
    store
        .begin_request("u1", key, plan)
        .unwrap()
        .step(|_| Ok(()))
        .unwrap()
        .step(|editor| {
            let x = editor.read(X, 0)?;
            editor.write(X, 0, x + 1.)
        })
        .unwrap()
}

fn replay(store: &SceneStore, key: &str, plan: &CanonicalPlan, expected: &Status) {
    let root = store.snapshot();
    let usage = store.usage();
    assert_eq!(store.receipt("u1", key).as_ref(), Some(expected));
    assert_eq!(
        store.begin_request("u1", key, plan.clone()).err().as_ref(),
        Some(expected)
    );
    assert!(Arc::ptr_eq(&root, &store.snapshot()));
    assert_eq!(store.usage(), usage);
}

fn conflict(result: Status) {
    assert_eq!(result.error(), Some(("key_conflict", 1)));
    assert_eq!(result.scene(), Some("aborted"));
    assert_eq!(result.changed(), Some(0));
    assert!(result.committed().is_none());
}

#[test]
fn pv2_boundary_retry_and_changed_threshold_do_not_delete_twice() {
    let mut scene = Scene::default();
    let zeros = Column::filled(1_000_000, 0.);
    let splats = Gaussians::new(
        0,
        GaussianColumns {
            centers: std::array::from_fn(|_| zeros.clone()),
            log_scales: std::array::from_fn(|_| zeros.clone()),
            rotations_wxyz: [
                Column::filled(1_000_000, 1.),
                zeros.clone(),
                zeros.clone(),
                zeros.clone(),
            ],
            sh_dc: std::array::from_fn(|_| zeros.clone()),
            opacity_logits: zeros,
            sh_rest: vec![],
        },
    )
    .unwrap();
    let total = splats.active().iter().unwrap().count();
    let selection = 950_000..1_000_000;
    let g = scene.insert(Object::Gaussians(splats)).unwrap();
    let store = SceneStore::new(scene, 9, usize::MAX, |name| Metadata {
        name: name.into(),
        rev: 7,
    })
    .unwrap();
    let initial = store.usage().0;
    let plan = CanonicalPlan {
        tool: "eval".into(),
        parameters: br#"[["on","g1",7],["use","s1"],["assert","fraction","<=",0.05],["delete"]]"#
            .to_vec(),
        steps: vec![On(g, 7), Action, Action, Action],
        options: ONE,
    };
    let mut removed = 0;
    let receipt = store
        .begin_request("u1", "k1", plan.clone())
        .unwrap()
        .step(|_| Ok(()))
        .unwrap()
        .step(|e| {
            assert!(e.active(950_000)?);
            Ok(())
        })
        .unwrap()
        .step(|_| {
            assert!(selection.len() * 100 <= total * 5);
            Ok(())
        })
        .unwrap()
        .step(|e| {
            for row in selection {
                removed += u64::from(e.delete_splat(row)?);
            }
            Ok(())
        })
        .unwrap()
        .commit(removed);
    assert_eq!(removed, 50_000);
    assert_eq!(receipt.changed(), Some(50_000));
    assert_eq!(receipt.committed().unwrap().tx(), "t10");
    assert_eq!(
        receipt.committed().unwrap().revisions,
        HashMap::from([(g, 8)])
    );
    replay(&store, "k1", &plan, &receipt);
    let mut different = plan.clone();
    different.parameters =
        br#"[["on","g1",7],["use","s1"],["assert","fraction","<=",0.01],["delete"]]"#.to_vec();
    conflict(store.begin_request("u1", "k1", different).err().unwrap());
    replay(&store, "k1", &plan, &receipt);
    let root = store.snapshot();
    let Object::Gaussians(gs) = root.state().objects().get(g).unwrap() else {
        panic!()
    };
    assert_eq!(gs.active().iter().unwrap().count(), 950_000);
    assert_eq!(root.state().rev(), 10);
    assert_eq!(root.state().metadata(g).unwrap().rev, 8);
    assert_eq!(root.history().len(), 1);
    assert_eq!(store.usage(), (initial + PAGE_BYTES, 0));
}

#[test]
fn simultaneous_claims_have_one_executor_and_reentrant_pending() {
    let (store, id) = fixture();
    let plan = plan(id);
    let start = Barrier::new(8);
    let (ready, observe) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let resume = std::sync::Mutex::new(resume);
    let worker = || {
        start.wait();
        match store.begin_request("u1", "k", plan.clone()) {
            Ok(batch) => {
                assert_eq!(batch.plan(), &plan);
                batch
                    .step(|_| Ok(()))
                    .unwrap()
                    .step(|e| {
                        e.write(X, 0, 1.)?;
                        replay(&store, "k", &plan, &Status::InFlight);
                        ready.send(true).unwrap();
                        resume.lock().unwrap().recv_timeout(WAIT).unwrap();
                        Ok(())
                    })
                    .unwrap()
                    .commit(1)
            }
            Err(pending) => {
                assert_eq!(pending, Status::InFlight);
                ready.send(false).unwrap();
                pending
            }
        }
    };
    thread::scope(|s| {
        let workers: Vec<_> = (0..8).map(|_| s.spawn(worker)).collect();
        let executors = (0..8)
            .filter(|_| observe.recv_timeout(WAIT).unwrap())
            .count();
        assert_eq!(executors, 1);
        assert_eq!(store.usage(), (4 * PAGE_BYTES, PAGE_BYTES));
        assert_eq!(store.snapshot().history().len(), 0);
        for i in 0..7 {
            let mut other = plan.clone();
            match i {
                0 => other.tool = "tx".into(),
                1 => other.parameters.push(0),
                2 => other.options.if_rev = None,
                3 => other.options.reserve_bytes = 0,
                4 => other.options.budget_bytes += 1,
                5 => other.steps[0] = On(id, 5),
                _ => other.steps[1] = Irreversible,
            }
            conflict(store.begin_request("u1", "k", other).err().unwrap());
        }
        replay(&store, "k", &plan, &Status::InFlight);
        release.send(()).unwrap();
        let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(
            results.iter().filter(|r| r.committed().is_some()).count(),
            1
        );
    });
    let root = store.snapshot();
    assert_eq!(root.state().rev(), 10);
    assert_eq!(root.state().metadata(id).unwrap().rev, 5);
    assert_eq!(root.history().len(), 1);
    let Object::Mesh(m) = root.state().objects().get(id).unwrap() else {
        panic!()
    };
    assert_eq!(m.position(0), Ok([1., 0., 0.]));
    assert_eq!(store.usage(), (5 * PAGE_BYTES, 0));
}

#[test]
fn lost_response_late_cancel_and_timeout_keep_original_commit_across_sessions_and_revisions() {
    let (store, id) = fixture();
    let first = plan(id);
    assert_eq!(store.receipt("u1", "k"), None);
    assert_eq!(store.interrupt("u1", "k", Interrupt::Timeout), None);
    let (ready, observe) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let batch = stage(&store, "k", first.clone());
    let original = thread::scope(|s| {
        let worker = s.spawn(move || {
            let _undelivered = batch.commit(1);
            ready.send(()).unwrap();
            resume.recv_timeout(WAIT).unwrap();
            panic!("reply channel closed");
        });
        observe.recv_timeout(WAIT).unwrap();
        let original = store.receipt("u1", "k").unwrap();
        assert_eq!(
            store.interrupt("u1", "k", Interrupt::Cancel),
            Some(original.clone())
        );
        replay(&store, "k", &first, &original);
        release.send(()).unwrap();
        assert!(worker.join().is_err());
        original
    });
    let Status::Committed(commit) = &original else {
        panic!()
    };
    assert_eq!(commit.tx(), "t10");
    assert_eq!(commit.revisions, HashMap::from([(id, 5)]));
    assert_eq!(store.receipt("u2", "k"), None);
    let second = CanonicalPlan {
        parameters: br#"[["on","m1",5],["move_x","2m"]]"#.to_vec(),
        steps: vec![On(id, 5), Action],
        options: Options {
            if_rev: Some(10),
            ..ONE
        },
        ..first.clone()
    };
    let later = store
        .begin_request("u2", "k", second.clone())
        .unwrap()
        .step(|_| Ok(()))
        .unwrap()
        .step(|e| e.write(X, 0, 3.))
        .unwrap()
        .commit(1);
    assert_eq!(later.committed().unwrap().tx(), "t11");
    assert_eq!(
        later.committed().unwrap().revisions,
        HashMap::from([(id, 6)])
    );
    replay(&store, "k", &first, &original);
    let recovered = store.interrupt("u1", "k", Interrupt::Timeout).unwrap();
    let Status::TimedOutAfterCommit(c) = &recovered else {
        panic!()
    };
    assert!(Arc::ptr_eq(c, commit));
    assert_eq!(recovered.scene(), Some("committed"));
    assert_eq!(recovered.changed(), Some(1));
    for signal in [Interrupt::Timeout, Interrupt::Cancel] {
        assert_eq!(store.interrupt("u1", "k", signal), Some(recovered.clone()));
    }
    replay(&store, "k", &first, &recovered);
    conflict(
        store
            .begin_request("u1", "k", second.clone())
            .err()
            .unwrap(),
    );
    assert_eq!(store.begin_request("u2", "k", second).err(), Some(later));
    assert_eq!(store.snapshot().state().rev(), 11);
    assert_eq!(store.snapshot().history().len(), 2);
    assert_eq!(store.usage(), (6 * PAGE_BYTES, 0));
}

#[test]
fn drop_cancel_timeout_and_panics_are_terminal_only_after_cleanup() {
    let (store, id) = fixture();
    let before = store.snapshot();
    let plan = plan(id);
    for key in ["drop", "cancel", "timeout", "signal", "panic", "unwind"] {
        let expected = Failure {
            fault: Fault::Cancelled,
            step: 2,
            object: Some(id),
            disposition: RolledBack,
        };
        if key == "panic" {
            let panic = catch_unwind(AssertUnwindSafe(|| {
                let _ = store
                    .begin_request("u1", key, plan.clone())
                    .unwrap()
                    .step(|_| Ok(()))
                    .unwrap()
                    .step(|e| {
                        e.write(X, 0, 1.)?;
                        panic!("in step");
                    });
            }));
            assert!(panic.is_err());
        } else {
            let batch = stage(&store, key, plan.clone());
            assert_eq!(store.usage(), (4 * PAGE_BYTES, PAGE_BYTES));
            match key {
                "drop" => drop(batch),
                "cancel" => assert_eq!(batch.cancel(), expected),
                "unwind" => {
                    assert!(
                        catch_unwind(AssertUnwindSafe(move || {
                            let _batch = batch;
                            panic!("after step");
                        }))
                        .is_err()
                    );
                }
                _ => {
                    let signal = if key == "timeout" {
                        Interrupt::Timeout
                    } else {
                        Interrupt::Cancel
                    };
                    assert_eq!(store.interrupt("u1", key, signal), Some(Status::InFlight));
                    replay(&store, key, &plan, &Status::InFlight);
                    assert_eq!(batch.commit(1), Status::Rejected(expected));
                }
            }
        }
        let rejected = Status::Rejected(expected);
        replay(&store, key, &plan, &rejected);
        assert_eq!(
            store.interrupt("u1", key, Interrupt::Timeout),
            Some(rejected)
        );
        assert!(Arc::ptr_eq(&before, &store.snapshot()));
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));
    }
    let early = store.begin_request("u1", "early", plan.clone()).unwrap();
    store.interrupt("u1", "early", Interrupt::Timeout);
    let failed = early
        .step(|_| panic!("cancelled before callback"))
        .err()
        .unwrap();
    assert_eq!(failed.disposition, Aborted);
    replay(&store, "early", &plan, &Status::Rejected(failed));
    assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));
    assert_eq!(
        stage(&store, "new", plan).commit(1).scene(),
        Some("committed")
    );
}

#[test]
fn no_change_and_first_failures_survive_newer_scene_and_budget_changes() {
    let (store, id) = fixture();
    let before = store.snapshot();
    let good = plan(id);
    let mut cases = Vec::new();
    for (key, reason) in [
        ("noop", UnchangedReason::NoWrites),
        ("revert", UnchangedReason::Reverted),
    ] {
        let plan = CanonicalPlan {
            parameters: key.as_bytes().to_vec(),
            ..good.clone()
        };
        let status = store
            .begin_request("u1", key, plan.clone())
            .unwrap()
            .step(|_| Ok(()))
            .unwrap()
            .step(|e| {
                if key == "revert" {
                    e.write(X, 0, 1.)?;
                }
                e.write(X, 0, 0.)
            })
            .unwrap()
            .commit(0);
        assert_eq!(status, Status::Unchanged(reason));
        cases.push((key, plan, status));
    }
    let failure = store
        .begin_request("u1", "assert", good.clone())
        .unwrap()
        .step(|_| Ok(()))
        .unwrap()
        .step(|e| {
            e.write(X, 0, 1.)?;
            Err(Fault::AssertFailed)
        })
        .err()
        .unwrap();
    assert_eq!(
        failure,
        Failure {
            fault: Fault::AssertFailed,
            step: 2,
            object: Some(id),
            disposition: RolledBack
        }
    );
    cases.push(("assert", good.clone(), Status::Rejected(failure)));
    let partial = store
        .begin_request("u1", "partial", good.clone())
        .unwrap()
        .step(|_| Ok(()))
        .unwrap()
        .commit(0);
    assert_eq!(partial.error(), Some(("bad_args", 2)));
    cases.push(("partial", good.clone(), partial));
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));

    let stale = stage(&store, "stale", good.clone());
    let winner = stage(&store, "winner", good.clone());
    let denied = store
        .begin_request("u1", "full", good.clone())
        .err()
        .unwrap();
    assert_eq!(denied.error(), Some(("resource_limit", 1)));
    cases.push(("full", good.clone(), denied));
    assert_eq!(winner.commit(1).scene(), Some("committed"));
    let conflict = stale.commit(1);
    assert_eq!(conflict.scene(), Some("rolled_back"));
    assert_eq!(conflict.error(), Some(("stale_rev", 1)));
    cases.push(("stale", good.clone(), conflict));
    let preflight = store
        .begin_request("u1", "old", good.clone())
        .err()
        .unwrap();
    assert_eq!(preflight.scene(), Some("aborted"));
    assert_eq!(preflight.error(), Some(("stale_rev", 1)));
    cases.push(("old", good, preflight));
    for (key, plan, status) in cases {
        assert_eq!(status.changed(), Some(0));
        replay(&store, key, &plan, &status);
    }
    assert_eq!(store.usage(), (5 * PAGE_BYTES, 0));
    assert_eq!(store.snapshot().history().len(), 1);
}

// Pause after installation in the private clone while B2 holds the writer
// lock. Receipt operations must not need that lock, even at this point.
#[derive(Clone)]
struct ObservedMesh {
    mesh: Mesh,
    after_apply: Arc<dyn Fn() + Send + Sync>,
}

impl Asset for ObservedMesh {
    type Field = Field;
    fn collect_pages<'a>(&'a self, pages: &mut HashSet<PageId<'a>>) {
        self.mesh.collect_pages(pages);
    }
    fn active_rows(&self) -> &ActiveRows {
        self.mesh.active_rows()
    }
    fn column(&self, field: Field) -> Option<&Column<f32>> {
        self.mesh.column(field)
    }
    fn apply(&mut self, field: Field, patch: PagePatch<f32>) {
        self.mesh.apply(field, patch);
        (self.after_apply)();
    }
}

#[test]
fn cancellation_or_panic_during_private_apply_cannot_publish() {
    for action in [Some(Interrupt::Cancel), Some(Interrupt::Timeout), None] {
        let (ready, observe) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let resume = std::sync::Mutex::new(resume);
        let mut scene = energon_core::ObjectTable::<ObservedMesh, Gaussians>::default();
        let id = scene
            .insert(Object::Mesh(ObservedMesh {
                mesh: mesh(),
                after_apply: Arc::new(move || {
                    ready.send(()).unwrap();
                    resume.lock().unwrap().recv_timeout(WAIT).unwrap();
                    assert!(action.is_some(), "private asset failure");
                }),
            }))
            .unwrap();
        let store = Store::new(scene, 9, 5 * PAGE_BYTES, |name| Metadata {
            name: name.into(),
            rev: 4,
        })
        .unwrap();
        let old = store.snapshot();
        let plan = plan(id);
        let batch = store
            .begin_request("u1", "k", plan.clone())
            .unwrap()
            .step(|_| Ok(()))
            .unwrap()
            .step(|e| e.write(X, 0, 1.))
            .unwrap();
        let rejected = Status::Rejected(Failure {
            fault: Fault::Cancelled,
            step: 2,
            object: Some(id),
            disposition: RolledBack,
        });
        thread::scope(|s| {
            let worker = s.spawn(move || batch.commit(1));
            observe.recv_timeout(WAIT).unwrap();
            assert_eq!(store.receipt("u1", "k"), Some(Status::InFlight));
            assert_eq!(
                store.begin_request("u1", "k", plan.clone()).err(),
                Some(Status::InFlight)
            );
            let mut other = plan.clone();
            other.parameters.push(1);
            conflict(store.begin_request("u1", "k", other).err().unwrap());
            if let Some(signal) = action {
                assert_eq!(store.interrupt("u1", "k", signal), Some(Status::InFlight));
            }
            release.send(()).unwrap();
            if action.is_some() {
                assert_eq!(worker.join().unwrap(), rejected);
            } else {
                assert!(worker.join().is_err());
            }
        });
        assert_eq!(store.receipt("u1", "k"), Some(rejected.clone()));
        assert_eq!(
            store.begin_request("u1", "k", plan.clone()).err(),
            Some(rejected)
        );
        assert!(Arc::ptr_eq(&old, &store.snapshot()));
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));
        let next = store.begin_request("u1", "next", plan).unwrap();
        assert_eq!(store.usage(), (4 * PAGE_BYTES, PAGE_BYTES));
        drop(next);
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));
    }
}

#[test]
fn sessions_are_independent_and_expiry_never_reopens_a_key() {
    let (store, id) = fixture();
    let plan = plan(id);
    let a = stage(&store, "k", plan.clone());
    let b = store.begin_request("u2", "k", plan.clone()).unwrap();
    assert_eq!(store.usage(), (4 * PAGE_BYTES, 2 * PAGE_BYTES));
    assert!(!store.expire_session("u1"));
    assert!(!store.expire_session("u2"));
    let cancelled = b
        .step(|e| {
            e.rename("temporary");
            assert_eq!(
                store.interrupt("u2", "k", Interrupt::Cancel),
                Some(Status::InFlight)
            );
            Ok(())
        })
        .err()
        .unwrap();
    assert_eq!(cancelled.disposition, RolledBack);
    assert_eq!(store.receipt("u2", "k"), Some(Status::Rejected(cancelled)));
    assert_eq!(store.usage(), (4 * PAGE_BYTES, PAGE_BYTES));
    assert!(store.expire_session("u2"));
    assert!(store.expire_session("u2"));
    let expired = store.receipt("u2", "k").unwrap();
    assert_eq!(expired.error(), Some(("session_expired", 1)));
    assert_eq!(expired.scene(), Some("aborted"));
    assert_eq!(
        store.begin_request("u2", "k", plan.clone()).err(),
        Some(expired.clone())
    );
    assert_eq!(
        store.begin_request("u2", "fresh", plan.clone()).err(),
        Some(expired)
    );
    replay(&store, "k", &plan, &Status::InFlight);
    let committed = a.commit(1);
    replay(&store, "k", &plan, &committed);
    assert_eq!(committed.scene(), Some("committed"));
    assert_eq!(store.snapshot().history().len(), 1);
    assert_eq!(store.usage(), (5 * PAGE_BYTES, 0));
}

#[test]
fn keyed_history_retries_and_lost_responses_share_the_edit_head() {
    use energon_core::transaction::Direction::{Redo, Undo};
    let (store, id) = fixture();
    let request = plan(id);
    let status = stage(&store, "edit", request.clone()).commit(1);
    let edit = status.committed().unwrap();
    assert_eq!(edit.tx(), "t10");
    assert_eq!(store.snapshot().tx_id(), Some(edit.tx_id));
    let initial = store.snapshot();
    conflict(store.tx_request("u1", "edit", Undo, edit.tx_id));
    let foreign = store.tx_request("u2", "undo", Undo, edit.tx_id);
    assert_eq!(foreign.error(), Some(("history_conflict", 1)));
    assert!(Arc::ptr_eq(&initial, &store.snapshot()));

    let undone = store.tx_request("u1", "undo", Undo, edit.tx_id);
    let undo = undone.committed().unwrap();
    assert_eq!(undo.tx(), "t11");
    assert_eq!(undo.revisions[&id], 6);
    assert_eq!(undo.changed, 1);
    let root = store.snapshot();
    assert_eq!((root.undo_len(), root.redo_len()), (0, 1));
    let Object::Mesh(mesh) = root.state().objects().get(id).unwrap() else {
        panic!()
    };
    assert_eq!(mesh.position(0).unwrap()[0], 0.);
    let timeout = store.interrupt("u1", "undo", Interrupt::Timeout).unwrap();
    assert!(matches!(timeout, Status::TimedOutAfterCommit(_)));
    assert_eq!(timeout.committed(), Some(undo));
    assert_eq!(store.tx_request("u1", "undo", Undo, edit.tx_id), timeout);
    conflict(store.tx_request("u1", "undo", Redo, undo.tx_id));
    conflict(
        store
            .begin_request("u1", "undo", request.clone())
            .err()
            .unwrap(),
    );
    replay(&store, "edit", &request, &status);
    assert!(Arc::ptr_eq(&root, &store.snapshot()));

    let redone = store.tx_request("u1", "redo", Redo, undo.tx_id);
    assert_eq!(redone.committed().unwrap().tx(), "t12");
    assert_eq!(redone.committed().unwrap().revisions[&id], 7);
    let now = store.snapshot();
    assert!(std::ptr::eq(
        now.state().objects(),
        initial.state().objects()
    ));
    assert_eq!(store.tx_request("u1", "undo", Undo, edit.tx_id), timeout);
    assert_eq!(store.tx_request("u1", "redo", Redo, undo.tx_id), redone);
    assert!(Arc::ptr_eq(&now, &store.snapshot()));
    assert!(store.expire_session("u1"));
    assert_eq!(
        store.tx_request("u1", "redo", Redo, undo.tx_id).error(),
        Some(("session_expired", 1))
    );
}

#[test]
fn retries_neither_fork_history_nor_pin_discarded_pages() {
    use energon_core::transaction::Direction::{Redo, Undo};
    let (store, id) = fixture();
    let original = plan(id);
    let first = stage(&store, "first", original.clone()).commit(1);
    let head = first.committed().unwrap().tx_id;
    let undone = store.tx_request("u1", "back", Undo, head);
    let undo = undone.committed().unwrap().tx_id;
    let fork = CanonicalPlan {
        parameters: br#"[["on","m1",6],["move_x","2m"]]"#.to_vec(),
        steps: vec![On(id, 6), Action],
        options: Options {
            if_rev: Some(11),
            ..ONE
        },
        ..original.clone()
    };
    let new = store
        .begin_request("u1", "fork", fork)
        .unwrap()
        .step(|_| Ok(()))
        .unwrap()
        .step(|e| e.write(X, 0, 2.))
        .unwrap()
        .commit(1);
    let current = store.snapshot();
    assert_eq!((current.undo_len(), current.redo_len()), (1, 0));
    assert_eq!(store.usage(), (5 * PAGE_BYTES, 0));
    replay(&store, "first", &original, &first);
    assert_eq!(store.tx_request("u1", "back", Undo, head), undone);
    assert_eq!(
        store.tx_request("u1", "stale", Redo, undo).error(),
        Some(("history_conflict", 1))
    );
    assert_eq!(
        store
            .tx_request("u1", "empty", Redo, new.committed().unwrap().tx_id)
            .error(),
        Some(("tx_empty_redo", 1))
    );
    assert!(Arc::ptr_eq(&current, &store.snapshot()));
}

#[test]
fn concurrent_retry_of_undo_has_one_publication() {
    use energon_core::transaction::Direction::Undo;
    let (store, id) = fixture();
    let head = stage(&store, "edit", plan(id))
        .commit(1)
        .committed()
        .unwrap()
        .tx_id;
    let gate = Barrier::new(2);
    let results = thread::scope(|scope| {
        let run = || {
            gate.wait();
            store.tx_request("u1", "undo", Undo, head)
        };
        let other = scope.spawn(run);
        [run(), other.join().unwrap()]
    });
    let receipt = store.receipt("u1", "undo").unwrap();
    assert_eq!(receipt.committed().unwrap().rev, 11);
    assert!(results.contains(&receipt));
    assert!(
        results
            .iter()
            .all(|r| r == &receipt || r == &Status::InFlight)
    );
    let root = store.snapshot();
    assert_eq!(root.state().rev(), 11);
    assert_eq!((root.undo_len(), root.redo_len()), (0, 1));
}
