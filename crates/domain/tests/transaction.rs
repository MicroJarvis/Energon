use energon_core::{
    Axis, Column, Handle, PAGE_BYTES, PAGE_LEN, StorageError,
    transaction::{
        Disposition::*, Failure, Fault, Metadata, Options, Outcome, Root, State, Step::*,
        UnchangedReason,
    },
};
use energon_domain::{
    Field::{self, OpacityLogit},
    GaussianColumns, Gaussians, Mesh, MeshColumns, Object, Scene, SceneStore,
};
use std::{collections::HashMap, sync::Arc};

#[path = "transaction/history.rs"]
mod history;

const X: Field = Field::Position(Axis::X);
const Y: Field = Field::Position(Axis::Y);
const ONE: Options = Options {
    if_rev: None,
    reserve_bytes: PAGE_BYTES,
    budget_bytes: PAGE_BYTES,
};
const TWO: Options = Options {
    budget_bytes: 2 * PAGE_BYTES,
    ..ONE
};
type Snapshot = Arc<Root<Mesh, Gaussians>>;

fn objects(n: usize) -> (Scene, Handle, Handle) {
    let mesh = Mesh::new(MeshColumns {
        positions: [
            Column::from_slice(&[0., 1., 0.]),
            Column::from_slice(&[0., 0., 1.]),
            Column::filled(3, 0.),
        ],
        vertex_normals: None,
        vertex_rgb: None,
        corner_vertices: Column::from_slice(&[0, 1, 2]),
        uv_sets: vec![[Column::filled(3, 0.1), Column::filled(3, 0.2)]],
        corner_normals: Some(std::array::from_fn(|i| {
            Column::filled(3, if i == 2 { 1. } else { 0. })
        })),
        face_groups: Some(Column::filled(1, 5)),
        face_materials: Some(Column::filled(1, 7)),
    })
    .unwrap();
    let mut gs = Gaussians::new(
        1,
        GaussianColumns {
            centers: std::array::from_fn(|_| Column::filled(n, 0.)),
            log_scales: std::array::from_fn(|_| Column::filled(n, -2.)),
            rotations_wxyz: std::array::from_fn(|i| {
                Column::filled(n, if i == 0 { 1. } else { 0. })
            }),
            opacity_logits: Column::filled(n, -1.),
            sh_dc: std::array::from_fn(|i| Column::filled(n, i as f32)),
            sh_rest: (0..9).map(|i| Column::filled(n, i as f32)).collect(),
        },
    )
    .unwrap();
    gs.set_center(1, [1., 0., 0.]).unwrap();
    let mut scene = Scene::default();
    let m = scene.insert(Object::Mesh(mesh.clone())).unwrap();
    let g = scene.insert(Object::Gaussians(gs)).unwrap();
    scene.insert(Object::Mesh(mesh)).unwrap(); // All 13 physical Mesh pages shared.
    (scene, m, g)
}

fn fixture(extra: usize) -> (SceneStore, Handle, Handle) {
    let (scene, m, g) = objects(2);
    let store = SceneStore::new(scene, 8, 37 * PAGE_BYTES + extra, |id| Metadata {
        name: id.to_owned(),
        rev: if id == "g1" { 7 } else { 3 },
    })
    .unwrap();
    let mut initial = store
        .begin(
            Options {
                reserve_bytes: 0,
                ..ONE
            },
            &[On(m, 3)],
        )
        .unwrap();
    initial
        .step(|e| {
            e.rename("mesh");
            Ok(())
        })
        .unwrap();
    initial.commit().unwrap();
    assert_eq!(store.usage(), (37 * PAGE_BYTES, 0));
    (store, m, g)
}

fn mesh(state: &State<Mesh, Gaussians>) -> &Mesh {
    let Object::Mesh(mesh) = state.objects().get("m1").unwrap() else {
        panic!()
    };
    mesh
}

fn splats(state: &State<Mesh, Gaussians>) -> &Gaussians {
    let Object::Gaussians(gs) = state.objects().get("g1").unwrap() else {
        panic!()
    };
    gs
}

