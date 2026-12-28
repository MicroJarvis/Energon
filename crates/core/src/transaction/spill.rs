//! The writer owns the root and reservations. The worker never takes the
//! writer lock. Only the short final eligibility check and payload swap are
//! serialized with publication. Pending work holds weak references only.
use super::{
    Asset, Fault, HISTORY_SPILL_LIMIT, HISTORY_SPILL_TRIGGER, Object, PAGE_BYTES, State,
    StorageError,
};
use crate::column::{ColdPage, WeakPage};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Debug, Default, Clone, Copy)]
pub struct SpillStats {
    pub active_bytes: usize,
    /// Unique resident payload outside the visible scene, including pinned readers.
    pub retained_bytes: usize,
    /// Subset of retained_bytes also reachable from a hidden object.
    pub hidden_bytes: usize,
    pub pending_pages: usize,
    pub writes: usize,
    pub restores: usize,
    pub peak_retained_bytes: usize,
    pub peak_with_reservations: usize,
    pub waits: usize,
    pub error: Option<StorageError>,
}

#[cfg(test)]
type Hook = Arc<dyn Fn(&std::path::Path, bool) -> Result<(), StorageError> + Send + Sync>;

#[derive(Default)]
struct Book {
    pages: HashMap<usize, WeakPage>,
    active: HashSet<usize>,
    hidden: HashSet<usize>,
    pending: HashSet<usize>,
    jobs: VecDeque<usize>,
    stats: SpillStats,
    closing: bool,
    #[cfg(test)]
    hook: Option<Hook>,
    #[cfg(test)]
    waiting: Option<std::sync::mpsc::Sender<()>>,
}

