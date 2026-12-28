#[cfg(test)]
use super::Page;
use super::{Allocation, Column, PAGE_BYTES, PAGE_LEN, PageId, Scalar};
use std::sync::{Arc, atomic::AtomicUsize};

/// A private destination page. Only the transaction can construct it. The
/// asset installs it into the same column from which it was derived.
pub struct PagePatch<T: Scalar> {
    index: usize,
    data: Data<T>,
    differences: usize,
    resident: Option<Arc<AtomicUsize>>,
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
            resident: None,
        }
    }

    pub(crate) fn snapshot(&self) -> Self {
        Self {
            index: self.index,
            data: self.data.clone(),
            differences: self.differences,
            resident: None,
        }
    }

    pub(crate) fn tracked(mut self, resident: &Arc<AtomicUsize>) -> Self {
        self.resident = Some(resident.clone());
        self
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

    pub(crate) fn set(&mut self, column: &Column<T>, row: usize, value: T)
    where
        T: PartialEq,
    {
        let offset = (row % PAGE_LEN) as u16;
        let base = &column.pages[self.index];
        let original = base.get(offset as usize).expect("base page is readable");
        let old = self.get(row, original);
        if old == value {
            return;
        }
        if old == original {
            self.differences += 1;
        } else if value == original {
            self.differences -= 1;
        }
        match &mut self.data {
            Data::Dense(page) => Arc::make_mut(page)
                .write(offset as usize, &[value])
                .expect("dense page is writable"),
            Data::Sparse(entries) => {
                match entries.binary_search_by_key(&offset, |e| e.0) {
                    Ok(i) if value == original => {
                        entries.remove(i);
                    }
                    Ok(i) => entries[i].1 = value,
                    Err(i) => entries.insert(i, (offset, value)),
                }
                if size_of_val(entries.as_slice()) > PAGE_BYTES / 4 {
                    let mut page = Arc::new((**base).clone());
                    let dst = Arc::make_mut(&mut page);
                    for &(i, v) in entries.iter() {
                        dst.write(i as usize, &[v]).expect("dense page is writable");
                    }
                    self.data = Data::Dense(page);
                }
            }
        }
    }

    /// Consume the sole overlay layer. Dense promotion already paid for and
    /// copied the page, so publishing it only moves the Arc.
    pub fn apply(self, column: &mut Column<T>) {
        let page = &mut Arc::make_mut(&mut column.pages)[self.index];
        match self.data {
            Data::Dense(new) => *page = new,
            Data::Sparse(entries) => {
                let dst = Arc::make_mut(page);
                for (i, v) in entries {
                    dst.write(i as usize, &[v]).expect("page is writable");
                }
            }
        }
        if let Some(counter) = self.resident {
            PageId(page.as_ref()).track(&counter);
        }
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
            patch.set(&base, i, 1);
            patch.set(&base, i, 2);
        }
        assert!(matches!(patch.data, Data::Sparse(_)));
        patch.set(&base, threshold, 3);
        let Data::Dense(page) = &patch.data else {
            panic!()
        };
        let ptr = Arc::as_ptr(page);
        for i in 0..=threshold {
            patch.set(&base, i, 0);
        }
        assert!(!patch.changed());
        patch.set(&base, 1, 4);
        let mut result = base.clone();
        patch.apply(&mut result);
        assert_eq!(Arc::as_ptr(&result.pages[0]), ptr);
        assert_eq!(base.get(1), Ok(0));
        assert_eq!(result.get(1), Ok(4));
    }
}
