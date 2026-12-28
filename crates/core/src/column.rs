//! Clones share the table and all its pages. Mutation detaches only shared
//! allocations. Page slices never include padding, even on the last page.

use crate::StorageError;
use std::{
    fs::{self, File},
    hash::{Hash, Hasher},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

mod patch;
pub use patch::PagePatch;

pub const PAGE_BYTES: usize = 16 * 1024;
pub const PAGE_LEN: usize = PAGE_BYTES / size_of::<f32>();

mod sealed {
    pub trait Scalar {}
    impl Scalar for f32 {}
    impl Scalar for u32 {}
}

/// Only the two 32-bit storage types have the required page layout.
pub trait Scalar: sealed::Scalar + Copy + Default + Send + Sync + 'static {
    fn encode(self) -> [u8; 4];
    fn decode(bytes: [u8; 4]) -> Self;
}
impl Scalar for f32 {
    fn encode(self) -> [u8; 4] {
        self.to_ne_bytes()
    }
    fn decode(bytes: [u8; 4]) -> Self {
        Self::from_ne_bytes(bytes)
    }
}
impl Scalar for u32 {
    fn encode(self) -> [u8; 4] {
        self.to_ne_bytes()
    }
    fn decode(bytes: [u8; 4]) -> Self {
        Self::from_ne_bytes(bytes)
    }
}

#[derive(Clone)]
#[repr(align(64))]
struct Page<T>([T; PAGE_LEN]);

// Allocation is the stable identity. Neither the background queue nor the
// accounting index owns it. Refund only after the payload has been dropped.
struct Allocation<T>(Mutex<Slot<T>>);

struct Slot<T> {
    data: PageData<T>,
    charge: Charge,
}

enum PageData<T> {
    Hot(Box<Page<T>>),
    Cold(Arc<ColdPage>),
}

#[derive(Default)]
struct Charge(Vec<Weak<AtomicUsize>>);

impl Drop for Charge {
    fn drop(&mut self) {
        for counter in self.0.iter().filter_map(Weak::upgrade) {
            counter.fetch_sub(PAGE_BYTES, Ordering::Release);
        }
    }
}

impl<T: Clone> Clone for Allocation<T> {
    fn clone(&self) -> Self {
        let data = match &self.0.lock().unwrap().data {
            PageData::Hot(page) => PageData::Hot(page.clone()),
            PageData::Cold(page) => PageData::Cold(page.clone()),
        };
        Self(Mutex::new(Slot {
            data,
            charge: Charge::default(),
        }))
    }
}

impl<T: Scalar> Allocation<T> {
    fn filled(value: T) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Slot {
            data: PageData::Hot(Box::new(Page([value; PAGE_LEN]))),
            charge: Charge::default(),
        })))
    }

    // Snapshot reads stream cold data into caller scratch. Only Store can
    // install a resident copy, after admission under both limits.
    fn read<R>(&self, f: impl FnOnce(&[T]) -> R) -> Result<R, StorageError> {
        let slot = self.0.lock().unwrap();
        match &slot.data {
            PageData::Hot(page) => Ok(f(&page.0)),
            PageData::Cold(cold) => {
                let cold = cold.clone();
                drop(slot);
                Ok(f(&cold.decode::<T>()?.0))
            }
        }
    }

    fn get(&self, offset: usize) -> Result<T, StorageError> {
        self.read(|values| values[offset])
    }

    fn write(&mut self, offset: usize, values: &[T]) -> Result<(), StorageError> {
        let slot = self.0.get_mut().unwrap();
        if let PageData::Cold(cold) = &slot.data {
            slot.data = PageData::Hot(cold.decode()?);
        }
        let PageData::Hot(page) = &mut slot.data else {
            unreachable!()
        };
        page.0[offset..offset + values.len()].copy_from_slice(values);
        Ok(())
    }
}

pub(crate) struct ColdPage {
    path: PathBuf,
    checksum: u64,
    lease: crate::quota::Lease,
    alias: Option<PathBuf>,
}

impl Drop for ColdPage {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            self.lease
                .remove(std::mem::take(&mut self.path), self.alias.take());
        }
    }
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(14695981039346656037u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(1099511628211)
    })
}