impl Book {
    fn retained(&self, total: usize) -> usize {
        total - self.active.len() * PAGE_BYTES
    }
    fn observe(&mut self, total: usize, reserved: usize) {
        let retained = self.retained(total);
        self.stats.peak_retained_bytes = self.stats.peak_retained_bytes.max(retained);
        self.stats.peak_with_reservations =
            self.stats.peak_with_reservations.max(retained + reserved);
    }
    fn pending_wait(&mut self) -> Result<(), Fault> {
        if let Some(e) = self.stats.error {
            return Err(e.into());
        }
        if self.pending.is_empty() {
            return Err(Fault::ResourceLimit);
        }
        self.stats.waits += 1;
        #[cfg(test)]
        if let Some(tx) = &self.waiting {
            let _ = tx.send(());
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Queue {
    total: Arc<AtomicUsize>,
    book: Mutex<Book>,
    changed: Condvar,
}

pub(super) struct Spill {
    queue: Arc<Queue>,
    worker: Option<JoinHandle<()>>,
    directory: PathBuf,
    limit: usize,
}

impl Spill {
    pub fn new(directory: Option<PathBuf>, limit: usize) -> Self {
        Self {
            queue: Arc::default(),
            worker: None,
            directory: directory.unwrap_or_else(std::env::temp_dir),
            limit,
        }
    }
    pub fn resident(&self) -> usize {
        self.queue.total.load(Ordering::Acquire)
    }

    pub fn stats(&self) -> SpillStats {
        let b = self.queue.book.lock().unwrap();
        SpillStats {
            active_bytes: b.active.len() * PAGE_BYTES,
            retained_bytes: b.retained(self.resident()),
            hidden_bytes: b
                .hidden
                .iter()
                .filter(|k| b.pages[k].upgrade().is_some_and(|p| p.hot()))
                .count()
                * PAGE_BYTES,
            pending_pages: b.pending.len(),
            ..b.stats
        }
    }

    pub fn queue(&self) -> Arc<Queue> {
        self.queue.clone()
    }

    pub fn retry(&mut self) {
        let q = self.queue.clone();
        let mut b = q.book.lock().unwrap();
        b.stats.error = None;
        self.schedule(&mut b);
    }

    pub fn admit(&mut self, reserved: usize) -> Result<Option<Arc<Queue>>, Fault> {
        let queue = self.queue();
        let mut b = queue.book.lock().unwrap();
        let total = self.resident();
        if reserved <= self.limit.saturating_sub(total)
            && reserved <= HISTORY_SPILL_LIMIT.saturating_sub(b.retained(total))
        {
            b.observe(total, reserved);
            return Ok(None);
        }
        self.schedule(&mut b);
        b.pending_wait()?;
        Ok(Some(self.queue()))
    }

    // Build the two disjoint sets from the current scene only. Historical
    // pages are already registered, with last-owner refunds even after a fork.
    pub fn switch<M: Asset, G: Asset>(
        &mut self,
        state: &State<M, G>,
        reserved: usize,
    ) -> Result<(), Fault> {
        let mut active = HashSet::new();
        let mut hidden = HashSet::new();
        for (name, obj) in state.objects().iter() {
            let id = state.objects().resolve(name)?;
            let set = if state.hidden.contains(&id) {
                &mut hidden
            } else {
                &mut active
            };
            match obj {
                Object::Mesh(m) => m.collect_pages(set),
                Object::Gaussians(g) => g.collect_pages(set),
            }
        }
        hidden.retain(|p| !active.contains(p));
        let q = self.queue.clone();
        let mut b = q.book.lock().unwrap();
        let new: Vec<_> = active
            .iter()
            .chain(&hidden)
            .filter(|p| !b.pages.contains_key(&p.key()))
            .map(|p| (p.key(), p.weak()))
            .collect();
        loop {
            // A pending job may have finished while waiting. Recompute both
            // the incoming cold set and the pre-publication allocation peak.
            let cold: Vec<_> = active
                .iter()
                .filter_map(|p| b.pages.get(&p.key())?.upgrade().filter(|p| !p.hot()))
                .collect();
            let total = self.resident();
            let growth = (new.len() + cold.len()) * PAGE_BYTES;
            let projected = total.saturating_add(growth).saturating_add(reserved);
            let transient = b
                .retained(total)
                .saturating_add(growth)
                .saturating_add(reserved);
            if projected > self.limit
                || projected.saturating_sub(active.len() * PAGE_BYTES) > HISTORY_SPILL_LIMIT
                || (!b.pages.is_empty() && transient > HISTORY_SPILL_LIMIT)
            {
                self.schedule(&mut b);
                b.pending_wait()?;
                b = q.changed.wait(b).unwrap();
                continue;
            }
            // No page is installed until the *whole* cold read set validates.
            let installs = cold
                .iter()
                .map(|page| page.clone().stage(&self.queue.total))
                .collect::<Result<Vec<_>, _>>()?;
            for (i, (_, weak)) in new.iter().enumerate() {
                // Cold files belong to their originating session. Never
                // silently promote one against another session's allowance.
                if !weak.upgrade().unwrap().register(&self.queue.total) {
                    for (_, previous) in &new[..i] {
                        previous.upgrade().unwrap().unregister(&self.queue.total);
                    }
                    return Err(Fault::ResourceLimit);
                }
            }
            for install in installs {
                install();
            }
            b.stats.restores += cold.len();
            if !b.pages.is_empty() {
                b.stats.peak_with_reservations = b.stats.peak_with_reservations.max(transient);
            }
            break;
        }
        // Keep the weak index bounded even on repeated small redo forks.
        if b.pages.len()
            > 2 * (self.resident() / PAGE_BYTES
                + b.stats.writes.saturating_sub(b.stats.restores)
                + 64)
        {
            let book = &mut *b;
            book.pages
                .retain(|key, p| book.pending.contains(key) || p.strong_count() > 0);
        }
        b.pages.extend(new);
        b.active = active.iter().map(|p| p.key()).collect();
        b.hidden = hidden.iter().map(|p| p.key()).collect();
        b.observe(self.resident(), reserved);
        self.schedule(&mut b);
        Ok(())
    }

    fn schedule(&mut self, b: &mut Book) {
        let retained = b.retained(self.resident());
        if retained < HISTORY_SPILL_TRIGGER || b.stats.error.is_some() {
            return;
        }
        let needed = (retained - HISTORY_SPILL_TRIGGER) / PAGE_BYTES + 1;
        if b.pending.len() >= needed {
            return;
        }
        if self.worker.is_none() {
            let q = self.queue.clone();
            let dir = self.directory.clone();
            match thread::Builder::new()
                .name("energon-spill".into())
                .spawn(move || q.run(dir))
            {
                Ok(worker) => self.worker = Some(worker),
                Err(_) => {
                    b.stats.error = Some(StorageError::ColdIo);
                    return;
                }
            }
        }

        self.queue.enqueue(b, needed);
        self.queue.changed.notify_all();
    }
}

impl Queue {
    fn enqueue(&self, b: &mut Book, needed: usize) {
        for (&key, page) in &b.pages {
            if b.active.contains(&key) || b.pending.contains(&key) {
                continue;
            }
            if page.upgrade().is_some_and(|p| p.eligible()) {
                b.pending.insert(key);
                b.jobs.push_back(key);
                if b.pending.len() >= needed {
                    break;
                }
            }
        }
    }

    pub fn drain(&self) -> Result<(), StorageError> {
        let b = self
            .changed
            .wait_while(self.book.lock().unwrap(), |b| !b.pending.is_empty())
            .unwrap();
        b.stats.error.map_or(Ok(()), Err)
    }

    fn run(&self, directory: PathBuf) {
        loop {
            let mut b = self
                .changed
                .wait_while(self.book.lock().unwrap(), |b| {
                    b.jobs.is_empty() && !b.closing
                })
                .unwrap();
            if b.closing {
                return;
            }
            let key = b.jobs.pop_front().unwrap();
            let page = b.pages.get(&key).cloned();
            let active = b.active.contains(&key);
            #[cfg(test)]
            let hook = b.hook.clone().unwrap_or_else(|| Arc::new(|_, _| Ok(())));
            drop(b);

            let result = page
                .as_ref()
                .filter(|_| !active)
                .and_then(|p| p.upgrade())
                .and_then(|p| p.encode())
                .map(|bytes| {
                    ColdPage::write(
                        &directory,
                        &bytes,
                        #[cfg(test)]
                        &*hook,
                    )
                })
                .transpose();

            let mut b = self.book.lock().unwrap();
            b.pending.remove(&key);
            if !b.active.contains(&key)
                && !b.closing
                && let Some(p) = page.and_then(|p| p.upgrade())
            {
                match result {
                    Ok(Some(cold)) => {
                        if p.evict(cold) {
                            b.stats.writes += 1;
                        }
                    }
                    Err(error) => {
                        b.stats.error = Some(error);
                        b.jobs.clear();
                        b.pending.clear();
                    }
                    _ => {}
                }
            } else {
                drop(result);
            }
            // A page may have been reactivated, shared, or dropped while
            // queued. Refill only the deficit left by such skipped writes.
            if !b.closing && b.stats.error.is_none() {
                let retained = b.retained(self.total.load(Ordering::Acquire));
                if retained >= HISTORY_SPILL_TRIGGER {
                    let needed = (retained - HISTORY_SPILL_TRIGGER) / PAGE_BYTES + 1;
                    if b.pending.len() < needed {
                        self.enqueue(&mut b, needed);
                    }
                }
            }
            self.changed.notify_all();
        }
    }
}

impl Drop for Spill {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.queue.book.lock().unwrap().closing = true;
            self.queue.changed.notify_all();
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
