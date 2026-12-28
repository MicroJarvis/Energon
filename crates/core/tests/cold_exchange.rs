//! Real 144 MiB threshold with only the two swapping objects eligible.
use energon_core::{
    ActiveRows, Column, Handle, Object, ObjectTable, PAGE_BYTES, PAGE_LEN, PageId, StorageError,
    transaction::{Asset, Fault, Metadata, Options, PagePatch, SplatAsset, Step, Store},
};
use std::{collections::HashSet, error::Error, fmt::Debug, fs, path::PathBuf, sync::Arc};

type Test<T = ()> = Result<T, Box<dyn Error>>;
fn checked<T>(value: Result<T, impl Debug>) -> Test<T> {
    value.map_err(|err| format!("{err:?}").into())
}

#[derive(Clone)]
struct Mask(ActiveRows);

impl Asset for Mask {
    type Field = usize;
    fn collect_pages<'a>(&'a self, set: &mut HashSet<PageId<'a>>) {
        set.extend(self.0.words().page_ids());
    }
    fn active_rows(&self) -> &ActiveRows {
        &self.0
    }
    fn column(&self, _: usize) -> Option<&Column<f32>> {
        None
    }
    fn apply(&mut self, _: usize, _: PagePatch<f32>) {
        unreachable!()
    }
}
impl SplatAsset for Mask {
    fn apply_deletions(&mut self, patch: PagePatch<u32>) {
        self.0.apply_deletions(patch);
    }
}

const OPT: Options = Options {
    if_rev: None,
    reserve_bytes: 0,
    budget_bytes: 0,
};
type Session = Store<Mask, Mask>;
struct Exchange {
    store: Session,
    _background: Session,
    a: Handle,
    b: Handle,
    dir: PathBuf,
    pages: usize,
}

impl Exchange {
    fn new(mode: &str, pages: usize, blocks: usize) -> Test<Self> {
        let dir = std::env::temp_dir().join(format!("exchange-{}-{mode}", std::process::id()));
        fs::create_dir(&dir)?;
        let object =
            |n: usize| Object::Gaussians(Mask(ActiveRows::new((n * 32 * PAGE_LEN) as u32)));
        let meta = |name: &str| Metadata {
            name: name.into(),
            rev: 1,
        };
        let mut table = ObjectTable::default();
        let filler = checked(table.insert(object(9215)))?;
        let background = checked(Session::new(table.clone(), 0, usize::MAX, meta))?;
        let a = checked(table.insert(object(pages)))?;
        let b = checked(table.insert(object(pages)))?;
        let store = checked(Session::new_with_spill_quota(
            table,
            0,
            usize::MAX,
            meta,
            Some(dir.clone()),
            blocks * PAGE_BYTES,
        ))?;
        let mut hide = checked(store.begin(OPT, &[Step::On(filler, 1), Step::On(a, 1)]))?;
        for _ in 0..2 {
            checked(hide.step(|e| {
                e.set_visible(false);
                Ok(())
            }))?;
        }
        checked(hide.commit())?;
        checked(store.flush_spills())?;
        for (rev, name) in [(1, "first"), (2, "second")] {
            let mut edit = checked(store.begin(OPT, &[Step::On(b, rev)]))?;
            checked(edit.step(|e| {
                e.rename(name);
                Ok(())
            }))?;
            checked(edit.commit())?;
        }
        for _ in 0..2 {
            checked(store.undo(store.snapshot().tx_id()))?;
        }
        assert_eq!(store.snapshot().redo_len(), 2);
        assert_eq!(store.spill_stats().disk.live, pages * PAGE_BYTES);
        Ok(Self {
            store,
            _background: background,
            a,
            b,
            dir,
            pages,
        })
    }

