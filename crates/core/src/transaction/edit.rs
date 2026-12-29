use super::{Asset, Disposition, Draft, Failure, Fault, PagePatch, SplatAsset, State};
use crate::{Column, Handle, Object, PAGE_BYTES, PAGE_LEN, StorageError};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(super) struct Changes<F, M, G> {
    names: HashMap<Handle, String>,
    visible: HashMap<Handle, bool>,
    replacements: HashMap<Handle, (Object<M, G>, usize)>,
    scalars: HashMap<(Handle, F, usize), PagePatch<f32>>,
    masks: HashMap<(Handle, usize), PagePatch<u32>>,
    pub(super) staged: bool,
}

impl<F, M, G> Default for Changes<F, M, G> {
    fn default() -> Self {
        Self {
            names: HashMap::new(),
            visible: HashMap::new(),
            replacements: HashMap::new(),
            scalars: HashMap::new(),
            masks: HashMap::new(),
            staged: false,
        }
    }
}

impl<F, M, G> Changes<F, M, G> {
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

    fn required_bytes(&self, additional: usize) -> Result<usize, Fault> {
        self.scalars
            .len()
            .checked_add(self.masks.len())
            .and_then(|n| n.checked_add(additional))
            .and_then(|n| {
                self.replacements
                    .values()
                    .try_fold(n, |sum, (_, count)| sum.checked_add(*count))
            })
            .and_then(|n| n.checked_mul(PAGE_BYTES))
            .ok_or(Fault::ResourceLimit)
    }