// The original immutable root pins every column, mask, slot and historical
// state. Check public lookups independently against the known entry values.
fn intact(store: &SceneStore, before: &Snapshot, m: Handle, g: Handle) {
    let now = store.snapshot();
    assert!(Arc::ptr_eq(&now, before));
    let state = now.state();
    assert_eq!(state.rev(), 9);
    assert_eq!(now.history().len(), 1);
    assert_eq!(now.history()[0].rev(), 8);
    assert_eq!(state.objects().iter().count(), 3);
    for (id, handle, rev, name) in [
        ("m1", m, 4, "mesh"),
        ("g1", g, 7, "g1"),
        (
            "m2",
            before.state().objects().resolve("m2").unwrap(),
            3,
            "m2",
        ),
    ] {
        assert_eq!(state.objects().resolve(id), Ok(handle));
        assert_eq!(state.objects().short_id(handle), Ok(id));
        assert_eq!(
            state.metadata(handle),
            Some(&Metadata {
                rev,
                name: name.to_owned()
            })
        );
        assert_eq!(state.named(name).collect::<Vec<_>>(), [handle]);
    }
    assert!(state.named("moved").next().is_none());
    assert_eq!(mesh(state).position(0), Ok([0.; 3]));
    assert_eq!(mesh(state).triangle(0), Ok([0, 1, 2]));
    assert_eq!(mesh(state).corner_uv(0, 1), Ok([0.1, 0.2]));
    assert_eq!(splats(state).center(1), Ok([1., 0., 0.]));
    assert_eq!(splats(state).active().words().get(0), Ok(3));
    assert_eq!(splats(state).columns().opacity_logits.get(0), Ok(-1.));
    assert_eq!(store.usage(), (37 * PAGE_BYTES, 0));
}

#[test]
fn pv4_success_cancel_and_failed_constraint_share_the_same_six_steps() {
    for fault in [None, Some(Fault::Cancelled), Some(Fault::AssertFailed)] {
        let (store, m, g) = fixture(2 * PAGE_BYTES);
        let old = store.snapshot();
        let mut tx = store
            .begin(
                TWO,
                &[On(m, 4), Action, Action, On(g, 7), Action, Action, Action],
            )
            .unwrap();
        tx.step(|_| Ok(())).unwrap();
        tx.step(|e| {
            e.rename("moved");
            Ok(())
        })
        .unwrap();
        tx.step(|e| {
            assert_eq!(e.name(), "moved");
            let x = e.read(X, 0)?;
            e.write(X, 0, x + 1.)
        })
        .unwrap();
        tx.step(|_| Ok(())).unwrap();
        assert!(tx.step(|e| e.active(1)).unwrap());
        assert!(tx.step(|e| e.delete_splat(1)).unwrap());
        assert_eq!(store.usage().1, 2 * PAGE_BYTES);
        assert!(Arc::ptr_eq(&old, &store.snapshot()));
        if fault == Some(Fault::Cancelled) {
            assert_eq!(
                tx.cancel(),
                Failure {
                    fault: Fault::Cancelled,
                    step: 6,
                    object: Some(g),
                    disposition: RolledBack
                }
            );
        } else {
            let result = tx.step(|e| {
                assert!(!e.delete_splat(1)?);
                assert!(!e.active(1)?);
                if e.active(0)? && fault.is_none() {
                    Ok(())
                } else {
                    Err(Fault::AssertFailed)
                }
            });
            if fault.is_none() {
                result.unwrap()
            }
        }
        if let Some(fault) = fault {
            let failure = Failure {
                fault,
                step: if fault == Fault::Cancelled { 6 } else { 7 },
                object: Some(g),
                disposition: RolledBack,
            };
            assert_eq!(tx.commit(), Err(failure));
            intact(&store, &old, m, g);
            continue;
        }
        assert_eq!(
            tx.commit(),
            Ok(Outcome::Committed {
                rev: 10,
                revisions: HashMap::from([(m, 5), (g, 8)])
            })
        );
        let now = store.snapshot();
        assert_eq!(now.history().len(), 2);
        assert!(std::ptr::eq(old.state(), now.history()[1].as_ref()));
        assert_eq!(old.state().metadata(m).unwrap().name, "mesh");
        assert_eq!(mesh(old.state()).position(0), Ok([0.; 3]));
        assert_eq!(splats(old.state()).active().iter().unwrap().count(), 2);
        let state = now.state();
        assert_eq!(state.named("moved").next(), Some(m));
        assert_eq!(state.named("mesh").next(), None);
        assert_eq!(state.objects().resolve("m1"), Ok(m));
        assert_eq!(mesh(state).position(0), Ok([1., 0., 0.]));
        assert_eq!(
            splats(state).active().iter().unwrap().collect::<Vec<_>>(),
            [0]
        );
        assert_eq!(splats(state).columns().centers[0].get(1), Ok(1.));
        assert!(
            mesh(state).columns().positions[1]
                .page_ids()
                .eq(mesh(old.state()).columns().positions[1].page_ids())
        );
        assert_eq!(store.usage(), (39 * PAGE_BYTES, 0));
    }
}