    fn blocks(&self) -> Test<Vec<(PathBuf, Vec<u8>)>> {
        let mut blocks = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            assert!(path.extension().is_some_and(|ext| ext == "cold"));
            blocks.push((path.clone(), fs::read(path)?));
        }
        blocks.sort();
        Ok(blocks)
    }

    fn column(&self, id: Handle) -> Test<Column<u32>> {
        let root = self.store.snapshot();
        let Object::Gaussians(data) = checked(root.state().objects().get(id))? else {
            return Err("mask".into());
        };
        Ok(data.0.words().clone())
    }

    fn pin(&self, id: Handle) -> Test<Column<u32>> {
        let mut column = self.column(id)?;
        let blocks = self.blocks()?;
        for (path, _) in &blocks {
            fs::write(path, [])?;
        }
        assert_eq!(column.set(0, 0), Err(StorageError::ColdCorrupt));
        for (path, bytes) in blocks {
            fs::write(path, bytes)?;
        }
        assert_eq!(checked(column.get(0))?, u32::MAX);
        Ok(column)
    }

    fn run(&self, op: &str) -> Result<(), Fault> {
        let root = self.store.snapshot();
        let step = |id| {
            root.state()
                .metadata(id)
                .map(|m| Step::On(id, m.rev))
                .ok_or(Fault::InvalidPlan)
        };
        match op {
            "edit" => {
                let mut tx = self
                    .store
                    .begin(OPT, &[step(self.a)?, step(self.b)?])
                    .map_err(|e| e.fault)?;
                for visible in [true, false] {
                    tx.step(|e| {
                        e.set_visible(visible);
                        Ok(())
                    })
                    .map_err(|e| e.fault)?;
                }
                tx.commit().map_err(|e| e.fault)?;
            }
            "undo" => {
                self.store.undo(root.tx_id()).map_err(|e| e.fault)?;
            }
            "redo" => {
                self.store.redo(root.tx_id()).map_err(|e| e.fault)?;
            }
            _ => return Err(Fault::InvalidPlan),
        }
        Ok(())
    }

    fn refuse(&self, op: &str, error: StorageError) -> Test {
        let s = &self.store;
        let root = s.snapshot();
        let blocks = self.blocks()?;
        let stats = s.cold_stats();
        let usage = s.usage();
        assert_eq!(self.run(op), Err(Fault::Storage(error)));
        assert!(Arc::ptr_eq(&root, &s.snapshot()));
        assert_eq!(usage, s.usage());
        assert_eq!(stats, s.cold_stats());
        checked(s.flush_spills())?;
        assert_eq!(blocks, self.blocks()?);
        let d = s.spill_stats().disk;
        assert_eq!((d.live, d.reserved), (self.pages * PAGE_BYTES, 0));
        assert!(d.peak <= d.limit);
        println!(
            "{} {op} {error:?} root=same rev={} tx={:?} undo={} redo={} disk={d:?}",
            self.dir.display(),
            root.state().rev(),
            root.tx_id(),
            root.undo_len(),
            root.redo_len()
        );
        Ok(())
    }

    fn retry(&self, op: &str) -> Test {
        let s = &self.store;
        if op == "edit" {
            for name in ["first", "second"] {
                checked(self.run("redo"))?;
                assert_eq!(
                    s.snapshot()
                        .state()
                        .metadata(self.b)
                        .ok_or("metadata")?
                        .name,
                    name
                );
            }
            checked(self.run("undo"))?;
            checked(self.run("undo"))?;
        }
        checked(self.run(op))?;
        checked(s.flush_spills())?;
        let d = s.spill_stats().disk;
        assert_eq!((d.live, d.reserved), (self.pages * PAGE_BYTES, 0));
        assert_eq!(self.blocks()?.len(), self.pages);
        assert_eq!(
            checked(s.snapshot().state().is_visible(self.a))?,
            op != "undo"
        );
        for id in [self.a, self.b] {
            assert!(self.column(id)?.values().all(|v| v == Ok(u32::MAX)));
        }
        println!("{op} retry committed disk={d:?}");
        Ok(())
    }

    fn close(self) -> Test {
        checked(self.store.close())?;
        fs::remove_dir(self.dir)?;
        Ok(())
    }
}