impl ColdPage {
    // Same-volume, exclusive publication. A hard link aliases the verified
    // inode without copying or replacing an existing destination.
    pub(crate) fn write(
        directory: &Path,
        bytes: &[u8],
        mut lease: crate::quota::Lease,
        #[cfg(test)] hook: &dyn Fn(&Path, bool) -> std::io::Result<()>,
    ) -> Result<Self, StorageError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if bytes.len() != PAGE_BYTES {
            return Err(StorageError::ColdCorrupt);
        }
        let io = |_| StorageError::ColdIo;
        // The queued lease owns any exchanged block. Never create a
        // staging file until its previous payload is gone.
        lease.retire_backing()?;
        fs::create_dir_all(directory).map_err(io)?;
        let (path, mut file) = loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!("energon-{}-{id}.part", std::process::id()));
            if path.with_extension("cold").try_exists().map_err(io)? {
                continue;
            }
            match File::create_new(&path) {
                Ok(file) => break (path, file),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io(e)),
            }
        };
        let mut cold = Self {
            path,
            checksum: checksum(bytes),
            lease,
            alias: None,
        };
        let (first, rest) = bytes.split_at(PAGE_BYTES / 2);
        file.write_all(first).map_err(io)?;
        #[cfg(test)]
        hook(&cold.path, false).map_err(io)?;
        file.write_all(rest)
            .and_then(|()| file.sync_all())
            .map_err(io)?;
        drop(file);
        #[cfg(test)]
        hook(&cold.path, true).map_err(io)?;
        if cold.bytes()? != bytes {
            return Err(StorageError::ColdCorrupt);
        }
        let published = cold.path.with_extension("cold");
        fs::hard_link(&cold.path, &published).map_err(io)?;
        if let Err(error) = fs::remove_file(&cold.path) {
            cold.alias = Some(published);
            return Err(io(error));
        }
        cold.path = published;
        Ok(cold)
    }

    // Keep a valid, named cold file throughout preparation. A same-directory
    // rename atomically vacates the old name without pinning an open inode.
    // The slot lock and Arc::get_mut exclude both readers and detached COW.
    pub(crate) fn relocate(&mut self, to: PathBuf) -> Result<PathBuf, StorageError> {
        let next = self.lease.relocate(&self.path, to)?;
        Ok(std::mem::replace(&mut self.path, next))
    }

    pub(crate) fn prepare_exchange(&mut self) -> Result<PathBuf, StorageError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = self
            .path
            .with_file_name(format!("energon-{}-exchange-{id}.cold", std::process::id()));
        self.relocate(path)
    }

    pub(crate) fn transfer(&mut self) -> crate::quota::Lease {
        self.lease.transfer(std::mem::take(&mut self.path))
    }

    fn bytes(&self) -> Result<Vec<u8>, StorageError> {
        let mut bytes = Vec::with_capacity(PAGE_BYTES + 1);
        File::open(&self.path)
            .and_then(|f| f.take(PAGE_BYTES as u64 + 1).read_to_end(&mut bytes))
            .map_err(|_| StorageError::ColdIo)?;
        if bytes.len() != PAGE_BYTES || checksum(&bytes) != self.checksum {
            return Err(StorageError::ColdCorrupt);
        }
        Ok(bytes)
    }

    fn decode<T: Scalar>(&self) -> Result<Box<Page<T>>, StorageError> {
        let bytes = self.bytes()?;
        let mut page = Box::new(Page([T::default(); PAGE_LEN]));
        for (value, chunk) in page.0.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *value = T::decode(*chunk);
        }
        Ok(page)
    }
}

pub(crate) type WeakPage = Weak<dyn Frame>;
// Staging keeps the slot locked until either abort or install. Both
// snapshot reads and detached COW allocations clone the Arc under this
// same lock. A previously cloned Arc also prevents exclusive access.
pub(crate) trait Staged {
    fn exclusive(&mut self) -> Option<&mut ColdPage>;
    fn install(self: Box<Self>, counter: &Arc<AtomicUsize>);
}

struct Restore<'a, T> {
    slot: MutexGuard<'a, Slot<T>>,
    page: Box<Page<T>>,
}

impl<T> Staged for Restore<'_, T> {
    fn exclusive(&mut self) -> Option<&mut ColdPage> {
        match &mut self.slot.data {
            PageData::Cold(cold) => Arc::get_mut(cold),
            PageData::Hot(_) => None,
        }
    }

    fn install(mut self: Box<Self>, counter: &Arc<AtomicUsize>) {
        self.slot.data = PageData::Hot(self.page);
        counter.fetch_add(PAGE_BYTES, Ordering::Relaxed);
        self.slot.charge.0.push(Arc::downgrade(counter));
    }
}