#[test]
fn second_or_middle_step_poison_discards_both_objects_and_releases_before_drop() {
    for at in [2, 3] {
        for fault in [Fault::ResourceLimit, Fault::Cancelled, Fault::AssertFailed] {
            let (store, m, g) = fixture(3 * PAGE_BYTES);
            let before = store.snapshot();
            let mut plan = vec![On(m, 4), On(g, 7)];
            if at == 3 {
                plan.push(Action)
            }
            plan.push(On(m, 4));
            let mut tx = store
                .begin(
                    Options {
                        budget_bytes: (at - usize::from(fault == Fault::ResourceLimit))
                            * PAGE_BYTES,
                        ..ONE
                    },
                    &plan,
                )
                .unwrap();
            tx.step(|e| {
                e.rename("moved");
                e.write(X, 0, 3.)
            })
            .unwrap();
            if at == 3 {
                tx.step(|e| e.write(OpacityLogit, 0, 4.)).unwrap()
            }
            let result = tx.step(|e| {
                let _ = e.delete_splat(1); // An ignored editor error must still poison commit.
                if fault == Fault::AssertFailed {
                    Err(fault)
                } else {
                    Ok(())
                }
            });
            let error = if fault == Fault::Cancelled {
                result.unwrap();
                tx.cancel()
            } else {
                result.unwrap_err()
            };
            assert_eq!(
                error,
                Failure {
                    fault,
                    step: at,
                    object: Some(g),
                    disposition: RolledBack
                }
            );
            intact(&store, &before, m, g);
            assert_eq!(tx.step(|_| Ok(())), Err(error));
            assert_eq!(tx.cancel(), error);
            assert_eq!(tx.commit(), Err(error));
            intact(&store, &before, m, g);
            drop(store.begin(TWO, &[On(m, 4)]).unwrap());
        }
    }
}

#[test]
fn same_page_is_reserved_once_and_net_zero_is_distinct_from_cancel() {
    let (store, m, g) = fixture(PAGE_BYTES);
    let before = store.snapshot();
    for cancel in [true, false] {
        let mut tx = store.begin(ONE, &[On(m, 4), Action, On(g, 7)]).unwrap();
        tx.step(|e| {
            e.rename("moved");
            e.write(X, 0, 1.)?;
            e.write(X, 1, 3.)?;
            e.write(X, 0, 2.)
        })
        .unwrap();
        tx.step(|e| {
            assert_eq!(e.read(X, 0)?, 2.);
            assert_eq!(e.read(X, 1)?, 3.);
            e.rename("mesh");
            e.write(X, 0, 0.)?;
            e.write(X, 1, 1.)
        })
        .unwrap();
        tx.step(|e| e.write(OpacityLogit, 0, -1.)).unwrap();
        assert_eq!(store.usage().1, PAGE_BYTES);
        if cancel {
            let failure = tx.cancel();
            assert_eq!(failure.fault, Fault::Cancelled);
            assert_eq!(tx.commit(), Err(failure));
        } else {
            assert_eq!(
                tx.commit(),
                Ok(Outcome::Unchanged(UnchangedReason::Reverted))
            );
        }
        intact(&store, &before, m, g);
    }
    let mut tx = store.begin(ONE, &[On(m, 4), On(g, 7)]).unwrap();
    tx.step(|e| e.read(X, 0)).unwrap();
    tx.step(|e| e.active(0)).unwrap();
    assert_eq!(tx.cancel().disposition, Aborted);
    assert_eq!(tx.commit().unwrap_err().fault, Fault::Cancelled);
    intact(&store, &before, m, g);
}

fn external_write(store: &SceneStore, g: Handle) {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut writer = store.begin(ONE, &[On(g, 7)]).unwrap();
            writer.step(|e| e.write(OpacityLogit, 0, 0.3)).unwrap();
            assert_eq!(
                writer.commit(),
                Ok(Outcome::Committed {
                    rev: 10,
                    revisions: HashMap::from([(g, 8)])
                })
            );
        });
    });
}

