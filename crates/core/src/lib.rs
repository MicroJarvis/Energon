//! Versioned reads, canonical coordinate contracts, and structured errors shared by CPU
//! operations and output adapters.

pub mod coord;
pub mod error;
pub mod idempotency;
pub mod selection;
pub mod transaction;

pub use coord::{
    Axis, AxisConvention, CANONICAL_FORWARD, CANONICAL_HANDEDNESS, CANONICAL_UNIT, CANONICAL_UP,
    FrameMetadata, Handedness, LengthUnit, Mat3, Mat4, SignedAxis, SourceTransform,
};
pub use error::{ContractError, ContractStage};

mod active;
mod column;
mod quota;
pub use quota::{DiskUsage, SPILL_QUOTA};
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
    /// A cold page could not be created or read back from its session file.
    ColdIo,
    /// Session block quota exhausted or configured above the hard ceiling.
    ColdQuota,
    /// A cold page failed its length or checksum validation.
    ColdCorrupt,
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

impl StorageError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::ColdQuota => "cold_quota",
            Self::ColdIo => "cold_io",
            Self::ColdCorrupt => "cold_corrupt",
            _ => "bad_args",
        }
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
