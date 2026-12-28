use super::*;
use crate::{
    ActiveRows, Column, Handle, ObjectTable, PAGE_LEN, PageId,
    transaction::{Batch, Metadata, Options, PagePatch, SplatAsset, Step, Store},
};
use std::{fs, sync::mpsc, time::Duration};

const WATER: usize = 9216;
const LIMIT: usize = 12288;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct Data {
    values: Vec<Column<f32>>,
    active: ActiveRows,
}
impl Asset for Data {
    type Field = usize;
    fn collect_pages<'a>(&'a self, set: &mut HashSet<PageId<'a>>) {
        set.extend(self.active.words().page_ids());
        for c in &self.values {
            set.extend(c.page_ids());
        }
    }
    fn active_rows(&self) -> &ActiveRows {
        &self.active
    }
    fn column(&self, i: usize) -> Option<&Column<f32>> {
        self.values.get(i)
    }
    fn apply(&mut self, i: usize, p: PagePatch<f32>) {
        p.apply(&mut self.values[i]);
    }
}
impl SplatAsset for Data {
    fn apply_deletions(&mut self, p: PagePatch<u32>) {
        self.active.apply_deletions(p);
    }
}
type Session = Store<Data, Data>;
fn metadata(id: &str) -> Metadata {
    Metadata {
        name: id.to_owned(),
        rev: 1,
    }
}
fn data_fixture(n: usize) -> (ObjectTable<Data, Data>, Handle, PathBuf) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "l3-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    let data = Data {
        values: (1..n).map(|i| Column::filled(PAGE_LEN, i as f32)).collect(),
        active: ActiveRows::new(PAGE_LEN as u32),
    };
    let mut objects = ObjectTable::default();
    let id = objects.insert(Object::Gaussians(data)).unwrap();
    (objects, id, dir)
}

fn fixture(n: usize) -> (Session, Handle, PathBuf) {
    let (objects, id, dir) = data_fixture(n);
    let store =
        Session::new_with_spill_dir(objects, 1, usize::MAX, metadata, Some(dir.clone())).unwrap();
    (store, id, dir)
}

fn begin(s: &Session, id: Handle, n: usize) -> Result<Batch<'_, Data, Data>, Fault> {
    let rev = s.snapshot().state().metadata(id).unwrap().rev;
    s.begin(
        Options {
            if_rev: None,
            reserve_bytes: n * PAGE_BYTES,
            budget_bytes: HISTORY_SPILL_LIMIT,
        },
        &[Step::On(id, rev)],
    )
    .map_err(|e| e.fault)
}
fn visible(s: &Session, id: Handle, v: bool) -> Result<(), Fault> {
    let mut tx = begin(s, id, 0)?;
    tx.step(|e| {
        e.set_visible(v);
        Ok(())
    })
    .unwrap();
    tx.commit().map(|_| ()).map_err(|e| e.fault)
}

fn verify(s: &Session, id: Handle, hot: usize) {
    let root = s.snapshot();
    let Object::Gaussians(data) = root.state().objects().get(id).unwrap() else {
        unreachable!()
    };
    let mut pages = HashSet::new();
    data.collect_pages(&mut pages);
    assert_eq!(
        pages
            .iter()
            .filter(|p| p.weak().upgrade().unwrap().hot())
            .count(),
        hot
    );
    for (i, c) in data.values.iter().enumerate() {
        let expected = ((i + 1) as f32).to_bits();
        assert!(c.values().all(|v| v.unwrap().to_bits() == expected));
    }
    assert_eq!(data.active.words().get(0).unwrap(), u32::MAX);
    assert_eq!(s.usage(), (hot * PAGE_BYTES, 0));
}