pub(crate) trait Frame: Send + Sync {
    fn hot(&self) -> bool;
    fn eligible(&self) -> bool;
    fn encode(&self) -> Option<Vec<u8>>;
    fn evict(&self, cold: ColdPage) -> bool;
    fn verify(&self) -> Result<(), StorageError>;
    fn stage(&self) -> Result<Box<dyn Staged + '_>, StorageError>;
    fn register(&self, counter: &Arc<AtomicUsize>) -> bool;
    fn unregister(&self, counter: &Arc<AtomicUsize>);
}

impl<T: Scalar> Frame for Allocation<T> {
    fn eligible(&self) -> bool {
        let s = self.0.lock().unwrap();
        matches!(s.data, PageData::Hot(_))
            && s.charge.0.iter().filter(|w| w.strong_count() > 0).count() == 1
    }
    fn hot(&self) -> bool {
        matches!(self.0.lock().unwrap().data, PageData::Hot(_))
    }
    fn encode(&self) -> Option<Vec<u8>> {
        let slot = self.0.lock().unwrap();
        let PageData::Hot(page) = &slot.data else {
            return None;
        };
        let mut bytes = Vec::with_capacity(PAGE_BYTES);
        for value in &page.0 {
            bytes.extend_from_slice(&value.encode());
        }
        Some(bytes)
    }
    fn evict(&self, mut cold: ColdPage) -> bool {
        let mut slot = self.0.lock().unwrap();
        // A different session may have registered this page during I/O.
        slot.charge.0.retain(|w| w.strong_count() != 0);
        if slot.charge.0.len() != 1 || !matches!(slot.data, PageData::Hot(_)) {
            return false;
        }
        cold.lease.publish();
        slot.data = PageData::Cold(Arc::new(cold));
        slot.charge = Charge::default();
        true
    }
    fn verify(&self) -> Result<(), StorageError> {
        if let PageData::Cold(cold) = &self.0.lock().unwrap().data {
            cold.bytes()?;
        }
        Ok(())
    }
    fn stage(&self) -> Result<Box<dyn Staged + '_>, StorageError> {
        let slot = self.0.lock().map_err(|_| StorageError::ColdIo)?;
        let PageData::Cold(cold) = &slot.data else {
            return Err(StorageError::ColdIo);
        };
        let page = cold.decode::<T>()?;
        Ok(Box::new(Restore { slot, page }))
    }
    fn register(&self, counter: &Arc<AtomicUsize>) -> bool {
        let mut slot = self.0.lock().unwrap();
        if !matches!(slot.data, PageData::Hot(_)) {
            return false;
        }
        let weak = Arc::downgrade(counter);
        slot.charge.0.retain(|w| w.strong_count() != 0);
        if !slot.charge.0.iter().any(|w| w.ptr_eq(&weak)) {
            counter.fetch_add(PAGE_BYTES, Ordering::Relaxed);
            slot.charge.0.push(weak);
        }
        true
    }
    fn unregister(&self, counter: &Arc<AtomicUsize>) {
        let mut slot = self.0.lock().unwrap();
        let weak = Arc::downgrade(counter);
        slot.charge.0.retain(|w| {
            if w.ptr_eq(&weak) {
                counter.fetch_sub(PAGE_BYTES, Ordering::Release);
                false
            } else {
                true
            }
        });
    }
}

trait Identity: Send + Sync {
    fn key(&self) -> usize;
    fn weak(&self) -> WeakPage;
}
impl<T: Scalar> Identity for Arc<Allocation<T>> {
    fn key(&self) -> usize {
        Arc::as_ptr(self).addr()
    }
    fn weak(&self) -> WeakPage {
        let weak: Weak<Allocation<T>> = Arc::downgrade(self);
        weak
    }
}

/// A physical allocation, comparable across columns and masks.
#[derive(Clone, Copy)]
pub struct PageId<'a>(&'a dyn Identity);
impl std::fmt::Debug for PageId<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PageId").field(&self.key()).finish()
    }
}
impl PartialEq for PageId<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for PageId<'_> {}
impl Hash for PageId<'_> {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.key().hash(h)
    }
}
impl PageId<'_> {
    pub(crate) fn key(self) -> usize {
        self.0.key()
    }
    pub(crate) fn weak(self) -> WeakPage {
        self.0.weak()
    }
    pub fn verify(self) -> Result<(), StorageError> {
        self.weak().upgrade().unwrap().verify()
    }
}

#[derive(Clone, Default)]
pub struct Column<T: Scalar> {
    pages: Arc<Vec<Arc<Allocation<T>>>>,
    len: usize,
}

impl<T: Scalar> Column<T> {
    pub fn filled(len: usize, value: T) -> Self {
        let pages = (0..len.div_ceil(PAGE_LEN))
            .map(|_| Allocation::filled(value))
            .collect();
        Self {
            pages: Arc::new(pages),
            len,
        }
    }

