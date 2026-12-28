//! Clones share the table and all its pages. Mutation detaches only shared
//! allocations. Page slices never include padding, even on the last page.

use crate::StorageError;
use std::{
    fs::{self, File},
    hash::{Hash, Hasher},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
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
pub trait Scalar: sealed::Scalar + Copy + Default + Send + Sync {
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

// Drop the allocation *before* refunding its charge. Attaching this to a
// state or a history index would miss outstanding clones of individual columns.
struct Allocation<T> {
    data: Mutex<PageData<T>>,
    charge: OnceLock<Charge>,
}

impl<T> std::fmt::Debug for Allocation<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Allocation").finish_non_exhaustive()
    }
}

enum PageData<T> {
    Hot(Box<Page<T>>),
    Cold(Arc<ColdPage>),
}

struct ColdPage {
    path: PathBuf,
    checksum: u64,
}

impl Drop for ColdPage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug)]
struct Charge(Arc<ChargeState>);

#[derive(Debug)]
struct ChargeState {
    counters: Mutex<Vec<Weak<AtomicUsize>>>,
    resident: AtomicBool,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.release();
    }
}

impl Charge {
    fn release(&self) {
        if self.0.resident.swap(false, Ordering::AcqRel) {
            let mut counters = self.0.counters.lock().unwrap();
            counters.retain(|counter| {
                if let Some(counter) = counter.upgrade() {
                    counter.fetch_sub(PAGE_BYTES, Ordering::Release);
                    true
                } else {
                    false
                }
            });
        }
    }
    fn track(&self) {
        if !self.0.resident.swap(true, Ordering::AcqRel) {
            let mut counters = self.0.counters.lock().unwrap();
            counters.retain(|counter| {
                if let Some(counter) = counter.upgrade() {
                    counter.fetch_add(PAGE_BYTES, Ordering::Relaxed);
                    true
                } else {
                    false
                }
            });
        }
    }
    fn register(&self, resident: &Arc<AtomicUsize>) {
        let mut counters = self.0.counters.lock().unwrap();
        let already = counters.iter().any(|counter| {
            counter
                .upgrade()
                .is_some_and(|counter| Arc::ptr_eq(&counter, resident))
        });
        if !already {
            counters.push(Arc::downgrade(resident));
            if self.0.resident.load(Ordering::Acquire) {
                resident.fetch_add(PAGE_BYTES, Ordering::Relaxed);
            }
        }
    }
}

impl<T: Clone> Clone for Allocation<T> {
    fn clone(&self) -> Self {
        let data = match &*self.data.lock().unwrap() {
            PageData::Hot(page) => PageData::Hot(page.clone()),
            PageData::Cold(page) => PageData::Cold(page.clone()),
        };
        Self {
            data: Mutex::new(data),
            charge: OnceLock::new(),
        }
    }
}

impl<T: Scalar> Allocation<T> {
    fn filled(value: T) -> Arc<Self> {
        Arc::new(Self {
            data: Mutex::new(PageData::Hot(Box::new(Page([value; PAGE_LEN])))),
            charge: OnceLock::new(),
        })
    }

    fn page(&self) -> Result<Box<Page<T>>, StorageError> {
        let mut data = self.data.lock().unwrap();
        let page = match &*data {
            PageData::Hot(page) => page.clone(),
            PageData::Cold(cold) => read_cold::<T>(cold)?,
        };
        if matches!(&*data, PageData::Cold(_)) {
            *data = PageData::Hot(page.clone());
            if let Some(charge) = self.charge.get() {
                charge.track();
            }
        }
        Ok(page)
    }

    fn get(&self, offset: usize) -> Result<T, StorageError> {
        Ok(self.page()?.0[offset])
    }

    fn write(&self, offset: usize, values: &[T]) -> Result<(), StorageError> {
        let mut data = self.data.lock().unwrap();
        if let PageData::Cold(cold) = &*data {
            let page = read_cold::<T>(cold)?;
            *data = PageData::Hot(page);
            if let Some(charge) = self.charge.get() {
                charge.track();
            }
        }
        let PageData::Hot(page) = &mut *data else {
            unreachable!()
        };
        page.0[offset..offset + values.len()].copy_from_slice(values);
        Ok(())
    }

