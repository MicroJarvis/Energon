//! One session, one ledger. A non-cloneable lease moves from the queue to
//! the staging file, then to the shared cold allocation until its last read.
use crate::{PAGE_BYTES, StorageError};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

pub const SPILL_QUOTA: usize = 2 * 1024 * 1024 * 1024;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskUsage {
    pub limit: usize,
    pub reserved: usize,
    pub live: usize,
    pub peak: usize,
}

pub(crate) struct Quota {
    usage: Mutex<DiskUsage>,
    // A failed unlink must not create unmetered disk space. Retain the
    // charge and retry only the names we created, never sweep a directory.
    pending: Mutex<Vec<(Vec<PathBuf>, usize)>>,
}

impl Quota {
    pub fn new(limit: usize) -> Result<Arc<Self>, StorageError> {
        if limit > SPILL_QUOTA {
            return Err(StorageError::ColdQuota);
        }
        Ok(Arc::new(Self {
            usage: Mutex::new(DiskUsage {
                limit,
                ..Default::default()
            }),
            pending: Mutex::default(),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, DiskUsage> {
        self.usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn usage(&self) -> DiskUsage {
        *self.lock()
    }

    pub fn cleanup_error(&self) -> Option<StorageError> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (!pending.is_empty()).then_some(StorageError::ColdIo)
    }

    pub fn cleanup(&self) -> Result<(), StorageError> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain_mut(|(paths, bytes)| {
            paths.retain(unlink_failed);
            if paths.is_empty() {
                self.lock().reserved -= *bytes;
                false
            } else {
                true
            }
        });
        if pending.is_empty() {
            Ok(())
        } else {
            Err(StorageError::ColdIo)
        }
    }

    pub fn reserve(self: &Arc<Self>, len: usize) -> Result<Lease, StorageError> {
        self.cleanup()?;
        let bytes = len
            .checked_next_multiple_of(PAGE_BYTES)
            .ok_or(StorageError::ColdQuota)?;
        let mut d = self.lock();
        if bytes > d.limit - d.live - d.reserved {
            return Err(StorageError::ColdQuota);
        }
        d.reserved += bytes;
        d.peak = d.peak.max(d.live + d.reserved);
        Ok(Lease {
            quota: self.clone(),
            bytes,
            live: false,
            backing: None,
        })
    }
}

fn unlink_failed(path: &PathBuf) -> bool {
    matches!(fs::remove_file(path), Err(e) if e.kind() != std::io::ErrorKind::NotFound)
}

impl Drop for Quota {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            use std::io::Write;
            // Library clients may drop the last snapshot after its Store.
            let _ = writeln!(
                std::io::stderr(),
                "{}: could not delete session spill files",
                error.code()
            );
        }
    }
}

pub(crate) struct Lease {
    quota: Arc<Quota>,
    bytes: usize,
    live: bool,
    // A transferred block remains charged by this job until removal. A
    // skipped job or a cleared queue must retire it just like a writer.
    backing: Option<PathBuf>,
}

impl Lease {
    pub fn remove(&mut self, path: PathBuf, alias: Option<PathBuf>) {
        let mut paths = Vec::new();
        if unlink_failed(&path) {
            paths.push(path);
        }
        if let Some(other) = alias.filter(unlink_failed) {
            paths.push(other);
        }
        if !paths.is_empty() {
            let mut pending = self
                .quota
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut d = self.quota.lock();
            if self.live {
                d.live -= self.bytes;
                d.reserved += self.bytes;
            }
            pending.push((paths, self.bytes));
            self.bytes = 0;
        }
    }

    // Move a live block directly into a new reservation. No interval
    // exists in which another writer could acquire the same bytes.
    pub fn transfer(&mut self, backing: PathBuf) -> Self {
        let mut d = self.quota.lock();
        d.live -= self.bytes;
        d.reserved += self.bytes;
        Self {
            quota: self.quota.clone(),
            bytes: std::mem::take(&mut self.bytes),
            live: false,
            backing: Some(backing),
        }
    }

    // Reserve the destination name exclusively. Only an empty file we
    // created can be replaced. Failed cleanup of that zero-byte placeholder
    // uses the same retry list as a failed staging-file unlink.
    pub fn relocate(&self, from: &std::path::Path, to: PathBuf) -> Result<PathBuf, StorageError> {
        let mut placeholder = self.quota.reserve(0)?;
        drop(fs::File::create_new(&to).map_err(|_| StorageError::ColdIo)?);
        if fs::rename(from, &to).is_err() {
            placeholder.remove(to, None);
            return Err(StorageError::ColdIo);
        }
        Ok(to)
    }

    pub fn retire_backing(&mut self) -> Result<(), StorageError> {
        if let Some(path) = &self.backing {
            fs::remove_file(path).map_err(|_| StorageError::ColdIo)?;
            self.backing = None;
        }
        Ok(())
    }

    pub fn publish(&mut self) {
        let mut d = self.quota.lock();
        d.reserved -= self.bytes;
        d.live += self.bytes;
        self.live = true;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(path) = self.backing.take() {
            self.remove(path, None);
        }
        let mut d = self.quota.lock();
        if self.live {
            d.live -= self.bytes;
        } else {
            d.reserved -= self.bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn l4_boundaries_and_concurrent_last_block() -> Result<(), StorageError> {
        assert_eq!(SPILL_QUOTA, 2_147_483_648);
        assert!(matches!(
            Quota::new(SPILL_QUOTA + 1),
            Err(StorageError::ColdQuota)
        ));
        let q = Quota::new(SPILL_QUOTA)?;
        let full = q.reserve(SPILL_QUOTA)?;
        assert!(matches!(q.reserve(1), Err(StorageError::ColdQuota)));
        drop(full);
        assert!(matches!(
            q.reserve(usize::MAX),
            Err(StorageError::ColdQuota)
        ));
        assert_eq!(q.usage().reserved, 0);
        println!("ceiling={:?}", q.usage());
        let q = Quota::new(2 * PAGE_BYTES - 1)?;
        assert!(matches!(
            q.reserve(PAGE_BYTES + 1),
            Err(StorageError::ColdQuota)
        ));
        let ready = Barrier::new(32);
        let held = Barrier::new(32);
        let wins = std::sync::atomic::AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..32 {
                scope.spawn(|| {
                    ready.wait();
                    let claim = q.reserve(1);
                    if claim.is_ok() {
                        wins.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    held.wait();
                    drop(claim);
                });
            }
        });
        let wins = wins.into_inner();
        assert_eq!(wins, 1);
        let mut lease = q.reserve(PAGE_BYTES)?;
        lease.publish();
        assert_eq!(q.usage().live, PAGE_BYTES);
        assert!(matches!(q.reserve(1), Err(StorageError::ColdQuota)));
        drop(lease);
        let usage = q.usage();
        assert_eq!((usage.live, usage.reserved, usage.peak), (0, 0, PAGE_BYTES));
        println!(
            "contenders=32 wins={wins} rejected={} final={usage:?}",
            32 - wins
        );
        Ok(())
    }
}