    pub fn from_slice(values: &[T]) -> Self {
        let mut column = Self::default();
        column.extend_from_slice(values).expect("new column");
        column
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Contiguous, read-only chunks for upload, in row order.
    pub fn chunks(&self) -> impl ExactSizeIterator<Item = Result<Vec<T>, StorageError>> {
        self.pages.iter().enumerate().map(|(i, page)| {
            let len = (self.len - i * PAGE_LEN).min(PAGE_LEN);
            page.read(|v| v[..len].to_vec())
        })
    }

    /// Iterate scalars without silently flattening a failed page into zero rows.
    pub fn values(&self) -> impl Iterator<Item = Result<T, StorageError>> {
        let mut chunks = self.chunks();
        let mut current = Vec::new().into_iter();
        std::iter::from_fn(move || {
            loop {
                if let Some(v) = current.next() {
                    return Some(Ok(v));
                }
                match chunks.next()? {
                    Ok(values) => current = values.into_iter(),
                    Err(error) => return Some(Err(error)),
                }
            }
        })
    }

    /// Collect into caller-owned output. Prefer chunks() to bound scratch.
    pub fn try_chunks(&self) -> Result<Vec<Vec<T>>, StorageError> {
        self.chunks().collect()
    }

    pub fn page_ids(&self) -> impl ExactSizeIterator<Item = PageId<'_>> {
        self.pages.iter().map(|p| PageId(p))
    }

    pub fn get(&self, row: usize) -> Result<T, StorageError> {
        if row >= self.len {
            return Err(StorageError::OutOfBounds);
        }
        self.pages[row / PAGE_LEN].get(row % PAGE_LEN)
    }

    pub fn set(&mut self, row: usize, value: T) -> Result<(), StorageError> {
        self.write(row, &[value])
    }

    // Validate the whole operation before touching the destination or the table.
    fn check(&self, start: usize, count: usize) -> Result<(), StorageError> {
        if start > self.len || count > self.len - start {
            return Err(StorageError::OutOfBounds);
        }
        Ok(())
    }

    pub fn read(&self, mut start: usize, mut out: &mut [T]) -> Result<(), StorageError> {
        self.check(start, out.len())?;
        while !out.is_empty() {
            let offset = start % PAGE_LEN;
            let n = out.len().min(PAGE_LEN - offset);
            self.pages[start / PAGE_LEN]
                .read(|page| out[..n].copy_from_slice(&page[offset..offset + n]))?;
            out = &mut out[n..];
            start += n;
        }
        Ok(())
    }

    pub fn write(&mut self, start: usize, values: &[T]) -> Result<(), StorageError> {
        self.check(start, values.len())?;
        self.copy_in(start, values)
    }

    /// Grow at the tail. Like Vec, capacity overflow is a programming error.
    pub fn extend_from_slice(&mut self, values: &[T]) -> Result<(), StorageError> {
        let len = self
            .len
            .checked_add(values.len())
            .expect("column length overflow");
        self.copy_in(self.len, values)?;
        self.len = len;
        Ok(())
    }