    fn spill(&self, directory: &Path, key: usize) -> Result<bool, StorageError> {
        let mut data = self.data.lock().unwrap();
        let PageData::Hot(page) = &*data else {
            return Ok(false);
        };
        fs::create_dir_all(directory).map_err(|_| StorageError::ColdIo)?;
        static FILE_ID: AtomicU64 = AtomicU64::new(0);
        let path = directory.join(format!(
            "page-{key:x}-{:x}.cold",
            FILE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let temp = path.with_extension("tmp");
        let mut bytes = Vec::with_capacity(PAGE_BYTES);
        for value in page.0 {
            bytes.extend_from_slice(&value.encode());
        }
        let digest = checksum(&bytes);
        let result = (|| {
            let mut file = File::create(&temp).map_err(|_| StorageError::ColdIo)?;
            file.write_all(&bytes).map_err(|_| StorageError::ColdIo)?;
            file.sync_all().map_err(|_| StorageError::ColdIo)?;
            let mut verify = Vec::new();
            File::open(&temp)
                .map_err(|_| StorageError::ColdIo)?
                .read_to_end(&mut verify)
                .map_err(|_| StorageError::ColdIo)?;
            if verify.len() != PAGE_BYTES || checksum(&verify) != digest {
                return Err(StorageError::ColdCorrupt);
            }
            fs::rename(&temp, &path).map_err(|_| StorageError::ColdIo)
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        *data = PageData::Cold(Arc::new(ColdPage {
            path,
            checksum: digest,
        }));
        if let Some(charge) = self.charge.get() {
            charge.release();
        }
        Ok(true)
    }
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(14695981039346656037u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(1099511628211)
    })
}

fn read_cold<T: Scalar>(cold: &ColdPage) -> Result<Box<Page<T>>, StorageError> {
    let bytes = fs::read(&cold.path).map_err(|_| StorageError::ColdIo)?;
    if bytes.len() != PAGE_BYTES || checksum(&bytes) != cold.checksum {
        return Err(StorageError::ColdCorrupt);
    }
    let mut values = [T::default(); PAGE_LEN];
    for (index, value) in values.iter_mut().enumerate() {
        let start = index * 4;
        *value = T::decode(bytes[start..start + 4].try_into().unwrap());
    }
    Ok(Box::new(Page(values)))
}

/// A physical allocation, comparable across columns, including active masks.
/// Only meaningful while the borrowed roots are live. Never serialize this key.
#[derive(Clone, Copy, Debug)]
pub struct PageId<'a>(&'a dyn PageCharge);

trait PageCharge: std::fmt::Debug + Send + Sync {
    fn track(&self, resident: &Arc<AtomicUsize>);
    fn resident(&self) -> bool;
    fn spill(&self, directory: &Path, key: usize) -> Result<bool, StorageError>;
}

impl<T: Scalar> PageCharge for Allocation<T> {
    fn track(&self, resident: &Arc<AtomicUsize>) {
        self.charge.get_or_init(|| {
            resident.fetch_add(PAGE_BYTES, Ordering::Relaxed);
            Charge(Arc::new(ChargeState {
                counters: Mutex::new(vec![Arc::downgrade(resident)]),
                resident: AtomicBool::new(true),
            }))
        });
        if let Some(charge) = self.charge.get() {
            charge.register(resident);
        }
    }
    fn resident(&self) -> bool {
        self.charge
            .get()
            .is_some_and(|charge| charge.0.resident.load(Ordering::Acquire))
    }
    fn spill(&self, directory: &Path, key: usize) -> Result<bool, StorageError> {
        self.spill(directory, key)
    }
}

impl PartialEq for PageId<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::addr_eq(self.0, other.0)
    }
}
impl Eq for PageId<'_> {}
impl Hash for PageId<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::ptr::from_ref(self.0).addr().hash(state);
    }
}

