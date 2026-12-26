//! Fixed-topology scene transactions. Multiple plans may pin a root while a
//! single writer publishes under the store lock. A plan can only access its
//! declared targets. Every step, including an `on`, has a one-based index.

mod edit;

pub use crate::column::PagePatch;
use crate::idempotency::{Registry, Ticket};
use crate::{ActiveRows, Column, Handle, Object, ObjectTable, PAGE_BYTES, PageId, StorageError};
use edit::Changes;
pub use edit::Editor;
use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    sync::{Arc, Mutex},
};

/// Domain bridge. Collect all resident pages, including masks and immutable
/// attributes. Each editable field must identify exactly one scalar column.
/// Install the patch into that same field without changing layout or row IDs.
pub trait Asset: Clone {
    type Field: Copy + Eq + Hash;
    fn collect_pages<'a>(&'a self, pages: &mut HashSet<PageId<'a>>);
    fn active_rows(&self) -> &ActiveRows;
    fn column(&self, field: Self::Field) -> Option<&Column<f32>>;
    fn apply(&mut self, field: Self::Field, patch: PagePatch<f32>);
}

pub trait SplatAsset: Asset {
    fn apply_deletions(&mut self, patch: PagePatch<u32>);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    On(Handle, u64),
    Action,
    Irreversible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// Optional strict scene fence, in addition to mandatory object revisions.
    pub if_rev: Option<u64>,
    /// Estimated new page payload, reserved before the first step.
    pub reserve_bytes: usize,
    /// Hard ceiling on new page payload, including growth beyond the estimate.
    pub budget_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    InvalidPlan,
    KeyConflict,
    SessionExpired,
    NonAtomic,
    StaleRev,
    ResourceLimit,
    Cancelled,
    AssertFailed,
    InvalidField,
    Storage(StorageError),
}

impl From<StorageError> for Fault {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Aborted,
    RolledBack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub fault: Fault,
    pub step: usize,
    pub object: Option<Handle>,
    pub disposition: Disposition,
}