#[test]
fn race_reports_first_on_including_read_only_dependency_and_preserves_external_commit() {
    for at in [2, 4] {
        for readonly in [false, true] {
            let (store, m, g) = fixture(3 * PAGE_BYTES);
            let before = store.snapshot();
            let mut plan = vec![On(m, 4)];
            plan.resize(at - 1, Action);
            plan.extend([On(g, 7), Action, On(g, 7), Action]);
            let mut tx = store
                .begin(
                    Options {
                        if_rev: Some(9),
                        ..TWO
                    },
                    &plan,
                )
                .unwrap();
            tx.step(|e| {
                e.rename("moved");
                e.write(X, 0, 2.)
            })
            .unwrap();
            for _ in 2..at {
                tx.step(|e| e.read(X, 0)).unwrap();
            }
            tx.step(|e| e.read(OpacityLogit, 0)).unwrap();
            if !readonly {
                external_write(&store, g)
            }
            tx.step(|e| {
                assert_eq!(e.read(OpacityLogit, 0)?, -1.);
                if !readonly {
                    e.delete_splat(1)?;
                }
                Ok(())
            })
            .unwrap();
            tx.step(|_| Ok(())).unwrap();
            assert_eq!(tx.step(|e| e.active(1)).unwrap(), readonly);
            if readonly {
                external_write(&store, g)
            }
            let live = store.snapshot();
            assert_eq!(
                tx.commit(),
                Err(Failure {
                    fault: Fault::StaleRev,
                    step: at,
                    object: Some(g),
                    disposition: RolledBack
                })
            );
            assert!(Arc::ptr_eq(&live, &store.snapshot()));
            assert_eq!(live.history().len(), 2);
            assert!(std::ptr::eq(before.state(), live.history()[1].as_ref()));
            let state = live.state();
            assert_eq!(state.rev(), 10);
            assert_eq!(state.metadata(g).unwrap().rev, 8);
            assert_eq!(state.metadata(m), before.state().metadata(m));
            assert_eq!(state.named("mesh").next(), Some(m));
            assert_eq!(state.objects().resolve("g1"), Ok(g));
            assert_eq!(state.objects().resolve("m1"), Ok(m));
            assert_eq!(mesh(state).position(0), Ok([0.; 3]));
            assert_eq!(splats(state).active().words().get(0), Ok(3));
            assert_eq!(splats(state).columns().opacity_logits.get(0), Ok(0.3));
            assert_eq!(store.usage(), (38 * PAGE_BYTES, 0));
        }
    }
}

#[test]
fn unrelated_commit_merges_unless_strict_scene_fence_is_set() {
    for if_rev in [None, Some(9)] {
        let (store, m, g) = fixture(2 * PAGE_BYTES);
        let mut tx = store
            .begin(Options { if_rev, ..ONE }, &[On(m, 4), On(m, 4)])
            .unwrap();
        tx.step(|e| e.write(X, 0, 2.)).unwrap();
        tx.step(|e| e.write(X, 1, 3.)).unwrap();
        external_write(&store, g);
        let live = store.snapshot();
        if if_rev.is_some() {
            assert_eq!(
                tx.commit(),
                Err(Failure {
                    fault: Fault::StaleRev,
                    step: 1,
                    object: None,
                    disposition: RolledBack
                })
            );
            assert!(Arc::ptr_eq(&live, &store.snapshot()));
        } else {
            assert_eq!(
                tx.commit(),
                Ok(Outcome::Committed {
                    rev: 11,
                    revisions: HashMap::from([(m, 5)])
                })
            );
            let now = store.snapshot();
            assert_eq!(now.history().len(), 3);
            assert!(std::ptr::eq(now.history()[2].as_ref(), live.state()));
            assert_eq!(mesh(now.state()).position(1), Ok([3., 0., 0.]));
            assert_eq!(splats(now.state()).columns().opacity_logits.get(0), Ok(0.3));
            assert_eq!(now.state().metadata(g).unwrap().rev, 8);
            assert_eq!(store.usage().0, 39 * PAGE_BYTES);
        }
        assert_eq!(store.usage().1, 0);
    }
}

