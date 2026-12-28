//! Persistent metadata indexed by the bits of a stable slot. Path copying
//! costs at most usize::BITS + 1 nodes per touched handle. No table scan or
//! name copy occurs when stepping through history.
use super::{Asset, Handle, Metadata, Object, State};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Default)]
pub(super) struct Versions {
    value: Option<Arc<Version>>,
    children: [Option<Arc<Versions>>; 2],
}

pub(super) struct Version {
    id: Handle,
    pub rev: u64,
    pub name: Arc<str>,
    // Keep the B2 borrowed metadata API without copying arbitrary strings
    // on the history path. Derived data belongs to this exact object version.
    metadata: OnceLock<Metadata>,
    active_count: OnceLock<usize>,
}

impl Versions {
    pub fn get(&self, id: Handle) -> Option<&Version> {
        let mut node = self;
        let mut slot = id.slot();
        while slot != 0 {
            node = node.children[slot & 1].as_deref()?;
            slot >>= 1;
        }
        node.value.as_deref().filter(|v| v.id == id)
    }

    pub fn set(&mut self, id: Handle, rev: u64, name: Arc<str>) {
        let mut node = self;
        let mut slot = id.slot();
        while slot != 0 {
            node = Arc::make_mut(node.children[slot & 1].get_or_insert_with(Arc::default));
            slot >>= 1;
        }
        node.value = Some(Arc::new(Version {
            id,
            rev,
            name,
            metadata: OnceLock::new(),
            active_count: OnceLock::new(),
        }));
    }
}

impl<M, G> State<M, G> {
    pub fn metadata(&self, id: Handle) -> Option<&Metadata> {
        let version = self.versions.get(id)?;
        Some(version.metadata.get_or_init(|| Metadata {
            rev: version.rev,
            name: version.name.to_string(),
        }))
    }

    pub fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = Handle> + 'a {
        self.objects.iter().filter_map(move |(key, _)| {
            let id = self.objects.resolve(key).ok()?;
            (self.versions.get(id)?.name.as_ref() == name).then_some(id)
        })
    }

    /// Inspect the derived count without scanning on a cache miss.
    pub fn cached_active_count(&self, id: Handle) -> Option<usize> {
        self.versions.get(id)?.active_count.get().copied()
    }
}

impl<M: Asset, G: Asset> State<M, G> {
    /// Live vertices or splats in this snapshot, computed once per revision.
    pub fn active_count(&self, id: Handle) -> Result<Option<usize>, crate::StorageError> {
        let Some(version) = self.versions.get(id) else {
            return Ok(None);
        };
        if let Some(count) = version.active_count.get() {
            return Ok(Some(*count));
        }
        let rows = match self.objects.get(id)? {
            Object::Mesh(m) => m.active_rows(),
            Object::Gaussians(g) => g.active_rows(),
        };
        let count = rows.count()?;
        Ok(Some(*version.active_count.get_or_init(|| count)))
    }
}