    pub(super) fn dirty(&self, base: &State<M, G>) -> HashSet<Handle> {
        let mut ids: HashSet<_> = self.replacements.keys().copied().collect();
        for (&id, &visible) in &self.visible {
            if base.hidden.contains(&id) == visible {
                ids.insert(id);
            }
        }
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

    pub(super) fn apply(
        mut self,
        state: &mut State<M, G>,
        revisions: &HashMap<Handle, u64>,
    ) -> Result<(), Fault>
    where
        M: Asset<Field = F>,
        G: SplatAsset<Field = F>,
        F: Copy,
    {
        for (id, visible) in self.visible {
            let hidden = Arc::make_mut(&mut state.hidden);
            if visible {
                hidden.remove(&id);
            } else {
                hidden.insert(id);
            }
        }
        for (&id, &rev) in revisions {
            let name = self
                .names
                .remove(&id)
                .map_or_else(|| state.versions.get(id).unwrap().name.clone(), Arc::from);
            state.versions.set(id, rev, name);
        }
        // Install private replacements before any later scalar/mask patches.
        // The published root is still untouched if patch preparation fails.
        for (id, (replacement, _)) in self.replacements {
            match (Arc::make_mut(&mut state.objects).get_mut(id)?, replacement) {
                (Object::Mesh(m), Object::Mesh(new)) => *m = new,
                (Object::Gaussians(g), Object::Gaussians(new)) => *g = new,
                _ => return Err(Fault::InvalidField),
            }
        }
        for ((id, field, _), mut patch) in self.scalars {
            if patch.changed() {
                let column = match state.objects.get(id)? {
                    Object::Mesh(m) => m.column(field),
                    Object::Gaussians(g) => g.column(field),
                }
                .ok_or(Fault::InvalidField)?;
                patch.prepare(column)?;
                match Arc::make_mut(&mut state.objects).get_mut(id).unwrap() {
                    Object::Mesh(m) => m.apply(field, patch),
                    Object::Gaussians(g) => g.apply(field, patch),
                }
            }
        }
        for ((id, _), mut patch) in self.masks {
            let Object::Gaussians(g) = Arc::make_mut(&mut state.objects).get_mut(id).unwrap()
            else {
                unreachable!()
            };
            patch.prepare(g.active_rows().words())?;
            g.apply_deletions(patch);
        }
        Ok(())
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

    pub fn is_visible(&self) -> bool {
        self.draft
            .changes
            .visible
            .get(&self.id)
            .copied()
            .unwrap_or_else(|| !self.base.hidden.contains(&self.id))
    }
    pub fn set_visible(&mut self, visible: bool) {
        if self.error.is_none() && visible != self.is_visible() {
            self.draft.changes.visible.insert(self.id, visible);
            self.draft.changes.staged = true;
        }
    }

    fn working(&self) -> Result<&Object<M, G>, Fault> {
        if let Some((asset, _)) = self.draft.changes.replacements.get(&self.id) {
            return Ok(asset);
        }
        Ok(self.base.objects.get(self.id)?)
    }

    fn mesh_base(&self) -> Result<&M, Fault> {
        match self.working()? {
            Object::Mesh(mesh) => Ok(mesh),
            _ => Err(Fault::InvalidField),
        }
    }

    /// Materialize the working geometry, including earlier scalar edits.
    pub fn mesh(&self) -> Result<M, Fault> {
        let mut mesh = self.mesh_base()?.clone();
        for (&(id, field, _), patch) in &self.draft.changes.scalars {
            if id == self.id && patch.changed() {
                let mut patch = patch.snapshot();
                patch.prepare(mesh.column(field).ok_or(Fault::InvalidField)?)?;
                mesh.apply(field, patch);
            }
        }
        Ok(mesh)
    }

    /// Materialize selection inputs from the same scalar pages and deletion
    /// masks that the transaction would publish, without changing the draft.
    pub fn gaussians(&self) -> Result<G, Fault> {
        let Object::Gaussians(base) = self.working()? else {
            return Err(Fault::InvalidField);
        };
        let mut g = base.clone();
        for (&(id, field, _), patch) in &self.draft.changes.scalars {
            if id == self.id && patch.changed() {
                let mut patch = patch.snapshot();
                patch.prepare(g.column(field).ok_or(Fault::InvalidField)?)?;
                g.apply(field, patch);
            }
        }
        for (&(id, _), patch) in &self.draft.changes.masks {
            if id == self.id {
                let mut patch = patch.snapshot();
                patch.prepare(g.active_rows().words())?;
                g.apply_deletions(patch);
            }
        }
        Ok(g)
    }

    /// Stage a topology result on the declared mesh. None preserves the
    /// current draft (including net-zero scalar edits). Reserve every new
    /// physical page before retaining it. Subsequent patches use the new IDs.
    pub fn edit_mesh<R>(
        &mut self,
        edit: impl FnOnce(&M) -> Result<(Option<M>, R), Fault>,
    ) -> Result<R, Fault> {
        self.checked(|this| {
            let (replacement, result) = edit(&this.mesh()?)?;
            if let Some(mesh) = replacement {
                this.replace(Object::Mesh(mesh))?;
            }
            Ok(result)
        })
    }

    /// Stage complete splat columns (including orientation and SH) on the
    /// declared object. Earlier edits have already been materialized.
    pub fn edit_gaussians<R>(
        &mut self,
        edit: impl FnOnce(&G) -> Result<(Option<G>, R), Fault>,
    ) -> Result<R, Fault> {
        self.checked(|this| {
            let (replacement, result) = edit(&this.gaussians()?)?;
            if let Some(g) = replacement {
                this.replace(Object::Gaussians(g))?;
            }
            Ok(result)
        })
    }

    fn replace(&mut self, replacement: Object<M, G>) -> Result<(), Fault> {
        let mut before = HashSet::new();
        let mut after = HashSet::new();
        match (self.base.objects.get(self.id)?, &replacement) {
            (Object::Mesh(old), Object::Mesh(new)) => {
                old.collect_pages(&mut before);
                new.collect_pages(&mut after);
            }
            (Object::Gaussians(old), Object::Gaussians(new)) => {
                old.collect_pages(&mut before);
                new.collect_pages(&mut after);
            }
            _ => return Err(Fault::InvalidField),
        }
        let pages = after.difference(&before).count();
        let changes = &mut self.draft.changes;
        changes.scalars.retain(|(id, _, _), _| *id != self.id);
        changes.masks.retain(|(id, _), _| *id != self.id);
        changes.replacements.remove(&self.id);
        self.draft.lease.reserve(changes.required_bytes(pages)?)?;
        changes.replacements.insert(self.id, (replacement, pages));
        changes.staged = true;
        Ok(())
    }

    pub fn active(&mut self, row: u32) -> Result<bool, Fault> {
        self.checked(|this| this.is_active(row))
    }

    fn is_active(&self, row: u32) -> Result<bool, Fault> {
        let rows = match self.working()? {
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
        Ok(mask.get(word, rows.words().get(word)?)? & (1 << (row % 32)) != 0)
    }

    pub fn delete_splat(&mut self, row: u32) -> Result<bool, Fault> {
        self.checked(|this| {
            let Object::Gaussians(g) = this.working()? else {
                return Err(Fault::InvalidField);
            };
            if !this.is_active(row)? {
                return Ok(false);
            }
            let words = g.active_rows().words().clone();
            let word = (row / 32) as usize;
            let key = (this.id, word / PAGE_LEN);
            let changes = &mut this.draft.changes;
            if !changes.masks.contains_key(&key) {
                this.draft.lease.reserve(changes.required_bytes(1)?)?;
            }
            let patch = changes
                .masks
                .entry(key)
                .or_insert_with(|| PagePatch::new(key.1));
            let value = patch.get(word, words.get(word)?)? & !(1 << (row % 32));
            patch.set(&words, word, value)?;
            changes.staged = true;
            Ok(true)
        })
    }

    fn column(&self, field: M::Field, row: u32) -> Result<&Column<f32>, Fault> {
        if !self.is_active(row)? {
            return Err(StorageError::InactiveRow.into());
        }
        match self.working()? {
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
                .map_or(Ok(original), |p| p.get(row as usize, original))?)
        })
    }

    pub fn write(&mut self, field: M::Field, row: u32, value: f32) -> Result<(), Fault> {
        self.checked(|this| {
            let column = this.column(field, row)?.clone();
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
                this.draft.lease.reserve(changes.required_bytes(1)?)?;
            }
            let patch = changes
                .scalars
                .entry(key)
                .or_insert_with(|| PagePatch::new(key.2));
            patch.set(&column, row, value)?;
            changes.staged = true;
            Ok(())
        })
    }
}
