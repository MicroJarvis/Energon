//! Scene transactions. Multiple plans may pin a root while a
//! single writer publishes under the store lock. A plan can only access its
//! declared targets. Every step, including an `on`, has a one-based index.
//!
//! A store is one history session. [Batch::commit_with_id] returns the
//! publication ID of a net edit. Pass the observed [Root::tx_id] to
//! [Store::undo] or [Store::redo]. Both compare the head under the writer
//! lock and return a fresh ID. [Store::tx] also supports keyed PV5 retries.
//! Use [Root::undo_len] and [Root::redo_len] for constant-time depths.
//! [Root::history] builds an owned list of earlier states on request.
//!
//! Publication indexes the incoming scene by physical page identity without
//! walking history. Discarded branches stay charged through their last reader.

mod spill;
pub use spill::SpillStats;
pub mod geometry;
pub use geometry::{
    GeometryAsset, GeometryBridgeError, GeometryBudget, GeometryBudgetResource, GeometryCommit,
    GeometryEditor, GeometryMetrics, GeometryStore, GeometryUsage,
};
mod edit;
mod history;
mod import;
pub use import::Imports;
mod versions;

pub use crate::column::PagePatch;
use crate::idempotency::{Registry, Ticket};
use crate::{ActiveRows, Column, Handle, Object, ObjectTable, PAGE_BYTES, PageId, StorageError};
use edit::Changes;
pub use edit::Editor;
use history::History;
pub use history::{Direction, HistoryError, HistoryReceipt, HistoryStats, Recovery, Root, TxId};
use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use versions::Versions;

/// Domain bridge. Collect all resident pages, including masks and immutable
/// attributes. Each editable field must identify exactly one scalar column.
/// Install the patch into that same field without changing layout or row IDs.
pub trait Asset: Clone {
    type Field: Copy + Eq + Hash;
    fn collect_pages<'a>(&'a self, pages: &mut HashSet<PageId<'a>>);
    /// Validate every cold input, including immutable source data and masks,
    /// before an export starts writing to its destination.
    fn verify_pages(&self) -> Result<(), StorageError> {
        let mut pages = HashSet::new();
        self.collect_pages(&mut pages);
        pages.into_iter().try_for_each(PageId::verify)
    }
    fn active_rows(&self) -> &ActiveRows;
    fn column(&self, field: Self::Field) -> Option<&Column<f32>>;
    fn apply(&mut self, field: Self::Field, patch: PagePatch<f32>);
}

pub trait SplatAsset: Asset {
    fn apply_deletions(&mut self, patch: PagePatch<u32>);
}

pub const HISTORY_SPILL_TRIGGER: usize = 144 * 1024 * 1024;
pub const HISTORY_SPILL_LIMIT: usize = 192 * 1024 * 1024;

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
    EmptySelection,
    InvalidField,
    History(HistoryError),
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
    objects: Arc<ObjectTable<M, G>>,
    versions: Versions,
    hidden: Arc<HashSet<Handle>>,
    page_identity: Arc<()>,
}

impl<M, G> State<M, G> {
    pub fn is_visible(&self, id: Handle) -> Result<bool, StorageError> {
        self.objects.resolve(id)?;
        Ok(!self.hidden.contains(&id))
    }
    pub fn rev(&self) -> u64 {
        self.rev
    }
    pub fn objects(&self) -> &ObjectTable<M, G> {
        &self.objects
    }

    pub(super) fn page_cache_key(&self) -> usize {
        Arc::as_ptr(&self.page_identity).addr()
    }
}

struct Live<M, G> {
    // Stop and join the worker before releasing any active root.
    spill: spill::Spill,
    root: Arc<Root<M, G>>,
    history: History<M, G>,
    reserved: usize,
}

