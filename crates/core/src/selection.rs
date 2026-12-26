//! Stable ordered membership for physical u32 rows. Only natural row-order
//! results can use a bitset. User order survives deduplication and set algebra.

use crate::StorageError;
use std::{ops::Range, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Domain {
    Vertex,
    Face,
    /// Least active vertex ID in a connected subgraph of live triangle
    /// edges. Isolated live vertices are singleton components.
    Component,
    Gaussian,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetOp {
    Union,
    Intersection,
    Difference,
}

/// Scratch for a single domain. All unused bits in the last word stay clear.
#[derive(Debug)]
pub struct RowSet {
    limit: u32,
    words: Box<[u64]>,
}

impl RowSet {
    pub fn new(limit: u32) -> Self {
        Self {
            limit,
            words: vec![0; limit.div_ceil(64) as usize].into_boxed_slice(),
        }
    }

    pub fn contains(&self, row: u32) -> bool {
        row < self.limit && self.words[(row / 64) as usize] & (1 << (row % 64)) != 0
    }

    pub fn insert(&mut self, row: u32) -> Result<bool, StorageError> {
        if row >= self.limit {
            return Err(StorageError::OutOfBounds);
        }
        let word = &mut self.words[(row / 64) as usize];
        let bit = 1 << (row % 64);
        let fresh = *word & bit == 0;
        *word |= bit;
        Ok(fresh)
    }

    pub fn combine(&mut self, op: SetOp, other: &Self) -> Result<(), StorageError> {
        if self.limit != other.limit {
            return Err(StorageError::OutOfBounds);
        }
        for (a, b) in self.words.iter_mut().zip(&other.words) {
            match op {
                SetOp::Union => *a |= b,
                SetOp::Intersection => *a &= b,
                SetOp::Difference => *a &= !b,
            }
        }
        Ok(())
    }

    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(i, &word)| {
            let mut bits = word;
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let row = i as u32 * 64 + bits.trailing_zeros();
                bits &= bits - 1;
                Some(row)
            })
        })
    }

    pub fn freeze(self) -> Members {
        let count: usize = self.words.iter().map(|w| w.count_ones() as usize).sum();
        let start = self.iter().next().unwrap_or(0);
        let end = start + count as u32;
        let last = self
            .words
            .iter()
            .enumerate()
            .rfind(|&(_, &w)| w != 0)
            .map(|(i, w)| i as u32 * 64 + (63 - w.leading_zeros()));
        if last.is_none_or(|row| row + 1 == end) {
            return Members(Layout::Span(start..end));
        }
        if count <= self.words.len() * 2 {
            let mut rows = Vec::with_capacity(count);
            rows.extend(self.iter());
            Members(Layout::Ordered(Arc::new(rows)))
        } else {
            Members(Layout::Dense(Arc::new(self), count))
        }
    }
}

#[derive(Debug, Clone)]
enum Layout {
    Span(Range<u32>),
    Dense(Arc<RowSet>, usize),
    Ordered(Arc<Vec<u32>>),
}

#[derive(Debug, Clone)]
pub struct Members(Layout);

impl Members {
    pub fn ordered(limit: u32, rows: impl IntoIterator<Item = u32>) -> Result<Self, StorageError> {
        let mut seen = RowSet::new(limit);
        // Natural-order input stays in a single mask until the first inversion.
        // Materialize only when a separate order really has to be preserved.
        let mut previous = 0;
        let mut ordered: Option<Vec<u32>> = None;
        for row in rows {
            if seen.contains(row) {
                continue;
            }
            if ordered.is_none() && row < previous {
                ordered = Some(seen.iter().collect());
            }
            seen.insert(row)?;
            if let Some(ids) = &mut ordered {
                ids.push(row);
            }
            previous = row;
        }
        Ok(match ordered {
            None => seen.freeze(),
            Some(ids) => Self(Layout::Ordered(Arc::new(ids))),
        })
    }

    pub fn len(&self) -> usize {
        match &self.0 {
            Layout::Span(rows) => rows.len(),
            Layout::Dense(_, n) => *n,
            Layout::Ordered(rows) => rows.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Row payload only, excluding enum, reference counts and allocator metadata.
    pub fn payload_bytes(&self) -> usize {
        match &self.0 {
            Layout::Span(_) => 0,
            Layout::Dense(set, _) => size_of_val(&*set.words),
            Layout::Ordered(rows) => rows.capacity() * size_of::<u32>(),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        let mut span = 0..0;
        let mut ordered = &[][..];
        let mut dense = None;
        match &self.0 {
            Layout::Span(rows) => span = rows.clone(),
            Layout::Dense(set, _) => dense = Some(set.iter()),
            Layout::Ordered(rows) => ordered = rows,
        }
        span.chain(ordered.iter().copied())
            .chain(dense.into_iter().flatten())
    }

    pub fn combine(&self, op: SetOp, other: &Self, limit: u32) -> Result<Self, StorageError> {
        if op == SetOp::Union {
            return Self::ordered(limit, self.iter().chain(other.iter()));
        }
        let mut right = RowSet::new(limit);
        for row in other.iter() {
            right.insert(row)?;
        }
        Self::ordered(
            limit,
            self.iter()
                .filter(|&r| right.contains(r) == (op == SetOp::Intersection)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn representation_preserves_exact_rows_at_word_boundaries() {
        for limit in [0u32, 1, 63, 64, 65, 130, 4097] {
            for stride in [1, 2, 33, 66] {
                let mut set = RowSet::new(limit);
                assert_eq!(set.insert(limit), Err(StorageError::OutOfBounds));
                let expected = (0..limit).step_by(stride);
                for row in expected.clone() {
                    assert!(set.insert(row).unwrap());
                    assert!(!set.insert(row).unwrap());
                }
                let members = set.freeze();
                assert_eq!(members.len(), expected.len());
                assert!(members.iter().eq(expected));
                assert!(members.payload_bytes() <= limit.div_ceil(64) as usize * 8);
            }
        }
    }

    #[test]
    fn first_occurrence_and_left_operand_control_order() {
        let a = Members::ordered(8, [4, 2, 4, 1, 2]).unwrap();
        let b = Members::ordered(8, [1, 7, 4, 0]).unwrap();
        for (op, ids) in [
            (SetOp::Union, vec![4, 2, 1, 7, 0]),
            (SetOp::Intersection, vec![4, 1]),
            (SetOp::Difference, vec![2]),
        ] {
            assert!(a.combine(op, &b, 8).unwrap().iter().eq(ids));
        }
    }
}
