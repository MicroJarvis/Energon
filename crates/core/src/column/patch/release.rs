//! Exercise the interval *during* dense-page destruction without an allocator
//! shim. Only the retiring thread installs a probe, so tests can run in parallel.
use super::{Column, PAGE_BYTES, Page};
use crate::{
    ActiveRows, Object, ObjectTable, PageId, StorageError,
    transaction::{
        Asset, Editor, Fault, Metadata, Options, Outcome, PagePatch, SplatAsset, Step::*, Store,
        UnchangedReason,
    },
};
use std::{
    cell::RefCell,
    collections::HashSet,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(5);
const TWO: Options = Options {
    reserve_bytes: 2 * PAGE_BYTES,
    budget_bytes: 2 * PAGE_BYTES,
    if_rev: None,
};

struct Probe {
    dropping: mpsc::Sender<()>,
    resume: mpsc::Receiver<()>,
}

thread_local! {
    static PROBE: RefCell<Option<Probe>> = const { RefCell::new(None) };
}

impl<T> Drop for Page<T> {
    fn drop(&mut self) {
        PROBE.with_borrow(|probe| {
            if let Some(probe) = probe {
                // Stop before freeing this page. On the second call the first
                // allocation has returned to the allocator. Never panic in Drop.
                let _ = probe.dropping.send(());
                let _ = probe.resume.recv_timeout(TIMEOUT);
            }
        });
    }
}

#[derive(Clone)]
struct Points {
    xyz: [Column<f32>; 3],
    active: ActiveRows,
}

impl Asset for Points {
    type Field = usize;
    fn collect_pages<'a>(&'a self, pages: &mut HashSet<PageId<'a>>) {
        for c in &self.xyz {
            pages.extend(c.page_ids());
        }
        pages.extend(self.active.words().page_ids());
    }
    fn active_rows(&self) -> &ActiveRows {
        &self.active
    }
    fn column(&self, field: usize) -> Option<&Column<f32>> {
        self.xyz.get(field)
    }
    fn apply(&mut self, field: usize, patch: PagePatch<f32>) {
        patch.apply(&mut self.xyz[field]);
    }
}

impl SplatAsset for Points {
    fn apply_deletions(&mut self, patch: PagePatch<u32>) {
        self.active.apply_deletions(patch);
    }
}

