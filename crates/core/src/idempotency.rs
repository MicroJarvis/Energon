//! Session-scoped request history for a single scene store. D4 validates the
//! session and canonicalizes the entire request before calling begin_request.
//! Records live until session expiry or store teardown. Never recycle IDs.
//! No cross-process recovery or external side effects are covered here.

use crate::{
    Handle, StorageError,
    transaction::{
        Asset, Batch, Direction, Disposition, Editor, Failure, Fault, Options, Outcome, SplatAsset,
        Step, Store, TxId, UnchangedReason,
    },
};
use std::{
    collections::{HashMap, hash_map::Entry},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

/// The adapter supplies the complete, lossless canonical encoding, never a
/// digest, source text or just a list of op names. Include registry semantics,
/// defaults, typed arguments, ordered operations and all tool-specific flags.
/// The exact B2 steps (including handle generations) and limits used to run
/// the batch are also compared, independently of that encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalPlan {
    pub tool: String,
    pub parameters: Vec<u8>,
    pub steps: Vec<Step>,
    pub options: Options,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Commit {
    pub tx_id: TxId,
    pub rev: u64,
    pub revisions: HashMap<Handle, u64>,
    pub changed: u64,
    pub recovery: Option<crate::transaction::Recovery>,
}

impl Commit {
    pub fn tx(&self) -> String {
        self.tx_id.to_string()
    }
}

/// InFlight maps to pending. Both commit variants report scene=committed.
/// Rejected preserves B2's first error, object, step and disposition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    InFlight,
    Committed(Arc<Commit>),
    TimedOutAfterCommit(Arc<Commit>),
    Unchanged(UnchangedReason),
    Rejected(Failure),
}