fn aborted(fault: Fault, step: usize, object: Option<Handle>) -> Failure {
    Failure {
        fault,
        step,
        object,
        disposition: Disposition::Aborted,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnchangedReason {
    NoWrites,
    Reverted,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Unchanged(UnchangedReason),
    Committed {
        rev: u64,
        revisions: HashMap<Handle, u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub name: String,
    pub rev: u64,
}

#[derive(Clone)]
pub struct State<M, G> {
    rev: u64,
    objects: ObjectTable<M, G>,
    metadata: HashMap<Handle, Metadata>,
}

impl<M, G> State<M, G> {
    pub fn rev(&self) -> u64 {
        self.rev
    }
    pub fn objects(&self) -> &ObjectTable<M, G> {
        &self.objects
    }
    pub fn metadata(&self, id: Handle) -> Option<&Metadata> {
        self.metadata.get(&id)
    }
    pub fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = Handle> + 'a {
        self.metadata
            .iter()
            .filter_map(move |(&h, m)| (m.name == name).then_some(h))
    }
}

/// Each entry is the complete state preceding one commit. The new scene
/// revision identifies that commit. Data and history share a publication point.
pub struct Root<M, G> {
    state: Arc<State<M, G>>,
    history: Vec<Arc<State<M, G>>>,
}

impl<M, G> Root<M, G> {
    pub fn state(&self) -> &State<M, G> {
        &self.state
    }
    pub fn history(&self) -> &[Arc<State<M, G>>] {
        &self.history
    }
}

struct Live<M, G> {
    root: Arc<Root<M, G>>,
    resident: usize,
    reserved: usize,
}

pub struct Store<M, G> {
    live: Mutex<Live<M, G>>,
    pub(crate) requests: Registry,
    limit: usize,
}

impl<M, G> Store<M, G> {
    fn lock(&self) -> std::sync::MutexGuard<'_, Live<M, G>> {
        // Asset code runs only against private copies, before the infallible
        // publication block. A panic there must still let Lease::drop run.
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl<M: Asset, G: SplatAsset<Field = M::Field>> Store<M, G> {
    pub fn new(
        objects: ObjectTable<M, G>,
        rev: u64,
        limit: usize,
        mut metadata: impl FnMut(&str) -> Metadata,
    ) -> Result<Self, Fault> {
        let mut pages = HashSet::new();
        let mut info = HashMap::new();
        for (id, object) in objects.iter() {
            match object {
                Object::Mesh(m) => m.collect_pages(&mut pages),
                Object::Gaussians(g) => g.collect_pages(&mut pages),
            }
            info.insert(objects.resolve(id)?, metadata(id));
        }
        let resident = pages
            .len()
            .checked_mul(PAGE_BYTES)
            .filter(|&bytes| bytes <= limit)
            .ok_or(Fault::ResourceLimit)?;
        let state = Arc::new(State {
            rev,
            objects,
            metadata: info,
        });
        let root = Arc::new(Root {
            state,
            history: Vec::new(),
        });
        Ok(Self {
            requests: Registry::default(),
            live: Mutex::new(Live {
                root,
                resident,
                reserved: 0,
            }),
            limit,
        })
    }

    pub fn snapshot(&self) -> Arc<Root<M, G>> {
        self.lock().root.clone()
    }

    /// Unique data page bytes in the current root and history, and bytes
    /// reserved for all open batches. Metadata/allocator overhead is separate.
    pub fn usage(&self) -> (usize, usize) {
        let live = self.lock();
        (live.resident, live.reserved)
    }

    pub fn begin(&self, options: Options, plan: &[Step]) -> Result<Batch<'_, M, G>, Failure> {
        let base = self.snapshot();
        if plan.is_empty() || plan.len() > 64 {
            return Err(aborted(Fault::InvalidPlan, plan.len().clamp(1, 65), None));
        }
        let mut targets = Vec::with_capacity(plan.len());
        let mut reads = Vec::new();
        let mut current = None;
        for (i, op) in plan.iter().enumerate() {
            let step = i + 1;
            match *op {
                Step::Irreversible => return Err(aborted(Fault::NonAtomic, step, current)),
                Step::On(id, rev) => {
                    if base.state.metadata(id).map(|m| m.rev) != Some(rev) {
                        return Err(aborted(Fault::StaleRev, step, Some(id)));
                    }
                    reads.push((step, id, rev));
                    current = Some(id);
                }
                Step::Action => {}
            }
            targets.push(current.ok_or_else(|| aborted(Fault::InvalidPlan, step, None))?);
        }
        if options.if_rev.is_some_and(|r| r != base.state.rev) {
            return Err(aborted(Fault::StaleRev, 1, None));
        }
        let mut lease = Lease {
            store: self,
            bytes: 0,
            limit: options.budget_bytes,
        };
        lease
            .reserve(options.reserve_bytes)
            .map_err(|e| aborted(e, 1, None))?;
        Ok(Batch {
            base,
            targets,
            reads,
            if_rev: options.if_rev,
            cursor: 0,
            draft: Ok(Draft {
                changes: Changes::default(),
                lease,
            }),
        })
    }
}

struct Lease<'a, M, G> {
    store: &'a Store<M, G>,
    bytes: usize,
    limit: usize,
}

impl<M, G> Lease<'_, M, G> {
    fn reserve(&mut self, bytes: usize) -> Result<(), Fault> {
        if bytes <= self.bytes {
            return Ok(());
        }
        let mut live = self.store.lock();
        let extra = bytes - self.bytes;
        if bytes > self.limit || extra > self.store.limit - live.resident - live.reserved {
            return Err(Fault::ResourceLimit);
        }
        live.reserved += extra;
        self.bytes = bytes;
        Ok(())
    }
}

impl<M, G> Drop for Lease<'_, M, G> {
    fn drop(&mut self) {
        if self.bytes != 0 {
            self.store.lock().reserved -= self.bytes;
        }
    }
}

struct Draft<'a, M: Asset, G> {
    // Field drop order keeps the lease charged until every private page is gone.
    changes: Changes<M::Field>,
    lease: Lease<'a, M, G>,
}

#[must_use = "dropping a batch discards all staged edits"]
pub struct Batch<'a, M: Asset, G> {
    base: Arc<Root<M, G>>,
    targets: Vec<Handle>,
    reads: Vec<(usize, Handle, u64)>,
    if_rev: Option<u64>,
    cursor: usize,
    draft: Result<Draft<'a, M, G>, Failure>,
}

