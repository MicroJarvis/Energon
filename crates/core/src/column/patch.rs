#[cfg(test)]
use super::Page;
use super::{Allocation, Column, PAGE_BYTES, PAGE_LEN, Scalar};
use crate::StorageError;
use std::sync::Arc;

/// A private destination page. Only the transaction can construct it. The
/// asset installs it into the same column from which it was derived.
pub struct PagePatch<T: Scalar> {
    index: usize,
    data: Data<T>,
    differences: usize,
}

#[derive(Clone)]
enum Data<T> {
    Sparse(Vec<(u16, T)>),
    Dense(Arc<Allocation<T>>),
}

impl<T: Scalar> PagePatch<T> {
    pub(crate) fn new(index: usize) -> Self {
        Self {
            index,
            data: Data::Sparse(Vec::new()),
            differences: 0,
        }
    }

    pub(crate) fn snapshot(&self) -> Self {
        Self {
            index: self.index,
            data: self.data.clone(),
            differences: self.differences,
        }
    }

    pub(crate) fn changed(&self) -> bool {
        self.differences != 0
    }

    pub(crate) fn get(&self, row: usize, original: T) -> T {
        let offset = (row % PAGE_LEN) as u16;
        match &self.data {
            Data::Sparse(entries) => entries
                .binary_search_by_key(&offset, |e| e.0)
                .map_or(original, |i| entries[i].1),
            Data::Dense(page) => page.get(offset as usize).expect("dense page is readable"),
        }
    }

    pub(crate) fn set(
        &mut self,
        column: &Column<T>,
        row: usize,
        value: T,
    ) -> Result<(), StorageError>
    where
        T: PartialEq,
    {
        let offset = (row % PAGE_LEN) as u16;
        let base = &column.pages[self.index];
        let original = base.get(offset as usize)?;
        let old = self.get(row, original);
        if old == value {
            return Ok(());
        }
        if old == original {
            self.differences += 1;
        } else if value == original {
            self.differences -= 1;
        }
        match &mut self.data {
            Data::Dense(page) => Arc::make_mut(page).write(offset as usize, &[value])?,
            Data::Sparse(entries) => {
                match entries.binary_search_by_key(&offset, |e| e.0) {
                    Ok(i) if value == original => {
                        entries.remove(i);
                    }
                    Ok(i) => entries[i].1 = value,
                    Err(i) => entries.insert(i, (offset, value)),
                }
                if size_of_val(entries.as_slice()) > PAGE_BYTES / 4 {
                    self.prepare(column)?;
                }
            }
        }
        Ok(())
    }

    // A hidden base may have become cold since the last edit. Resolve the
    // entire patch fallibly before calling the infallible domain bridge.
    pub(crate) fn prepare(&mut self, column: &Column<T>) -> Result<(), StorageError> {
        if let Data::Sparse(entries) = &self.data {
            let mut page = (*column.pages[self.index]).clone();
            for &(i, v) in entries {
                page.write(i as usize, &[v])?;
            }
            self.data = Data::Dense(Arc::new(page));
        }
        Ok(())
    }

    /// A prepared patch owns the complete destination page.
    pub fn apply(self, column: &mut Column<T>) {
        let Data::Dense(new) = self.data else {
            unreachable!("unprepared page patch")
        };
        Arc::make_mut(&mut column.pages)[self.index] = new;
    }
}

#[cfg(test)]
mod release;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_page_lifecycle() {
        sorted_overwrites_promote_once_above_quarter_page_and_revert_exactly();
        release::dense_pages_retain_their_lease_through_every_early_commit_exit();
    }

    fn sorted_overwrites_promote_once_above_quarter_page_and_revert_exactly() {
        let base = Column::filled(PAGE_LEN, 0u32);
        let mut patch = PagePatch::new(0);
        let threshold = PAGE_BYTES / 4 / size_of::<(u16, u32)>();
        for i in (0..threshold).rev() {
            patch.set(&base, i, 1).unwrap();
            patch.set(&base, i, 2).unwrap();
        }
        assert!(matches!(patch.data, Data::Sparse(_)));
        patch.set(&base, threshold, 3).unwrap();
        let Data::Dense(page) = &patch.data else {
            panic!()
        };
        let ptr = Arc::as_ptr(page);
        for i in 0..=threshold {
            patch.set(&base, i, 0).unwrap();
        }
        assert!(!patch.changed());
        patch.set(&base, 1, 4).unwrap();
        let mut result = base.clone();
        patch.apply(&mut result);
        assert_eq!(Arc::as_ptr(&result.pages[0]), ptr);
        assert_eq!(base.get(1), Ok(0));
        assert_eq!(result.get(1), Ok(4));
    }
}
