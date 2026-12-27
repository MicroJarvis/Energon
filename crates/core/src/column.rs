//! Clones share the table and all its pages. Mutation detaches only shared
//! allocations. Page slices never include padding, even on the last page.

use crate::StorageError;
use std::{
    hash::{Hash, Hasher},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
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
pub trait Scalar: sealed::Scalar + Copy + Default {}
impl Scalar for f32 {}
impl Scalar for u32 {}

#[derive(Clone)]
#[repr(align(64))]
struct Page<T>([T; PAGE_LEN]);

// Drop the allocation *before* refunding its charge. Attaching this to a
// state or a history index would miss outstanding clones of individual columns.
struct Allocation<T> {
    data: Box<Page<T>>,
    charge: OnceLock<Charge>,
}

#[derive(Debug)]
struct Charge(Arc<AtomicUsize>);

impl Drop for Charge {
    fn drop(&mut self) {
        self.0.fetch_sub(PAGE_BYTES, Ordering::Release);
    }
}

impl<T: Clone> Clone for Allocation<T> {
    fn clone(&self) -> Self {
        // CoW creates a different physical page. The store charges only
        // destinations it publishes, never a detached caller's private copy.
        Self {
            data: self.data.clone(),
            charge: OnceLock::new(),
        }
    }
}

impl<T: Copy> Allocation<T> {
    fn filled(value: T) -> Arc<Self> {
        Arc::new(Self {
            data: Box::new(Page([value; PAGE_LEN])),
            charge: OnceLock::new(),
        })
    }
}

/// A physical allocation, comparable across columns, including active masks.
/// Only meaningful while the borrowed roots are live. Never serialize this key.
#[derive(Clone, Copy, Debug)]
pub struct PageId<'a>(&'a dyn PageCharge);

trait PageCharge: std::fmt::Debug + Send + Sync {
    fn track(&self, resident: &Arc<AtomicUsize>);
}

impl PageCharge for OnceLock<Charge> {
    fn track(&self, resident: &Arc<AtomicUsize>) {
        self.get_or_init(|| {
            resident.fetch_add(PAGE_BYTES, Ordering::Relaxed);
            Charge(resident.clone())
        });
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
    pub fn chunks(&self) -> impl ExactSizeIterator<Item = &[T]> {
        self.pages
            .iter()
            .enumerate()
            .map(|(i, page)| &page.data.0[..(self.len - i * PAGE_LEN).min(PAGE_LEN)])
    }

    pub fn page_ids(&self) -> impl ExactSizeIterator<Item = PageId<'_>> {
        self.pages.iter().map(|p| PageId(&p.charge))
    }

    pub fn get(&self, row: usize) -> Result<T, StorageError> {
        if row >= self.len {
            return Err(StorageError::OutOfBounds);
        }
        Ok(self.pages[row / PAGE_LEN].data.0[row % PAGE_LEN])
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
            out[..n].copy_from_slice(&self.pages[start / PAGE_LEN].data.0[offset..offset + n]);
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
            Arc::make_mut(&mut pages[i]).data.0[offset..offset + n].copy_from_slice(&values[..n]);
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
            c.chunks().map(<[_]>::len).collect::<Vec<_>>(),
            [4096, 4096, 4096, 7]
        );
        assert!(c.chunks().all(|s| s.as_ptr().align_offset(64) == 0));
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
        assert!(snapshot.chunks().flatten().all(|&v| v == 0));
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