// Each 513th offset puts the sorted overlay above 25% of a page.
fn write_pair(e: &mut Editor<'_, '_, Points, Points>, value: f32) -> Result<(), Fault> {
    for row in 0..513 {
        e.write(0, row, value)?;
        e.write(1, row, value)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exit {
    Partial,
    StaleObject,
    SceneOverflow,
    Reverted,
    StaleScene,
    ObjectOverflow,
}

pub(super) fn dense_pages_retain_their_lease_through_every_early_commit_exit() {
    use Exit::*;
    for case in [
        Partial,
        StaleObject,
        SceneOverflow,
        Reverted,
        StaleScene,
        ObjectOverflow,
    ] {
        let points = Points {
            xyz: std::array::from_fn(|_| Column::filled(600, 0.)),
            active: ActiveRows::new(600),
        };
        let mut objects = ObjectTable::<Points, Points>::default();
        let id = objects.insert(Object::Mesh(points.clone())).unwrap();
        let other = objects.insert(Object::Mesh(points)).unwrap();
        let scene_rev = if case == SceneOverflow { u64::MAX } else { 1 };
        let rev = if case == ObjectOverflow { u64::MAX } else { 1 };
        let store = Store::new(objects, scene_rev, 6 * PAGE_BYTES, |name| Metadata {
            name: name.into(),
            rev,
        })
        .unwrap();
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));

        let mut tx = store
            .begin(
                Options {
                    if_rev: (case == StaleScene).then_some(scene_rev),
                    ..TWO
                },
                &[On(id, rev), Action],
            )
            .unwrap();
        tx.step(|e| write_pair(e, 1.)).unwrap();
        if case != Partial {
            tx.step(|e| {
                if case == Reverted {
                    write_pair(e, 0.)?;
                }
                Ok(())
            })
            .unwrap();
        }
        if matches!(case, StaleObject | StaleScene) {
            let target = if case == StaleScene { other } else { id };
            let mut writer = store
                .begin(
                    Options {
                        reserve_bytes: 0,
                        budget_bytes: 0,
                        if_rev: None,
                    },
                    &[On(target, rev)],
                )
                .unwrap();
            writer
                .step(|e| {
                    e.rename("new");
                    Ok(())
                })
                .unwrap();
            writer.commit().unwrap();
        }

        let root = store.snapshot();
        let current = [On(id, root.state().metadata(id).unwrap().rev)];
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 2 * PAGE_BYTES));
        let result = thread::scope(|scope| {
            let (dropping, observe) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let worker = scope.spawn(move || {
                PROBE.set(Some(Probe { dropping, resume }));
                tx.commit()
            });
            // Two real private page destructors, at six then five live pages.
            // A full reservation must fail in both windows and the writer lock
            // must already be available to the competing begin().
            for live in [6, 5] {
                observe.recv_timeout(TIMEOUT).unwrap();
                let usage = store.usage();
                match store.begin(TWO, &current) {
                    Err(failure) => assert_eq!(failure.fault, Fault::ResourceLimit),
                    Ok(mut contender) => {
                        contender.step(|e| write_pair(e, 3.)).unwrap();
                        panic!(
                            "{case:?}: {} bytes live during teardown",
                            (live + 2) * PAGE_BYTES
                        );
                    }
                }
                assert_eq!(usage, (4 * PAGE_BYTES, 2 * PAGE_BYTES));
                release.send(()).unwrap();
            }
            let result = worker.join().unwrap();
            assert!(observe.try_recv().is_err());
            result
        });
        match case {
            Reverted => assert_eq!(result, Ok(Outcome::Unchanged(UnchangedReason::Reverted))),
            Partial => assert_eq!(result.unwrap_err().fault, Fault::InvalidPlan),
            StaleScene | StaleObject => {
                let failure = result.unwrap_err();
                assert_eq!(failure.fault, Fault::StaleRev);
                assert_eq!(failure.object, (case == StaleObject).then_some(id));
            }
            SceneOverflow | ObjectOverflow => {
                let failure = result.unwrap_err();
                assert_eq!(failure.fault, Fault::Storage(StorageError::IdExhausted));
                assert_eq!(failure.object, (case == ObjectOverflow).then_some(id));
            }
        }
        assert!(Arc::ptr_eq(&root, &store.snapshot()));
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));
        let mut next = store.begin(TWO, &current).unwrap();
        next.step(|e| write_pair(e, 4.)).unwrap();
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 2 * PAGE_BYTES));
        drop(next);
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));
    }
}

