use crate::{Column, StorageError};

/// One bit per stable domain row. Clearing a bit never moves the payload.
#[derive(Clone)]
pub struct ActiveRows {
    len: u32,
    words: Column<u32>,
}

impl ActiveRows {
    pub fn new(len: u32) -> Self {
        let n = len.div_ceil(32) as usize;
        let mut words = Column::filled(n, u32::MAX);
        if !len.is_multiple_of(32) {
            words.set(n - 1, (1 << (len % 32)) - 1).unwrap();
        }
        Self { len, words }
    }

    /// Raw upload mask, least significant bit first, unused bits cleared.
    pub fn words(&self) -> &Column<u32> {
        &self.words
    }

    pub fn apply_deletions(&mut self, patch: crate::transaction::PagePatch<u32>) {
        patch.apply(&mut self.words);
    }

    pub fn is_active(&self, row: u32) -> Result<bool, StorageError> {
        if row >= self.len {
            return Err(StorageError::OutOfBounds);
        }
        Ok(self.words.get((row / 32) as usize)? & (1 << (row % 32)) != 0)
    }

    pub fn require_active(&self, row: u32) -> Result<(), StorageError> {
        if self.is_active(row)? {
            Ok(())
        } else {
            Err(StorageError::InactiveRow)
        }
    }

    /// Returns false on repeated deletion.
    pub fn delete(&mut self, row: u32) -> Result<bool, StorageError> {
        if !self.is_active(row)? {
            return Ok(false);
        }
        let index = (row / 32) as usize;
        let bits = self.words.get(index)?;
        self.words.set(index, bits & !(1 << (row % 32)))?;
        Ok(true)
    }

    /// Count only after every mask page has been read successfully.
    pub fn count(&self) -> Result<usize, StorageError> {
        self.words.chunks().try_fold(0, |total, page| {
            Ok(total
                + page?
                    .iter()
                    .map(|word| word.count_ones() as usize)
                    .sum::<usize>())
        })
    }

    /// Snapshot the packed bits before yielding rows. This keeps count, zip and
    /// other infallible iterator adapters from hiding a later page failure.
    pub fn iter(&self) -> Result<impl Iterator<Item = u32>, StorageError> {
        Ok(self
            .words
            .try_chunks()?
            .into_iter()
            .flatten()
            .enumerate()
            .flat_map(live_bits))
    }

    /// A scalar page spans at most 128 mask words. Read them in one operation.
    pub fn iter_page(&self, page: usize) -> Result<impl Iterator<Item = u32>, StorageError> {
        const WORDS: usize = crate::PAGE_LEN / 32;
        let start = page.saturating_mul(WORDS).min(self.words.len());
        let n = WORDS.min(self.words.len() - start);
        let mut words = [0; WORDS];
        self.words.read(start, &mut words[..n])?;
        Ok((start..start + n).zip(words).flat_map(live_bits))
    }
}

fn live_bits((i, mut bits): (usize, u32)) -> impl Iterator<Item = u32> {
    std::iter::from_fn(move || {
        if bits == 0 {
            return None;
        }
        let bit = bits.trailing_zeros();
        bits &= bits - 1;
        Some(i as u32 * 32 + bit)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PAGE_LEN, StorageError::*};

    #[test]
    fn masks_filter_rows_across_words_and_pages_without_tail_bits() {
        assert_eq!(ActiveRows::new(0).iter().unwrap().next(), None);
        assert_eq!(ActiveRows::new(32).iter().unwrap().count(), 32);
        let boundary = PAGE_LEN as u32 * 32;
        let mut rows = ActiveRows::new(boundary + 2);
        let old = rows.clone();
        assert_eq!(rows.words().get(PAGE_LEN), Ok(3));
        for row in [0, 31, 32, boundary - 1, boundary] {
            assert_eq!(rows.delete(row), Ok(true));
            assert_eq!(rows.delete(row), Ok(false));
            assert_eq!(rows.require_active(row), Err(InactiveRow));
            assert_eq!(old.is_active(row), Ok(true));
        }
        assert_eq!(rows.delete(boundary + 2), Err(OutOfBounds));
        assert_eq!(rows.iter().unwrap().count(), boundary as usize + 2 - 5);
        assert_eq!(rows.iter().unwrap().last(), Some(boundary + 1));
        assert_eq!(rows.iter().unwrap().take(31).last(), Some(33));
    }
}