pub struct Store<M, G> {
    live: Mutex<Live<M, G>>,
    pub(crate) requests: Registry,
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
        metadata: impl FnMut(&str) -> Metadata,
    ) -> Result<Self, Fault> {
        Self::new_with_spill_dir(objects, rev, limit, metadata, None::<PathBuf>)
    }

    pub fn new_with_spill_dir(
        objects: ObjectTable<M, G>,
        rev: u64,
        limit: usize,
        metadata: impl FnMut(&str) -> Metadata,
        spill_dir: Option<PathBuf>,
    ) -> Result<Self, Fault> {
        Self::new_with_spill_quota(objects, rev, limit, metadata, spill_dir, crate::SPILL_QUOTA)
    }

    /// A smaller session budget is allowed. Partial final blocks cannot be used.
    pub fn new_with_spill_quota(
        objects: ObjectTable<M, G>,
        rev: u64,
        limit: usize,
        mut metadata: impl FnMut(&str) -> Metadata,
        spill_dir: Option<PathBuf>,
        quota: usize,
    ) -> Result<Self, Fault> {
        let mut versions = Versions::default();
        for (id, _) in objects.iter() {
            let info = metadata(id);
            versions.set(objects.resolve(id)?, info.rev, info.name.into());
        }
        let mut spill = spill::Spill::new(spill_dir, limit, quota)?;
        let state = Arc::new(State {
            rev,
            objects: Arc::new(objects),
            versions,
            hidden: Arc::default(),
            page_identity: Arc::new(()),
        });
        spill.switch(&state, 0, None, |_| Ok(()))?;
        let root = Arc::new(Root::new(state)?);
        Ok(Self {
            requests: Registry::default(),
            live: Mutex::new(Live {
                root,
                history: History::new(),
                spill,
                reserved: 0,
            }),
        })
    }

    pub fn snapshot(&self) -> Arc<Root<M, G>> {
        self.lock().root.clone()
    }

    /// Atomically create a new directory entry for a verified local file at
    /// the requested object revision. False means stale. The caller owns both
    /// paths and handles all staging, syncing, verification and cleanup.
    /// Concrete paths keep callbacks and user conversions outside the lock.
    pub fn link_if_current(
        &self,
        id: Handle,
        rev: u64,
        staged: &std::path::Path,
        target: &std::path::Path,
    ) -> std::io::Result<bool> {
        let live = self.lock();
        if live.root.state.versions.get(id).map(|v| v.rev) != Some(rev) {
            return Ok(false);
        }
        std::fs::hard_link(staged, target)?;
        Ok(true)
    }

    /// Atomically publish or replace a regular file at `target` for a verified
    /// staged file at the requested object revision. Refuses to overwrite
    /// directories or symlinks.
    pub fn replace_if_current(
        &self,
        id: Handle,
        rev: u64,
        staged: &std::path::Path,
        target: &std::path::Path,
    ) -> std::io::Result<bool> {
        let live = self.lock();
        if live.root.state.versions.get(id).map(|v| v.rev) != Some(rev) {
            return Ok(false);
        }
        match target.symlink_metadata() {
            Ok(meta) if !meta.is_file() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "target is not a regular file",
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::fs::rename(staged, target)?;
        Ok(true)
    }

    /// Unique data page bytes in the current root, history and pinned reads, and bytes
    /// reserved for all open batches. Metadata/allocator overhead is separate.
    pub fn usage(&self) -> (usize, usize) {
        let live = self.lock();
        (live.spill.resident(), live.reserved)
    }

    pub fn spill_stats(&self) -> SpillStats {
        self.lock().spill.stats()
    }
    pub fn cold_stats(&self) -> (usize, usize) {
        let stats = self.spill_stats();
        (stats.writes, stats.restores)
    }
    /// Wait for the current queue. Errors stay visible until explicit retry.
    pub fn flush_spills(&self) -> Result<(), StorageError> {
        let queue = self.lock().spill.queue();
        queue.drain()
    }
    /// Release external snapshots and asset clones first. Wait for writes,
    /// then join the worker and drop roots/history before checking unlinks.
    pub fn close(self) -> Result<(), StorageError> {
        let queue = self.lock().spill.queue();
        queue.drain_after(|| drop(self))
    }

    pub fn retry_spills(&self) {
        self.lock().spill.retry();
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
                    if base.state.versions.get(id).map(|m| m.rev) != Some(rev) {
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
        let extra = bytes - self.bytes;
        if bytes > self.limit {
            return Err(Fault::ResourceLimit);
        }
        loop {
            let mut live = self.store.lock();
            let reserved = live
                .reserved
                .checked_add(extra)
                .ok_or(Fault::ResourceLimit)?;
            let Some(queue) = live.spill.admit(reserved)? else {
                live.reserved = reserved;
                break;
            };
            drop(live);
            queue.drain()?;
        }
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
    changes: Changes<M::Field, M, G>,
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
        self.commit_with_id().map(|(outcome, _)| outcome)
    }

    /// Return the ID from the same publication point, without a racy second
    /// snapshot. Unchanged batches have no new transaction ID.
    pub fn commit_with_id(self) -> Result<(Outcome, Option<TxId>), Failure> {
        self.commit_with(None)
    }

    pub(crate) fn commit_with(
        self,
        request: Option<(&Ticket, u64)>,
    ) -> Result<(Outcome, Option<TxId>), Failure> {
        // Keep the draft intact across early returns. The later lock guard
        // drops first, then the draft drops its changes before its lease.
        let mut draft = self.draft?;
        let changes = &draft.changes;
        let staged = changes.staged;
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
            if root.state.versions.get(id).map(|m| m.rev) != Some(rev) {
                return Err(changes.failure(Fault::StaleRev, step, Some(id)));
            }
        }
        if self.if_rev.is_some_and(|r| r != root.state.rev) {
            return Err(changes.failure(Fault::StaleRev, 1, None));
        }
        let dirty = changes.dirty(&self.base.state);
        if dirty.is_empty() {
            return Ok((
                Outcome::Unchanged(if changes.staged {
                    UnchangedReason::Reverted
                } else {
                    UnchangedReason::NoWrites
                }),
                None,
            ));
        }
        let tx_id = root
            .next_id()
            .map_err(|e| changes.failure(e.into(), 1, None))?;
        let rev = tx_id.revision();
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
        state.page_identity = Arc::new(());
        let rollback = |fault| Failure {
            fault,
            step: 1,
            object: None,
            disposition: if staged {
                Disposition::RolledBack
            } else {
                Disposition::Aborted
            },
        };
        draft
            .changes
            .apply(&mut state, &revisions)
            .map_err(rollback)?;
        let reserved = live.reserved - draft.lease.bytes;
        let mut cancellation = None;
        let publication = live
            .spill
            .switch(&state, reserved, None, |_| {
                request
                    .map(|(t, changed)| t.prepare(tx_id, &revisions, changed, None))
                    .transpose()
                    .map_err(|failure| {
                        cancellation = Some(failure);
                        failure.fault
                    })
            })
            .map_err(|fault| cancellation.unwrap_or_else(|| rollback(fault)))?;
        live.reserved = reserved;
        draft.lease.bytes = 0;
        let retired = live.publish(
            Arc::new(state),
            tx_id,
            dirty.into_iter().collect(),
            request.map(|(t, _)| t.session.clone()),
        );
        if let Some(publication) = publication {
            publication.finish();
        }
        // The receipt and history are both visible before releasing the
        // writer. Dropping a discarded redo branch can run destructors.
        drop(live);
        drop(retired);
        Ok((Outcome::Committed { rev, revisions }, Some(tx_id)))
    }
}