#[test]
fn preflight_and_reservations_reject_before_writes_and_release_on_drop_or_unwind() {
    let (store, m, g) = fixture(PAGE_BYTES);
    let before = store.snapshot();
    for (options, plan, fault, step) in [
        (ONE, vec![On(m, 4), On(g, 6)], Fault::StaleRev, 2),
        (
            ONE,
            vec![On(m, 4), Action, Irreversible],
            Fault::NonAtomic,
            3,
        ),
        (
            Options {
                if_rev: Some(8),
                ..ONE
            },
            vec![On(m, 4)],
            Fault::StaleRev,
            1,
        ),
        (
            Options {
                budget_bytes: PAGE_BYTES - 1,
                ..ONE
            },
            vec![On(m, 4)],
            Fault::ResourceLimit,
            1,
        ),
        (
            Options {
                budget_bytes: usize::MAX,
                reserve_bytes: usize::MAX,
                ..ONE
            },
            vec![On(m, 4)],
            Fault::ResourceLimit,
            1,
        ),
        (ONE, vec![], Fault::InvalidPlan, 1),
        (ONE, vec![On(m, 4); 65], Fault::InvalidPlan, 65),
    ] {
        let error = store.begin(options, &plan).err().unwrap();
        assert_eq!(
            (error.fault, error.step, error.disposition),
            (fault, step, Aborted)
        );
        intact(&store, &before, m, g);
    }
    let mut held = store.begin(ONE, &[On(m, 4)]).unwrap();
    assert_eq!(store.usage().1, PAGE_BYTES);
    assert_eq!(
        store.begin(ONE, &[On(g, 7)]).err().unwrap().fault,
        Fault::ResourceLimit
    );
    held.step(|e| e.write(X, 0, 3.)).unwrap();
    drop(held);
    intact(&store, &before, m, g);
    let mut partial = store.begin(ONE, &[On(m, 4), Action]).unwrap();
    partial.step(|e| e.write(X, 0, 1.)).unwrap();
    assert_eq!(partial.commit().unwrap_err().fault, Fault::InvalidPlan);
    intact(&store, &before, m, g);
    let mut tx = store.begin(ONE, &[On(m, 4)]).unwrap();
    let raised = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Result<(), _> = tx.step(|e| {
            e.write(X, 0, 2.)?;
            panic!("step fault")
        });
    }));
    assert!(raised.is_err());
    assert!(tx.commit().is_err());
    intact(&store, &before, m, g);
}

#[test]
fn shared_source_pages_diverge_and_memory_limit_rejects_one_byte_short() {
    for extra in [2 * PAGE_BYTES - 1, 2 * PAGE_BYTES] {
        let (store, m, g) = fixture(extra);
        let before = store.snapshot();
        let other = before.state().objects().resolve("m2").unwrap();
        let mut tx = store.begin(TWO, &[On(m, 4), On(other, 3)]).unwrap();
        tx.step(|e| e.write(X, 0, 2.)).unwrap();
        let second = tx.step(|e| {
            assert_eq!(e.read(X, 0)?, 0.);
            e.write(X, 0, 3.)
        });
        if extra < 2 * PAGE_BYTES {
            let failure = second.unwrap_err();
            assert_eq!(failure.fault, Fault::ResourceLimit);
            assert_eq!(tx.commit(), Err(failure));
            intact(&store, &before, m, g);
        } else {
            second.unwrap();
            tx.commit().unwrap();
            let now = store.snapshot();
            let Object::Mesh(m2) = now.state().objects().get(other).unwrap() else {
                panic!()
            };
            assert_eq!(mesh(now.state()).position(0), Ok([2., 0., 0.]));
            assert_eq!(m2.position(0), Ok([3., 0., 0.]));
            assert_eq!(store.usage(), (39 * PAGE_BYTES, 0));
            assert!(store.begin(ONE, &[On(g, 7)]).is_err());
        }
    }
}

#[test]
fn dense_and_tail_pages_count_separately_and_only_net_changes_publish() {
    let (scene, m, g) = objects(PAGE_LEN + 1);
    let store = SceneStore::new(scene, 1, usize::MAX, |id| Metadata {
        rev: 1,
        name: id.into(),
    })
    .unwrap();
    let (used, _) = store.usage();
    let mut tx = store.begin(TWO, &[On(g, 1), Action, On(m, 1)]).unwrap();
    tx.step(|e| {
        for row in 0..PAGE_LEN as u32 {
            e.write(X, row, 3.)?;
        }
        assert_eq!(e.read(X, 1)?, 3.);
        e.write(X, PAGE_LEN as u32, 4.)
    })
    .unwrap();
    assert_eq!(store.usage(), (used, 2 * PAGE_BYTES));
    tx.step(|e| {
        for row in 0..PAGE_LEN as u32 {
            e.write(X, row, if row == 1 { 1. } else { 0. })?;
        }
        Ok(())
    })
    .unwrap();
    tx.step(|e| {
        e.rename("temp");
        e.rename("m1");
        e.write(Y, 0, 0.)
    })
    .unwrap();
    assert_eq!(
        tx.commit(),
        Ok(Outcome::Committed {
            rev: 2,
            revisions: HashMap::from([(g, 2)])
        })
    );
    assert_eq!(store.usage(), (used + PAGE_BYTES, 0));
    let root = store.snapshot();
    assert_eq!(
        splats(root.state()).center(PAGE_LEN as u32),
        Ok([4., 0., 0.])
    );
    assert_eq!(root.state().metadata(m).unwrap().rev, 1);
}