impl Status {
    pub fn scene(&self) -> Option<&'static str> {
        match self {
            Self::InFlight => None,
            Self::Committed(_) | Self::TimedOutAfterCommit(_) => Some("committed"),
            Self::Unchanged(_) => Some("unchanged"),
            Self::Rejected(failure) => Some(match failure.disposition {
                Disposition::Aborted => "aborted",
                Disposition::RolledBack => "rolled_back",
            }),
        }
    }

    /// Protocol summary. The full typed B2 failure remains available.
    pub fn error(&self) -> Option<(&'static str, usize)> {
        let Self::Rejected(failure) = self else {
            return None;
        };
        let code = match failure.fault {
            Fault::History(error) => error.protocol_code(),
            Fault::KeyConflict => "key_conflict",
            Fault::SessionExpired => "session_expired",
            Fault::NonAtomic => "non_atomic",
            Fault::StaleRev => "stale_rev",
            Fault::ResourceLimit | Fault::Storage(StorageError::IdExhausted) => "resource_limit",
            Fault::Cancelled => "cancelled",
            Fault::EmptySelection => "empty_selection",
            Fault::AssertFailed => "assert_failed",
            Fault::Storage(e) => e.code(),
            Fault::InvalidPlan | Fault::InvalidField => "bad_args",
        };
        Some((code, failure.step))
    }

    pub fn committed(&self) -> Option<&Commit> {
        match self {
            Self::Committed(c) | Self::TimedOutAfterCommit(c) => Some(c),
            _ => None,
        }
    }

    /// Pending has no final scene or change count.
    pub fn changed(&self) -> Option<u64> {
        match self {
            Self::InFlight => None,
            Self::Committed(c) | Self::TimedOutAfterCommit(c) => Some(c.changed),
            _ => Some(0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupt {
    Cancel,
    Timeout,
}

struct State {
    status: Status,
    cancelled: bool,
}

#[derive(PartialEq, Eq)]
enum Request {
    Batch(CanonicalPlan),
    History(Direction, TxId),
}

struct Record {
    plan: Request,
    state: Mutex<State>,
}

impl Record {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

type Session = HashMap<String, Arc<Record>>;

// Directory locks are released before comparing plans, entering B2 or locking
// a record. The only nested order is B2 writer -> one record at publication.
#[derive(Default)]
pub(crate) struct Registry(Mutex<HashMap<String, Option<Session>>>); // None is an expired ID.

impl Registry {
    fn lookup(
        &self,
        session: &str,
        key: &str,
        visit: impl FnOnce(&mut State) -> Status,
    ) -> Option<Status> {
        let record = {
            let sessions = self.0.lock().unwrap();
            let Some(records) = sessions.get(session)? else {
                return Some(Status::Rejected(aborted(Fault::SessionExpired)));
            };
            records.get(key)?.clone()
        };
        Some(visit(&mut record.lock()))
    }

    fn claim(&self, session: &str, key: &str, plan: Request) -> Result<Ticket, Status> {
        if session.is_empty() || key.is_empty() {
            return Err(Status::Rejected(aborted(Fault::InvalidPlan)));
        }
        let mut sessions = self.0.lock().unwrap();
        let records = sessions
            .entry(session.into())
            .or_insert_with(|| Some(Session::new()))
            .as_mut()
            .ok_or_else(|| Status::Rejected(aborted(Fault::SessionExpired)))?;
        match records.entry(key.into()) {
            Entry::Occupied(entry) => {
                let record = entry.get().clone();
                drop(sessions);
                if record.plan != plan {
                    return Err(Status::Rejected(aborted(Fault::KeyConflict)));
                }
                Err(record.lock().status.clone())
            }
            Entry::Vacant(entry) => {
                let record = Arc::new(Record {
                    plan,
                    state: Mutex::new(State {
                        status: Status::InFlight,
                        cancelled: false,
                    }),
                });
                entry.insert(record.clone());
                Ok(Ticket {
                    session: session.into(),
                    record,
                    failure: aborted(Fault::Cancelled),
                    cancellation: None,
                })
            }
        }
    }
}

fn aborted(fault: Fault) -> Failure {
    Failure {
        fault,
        step: 1,
        object: None,
        disposition: Disposition::Aborted,
    }
}

impl<M: Asset, G: SplatAsset<Field = M::Field>> Store<M, G> {
    /// Session-scoped undo/redo shares the edit key space. Replays must
    /// resolve before the head check, even after the redo branch is gone.
    pub fn tx_request(&self, session: &str, key: &str, direction: Direction, head: TxId) -> Status {
        self.tx_request_with_cancel(session, key, direction, head, None)
    }

    /// The transport may cancel during a cold read. Sample its token under
    /// the same publication fence as a registry interrupt.
    pub fn tx_request_with_cancel(
        &self,
        session: &str,
        key: &str,
        direction: Direction,
        head: TxId,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> Status {
        let mut ticket = match self
            .requests
            .claim(session, key, Request::History(direction, head))
        {
            Ok(ticket) => ticket,
            Err(status) => return status,
        };
        ticket.cancellation = cancellation;
        let result = self.traverse_request(direction, head, &ticket);
        let mut state = ticket.record.lock();
        if let Err(failure) = result {
            state.status = Status::Rejected(failure);
        }
        state.status.clone()
    }

    pub fn receipt(&self, session: &str, key: &str) -> Option<Status> {
        self.requests
            .lookup(session, key, |state| state.status.clone())
    }

    /// Stop admissions at the adapter before expiring a session. Returns
    /// false while an executor or lookup still pins a record. Retry after it
    /// drains. Retain only a tombstone so even a late retry cannot reopen it.
    #[must_use]
    pub fn expire_session(&self, session: &str) -> bool {
        let mut sessions = self.requests.0.lock().unwrap();
        let slot = sessions.entry(session.into()).or_default();
        // The directory is the sole source of new record references. Each
        // ticket holds one until its terminal state has been installed.
        if slot
            .as_ref()
            .is_some_and(|records| records.values().any(|r| Arc::strong_count(r) != 1))
        {
            return false;
        }
        let retired = slot.take();
        drop(sessions);
        drop(retired);
        true
    }

    /// Signal the executor cooperatively. Until its draft has been discarded
    /// the request remains pending. A late timeout only annotates delivery.
    pub fn interrupt(&self, session: &str, key: &str, signal: Interrupt) -> Option<Status> {
        self.requests.lookup(session, key, |state| {
            match &state.status {
                Status::InFlight => state.cancelled = true,
                Status::Committed(c) if signal == Interrupt::Timeout => {
                    state.status = Status::TimedOutAfterCommit(c.clone());
                }
                _ => {}
            }
            state.status.clone()
        })
    }
}

impl<M: Asset, G: SplatAsset<Field = M::Field>> Store<M, G> {
    /// Only Ok grants execution rights. Err returns the original result,
    /// pending, a key conflict or a preflight rejection. Never retry the plan
    /// through unkeyed begin on Err.
    pub fn begin_request(
        &self,
        session: &str,
        key: &str,
        plan: CanonicalPlan,
    ) -> Result<RequestBatch<'_, M, G>, Status> {
        let mut ticket = self.requests.claim(session, key, Request::Batch(plan))?;
        let plan = ticket.batch_plan();
        if plan.tool.is_empty() || plan.parameters.is_empty() {
            ticket.failure = aborted(Fault::InvalidPlan);
            return Err(Status::Rejected(ticket.failure));
        }
        let batch = self.begin(plan.options, &plan.steps).map_err(|failure| {
            ticket.failure = failure;
            Status::Rejected(failure)
        })?;
        ticket.failure = batch.cancellation();
        if ticket.record.lock().cancelled {
            return Err(Status::Rejected(ticket.failure));
        }
        Ok(RequestBatch { batch, ticket })
    }
}

// A single owner from admission through publication. On early return or
// unwind the draft drops first, then the ticket seals the key permanently.
pub(crate) struct Ticket {
    pub(crate) session: Arc<str>,
    record: Arc<Record>,
    failure: Failure,
    cancellation: Option<Arc<AtomicBool>>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.record.lock();
        if state.status == Status::InFlight {
            state.status = Status::Rejected(self.failure);
        }
    }
}

impl Ticket {
    fn batch_plan(&self) -> &CanonicalPlan {
        let Request::Batch(plan) = &self.record.plan else {
            unreachable!("only batch tickets enter RequestBatch")
        };
        plan
    }

    pub(crate) fn prepare(
        &self,
        tx_id: TxId,
        revisions: &HashMap<Handle, u64>,
        changed: u64,
        recovery: Option<crate::transaction::Recovery>,
    ) -> Result<Publication<'_>, Failure> {
        let commit = Arc::new(Commit {
            tx_id,
            rev: tx_id.revision(),
            revisions: revisions.clone(),
            changed,
            recovery,
        });
        let state = self.record.lock();
        if state.cancelled
            || self
                .cancellation
                .as_ref()
                .is_some_and(|t| t.load(Ordering::Acquire))
        {
            return Err(self.failure);
        }
        Ok(Publication { state, commit })
    }
}

pub(crate) struct Publication<'a> {
    state: MutexGuard<'a, State>,
    commit: Arc<Commit>,
}

impl Publication<'_> {
    // No allocation, callback or fallible operation after B2 swaps the root.
    pub(crate) fn finish(mut self) {
        self.state.status = Status::Committed(self.commit);
    }
}