impl PageId<'_> {
    // Track a new topology page even if the operation shared it between columns.
    pub(crate) fn track(self, resident: &Arc<AtomicUsize>) {
        self.0.track(resident);
    }

    pub(crate) fn resident(self) -> bool {
        self.0.resident()
    }

    pub(crate) fn spill(self, directory: &Path, key: usize) -> Result<bool, StorageError> {
        self.0.spill(directory, key)
    }

    pub(crate) fn key(self) -> usize {
        std::ptr::from_ref(self.0).addr()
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
        column.extend_from_slice(values);
        column
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Contiguous, read-only chunks for upload, in row order.
    pub fn chunks(&self) -> impl ExactSizeIterator<Item = Vec<T>> {
        self.pages.iter().enumerate().map(|(i, page)| {
            let len = (self.len - i * PAGE_LEN).min(PAGE_LEN);
            page.page().expect("cold page read failed").0[..len].to_vec()
        })
    }

    /// Fallible form used by recovery paths where a damaged cold page must be
    /// returned to the caller instead of being treated as a programming error.
    pub fn try_chunks(&self) -> Result<Vec<Vec<T>>, StorageError> {
        self.pages
            .iter()
            .enumerate()
            .map(|(i, page)| {
                let len = (self.len - i * PAGE_LEN).min(PAGE_LEN);
                Ok(page.page()?.0[..len].to_vec())
            })
            .collect()
    }

    pub fn page_ids(&self) -> impl ExactSizeIterator<Item = PageId<'_>> {
        self.pages.iter().map(|p| PageId(p.as_ref()))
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
            let page = self.pages[start / PAGE_LEN].page()?;
            out[..n].copy_from_slice(&page.0[offset..offset + n]);
            out = &mut out[n..];
            start += n;
        }
        Ok(())
    }

    pub fn write(&mut self, start: usize, values: &[T]) -> Result<(), StorageError> {
        self.check(start, values.len())?;
        self.copy_in(start, values);
        Ok(())
    }

    /// Grow at the tail. Like Vec, capacity overflow is a programming error.
    pub fn extend_from_slice(&mut self, values: &[T]) {
        let len = self
            .len
            .checked_add(values.len())
            .expect("column length overflow");
        self.copy_in(self.len, values);
        self.len = len;
    }

    fn copy_in(&mut self, mut start: usize, mut values: &[T]) {
        if values.is_empty() {
            return;
        }
        let pages = Arc::make_mut(&mut self.pages);
        while !values.is_empty() {
            let i = start / PAGE_LEN;
            if i == pages.len() {
                pages.push(Allocation::filled(T::default()));
            }
            let offset = start % PAGE_LEN;
            let n = values.len().min(PAGE_LEN - offset);
            Arc::make_mut(&mut pages[i])
                .write(offset, &values[..n])
                .expect("cold page write failed");
            values = &values[n..];
            start += n;
        }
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
        c.extend_from_slice(&[]);
        assert!(c.is_empty());
        assert_eq!(c.chunks().len(), 0);
        assert_eq!(c.get(0), Err(OutOfBounds));
        assert_eq!(c.set(0, 1), Err(OutOfBounds));
        assert_eq!(c.write(1, &[]), Err(OutOfBounds));
        assert_eq!(c.read(usize::MAX, &mut []), Err(OutOfBounds));
        c.extend_from_slice(&[1, 2]);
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
        assert_eq!(c.chunks().next().unwrap().len(), PAGE_LEN);
        c.set(PAGE_LEN - 1, 2.0).unwrap();
        assert_eq!(c.get(PAGE_LEN), Err(OutOfBounds));
        let full = c.clone();
        c.extend_from_slice(&vec![3.0; 2 * PAGE_LEN + 7]);
        assert_eq!(full.page_ids().next(), c.page_ids().next());
        assert_eq!(c.len(), PAGE_LEN * 3 + 7);
        assert_eq!(
            c.chunks().map(|chunk| chunk.len()).collect::<Vec<_>>(),
            [4096, 4096, 4096, 7]
        );
        assert!(c.chunks().all(|s| s.as_ptr().align_offset(4) == 0));
        let tail = c.clone();
        c.extend_from_slice(&[4.0; 3]);
        assert_eq!(tail.get(c.len() - 1), Err(OutOfBounds));
        assert_eq!(c.get(c.len() - 1), Ok(4.0));
        assert_eq!(c.get(PAGE_LEN - 1), Ok(2.0));
        assert_eq!(c.get(PAGE_LEN), Ok(3.0));
    }

    #[test]
    fn append_across_a_partial_tail_then_overwrite_through_the_last_row() {
        let mut c = Column::filled(PAGE_LEN - 1, 0u32);
        let before = c.clone();
        c.extend_from_slice(&[1, 2, 3]);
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
        assert!(snapshot.chunks().flatten().all(|v| v == 0));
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

    #[test]
    fn cold_page_writes_verify_before_release_and_reload_with_checksum() {
        let directory =
            std::env::temp_dir().join(format!("energon-core-cold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let resident = Arc::new(AtomicUsize::new(0));
        let column = Column::filled(PAGE_LEN, 7u32);
        let page = column.page_ids().next().unwrap();
        page.track(&resident);
        assert_eq!(resident.load(Ordering::Acquire), PAGE_BYTES);
        assert!(page.spill(&directory, page.key()).unwrap());
        assert_eq!(resident.load(Ordering::Acquire), 0);
        let files: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        assert_eq!(column.get(3), Ok(7));
        assert_eq!(resident.load(Ordering::Acquire), PAGE_BYTES);
        assert!(page.spill(&directory, page.key()).unwrap());
        let files: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let latest = files.into_iter().max().unwrap();
        std::fs::write(latest, [0u8; PAGE_BYTES - 1]).unwrap();
        let _page = column.page_ids().next().unwrap();
        assert_eq!(column.get(3), Err(StorageError::ColdCorrupt));
        let _ = std::fs::remove_dir_all(directory);
    }
}