#[test]
#[ignore = "allocates the production 144 MiB history watermark"]
fn real_history_watermark_spills_only_after_verified_cold_write() {
    let pages = 10_000;
    let rows = pages * super::PAGE_LEN;
    let points = Points {
        xyz: [
            Column::filled(rows, 0.),
            Column::filled(1, 0.),
            Column::filled(1, 0.),
        ],
        active: ActiveRows::new(rows as u32),
    };
    let mut objects = ObjectTable::<Points, Points>::default();
    let id = objects.insert(Object::Mesh(points.clone())).unwrap();
    let directory =
        std::env::temp_dir().join(format!("energon-history-watermark-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let store = Store::new_with_spill_dir(
        objects,
        1,
        usize::MAX,
        |name| Metadata {
            name: name.into(),
            rev: 1,
        },
        Some(directory.clone()),
    )
    .unwrap();
    let mut batch = store
        .begin(
            Options {
                reserve_bytes: 0,
                budget_bytes: 192 * 1024 * 1024,
                if_rev: None,
            },
            &[On(id, 1)],
        )
        .unwrap();
    batch
        .step(|editor| {
            editor.edit_mesh(|_| {
                Ok((
                    Some(Points {
                        xyz: [
                            Column::filled(rows, 1.),
                            Column::filled(1, 0.),
                            Column::filled(1, 0.),
                        ],
                        active: ActiveRows::new(rows as u32),
                    }),
                    (),
                ))
            })
        })
        .unwrap();
    batch.commit().unwrap();
    assert!(store.cold_stats().0 > 0);
    let current = store.snapshot();
    let rev = current.state().metadata(id).unwrap().rev;
    let at_limit = store
        .begin(
            Options {
                reserve_bytes: 3_072 * PAGE_BYTES,
                budget_bytes: 192 * 1024 * 1024,
                if_rev: None,
            },
            &[On(id, rev)],
        )
        .unwrap();
    assert_eq!(store.usage().1, 3_072 * PAGE_BYTES);
    drop(at_limit);
    let rejected = store.begin(
        Options {
            reserve_bytes: 3_073 * PAGE_BYTES,
            budget_bytes: 192 * 1024 * 1024,
            if_rev: None,
        },
        &[On(id, rev)],
    );
    assert!(matches!(rejected, Err(failure) if failure.fault == Fault::ResourceLimit));
    drop(rejected);
    drop(current);
    drop(store);
    drop(points);
    assert!(std::fs::read_dir(&directory).map_or(true, |mut entries| entries.next().is_none()));
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn fork_refunds_each_page_only_after_deallocation_even_with_a_last_reader() {
    for pinned in [false, true] {
        let mut objects = ObjectTable::<Points, Points>::default();
        let id = objects
            .insert(Object::Mesh(Points {
                xyz: std::array::from_fn(|_| Column::filled(600, 0.)),
                active: ActiveRows::new(600),
            }))
            .unwrap();
        let store = Store::new(objects, 1, 6 * PAGE_BYTES, |name| Metadata {
            name: name.into(),
            rev: 1,
        })
        .unwrap();
        let mut writer = store.begin(TWO, &[On(id, 1)]).unwrap();
        writer.step(|e| write_pair(e, 1.)).unwrap();
        writer.commit().unwrap();
        let reader = pinned.then(|| store.snapshot());
        store.undo(store.snapshot().tx_id()).unwrap();
        let mut fork = store
            .begin(
                Options {
                    reserve_bytes: 0,
                    ..TWO
                },
                &[On(id, 3)],
            )
            .unwrap();
        fork.step(|e| {
            e.rename("fork");
            Ok(())
        })
        .unwrap();
        thread::scope(|scope| {
            let (dropping, observe) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let worker = scope.spawn(move || {
                PROBE.set(Some(Probe { dropping, resume }));
                fork.commit().unwrap();
                drop(reader);
            });
            for remaining in [6, 5] {
                observe.recv_timeout(TIMEOUT).unwrap();
                // Both the writer and last-reader teardown must be outside
                // the publication lock. The page in Drop is still resident.
                assert_eq!(store.usage(), (remaining * PAGE_BYTES, 0));
                assert_eq!(store.snapshot().redo_len(), 0);
                let plan = [On(id, 4)];
                let needed = (7 - remaining) * PAGE_BYTES;
                assert_eq!(
                    store
                        .begin(
                            Options {
                                reserve_bytes: needed,
                                ..TWO
                            },
                            &plan
                        )
                        .err()
                        .unwrap()
                        .fault,
                    Fault::ResourceLimit
                );
                if remaining == 5 {
                    let contender = store
                        .begin(
                            Options {
                                reserve_bytes: PAGE_BYTES,
                                ..TWO
                            },
                            &plan,
                        )
                        .unwrap();
                    assert_eq!(store.usage(), (5 * PAGE_BYTES, PAGE_BYTES));
                    drop(contender);
                }
                release.send(()).unwrap();
            }
            worker.join().unwrap();
            assert!(observe.try_recv().is_err());
        });
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 0));
        let next = store.begin(TWO, &[On(id, 4)]).unwrap();
        assert_eq!(store.usage(), (4 * PAGE_BYTES, 2 * PAGE_BYTES));
        drop(next);
    }
}