/// Consuming each step prevents recovery of a poisoned batch, even when a
/// caller catches a panic. No unguarded Batch or commit capability escapes.
#[must_use = "dropping a request cancels it and preserves its rejection"]
pub struct RequestBatch<'a, M: Asset, G> {
    batch: Batch<'a, M, G>,
    ticket: Ticket,
}

impl<M: Asset, G: SplatAsset<Field = M::Field>> RequestBatch<'_, M, G> {
    pub fn plan(&self) -> &CanonicalPlan {
        self.ticket.batch_plan()
    }

    pub fn step(
        mut self,
        run: impl FnOnce(&mut Editor<'_, '_, M, G>) -> Result<(), Fault>,
    ) -> Result<Self, Failure> {
        if self.ticket.record.lock().cancelled {
            return Err(self.ticket.failure);
        }
        // Let B2 classify any staged writes in the panicking step before
        // resuming the unwind. The caller cannot catch and commit a prefix.
        let mut panic = None;
        let result = self.batch.step(|editor| {
            catch_unwind(AssertUnwindSafe(|| run(editor))).unwrap_or_else(|payload| {
                panic = Some(payload);
                Err(Fault::Cancelled)
            })
        });
        self.ticket.failure = self.batch.cancellation();
        if let Some(payload) = panic {
            resume_unwind(payload);
        }
        result?;
        if self.ticket.record.lock().cancelled {
            return Err(self.ticket.failure);
        }
        Ok(self)
    }

    pub fn cancel(self) -> Failure {
        self.ticket.failure
    }

    /// Supply the executor's net changed-member count. B2 decides whether
    /// there was any change. Rejections and no-ops always report zero.
    pub fn commit_with_cancel(mut self, changed: u64, cancellation: Arc<AtomicBool>) -> Status {
        self.ticket.cancellation = Some(cancellation);
        self.commit(changed)
    }

    pub fn commit(self, changed: u64) -> Status {
        if self.ticket.record.lock().cancelled {
            return Status::Rejected(self.ticket.failure);
        }
        let ticket = self.ticket;
        let result = self.batch.commit_with(Some((&ticket, changed)));
        let mut state = ticket.record.lock();
        match result {
            Ok((Outcome::Committed { .. }, _)) => {} // already published under both locks
            Ok((Outcome::Unchanged(reason), _)) if !state.cancelled => {
                state.status = Status::Unchanged(reason);
            }
            Ok((Outcome::Unchanged(_), _)) => state.status = Status::Rejected(ticket.failure),
            Err(failure) => state.status = Status::Rejected(failure),
        }
        state.status.clone()
    }
}