impl<M: Asset, G: SplatAsset<Field = M::Field>> Batch<'_, M, G> {
    /// Executes one declared step. Even if the caller catches an editor error
    /// or unwinds, the batch cannot publish a successful prefix.
    pub fn step<T>(
        &mut self,
        run: impl FnOnce(&mut Editor<'_, '_, M, G>) -> Result<T, Fault>,
    ) -> Result<T, Failure> {
        let step = self.cursor + 1;
        let target = self.targets.get(self.cursor).copied();
        let failure =
            self.draft
                .as_ref()
                .map_err(|e| *e)?
                .changes
                .failure(Fault::InvalidPlan, step, target);
        // Leave the batch closed until the entire step returns successfully.
        let mut draft = std::mem::replace(&mut self.draft, Err(failure))?;
        let id = target.ok_or(failure)?;
        self.cursor = step;
        let mut editor = Editor::new(id, &self.base.state, &mut draft);
        let result = run(&mut editor);
        let result = editor.error.map_or(result, Err);
        match result {
            Ok(value) => {
                self.draft = Ok(draft);
                Ok(value)
            }
            Err(fault) => {
                let failure = draft.changes.failure(fault, step, target);
                self.draft = Err(failure);
                Err(failure)
            }
        }
    }

    /// Cancellation after a completed step is attributed to that step.
    pub fn cancel(&mut self) -> Failure {
        let failure = self.cancellation();
        self.draft = Err(failure);
        failure
    }

    pub(crate) fn cancellation(&self) -> Failure {
        let draft = match &self.draft {
            Err(first) => return *first,
            Ok(draft) => draft,
        };
        let step = self.cursor.max(1);
        draft
            .changes
            .failure(Fault::Cancelled, step, Some(self.targets[step - 1]))
    }

    pub fn commit(self) -> Result<Outcome, Failure> {
        self.commit_with(None)
    }

    pub(crate) fn commit_with(self, request: Option<(&Ticket, u64)>) -> Result<Outcome, Failure> {
        // Keep the draft intact across early returns. The later lock guard
        // drops first, then the draft drops its changes before its lease.
        let mut draft = self.draft?;
        let changes = &draft.changes;
        if self.cursor != self.targets.len() {
            return Err(changes.failure(
                Fault::InvalidPlan,
                self.cursor + 1,
                Some(self.targets[self.cursor]),
            ));
        }
        let mut live = draft.lease.store.lock();
        let root = &live.root;
        for &(step, id, rev) in &self.reads {
            if root.state.metadata(id).map(|m| m.rev) != Some(rev) {
                return Err(changes.failure(Fault::StaleRev, step, Some(id)));
            }
        }
        if self.if_rev.is_some_and(|r| r != root.state.rev) {
            return Err(changes.failure(Fault::StaleRev, 1, None));
        }
        let dirty = changes.dirty(&self.base.state);
        if dirty.is_empty() {
            return Ok(Outcome::Unchanged(if changes.staged {
                UnchangedReason::Reverted
            } else {
                UnchangedReason::NoWrites
            }));
        }
        let rev =
            root.state.rev.checked_add(1).ok_or_else(|| {
                changes.failure(Fault::Storage(StorageError::IdExhausted), 1, None)
            })?;
        let mut revisions = HashMap::new();
        for &(step, id, old) in &self.reads {
            if dirty.contains(&id) {
                let next = old.checked_add(1).ok_or_else(|| {
                    changes.failure(Fault::Storage(StorageError::IdExhausted), step, Some(id))
                })?;
                revisions.insert(id, next);
            }
        }
        // Start with the latest state, never the entry state. Unread objects
        // and history entries from intervening commits must survive.
        let mut state = (*root.state).clone();
        state.rev = rev;
        for (&id, &next) in &revisions {
            state.metadata.get_mut(&id).unwrap().rev = next;
        }
        let added = draft.changes.apply(&mut state);
        let mut history = root.history.clone();
        history.push(root.state.clone());
        let next = Arc::new(Root {
            state: Arc::new(state),
            history,
        });
        // Only take the receipt lock after all asset code has finished. If a
        // cancellation won, retire the private root outside the writer lock
        // and before the draft's lease, just like the other early exits.
        let publication = if let Some((ticket, changed)) = request {
            match ticket.prepare(rev, &revisions, changed) {
                Ok(publication) => Some(publication),
                Err(failure) => {
                    drop(live);
                    return Err(failure);
                }
            }
        } else {
            None
        };
        // Every changed destination adds exactly one page. All old physical
        // pages are still reachable through history, including long reads.
        live.reserved -= draft.lease.bytes;
        draft.lease.bytes = 0;
        live.resident += added;
        live.root = next;
        if let Some(publication) = publication {
            publication.finish();
        }
        Ok(Outcome::Committed { rev, revisions })
    }
}