fn pause(
    s: &Session,
) -> (
    mpsc::Receiver<PathBuf>,
    mpsc::Sender<()>,
    mpsc::Receiver<()>,
) {
    let (notify, arrived) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let release = Mutex::new(release);
    let (waiting, wait) = mpsc::channel();
    let queue = s.lock().spill.queue();
    let mut b = queue.book.lock().unwrap();
    b.waiting = Some(waiting);
    b.hook = Some(Arc::new(move |path, written| {
        if written {
            notify.send(path.to_owned()).unwrap();
            release
                .lock()
                .unwrap()
                .recv_timeout(TIMEOUT)
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    }));
    (arrived, resume, wait)
}

#[test]
#[ignore = "allocates real 144/192 MiB page sets"]
fn async_exact_watermark_wait_admit_and_reject() {
    let (s, id, dir) = fixture(WATER - 1);
    visible(&s, id, false).unwrap();
    assert_eq!(
        s.spill_stats().retained_bytes,
        HISTORY_SPILL_TRIGGER - PAGE_BYTES
    );
    assert_eq!(s.spill_stats().pending_pages, 0);
    assert_eq!(s.cold_stats(), (0, 0));
    println!("below={:?}", s.spill_stats());
    drop(s);
    fs::remove_dir(dir).unwrap();
    for extra in [1, 2] {
        let (s, id, dir) = fixture(WATER);
        let (arrived, resume, wait) = pause(&s);
        visible(&s, id, false).unwrap();
        let file = arrived.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().len(), PAGE_BYTES as u64);
        verify(&s, id, WATER);
        let stats = s.spill_stats();
        assert_eq!(
            (
                stats.retained_bytes,
                stats.hidden_bytes,
                stats.pending_pages,
                stats.writes
            ),
            (HISTORY_SPILL_TRIGGER, HISTORY_SPILL_TRIGGER, 1, 0)
        );
        let mut lease = begin(&s, id, LIMIT - WATER).unwrap();
        assert_eq!(
            s.usage(),
            (
                HISTORY_SPILL_TRIGGER,
                HISTORY_SPILL_LIMIT - HISTORY_SPILL_TRIGGER
            )
        );
        println!(
            "after_sync_before_verify={stats:?} exact_reserved={} total={}",
            s.usage().1,
            s.usage().0 + s.usage().1
        );
        thread::scope(|scope| {
            let contender = scope.spawn(|| begin(&s, id, extra));
            wait.recv_timeout(TIMEOUT).unwrap();
            assert!(!contender.is_finished());
            assert_eq!(s.spill_stats().pending_pages, 1);
            resume.send(()).unwrap();
            let result = contender.join().unwrap();
            if extra == 1 {
                assert!(result.is_ok());
                assert_eq!(s.usage().0 + s.usage().1, HISTORY_SPILL_LIMIT);
            } else {
                assert_eq!(result.as_ref().err(), Some(&Fault::ResourceLimit));
            }
            println!(
                "pressure_extra_pages={extra} result={:?} ledger={:?}",
                result.as_ref().err(),
                s.usage()
            );
        });
        lease.cancel();
        s.flush_spills().unwrap();
        verify(&s, id, WATER - 1);
        assert!(!file.exists());
        let file = file.with_extension("cold");
        let stats = s.spill_stats();
        assert_eq!(stats.writes, 1);
        assert_eq!(stats.peak_with_reservations, HISTORY_SPILL_LIMIT);
        assert_eq!(stats.waits, 1);
        println!("verified={stats:?}");
        let before = s.snapshot();
        let full = begin(&s, id, LIMIT - WATER + 1).unwrap();
        assert_eq!(
            s.undo(before.tx_id()).unwrap_err().fault,
            Fault::ResourceLimit
        );
        assert!(Arc::ptr_eq(&before, &s.snapshot()));
        assert_eq!(s.cold_stats(), (1, 0));
        println!(
            "restore_at_cap=ResourceLimit ledger={:?} cold_file_retained={}",
            s.usage(),
            file.exists()
        );
        drop(full);
        let good = fs::read(&file).unwrap();
        fs::write(&file, vec![55; PAGE_BYTES]).unwrap();
        assert_eq!(
            s.undo(before.tx_id()).unwrap_err().fault,
            Fault::Storage(StorageError::ColdCorrupt)
        );
        assert!(Arc::ptr_eq(&before, &s.snapshot()));
        let Object::Gaussians(g) = before.state().objects().get(id).unwrap() else {
            unreachable!()
        };
        assert_eq!(g.verify_pages(), Err(StorageError::ColdCorrupt));
        let errors = g
            .values
            .iter()
            .filter(|c| c.chunks().next().unwrap() == Err(StorageError::ColdCorrupt))
            .count()
            + usize::from(
                g.active.words().chunks().next().unwrap() == Err(StorageError::ColdCorrupt),
            );
        assert_eq!(errors, 1);
        fs::write(&file, good).unwrap();
        s.undo(before.tx_id()).unwrap();
        verify(&s, id, WATER);
        assert_eq!(s.cold_stats(), (1, 1));
        println!(
            "corrupt=ColdCorrupt head_unchanged=true restored={:?}",
            s.spill_stats()
        );
        fs::remove_dir(dir).unwrap();
    }
}

