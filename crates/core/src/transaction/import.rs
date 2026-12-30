//! Exclusive admission for a load prefix. Only the dispatcher holding the
//! mutable store can see provisional handles. Existing snapshots stay pinned.
use super::{Asset, Fault, Object, Root, SplatAsset, Store, spill::Visibility};
use std::sync::Arc;

struct Previous<M, G> {
    root: Arc<Root<M, G>>,
    visibility: Visibility,
}

pub struct Imports<'a, M, G> {
    store: &'a mut Store<M, G>,
    previous: Option<Previous<M, G>>,
    names: Vec<String>,
}

impl<M: Asset, G: SplatAsset<Field = M::Field>> Store<M, G> {
    pub fn stage_imports(&mut self, assets: Vec<Object<M, G>>) -> Result<Imports<'_, M, G>, Fault> {
        let mut names = Vec::new();
        let mut previous = None;
        if !assets.is_empty() {
            let mut live = self.lock();
            let old = live.root.clone();
            let mut state = (*old.state).clone();
            let objects = Arc::make_mut(&mut state.objects);
            for asset in assets {
                let id = objects.insert(asset)?;
                let name = objects.short_id(id)?;
                state.versions.set(id, 1, name.into());
                names.push(name.to_owned());
            }
            state.page_identity = Arc::new(());
            // Register the pre-edit pages now. A load followed by an edit
            // can retain them exclusively through history or a baseline.
            let visibility = live.spill.admit_import(&state)?;
            live.root = Arc::new(old.with_state(state));
            previous = Some(Previous {
                root: old,
                visibility,
            });
        }
        Ok(Imports {
            store: self,
            previous,
            names,
        })
    }
}

impl<M: Asset, G: SplatAsset<Field = M::Field>> Imports<'_, M, G> {
    pub fn store(&self) -> &Store<M, G> {
        self.store
    }
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// An edit already published a new scene revision. Advance the scene
    /// fence for an append without an edit, keeping the initial load at 0.
    pub fn finish(mut self) -> Result<(), Fault> {
        if let Some(Previous { root: old, .. }) = &self.previous {
            let mut live = self.store.lock();
            if live.root.state.rev == old.state.rev {
                let mut state = (*live.root.state).clone();
                if old.state.objects.iter().next().is_some() {
                    state.rev = old.next_id()?.revision();
                }
                live.root = Arc::new(live.root.with_state(state));
            }
        }
        self.previous = None;
        Ok(())
    }
}

impl<M, G> Drop for Imports<'_, M, G> {
    fn drop(&mut self) {
        if let Some(Previous {
            root: old,
            visibility,
        }) = self.previous.take()
        {
            let mut live = self.store.lock();
            if old.state.rev == live.root.state.rev {
                live.spill.abort_import(visibility);
                live.root = old;
            }
        }
    }
}
