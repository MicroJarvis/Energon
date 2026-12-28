use super::*;
use crate::idempotency::{CanonicalPlan, Interrupt, Status};
use crate::transaction::Direction;
use std::{error::Error, fmt::Debug, sync::Barrier};

type Test<T = ()> = Result<T, Box<dyn Error>>;

fn checked<T>(result: Result<T, impl Debug>) -> Test<T> {
    result.map_err(|e| format!("{e:?}").into())
}

fn fixture_with_quota(n: usize, quota: usize) -> Test<(Session, Handle, PathBuf)> {
    let (objects, id, dir) = data_fixture(n);
    let store = checked(Session::new_with_spill_quota(
        objects,
        1,
        usize::MAX,
        metadata,
        Some(dir.clone()),
        quota,
    ))?;
    Ok((store, id, dir))
}

fn files(dir: &PathBuf) -> Test<Vec<PathBuf>> {
    Ok(fs::read_dir(dir)?
        .map(|e| e.map(|f| f.path()))
        .collect::<Result<_, _>>()?)
}

fn rename(s: &Session, id: Handle, name: &str) -> Test {
    let mut edit = checked(begin(s, id, 0))?;
    checked(edit.step(|e| {
        e.rename(name);
        Ok(())
    }))?;
    checked(edit.commit())?;
    Ok(())
}