#[test]
#[ignore = "real asynchronous cold I/O at 144 MiB"]
fn async_failures_retain_retry_and_reactivation_cancels_eviction() {
    for error in [StorageError::ColdIo, StorageError::ColdCorrupt] {
        let (s, id, dir) = fixture(WATER);
        let q = s.lock().spill.queue();
        q.book.lock().unwrap().hook = Some(Arc::new(move |path, written| {
            if error == StorageError::ColdIo && !written {
                return Err(std::io::Error::other("injected I/O failure"));
            }
            if written {
                fs::write(path, vec![0; PAGE_BYTES]).unwrap();
            }
            Ok(())
        }));
        visible(&s, id, false).unwrap();
        let committed = s.snapshot();
        assert_eq!(s.flush_spills(), Err(error));
        assert_eq!(s.spill_stats().error, Some(error));
        assert_eq!(s.cold_stats(), (0, 0));
        assert_eq!(
            begin(&s, id, LIMIT - WATER + 1).err(),
            Some(Fault::Storage(error))
        );
        verify(&s, id, WATER);
        assert!(Arc::ptr_eq(&committed, &s.snapshot()));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        println!(
            "failure={error:?} unchanged=true files=0 ledger={:?}",
            s.spill_stats()
        );
        q.book.lock().unwrap().hook = None;
        s.retry_spills();
        s.flush_spills().unwrap();
        verify(&s, id, WATER - 1);
        visible(&s, id, true).unwrap();
        assert_eq!(s.cold_stats(), (1, 1));
        println!("retry={:?}", s.spill_stats());
        fs::remove_dir(dir).unwrap();
    }
    let (s, id, dir) = fixture(WATER);
    let (arrived, resume, _) = pause(&s);
    visible(&s, id, false).unwrap();
    arrived.recv_timeout(TIMEOUT).unwrap();
    visible(&s, id, true).unwrap();
    assert_eq!(s.spill_stats().retained_bytes, 0);
    resume.send(()).unwrap();
    s.flush_spills().unwrap();
    verify(&s, id, WATER);
    assert_eq!(s.cold_stats(), (0, 0));
    println!("reactivated={:?}", s.spill_stats());
    fs::remove_dir(dir).unwrap();
}

#[test]
#[ignore = "real 192 MiB of unique data and a second Store"]
fn async_shared_sessions_exact_cap_and_batch_rollback() {
    let (s, id, dir) = fixture(LIMIT);
    let table = s.snapshot().state().objects().clone();
    assert!(matches!(
        Session::new(table.clone(), 1, HISTORY_SPILL_LIMIT - 1, metadata),
        Err(Fault::ResourceLimit)
    ));
    let other = Session::new(table, 1, HISTORY_SPILL_LIMIT, metadata).unwrap();
    visible(&s, id, false).unwrap();
    s.flush_spills().unwrap();
    assert_eq!(s.spill_stats().retained_bytes, HISTORY_SPILL_LIMIT);
    assert_eq!(other.usage(), (HISTORY_SPILL_LIMIT, 0));
    let before = s.snapshot();
    let mut tx = begin(&s, id, 0).unwrap();
    assert_eq!(
        tx.step(|e| e.write(0, 0, -42.)).unwrap_err().fault,
        Fault::ResourceLimit
    );
    assert!(Arc::ptr_eq(&before, &s.snapshot()));
    assert_eq!(s.spill_stats().peak_retained_bytes, HISTORY_SPILL_LIMIT);
    assert_eq!(begin(&other, id, 1).err(), Some(Fault::ResourceLimit));
    println!(
        "shared_exact_cap={:?} other={:?} growth=ResourceLimit",
        s.spill_stats(),
        other.usage()
    );
    fs::remove_dir(dir).unwrap();
}

#[test]
#[ignore = "full COW batch and a discarded redo branch during async verification"]
fn async_pending_cow_undo_cancel_and_fork() {
    let (s, id, dir) = fixture(WATER);
    let (arrived, resume, _) = pause(&s);
    let mut edit = begin(&s, id, WATER).unwrap();
    edit.step(|e| {
        for i in 0..WATER - 1 {
            e.write(i, 0, -1.)?;
        }
        e.delete_splat(1)?;
        Ok(())
    })
    .unwrap();
    edit.commit().unwrap();
    arrived.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(s.spill_stats().pending_pages, 1);
    assert_eq!(s.usage(), (2 * HISTORY_SPILL_TRIGGER, 0));
    s.undo(s.snapshot().tx_id()).unwrap();
    let mut cancel = begin(&s, id, 1).unwrap();
    cancel
        .step(|e| {
            e.set_visible(false);
            e.write(0, 0, -2.)
        })
        .unwrap();
    cancel.cancel();
    assert_eq!(s.snapshot().redo_len(), 1);
    let mut fork = begin(&s, id, 0).unwrap();
    fork.step(|e| {
        e.rename("fork");
        Ok(())
    })
    .unwrap();
    fork.commit().unwrap();
    assert_eq!(s.snapshot().redo_len(), 0);
    assert_eq!(s.spill_stats().pending_pages, 1);
    resume.send(()).unwrap();
    s.flush_spills().unwrap();
    verify(&s, id, WATER);
    assert_eq!(s.cold_stats(), (0, 0));
    fs::remove_dir(dir).unwrap();
    println!(
        "cancel_preserves_redo=true fork_files=0 stats={:?}",
        s.spill_stats()
    );
}

#[path = "l4.rs"]
mod l4;