#[test]
fn revision_exhaustion_cannot_publish_or_leak() {
    for (scene_rev, object_rev) in [(u64::MAX, 1), (1, u64::MAX)] {
        let (scene, m, _) = objects(2);
        let store = SceneStore::new(scene, scene_rev, usize::MAX, |id| Metadata {
            rev: object_rev,
            name: id.into(),
        })
        .unwrap();
        let before = store.snapshot();
        let mut tx = store.begin(ONE, &[On(m, object_rev)]).unwrap();
        tx.step(|e| e.write(X, 0, 1.)).unwrap();
        assert_eq!(
            tx.commit().unwrap_err().fault,
            Fault::Storage(StorageError::IdExhausted)
        );
        assert!(Arc::ptr_eq(&before, &store.snapshot()));
        assert_eq!(store.usage().1, 0);
    }
}

#[test]
fn no_writes_still_recheck_versions_and_never_append_history() {
    let (store, m, g) = fixture(2 * PAGE_BYTES);
    let before = store.snapshot();
    let mut tx = store.begin(ONE, &[On(m, 4), On(g, 7)]).unwrap();
    tx.step(|e| e.read(X, 0)).unwrap();
    tx.step(|e| e.active(1)).unwrap();
    assert_eq!(
        tx.commit(),
        Ok(Outcome::Unchanged(UnchangedReason::NoWrites))
    );
    intact(&store, &before, m, g);

    let mut stale = store.begin(ONE, &[On(m, 4), On(g, 7)]).unwrap();
    stale.step(|e| e.read(X, 0)).unwrap();
    stale.step(|e| e.active(1)).unwrap();
    external_write(&store, g);
    let now = store.snapshot();
    assert_eq!(
        stale.commit(),
        Err(Failure {
            fault: Fault::StaleRev,
            step: 2,
            object: Some(g),
            disposition: Aborted
        })
    );
    assert!(Arc::ptr_eq(&now, &store.snapshot()));
    assert_eq!(store.usage().1, 0);
}

#[test]
fn distinct_columns_masks_and_invalid_rows_use_the_same_abort_path() {
    let (store, m, g) = fixture(2 * PAGE_BYTES);
    let before = store.snapshot();
    for fault in [
        Fault::InvalidField,
        Fault::Storage(StorageError::OutOfBounds),
        Fault::AssertFailed,
        Fault::ResourceLimit,
    ] {
        let mut tx = store.begin(ONE, &[On(m, 4), Action]).unwrap();
        tx.step(|e| e.write(X, 1, 4.)).unwrap();
        let error = tx
            .step(|e| match fault {
                Fault::InvalidField => e.write(OpacityLogit, 0, 0.1),
                Fault::Storage(_) => e.write(X, u32::MAX, 3.),
                Fault::AssertFailed => e.write(X, 0, f32::NAN),
                _ => e.write(Y, 0, 1.),
            })
            .unwrap_err();
        assert_eq!(error.fault, fault);
        assert_eq!(tx.commit(), Err(error));
        intact(&store, &before, m, g);
    }
    let mut tx = store.begin(ONE, &[On(g, 7), Action]).unwrap();
    tx.step(|e| {
        e.delete_splat(1)?;
        e.delete_splat(0)
    })
    .unwrap();
    let error = tx
        .step(|e| {
            assert!(!e.active(0)? && !e.active(1)?);
            e.read(X, 0)
        })
        .unwrap_err();
    assert_eq!(error.fault, Fault::Storage(StorageError::InactiveRow));
    assert_eq!(tx.commit(), Err(error));
    intact(&store, &before, m, g);
}