#[test]
fn quota_rejection_preserves_redo_and_refunds_whole_plan() -> Test {
    let (s, id, dir) = fixture_with_quota(WATER + 1, PAGE_BYTES)?;
    rename(&s, id, "a")?;
    rename(&s, id, "b")?;
    checked(s.undo(s.snapshot().tx_id()))?;
    let root = s.snapshot();
    assert_eq!((root.undo_len(), root.redo_len()), (1, 1));
    assert_eq!(
        visible(&s, id, false),
        Err(Fault::Storage(StorageError::ColdQuota))
    );
    assert!(Arc::ptr_eq(&root, &s.snapshot()));
    let d = s.spill_stats().disk;
    assert_eq!((d.live, d.reserved, d.peak), (0, 0, PAGE_BYTES));
    assert!(files(&dir)?.is_empty());
    println!("required=32768 refused=ColdQuota root=same undo=1 redo=1 disk={d:?} files=[]");
    checked(s.redo(root.tx_id()))?;
    assert_eq!(
        s.snapshot().state().metadata(id).ok_or("metadata")?.name,
        "b"
    );
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn partial_enospc_collision_validation_and_stale_completion() -> Test {
    let (s, id, dir) = fixture_with_quota(WATER, PAGE_BYTES)?;
    let q = s.lock().spill.queue();
    for mode in ["ENOSPC", "collision", "checksum"] {
        q.book.lock().map_err(|_| "book")?.hook = Some(Arc::new(move |path, written| {
            if !written && mode == "ENOSPC" {
                assert_eq!(fs::metadata(path)?.len(), PAGE_BYTES as u64 / 2);
                return Err(std::io::Error::from_raw_os_error(28));
            }
            if written && mode == "collision" {
                fs::write(path.with_extension("cold"), b"unrelated")?;
            }
            if written && mode == "checksum" {
                fs::write(path, [0; PAGE_BYTES])?;
            }
            Ok(())
        }));
        checked(visible(&s, id, false))?;
        let root = s.snapshot();
        let error = if mode == "checksum" {
            StorageError::ColdCorrupt
        } else {
            StorageError::ColdIo
        };
        assert_eq!(s.flush_spills(), Err(error));
        let d = s.spill_stats().disk;
        assert_eq!((d.live, d.reserved, d.peak), (0, 0, PAGE_BYTES));
        let mut blocked = checked(begin(&s, id, 0))?;
        checked(blocked.step(|e| {
            e.rename("blocked");
            Ok(())
        }))?;
        assert_eq!(
            blocked.commit().err().map(|e| e.fault),
            Some(Fault::Storage(error))
        );
        assert!(Arc::ptr_eq(&root, &s.snapshot()));
        let entries = files(&dir)?;
        if mode == "collision" {
            assert_eq!(entries.len(), 1);
            assert_eq!(fs::read(&entries[0])?, b"unrelated");
            fs::remove_file(&entries[0])?;
        } else {
            assert!(entries.is_empty());
        }
        println!("injection={mode} error={error:?} root=same files={entries:?} disk={d:?}");
        q.book.lock().map_err(|_| "book")?.hook = None;
        s.retry_spills();
        checked(s.flush_spills())?;
        assert_eq!(s.spill_stats().disk.live, PAGE_BYTES);
        checked(visible(&s, id, true))?;
        assert_eq!(s.spill_stats().disk.live, 0);
        assert!(files(&dir)?.is_empty());
    }

    // Invalidate a half-written job, reactivate and hide again. The old
    // error must neither poison nor free the replacement.
    let (tx, rx) = mpsc::channel();
    let resume = Arc::new(Barrier::new(2));
    let gate = resume.clone();
    q.book.lock().map_err(|_| "book")?.hook = Some(Arc::new(move |path, written| {
        if !written {
            tx.send(path.to_owned()).map_err(std::io::Error::other)?;
            gate.wait();
            return Err(std::io::Error::other("obsolete job"));
        }
        Ok(())
    }));
    checked(visible(&s, id, false))?;
    let partial = rx.recv_timeout(TIMEOUT)?;
    let held = s.spill_stats().disk;
    let half = fs::metadata(&partial)?.len();
    q.book.lock().map_err(|_| "book")?.hook = None;
    let show = visible(&s, id, true);
    let hide = visible(&s, id, false);
    resume.wait();
    checked(show)?;
    checked(hide)?;
    checked(s.flush_spills())?;
    assert_eq!(half, 8192);
    assert_eq!((held.live, held.reserved), (0, PAGE_BYTES));
    assert!(!partial.exists());
    assert_eq!(files(&dir)?.len(), 1);
    assert_eq!(s.spill_stats().disk.live, PAGE_BYTES);
    let pinned = s.snapshot();
    drop(s);
    assert_eq!(q.quota.usage().live, PAGE_BYTES);
    drop(pinned);
    assert!(files(&dir)?.is_empty());
    assert_eq!(q.quota.usage().live, 0);
    println!(
        "cancelled_at={half} held={held:?} replacement=verified last_drop={:?} files=[]",
        q.quota.usage()
    );
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn later_read_failure_and_cancel_do_not_install_a_prefix() -> Test {
    let (s, id, dir) = fixture_with_quota(WATER + 2, 3 * PAGE_BYTES)?;
    let plan = CanonicalPlan {
        tool: "eval".into(),
        parameters: vec![1],
        steps: vec![Step::On(id, 1)],
        options: Options {
            if_rev: None,
            reserve_bytes: 0,
            budget_bytes: 0,
        },
    };
    let batch = checked(s.begin_request("session", "hide", plan))?;
    let result = checked(batch.step(|e| {
        e.set_visible(false);
        Ok(())
    }))?
    .commit(1);
    let head = result.committed().ok_or("missing commit")?.tx_id;
    checked(s.flush_spills())?;
    let q = s.lock().spill.queue();
    let root = s.snapshot();
    let blocks = files(&dir)?
        .into_iter()
        .map(|p| fs::read(&p).map(|bytes| (p, bytes)))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(blocks.len(), 3);
    for key in ["later", "cancel"] {
        let gate = Arc::new(Barrier::new(2));
        let wait = gate.clone();
        q.book.lock().map_err(|_| "book")?.after_read = Some(Arc::new(move |verified| {
            if verified == 1 {
                wait.wait();
                wait.wait();
            }
        }));
        let status = thread::scope(|scope| -> Test<Status> {
            let reader = scope.spawn(|| s.tx_request("session", key, Direction::Undo, head));
            gate.wait();
            if key == "later" {
                for (path, _) in &blocks {
                    fs::write(path, [1])?;
                }
            } else {
                assert_eq!(
                    s.interrupt("session", key, Interrupt::Cancel),
                    Some(Status::InFlight)
                );
            }
            gate.wait();
            reader.join().map_err(|_| "reader".into())
        })?;
        q.book.lock().map_err(|_| "book")?.after_read = None;
        assert_eq!(
            status.error(),
            Some((
                if key == "later" {
                    "cold_corrupt"
                } else {
                    "cancelled"
                },
                1
            ))
        );
        let h = s.history_stats();
        assert_eq!(h.last.verified, if key == "later" { 1 } else { 3 });
        assert_eq!(status, s.tx_request("session", key, Direction::Undo, head));
        assert_eq!(h, s.history_stats());
        assert!(Arc::ptr_eq(&root, &s.snapshot()));
        assert_eq!(s.cold_stats(), (3, 0));
        assert_eq!(s.spill_stats().disk.live, 3 * PAGE_BYTES);
        println!("{key} status={status:?} stats={h:?} root=same installed=0");
        for (path, bytes) in &blocks {
            fs::write(path, bytes)?;
        }
    }
    let status = s.tx_request("session", "retry", Direction::Undo, head);
    let report = status
        .committed()
        .and_then(|c| c.recovery)
        .ok_or("missing recovery")?;
    assert_eq!((report.attempted, report.verified), (3, 3));
    assert_eq!(
        status,
        s.tx_request("session", "retry", Direction::Undo, head)
    );
    assert_eq!(s.history_stats().cold_undo, 1);
    verify(&s, id, WATER + 2);
    assert!(files(&dir)?.is_empty());
    println!("retry={report:?} disk={:?} files=[]", s.spill_stats().disk);
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn failed_unlink_stays_charged_until_cleanup() -> Test {
    let (s, _, dir) = fixture_with_quota(1, PAGE_BYTES)?;
    let queue = s.lock().spill.queue();
    let mut lease = checked(queue.quota.reserve(PAGE_BYTES))?;
    lease.publish();
    let path = dir.join("blocked");
    fs::create_dir(&path)?;
    lease.remove(path.clone(), None);
    drop(lease);
    assert_eq!(s.flush_spills(), Err(StorageError::ColdIo));
    assert_eq!(s.spill_stats().disk.reserved, PAGE_BYTES);
    assert!(matches!(
        queue.quota.reserve(PAGE_BYTES),
        Err(StorageError::ColdIo)
    ));
    fs::remove_dir(&path)?;
    checked(s.flush_spills())?;
    assert_eq!(s.spill_stats().disk.reserved, 0);
    println!(
        "unlink=ColdIo retained={PAGE_BYTES} retry={:?} files=[]",
        s.spill_stats().disk
    );
    fs::remove_dir(dir)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn cached_write_failure_does_not_skip_unlink() -> Test {
    use std::os::unix::fs::PermissionsExt;
    let (s, id, dir) = fixture_with_quota(WATER, PAGE_BYTES)?;
    let q = s.lock().spill.queue();
    let private = dir.clone();
    q.book.lock().map_err(|_| "book")?.hook = Some(Arc::new(move |path, written| {
        if written {
            fs::write(path, [0])?;
            fs::set_permissions(&private, fs::Permissions::from_mode(0o500))?;
        }
        Ok(())
    }));
    checked(visible(&s, id, false))?;
    let root = s.snapshot();
    let first = s.flush_spills();
    let before = s.spill_stats();
    let second = s.flush_spills();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    assert_eq!(first, Err(StorageError::ColdIo));
    assert_eq!(first, second);
    assert_eq!(before.error, Some(StorageError::ColdCorrupt));
    assert_eq!(before.cleanup_error, Some(StorageError::ColdIo));
    assert_eq!((before.disk.live, before.disk.reserved), (0, PAGE_BYTES));
    assert_eq!(files(&dir)?.len(), 1);
    assert_eq!(s.flush_spills(), Err(StorageError::ColdCorrupt));
    let after = s.spill_stats();
    assert_eq!(after.error, before.error);
    assert_eq!(after.cleanup_error, None);
    assert_eq!((after.disk.live, after.disk.reserved), (0, 0));
    assert!(files(&dir)?.is_empty());
    assert!(Arc::ptr_eq(&root, &s.snapshot()));
    println!(
        "cached={:?} unlink={:?} before={:?} repaired={:?} files=[]",
        before.error, before.cleanup_error, before.disk, after.disk
    );
    q.book.lock().map_err(|_| "book")?.hook = None;
    s.retry_spills();
    checked(s.flush_spills())?;
    assert_eq!(s.spill_stats().disk.live, PAGE_BYTES);
    drop(root);
    checked(s.close())?;
    assert_eq!(q.quota.usage().live, 0);
    fs::remove_dir(dir)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn earlier_detached_block_survives_later_unlink_failure() -> Test {
    use std::os::unix::fs::PermissionsExt;
    let (s, id, dir) = fixture_with_quota(WATER + 1, 2 * PAGE_BYTES)?;
    checked(visible(&s, id, false))?;
    checked(s.flush_spills())?;
    let root = s.snapshot();
    let Object::Gaussians(data) = checked(root.state().objects().get(id))? else {
        return Err("object".into());
    };
    let mut pages = HashSet::new();
    data.collect_pages(&mut pages);
    let cold: Vec<_> = pages
        .into_iter()
        .filter_map(|page| page.weak().upgrade())
        .filter(|page| !page.hot())
        .collect();
    assert_eq!(cold.len(), 2);
    {
        let mut first = checked(cold[0].stage())?;
        let mut second = checked(cold[1].stage())?;
        checked(first.exclusive().ok_or("shared first")?.detach())?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500))?;
        let result = second.exclusive().ok_or("shared second")?.detach();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        assert_eq!(result, Err(StorageError::ColdIo));
    }
    for _ in 0..2 {
        for page in &cold {
            assert!(!page.hot());
            checked(page.verify())?;
        }
    }
    let d = s.spill_stats().disk;
    assert_eq!((d.live, d.reserved), (2 * PAGE_BYTES, 0));
    assert_eq!(files(&dir)?.len(), 1);
    assert!(Arc::ptr_eq(&root, &s.snapshot()));
    checked(s.undo(root.tx_id()))?;
    assert_eq!(s.spill_stats().disk.live, 0);
    assert!(files(&dir)?.is_empty());
    println!(
        "second unlink failed charged={d:?} reread=2x2 retry={:?} files=[]",
        s.spill_stats().disk
    );
    fs::remove_dir(dir)?;
    Ok(())
}
