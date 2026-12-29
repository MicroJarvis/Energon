//! Session-local names and stable handles. Cloned roots share allocation
//! counters so discarding an edit or branching from history cannot recycle IDs.

use crate::StorageError;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Handle {
    slot: usize,
    generation: u64,
}

impl Handle {
    pub fn slot(self) -> usize {
        self.slot
    }
    pub fn generation(self) -> u64 {
        self.generation
    }
}

pub enum Key<'a> {
    ShortId(&'a str),
    Handle(Handle),
}

impl From<Handle> for Key<'_> {
    fn from(handle: Handle) -> Self {
        Self::Handle(handle)
    }
}

impl<'a> From<&'a str> for Key<'a> {
    fn from(id: &'a str) -> Self {
        Self::ShortId(id)
    }
}

/// Payloads live in the domain layer. A mutable lookup lends only the payload,
/// so callers cannot change an m ID into a Gaussian object or vice versa.
#[derive(Clone, Debug, PartialEq)]
pub enum Object<M, G> {
    Mesh(M),
    Gaussians(G),
}

#[derive(Clone)]
struct Entry<M, G> {
    id: String,
    generation: u64,
    object: Object<M, G>,
}

#[derive(Default)]
struct Names {
    mesh: AtomicU64,
    gs: AtomicU64,
}

// A process-wide ticket also rejects a handle from another session. Only
// uniqueness is needed here. The borrow of the table orders payload access.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn next(counter: &AtomicU64) -> Result<u64, StorageError> {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
        .map(|v| v + 1)
        .map_err(|_| StorageError::IdExhausted)
}

#[derive(Clone)]
pub struct ObjectTable<M, G> {
    names: Arc<Names>,
    ids: HashMap<String, Handle>,
    slots: Vec<Option<Entry<M, G>>>,
    free: Vec<usize>,
}

impl<M, G> Default for ObjectTable<M, G> {
    fn default() -> Self {
        Self {
            names: Arc::default(),
            ids: HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<M, G> ObjectTable<M, G> {
    pub fn insert(&mut self, object: Object<M, G>) -> Result<Handle, StorageError> {
        let (prefix, counter) = match &object {
            Object::Mesh(_) => ('m', &self.names.mesh),
            Object::Gaussians(_) => ('g', &self.names.gs),
        };
        let generation = next(&GENERATION)?;
        let id = format!("{prefix}{}", next(counter)?);
        let slot = self.free.pop().unwrap_or_else(|| {
            self.slots.push(None);
            self.slots.len() - 1
        });
        let handle = Handle { slot, generation };
        self.ids.insert(id.clone(), handle);
        self.slots[slot] = Some(Entry {
            id,
            generation,
            object,
        });
        Ok(handle)
    }

    /// The only path from an external key to a slot, for reads and writes alike.
    pub fn resolve<'a>(&self, key: impl Into<Key<'a>>) -> Result<Handle, StorageError> {
        let handle = match key.into() {
            Key::ShortId(id) => *self.ids.get(id).ok_or(StorageError::InvalidShortId)?,
            Key::Handle(handle) => handle,
        };
        match self.slots.get(handle.slot) {
            Some(Some(entry)) if entry.generation == handle.generation => Ok(handle),
            _ => Err(StorageError::StaleHandle),
        }
    }

    pub fn short_id(&self, handle: Handle) -> Result<&str, StorageError> {
        let slot = self.resolve(handle)?.slot;
        Ok(&self.slots[slot].as_ref().unwrap().id)
    }

    pub fn get<'a>(&self, key: impl Into<Key<'a>>) -> Result<&Object<M, G>, StorageError> {
        let slot = self.resolve(key)?.slot;
        Ok(&self.slots[slot].as_ref().unwrap().object)
    }

    pub fn get_mut<'a>(
        &mut self,
        key: impl Into<Key<'a>>,
    ) -> Result<Object<&mut M, &mut G>, StorageError> {
        let slot = self.resolve(key)?.slot;
        Ok(match &mut self.slots[slot].as_mut().unwrap().object {
            Object::Mesh(m) => Object::Mesh(m),
            Object::Gaussians(g) => Object::Gaussians(g),
        })
    }

