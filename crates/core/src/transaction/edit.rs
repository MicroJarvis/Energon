use super::{Asset, Disposition, Draft, Failure, Fault, PagePatch, SplatAsset, State};
use crate::{Column, Handle, Object, PAGE_BYTES, PAGE_LEN, StorageError};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, atomic::AtomicUsize};

pub(super) struct Changes<F> {
    names: HashMap<Handle, String>,
    scalars: HashMap<(Handle, F, usize), PagePatch<f32>>,
    masks: HashMap<(Handle, usize), PagePatch<u32>>,
    pub(super) staged: bool,
}

impl<F> Default for Changes<F> {
    fn default() -> Self {
        Self {
            names: HashMap::new(),
            scalars: HashMap::new(),
            masks: HashMap::new(),
            staged: false,
        }
    }
}

impl<F> Changes<F> {
    pub(super) fn failure(&self, fault: Fault, step: usize, object: Option<Handle>) -> Failure {
        let disposition = if self.staged {
            Disposition::RolledBack
        } else {
            Disposition::Aborted
        };
        Failure {
            fault,
            step,
            object,
            disposition,
        }
    }

    fn next_bytes(&self) -> Result<usize, Fault> {
        self.scalars
            .len()
            .checked_add(self.masks.len())
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_mul(PAGE_BYTES))
            .ok_or(Fault::ResourceLimit)
    }

    pub(super) fn dirty<M, G>(&self, base: &State<M, G>) -> HashSet<Handle> {
        let mut ids = HashSet::new();
        for (&id, name) in &self.names {
            if name.as_str() != base.versions.get(id).unwrap().name.as_ref() {
                ids.insert(id);
            }
        }
        for (&(id, _, _), patch) in &self.scalars {
            if patch.changed() {
                ids.insert(id);
            }
        }
        ids.extend(self.masks.keys().map(|k| k.0));
        ids
    }

    pub(super) fn apply<M: Asset<Field = F>, G: SplatAsset<Field = F>>(
        mut self,
        state: &mut State<M, G>,
        revisions: &HashMap<Handle, u64>,
        resident: &Arc<AtomicUsize>,
    ) {
        for (&id, &rev) in revisions {
            let name = self
                .names
                .remove(&id)
                .map_or_else(|| state.versions.get(id).unwrap().name.clone(), Arc::from);
            state.versions.set(id, rev, name);
        }
        for ((id, field, _), patch) in self.scalars {
            if patch.changed() {
                let patch = patch.tracked(resident);
                match Arc::make_mut(&mut state.objects).get_mut(id).unwrap() {
                    Object::Mesh(m) => m.apply(field, patch),
                    Object::Gaussians(g) => g.apply(field, patch),
                }
            }
        }
        for ((id, _), patch) in self.masks {
            let Object::Gaussians(g) = Arc::make_mut(&mut state.objects).get_mut(id).unwrap()
            else {
                unreachable!()
            };
            g.apply_deletions(patch.tracked(resident));
        }
    }
}

/// A step is restricted to its declared object. No mutable reference to a
/// column or table escapes the reservation and revision checks.
pub struct Editor<'a, 'store, M: Asset, G> {
    id: Handle,
    base: &'a State<M, G>,
    draft: &'a mut Draft<'store, M, G>,
    pub(super) error: Option<Fault>,
}

impl<'a, 'store, M: Asset, G: SplatAsset<Field = M::Field>> Editor<'a, 'store, M, G> {
    pub(super) fn new(
        id: Handle,
        base: &'a State<M, G>,
        draft: &'a mut Draft<'store, M, G>,
    ) -> Self {
        Self {
            id,
            base,
            draft,
            error: None,
        }
    }

    fn checked<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Fault>) -> Result<T, Fault> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let result = f(self);
        self.error = result.as_ref().err().copied();
        result
    }

    pub fn name(&self) -> &str {
        self.draft.changes.names.get(&self.id).map_or_else(
            || self.base.versions.get(self.id).unwrap().name.as_ref(),
            String::as_str,
        )
    }

    pub fn rename(&mut self, name: &str) {
        if self.error.is_none() && name != self.name() {
            self.draft.changes.names.insert(self.id, name.to_owned());
            self.draft.changes.staged = true;
        }
    }

    pub fn active(&mut self, row: u32) -> Result<bool, Fault> {
        self.checked(|this| this.is_active(row))
    }

    fn is_active(&self, row: u32) -> Result<bool, Fault> {
        let rows = match self.base.objects.get(self.id)? {
            Object::Mesh(m) => m.active_rows(),
            Object::Gaussians(g) => g.active_rows(),
        };
        if !rows.is_active(row)? {
            return Ok(false);
        }
        let word = (row / 32) as usize;
        let Some(mask) = self.draft.changes.masks.get(&(self.id, word / PAGE_LEN)) else {
            return Ok(true);
        };
        Ok(mask.get(word, rows.words().get(word)?) & (1 << (row % 32)) != 0)
    }

    pub fn delete_splat(&mut self, row: u32) -> Result<bool, Fault> {
        self.checked(|this| {
            let Object::Gaussians(g) = this.base.objects.get(this.id)? else {
                return Err(Fault::InvalidField);
            };
            if !this.is_active(row)? {
                return Ok(false);
            }
            let words = g.active_rows().words();
            let word = (row / 32) as usize;
            let key = (this.id, word / PAGE_LEN);
            let changes = &mut this.draft.changes;
            if !changes.masks.contains_key(&key) {
                this.draft.lease.reserve(changes.next_bytes()?)?;
            }
            let patch = changes
                .masks
                .entry(key)
                .or_insert_with(|| PagePatch::new(key.1));
            let value = patch.get(word, words.get(word)?) & !(1 << (row % 32));
            patch.set(words, word, value);
            changes.staged = true;
            Ok(true)
        })
    }

    fn column(&self, field: M::Field, row: u32) -> Result<&'a Column<f32>, Fault> {
        if !self.is_active(row)? {
            return Err(StorageError::InactiveRow.into());
        }
        match self.base.objects.get(self.id)? {
            Object::Mesh(m) => m.column(field),
            Object::Gaussians(g) => g.column(field),
        }
        .ok_or(Fault::InvalidField)
    }

    pub fn read(&mut self, field: M::Field, row: u32) -> Result<f32, Fault> {
        self.checked(|this| {
            let original = this.column(field, row)?.get(row as usize)?;
            let key = (this.id, field, row as usize / PAGE_LEN);
            Ok(this
                .draft
                .changes
                .scalars
                .get(&key)
                .map_or(original, |p| p.get(row as usize, original)))
        })
    }

    pub fn write(&mut self, field: M::Field, row: u32, value: f32) -> Result<(), Fault> {
        self.checked(|this| {
            let column = this.column(field, row)?;
            let row = row as usize;
            let original = column.get(row)?;
            if !value.is_finite() || !original.is_finite() {
                return Err(Fault::AssertFailed);
            }
            let key = (this.id, field, row / PAGE_LEN);
            let changes = &mut this.draft.changes;
            if !changes.scalars.contains_key(&key) {
                if original == value {
                    return Ok(());
                }
                this.draft.lease.reserve(changes.next_bytes()?)?;
            }
            let patch = changes
                .scalars
                .entry(key)
                .or_insert_with(|| PagePatch::new(key.2));
            patch.set(column, row, value);
            changes.staged = true;
            Ok(())
        })
    }
}
