//! Immutable edit edges, with a separate publication head. Traversing an
//! edge consumes a fresh head even when it restores the same page identities.
use super::{
    Asset, Failure, Fault, Handle, HashMap, Live, Object, PAGE_BYTES, State, StorageError, Store,
    Ticket, aborted,
};
use std::{
    collections::HashSet,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TxId {
    session: u64,
    number: u64,
}

impl TxId {
    pub(crate) fn revision(self) -> u64 {
        self.number
    }
}

impl fmt::Display for TxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "t{}", self.number)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Undo,
    Redo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryError {
    HeadConflict,
    EmptyUndo,
    EmptyRedo,
    InvalidKey,
    KeyConflict,
}

impl HistoryError {
    pub fn code(self) -> &'static str {
        match self {
            Self::HeadConflict => "tx_head_conflict",
            Self::EmptyUndo => "tx_empty_undo",
            Self::EmptyRedo => "tx_empty_redo",
            Self::InvalidKey => "bad_args",
            Self::KeyConflict => "key_conflict",
        }
    }

    pub fn protocol_code(self) -> &'static str {
        match self {
            Self::HeadConflict => "history_conflict",
            _ => self.code(),
        }
    }

    fn failure(self) -> Failure {
        aborted(Fault::History(self), 1, None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryReceipt {
    pub tx_id: TxId,
    /// The original edit, distinct from this undo/redo publication.
    pub edit: TxId,
    pub rev: u64,
    pub revisions: HashMap<Handle, u64>,
}

struct Replay {
    direction: Direction,
    expected_head: Option<TxId>,
    result: Result<HistoryReceipt, Failure>,
}

// A snapshot pins only its applied prefix. In particular, taking a snapshot
// *after* undo must not keep discarded redo pages alive on a later fork.
pub(super) struct Edit<M, G> {
    owner: Option<Arc<str>>,
    tx_id: TxId,
    before: Arc<State<M, G>>,
    after: Arc<State<M, G>>,
    touched: Box<[Handle]>,
    previous: Option<Arc<Self>>,
}

impl<M, G> Drop for Edit<M, G> {
    fn drop(&mut self) {
        // The last reader can outlive a very deep discarded branch.
        while let Some(mut previous) = self.previous.take().and_then(Arc::into_inner) {
            self.previous = previous.previous.take();
        }
    }
}

pub struct Root<M, G> {
    pub(super) state: Arc<State<M, G>>,
    session: u64,
    head: Option<TxId>,
    tip: Option<Arc<Edit<M, G>>>,
    cursor: usize,
    len: usize,
}

impl<M, G> Root<M, G> {
    pub(super) fn new(state: Arc<State<M, G>>) -> Result<Self, Fault> {
        static SESSION: AtomicU64 = AtomicU64::new(0);
        let session = SESSION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |s| s.checked_add(1))
            .map_err(|_| StorageError::IdExhausted)?;
        Ok(Self {
            state,
            session,
            head: None,
            tip: None,
            cursor: 0,
            len: 0,
        })
    }

    pub fn state(&self) -> &State<M, G> {
        &self.state
    }

    /// Scope handles even when independent stores start from the same table.
    pub fn session_id(&self) -> u64 {
        self.session
    }

    pub fn tx_id(&self) -> Option<TxId> {
        self.head
    }

    pub fn undo_len(&self) -> usize {
        self.cursor
    }

    pub fn redo_len(&self) -> usize {
        self.len - self.cursor
    }

    /// Materialize the applied pre-states only on explicit inspection.
    pub fn history(&self) -> Vec<Arc<State<M, G>>> {
        let mut states = Vec::with_capacity(self.cursor);
        let mut tip = self.tip.as_deref();
        while let Some(edit) = tip {
            states.push(edit.before.clone());
            tip = edit.previous.as_deref();
        }
        states.reverse();
        states
    }

    pub(super) fn next_id(&self) -> Result<TxId, StorageError> {
        let number = self
            .state
            .rev
            .checked_add(1)
            .ok_or(StorageError::IdExhausted)?;
        Ok(TxId {
            session: self.session,
            number,
        })
    }
}

pub(super) struct History<M, G> {
    // Indexing makes both directions allocation-free with respect to depth.
    edits: Vec<Arc<Edit<M, G>>>,
    receipts: HashMap<String, Replay>,
}

impl<M, G> History<M, G> {
    pub fn new() -> Self {
        Self {
            edits: Vec::new(),
            receipts: HashMap::new(),
        }
    }
}

impl<M, G> Live<M, G> {
    pub(super) fn spill_history_for(&mut self, candidate: &State<M, G>) -> Result<(), StorageError>
    where
        M: Asset,
        G: Asset<Field = M::Field>,
    {
        let Some(directory) = self.spill_dir.clone() else {
            return Ok(());
        };
        let mut active = HashSet::new();
        collect_state_pages(candidate, &mut active);
        let mut seen = HashSet::new();
        let mut hot_extra = 0usize;
        let mut states = Vec::with_capacity(self.history.edits.len() * 2 + 1);
        states.push(self.root.state.clone());
        for edit in &self.history.edits {
            states.push(edit.before.clone());
            states.push(edit.after.clone());
        }
        for state in states {
            let mut pages = HashSet::new();
            for (_, object) in state.objects().iter() {
                match object {
                    Object::Mesh(mesh) => mesh.collect_pages(&mut pages),
                    Object::Gaussians(gaussians) => gaussians.collect_pages(&mut pages),
                }
            }
            for page in pages {
                let key = page.key();
                if active.contains(&key) || !seen.insert(key) || !page.resident() {
                    continue;
                }
                hot_extra = hot_extra.saturating_add(PAGE_BYTES);
                if hot_extra > super::HISTORY_SPILL_TRIGGER && page.spill(&directory, key)? {
                    self.cold_written += 1;
                    hot_extra -= PAGE_BYTES;
                }
            }
        }
        self.history_hot = hot_extra;
        Ok(())
    }

    pub(super) fn publish(
        &mut self,
        state: Arc<State<M, G>>,
        tx_id: TxId,
        touched: Box<[Handle]>,
        owner: Option<Arc<str>>,
    ) -> Vec<Arc<Edit<M, G>>> {
        let edit = Arc::new(Edit {
            owner,
            tx_id,
            before: self.root.state.clone(),
            after: state.clone(),
            touched,
            previous: self.root.tip.clone(),
        });
        let cursor = self.root.cursor + 1;
        let next = Arc::new(Root {
            state,
            session: self.root.session,
            head: Some(tx_id),
            tip: Some(edit.clone()),
            cursor,
            len: cursor,
        });
        let retired = self.history.edits.split_off(self.root.cursor);
        self.history.edits.push(edit);
        self.root = next;
        retired
    }

    fn traverse(
        &mut self,
        direction: Direction,
        expected_head: Option<TxId>,
        ticket: Option<&Ticket>,
    ) -> Result<HistoryReceipt, Failure>
    where
        M: Asset,
        G: Asset<Field = M::Field>,
    {
        let root = self.root.clone();
        if expected_head != root.head {
            return Err(HistoryError::HeadConflict.failure());
        }
        let (index, cursor) = match direction {
            Direction::Undo if root.cursor == 0 => return Err(HistoryError::EmptyUndo.failure()),
            Direction::Redo if root.cursor == root.len => {
                return Err(HistoryError::EmptyRedo.failure());
            }
            Direction::Undo => (root.cursor - 1, root.cursor - 1),
            Direction::Redo => (root.cursor, root.cursor + 1),
        };
        let edit = self.history.edits[index].clone();
        if ticket.is_some_and(|t| edit.owner.as_ref() != Some(&t.session)) {
            return Err(HistoryError::HeadConflict.failure());
        }
        let target = match direction {
            Direction::Undo => edit.before.clone(),
            Direction::Redo => edit.after.clone(),
        };
        let overflow = |id| aborted(Fault::Storage(StorageError::IdExhausted), 1, id);
        let tx_id = root.next_id().map_err(|_| overflow(None))?;
        let rev = tx_id.revision();
        // Start from live version stamps, never from historical revisions.
        // Every untouched object retains its cache, including after long walks.
        let mut versions = root.state.versions.clone();
        let mut revisions = HashMap::with_capacity(edit.touched.len());
        for &id in &edit.touched {
            let next = versions
                .get(id)
                .unwrap()
                .rev
                .checked_add(1)
                .ok_or_else(|| overflow(Some(id)))?;
            versions.set(id, next, target.versions.get(id).unwrap().name.clone());
            revisions.insert(id, next);
        }
        let state = Arc::new(State {
            rev,
            objects: target.objects.clone(),
            versions,
        });
        let receipt = HistoryReceipt {
            tx_id,
            edit: edit.tx_id,
            rev,
            revisions,
        };
        let session = root.session;
        let root_len = root.len;
        drop(root);
        self.spill_history_for(&state)
            .map_err(|error| aborted(Fault::Storage(error), 1, None))?;
        let publication = ticket
            .map(|t| t.prepare(tx_id, &receipt.revisions, edit.touched.len() as u64))
            .transpose()?;
        self.root = Arc::new(Root {
            state,
            session,
            head: Some(tx_id),
            cursor,
            len: root_len,
            tip: cursor.checked_sub(1).map(|i| self.history.edits[i].clone()),
        });
        if let Some(publication) = publication {
            publication.finish();
        }
        Ok(receipt)
    }
}

fn collect_state_pages<M: Asset, G: Asset<Field = M::Field>>(
    state: &State<M, G>,
    keys: &mut HashSet<usize>,
) {
    for (_, object) in state.objects().iter() {
        let mut pages = HashSet::new();
        match object {
            Object::Mesh(mesh) => mesh.collect_pages(&mut pages),
            Object::Gaussians(gaussians) => gaussians.collect_pages(&mut pages),
        }
        keys.extend(pages.into_iter().map(|page| page.key()));
    }
}

impl<M: Asset, G: Asset<Field = M::Field>> Store<M, G> {
    pub(crate) fn traverse_request(
        &self,
        direction: Direction,
        head: TxId,
        ticket: &Ticket,
    ) -> Result<HistoryReceipt, Failure> {
        self.lock().traverse(direction, Some(head), Some(ticket))
    }

    pub fn undo(&self, expected_head: Option<TxId>) -> Result<HistoryReceipt, Failure> {
        self.lock().traverse(Direction::Undo, expected_head, None)
    }

    pub fn redo(&self, expected_head: Option<TxId>) -> Result<HistoryReceipt, Failure> {
        self.lock().traverse(Direction::Redo, expected_head, None)
    }

    /// PV5 tx-only retry scope. A session-wide dispatcher that already owns
    /// key binding can call undo/redo directly. Receipts never hold roots.
    pub fn tx(
        &self,
        key: &str,
        direction: Direction,
        expected_head: Option<TxId>,
    ) -> Result<HistoryReceipt, Failure> {
        if key.is_empty() {
            return Err(HistoryError::InvalidKey.failure());
        }
        let mut live = self.lock();
        if let Some(replay) = live.history.receipts.get(key) {
            if replay.direction != direction || replay.expected_head != expected_head {
                return Err(HistoryError::KeyConflict.failure());
            }
            return replay.result.clone();
        }
        let result = live.traverse(direction, expected_head, None);
        live.history.receipts.insert(
            key.to_owned(),
            Replay {
                direction,
                expected_head,
                result: result.clone(),
            },
        );
        result
    }
}