    pub fn remove<'a>(&mut self, key: impl Into<Key<'a>>) -> Result<Object<M, G>, StorageError> {
        let slot = self.resolve(key)?.slot;
        let entry = self.slots[slot].take().unwrap();
        self.ids.remove(&entry.id);
        self.free.push(slot);
        Ok(entry.object)
    }

    /// Include gaps from aborted admissions when restoring a session.
    pub fn name_counters(&self) -> [u64; 2] {
        [
            self.names.mesh.load(Ordering::Relaxed),
            self.names.gs.load(Ordering::Relaxed),
        ]
    }

    pub fn reserve_names(&self, [mesh, gs]: [u64; 2]) {
        self.names.mesh.fetch_max(mesh, Ordering::Relaxed);
        self.names.gs.fetch_max(gs, Ordering::Relaxed);
    }

    pub(crate) fn entry_count(&self) -> usize {
        self.ids.len()
    }

    pub(crate) fn restore_from(&mut self, source: &Self, id: Handle) -> Result<(), StorageError>
    where
        M: Clone,
        G: Clone,
    {
        self.resolve(id)?;
        source.resolve(id)?;
        self.slots[id.slot] = source.slots[id.slot].clone();
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Object<M, G>)> {
        self.slots
            .iter()
            .flatten()
            .map(|e| (e.id.as_str(), &e.object))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StorageError::*;

    #[test]
    fn same_and_cross_kind_reuse_rejects_stale_reads_writes_and_removals() {
        let mut table = ObjectTable::default();
        let mut handle = table.insert(Object::Mesh(1)).unwrap();
        let other = table.insert(Object::Gaussians(2)).unwrap();
        assert_eq!(table.resolve("m1"), Ok(handle));
        assert_eq!(table.short_id(other), Ok("g1"));
        for i in 0..100 {
            let old = handle;
            let id = table.short_id(old).unwrap().to_owned();
            table.remove(old).unwrap();
            assert_eq!(table.get(old), Err(StaleHandle));
            assert_eq!(table.get_mut(id.as_str()), Err(InvalidShortId));
            let object = if i % 3 == 0 {
                Object::Mesh(i)
            } else {
                Object::Gaussians(i)
            };
            handle = table.insert(object.clone()).unwrap();
            assert_eq!(handle.slot(), old.slot());
            assert!(handle.generation() > old.generation());
            assert_eq!(table.get(old), Err(StaleHandle));
            assert_eq!(table.get_mut(old), Err(StaleHandle));
            assert_eq!(table.remove(old), Err(StaleHandle));
            assert_eq!(table.get(id.as_str()), Err(InvalidShortId));
            assert_eq!(table.get_mut(id.as_str()), Err(InvalidShortId));
            assert_eq!(table.remove(id.as_str()), Err(InvalidShortId));
            assert_eq!(table.get(handle), Ok(&object));
            assert_eq!(table.get("g1"), Ok(&Object::Gaussians(2)));
        }
        assert_eq!(table.iter().count(), 2);
    }

    #[test]
    fn reuse_in_a_new_root_preserves_the_old_mapping_only_in_the_snapshot() {
        let mut current = ObjectTable::<_, u32>::default();
        let old = current.insert(Object::Mesh(7)).unwrap();
        let snapshot = current.clone();
        current.remove("m1").unwrap();
        let new = current.insert(Object::Mesh(8)).unwrap();
        assert_eq!(old.slot(), new.slot());
        assert_eq!(current.get(old), Err(StaleHandle));
        assert_eq!(current.get("m1"), Err(InvalidShortId));
        assert_eq!(snapshot.get(old), Ok(&Object::Mesh(7)));
        assert_eq!(snapshot.resolve("m1"), Ok(old));
        assert_eq!(snapshot.get(new), Err(StaleHandle));
        assert_eq!(current.get("m2"), Ok(&Object::Mesh(8)));
    }

    #[test]
    fn divergent_roots_do_not_reissue_names_or_handles() {
        let mut table = ObjectTable::<u32, u32>::default();
        let mut branch = table.clone();
        let a = branch.insert(Object::Mesh(5)).unwrap();
        let b = table.insert(Object::Mesh(8)).unwrap();
        assert_eq!(a.slot(), b.slot());
        assert_eq!(table.get_mut(a), Err(StaleHandle));
        assert_eq!(table.get("m1"), Err(InvalidShortId));
        assert_eq!(branch.get(b), Err(StaleHandle));
        assert_eq!(table.get("m2"), Ok(&Object::Mesh(8)));
        assert_eq!(branch.remove("m1"), Ok(Object::Mesh(5)));
    }

    #[test]
    fn counters_never_wrap_or_consume_free_slots_on_failure() {
        let generation = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next(&generation), Ok(u64::MAX));
        assert_eq!(next(&generation), Err(IdExhausted));
        assert_eq!(next(&generation), Err(IdExhausted));
        let mut table = ObjectTable::default();
        let a = table.insert(Object::Mesh(1)).unwrap();
        table.remove(a).unwrap();
        table.names.mesh.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(table.insert(Object::Mesh(2)), Err(IdExhausted));
        assert_eq!(table.insert(Object::Gaussians(3)).unwrap().slot(), a.slot());
        assert_eq!(table.get(a), Err(StaleHandle));
    }
}