    fn copy_in(&mut self, mut start: usize, mut values: &[T]) -> Result<(), StorageError> {
        if values.is_empty() {
            return Ok(());
        }
        let pages = Arc::make_mut(&mut self.pages);
        while !values.is_empty() {
            let i = start / PAGE_LEN;
            if i == pages.len() {
                pages.push(Allocation::filled(T::default()));
            }
            let offset = start % PAGE_LEN;
            let n = values.len().min(PAGE_LEN - offset);
            Arc::make_mut(&mut pages[i]).write(offset, &values[..n])?;
            values = &values[n..];
            start += n;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StorageError::OutOfBounds;
    use std::collections::HashSet;

    #[test]
    fn empty_and_invalid_ranges_are_atomic() {
        let mut c = Column::<u32>::default();
        c.read(0, &mut []).unwrap();
        c.write(0, &[]).unwrap();
        c.extend_from_slice(&[]).unwrap();
        assert!(c.is_empty());
        assert_eq!(c.chunks().len(), 0);
        assert_eq!(c.get(0), Err(OutOfBounds));
        assert_eq!(c.set(0, 1), Err(OutOfBounds));
        assert_eq!(c.write(1, &[]), Err(OutOfBounds));
        assert_eq!(c.read(usize::MAX, &mut []), Err(OutOfBounds));
        c.extend_from_slice(&[1, 2]).unwrap();
        let saved = c.clone();
        let mut out = [9, 9];
        assert_eq!(c.read(1, &mut out), Err(OutOfBounds));
        assert_eq!(out, [9, 9]);
        assert_eq!(c.write(1, &[3, 4]), Err(OutOfBounds));
        assert_eq!(c.write(usize::MAX, &[1]), Err(OutOfBounds));
        c.write(2, &[]).unwrap();
        assert!(Arc::ptr_eq(&c.pages, &saved.pages));
        assert_eq!(c.get(1), Ok(2));
    }

    #[test]
    fn aligned_full_page_then_multi_page_growth_and_short_tail() {
        assert_eq!(size_of::<Page<f32>>(), PAGE_BYTES);
        assert_eq!(size_of::<Page<u32>>(), PAGE_BYTES);
        let mut c = Column::filled(PAGE_LEN, 1.0f32);
        assert_eq!(c.chunks().len(), 1);
        assert_eq!(c.chunks().next().unwrap().unwrap().len(), PAGE_LEN);
        c.set(PAGE_LEN - 1, 2.0).unwrap();
        assert_eq!(c.get(PAGE_LEN), Err(OutOfBounds));
        let full = c.clone();
        c.extend_from_slice(&vec![3.0; 2 * PAGE_LEN + 7]).unwrap();
        assert_eq!(full.page_ids().next(), c.page_ids().next());
        assert_eq!(c.len(), PAGE_LEN * 3 + 7);
        assert_eq!(
            c.chunks()
                .map(|chunk| chunk.unwrap().len())
                .collect::<Vec<_>>(),
            [4096, 4096, 4096, 7]
        );
        assert!(c.chunks().all(|s| {
            let page = s.unwrap();
            page.as_ptr().align_offset(4) == 0
        }));
        let tail = c.clone();
        c.extend_from_slice(&[4.0; 3]).unwrap();
        assert_eq!(tail.get(c.len() - 1), Err(OutOfBounds));
        assert_eq!(c.get(c.len() - 1), Ok(4.0));
        assert_eq!(c.get(PAGE_LEN - 1), Ok(2.0));
        assert_eq!(c.get(PAGE_LEN), Ok(3.0));
    }

    #[test]
    fn append_across_a_partial_tail_then_overwrite_through_the_last_row() {
        let mut c = Column::filled(PAGE_LEN - 1, 0u32);
        let before = c.clone();
        c.extend_from_slice(&[1, 2, 3]).unwrap();
        let mut out = [0; 3];
        c.read(PAGE_LEN - 1, &mut out).unwrap();
        assert_eq!(out, [1, 2, 3]);
        assert_eq!(before.len(), PAGE_LEN - 1);
        assert_ne!(before.page_ids().next(), c.page_ids().next());
        assert_eq!(c.write(PAGE_LEN - 1, &[4, 5, 6, 7]), Err(OutOfBounds));
        assert_eq!(c.get(PAGE_LEN - 1), Ok(1));
        c.write(PAGE_LEN - 1, &[4, 5, 6]).unwrap();
        c.read(PAGE_LEN - 1, &mut out).unwrap();
        assert_eq!(out, [4, 5, 6]);
        assert_eq!(c.get(PAGE_LEN + 2), Err(OutOfBounds));
    }

    #[test]
    fn cross_page_write_detaches_only_touched_pages_once() {
        let mut c = Column::filled(4 * PAGE_LEN, 0u32);
        let snapshot = c.clone();
        assert!(Arc::ptr_eq(&c.pages, &snapshot.pages));
        let values: Vec<_> = (1..=PAGE_LEN as u32 + 2).collect();
        let start = PAGE_LEN - 1;
        c.write(start, &values).unwrap();
        let mut out = vec![0; values.len()];
        c.read(start, &mut out).unwrap();
        assert_eq!(out, values);
        assert_eq!(c.get(start - 1), Ok(0));
        assert_eq!(c.get(start + values.len()), Ok(0));
        assert!(snapshot.chunks().flat_map(Result::unwrap).all(|v| v == 0));
        assert_eq!(
            c.page_ids()
                .zip(snapshot.page_ids())
                .map(|(a, b)| a == b)
                .collect::<Vec<_>>(),
            [false, false, false, true]
        );
        let unique: HashSet<_> = c.page_ids().chain(snapshot.page_ids()).collect();
        assert_eq!(unique.len() * PAGE_BYTES, 7 * PAGE_BYTES);
        let ptr = Arc::as_ptr(&c.pages[1]);
        c.set(PAGE_LEN, 99).unwrap();
        assert_eq!(Arc::as_ptr(&c.pages[1]), ptr);
    }
}