#[test]
fn l4_cow_mixed_exchange_and_spare_capacity() -> Test {
    for pages in [1, 3] {
        let swap = Exchange::new("cow", pages, pages)?;
        for (op, id) in [("edit", swap.a), ("undo", swap.b), ("redo", swap.a)] {
            let pin = swap.pin(id)?;
            swap.refuse(op, StorageError::ColdQuota)?;
            assert_eq!(checked(pin.get(0))?, u32::MAX);
            drop(pin);
            swap.retry(op)?;
        }
        assert_eq!(swap.store.history_stats().cold_failed, 2);
        swap.close()?;
    }
    let swap = Exchange::new("spare", 3, 4)?;
    // Prepare sees the cancellation after verification, while holding a
    // spare lease and two exclusive credits. Neither may escape on abort.
    let root = swap.store.snapshot();
    let blocks = swap.blocks()?;
    let plan = energon_core::idempotency::CanonicalPlan {
        tool: "eval".into(),
        parameters: vec![1],
        steps: vec![Step::On(swap.a, 2), Step::On(swap.b, 5)],
        options: OPT,
    };
    let mut tx = checked(swap.store.begin_request("s", "cancel", plan))?;
    for visible in [true, false] {
        tx = checked(tx.step(|e| {
            e.set_visible(visible);
            Ok(())
        }))?;
    }
    let cancelled = tx.commit_with_cancel(2, Arc::new(std::sync::atomic::AtomicBool::new(true)));
    assert_eq!(cancelled.error().map(|e| e.0), Some("cancelled"));
    assert!(Arc::ptr_eq(&root, &swap.store.snapshot()));
    assert_eq!(blocks, swap.blocks()?);
    assert_eq!(swap.store.cold_stats(), (3, 0));
    let d = swap.store.spill_stats().disk;
    assert_eq!(
        (d.live, d.reserved, d.peak),
        (3 * PAGE_BYTES, 0, 4 * PAGE_BYTES)
    );
    println!("cancel exchange root=same disk={d:?}");
    drop(root);
    let pin = swap.pin(swap.a)?;
    checked(swap.run("edit"))?;
    checked(swap.store.flush_spills())?;
    let full = swap.store.spill_stats().disk;
    assert_eq!(
        (full.peak, full.live, full.reserved),
        (4 * PAGE_BYTES, 4 * PAGE_BYTES, 0)
    );
    assert_eq!(checked(pin.get(0))?, u32::MAX);
    drop(pin);
    assert_eq!(swap.store.spill_stats().disk.live, 3 * PAGE_BYTES);
    println!(
        "spare while pinned={full:?} released={:?}",
        swap.store.spill_stats().disk
    );
    swap.close()
}

#[cfg(unix)]
#[test]
fn l4_snapshot_reader_and_unlink_failure() -> Test {
    use std::{io::Write, os::unix::fs::PermissionsExt, process::Command, thread};
    let swap = Exchange::new("reader", 1, 1)?;
    for (op, id) in [("edit", swap.a), ("undo", swap.b), ("redo", swap.a)] {
        let (path, bytes) = swap.blocks()?.pop().ok_or("block")?;
        let column = swap.column(id)?;
        fs::remove_file(&path)?;
        assert!(Command::new("mkfifo").arg(&path).status()?.success());
        let read = thread::spawn(move || column.get(0));
        // FIFO open synchronizes after the reader has acquired its cold Arc.
        let mut writer = fs::OpenOptions::new().write(true).open(&path)?;
        fs::remove_file(&path)?;
        fs::write(&path, &bytes)?;
        let result = swap.refuse(op, StorageError::ColdQuota);
        writer.write_all(&bytes)?;
        drop(writer);
        assert_eq!(read.join().map_err(|_| "reader")?, Ok(u32::MAX));
        result?;
        fs::set_permissions(&swap.dir, fs::Permissions::from_mode(0o500))?;
        let result = swap.refuse(op, StorageError::ColdIo);
        fs::set_permissions(&swap.dir, fs::Permissions::from_mode(0o700))?;
        result?;
        swap.retry(op)?;
    }
    swap.close()
}
