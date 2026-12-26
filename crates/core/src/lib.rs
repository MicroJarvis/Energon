//! Versioned reads shared by CPU operations and output adapters.

mod active;
mod column;
mod table;

pub use active::ActiveRows;
pub use column::{Column, PAGE_BYTES, PAGE_LEN, PageId, Scalar};
pub use table::{Handle, Key, Object, ObjectTable};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageError {
    OutOfBounds,
    InactiveRow,
    InvalidShortId,
    StaleHandle,
    IdExhausted,
}

pub struct Snapshot<T> {
    revision: u64,
    data: T,
}

impl<T> Snapshot<T> {
    pub fn new(revision: u64, data: T) -> Self {
        Self { revision, data }
    }

    pub fn read_at(&self, revision: u64) -> Option<&T> {
        (self.revision == revision).then_some(&self.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_requested_revision_is_visible() {
        let snapshot = Snapshot::new(7, [1, 2]);
        assert_eq!(snapshot.read_at(7), Some(&[1, 2]));
        assert_eq!(snapshot.read_at(6), None);
        assert_eq!(snapshot.read_at(8), None);
    }
}
