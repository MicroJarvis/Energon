//! The writer owns the root and reservations. The worker never takes the
//! writer lock. Only the short final eligibility check and payload swap are
//! serialized with publication. Pending work holds weak references only.
use super::{
    Asset, Fault, HISTORY_SPILL_LIMIT, HISTORY_SPILL_TRIGGER, Object, PAGE_BYTES, State,
    StorageError,
};
use super::{Handle, Recovery};
use crate::column::{ColdPage, WeakPage};
use crate::quota::{Lease, Quota};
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
    pub disk: crate::DiskUsage,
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
    /// Tracked separately so a cached write failure cannot mask a failed unlink.
    pub cleanup_error: Option<StorageError>,
}

#[cfg(test)]
type Hook = Arc<dyn Fn(&std::path::Path, bool) -> std::io::Result<()> + Send + Sync>;

#[derive(Clone)]
struct PageRef {
    key: usize,
    page: WeakPage,
}

#[derive(Clone)]
struct CachedObjectPages {
    id: Handle,
    pages: Vec<PageRef>,
}

#[derive(Clone)]
struct CachedPages {
    identity: Arc<()>,
    active: Vec<PageRef>,
    active_keys: Arc<HashSet<usize>>,
    hidden: Vec<PageRef>,
    objects: Vec<CachedObjectPages>,
}

#[derive(Default)]
struct Book {
    pages: HashMap<usize, WeakPage>,
    active: Arc<HashSet<usize>>,
    hidden: HashSet<usize>,
    pending: HashSet<usize>,
    jobs: VecDeque<(usize, Lease)>,
    // Reactivation invalidates an in-flight result even if the page is
    // hidden again before the old I/O finishes.
    obsolete: HashSet<usize>,
    stats: SpillStats,
    closing: bool,
    #[cfg(test)]
    hook: Option<Hook>,
    #[cfg(test)]
    after_read: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    #[cfg(test)]
    after_exchange: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    #[cfg(test)]
    waiting: Option<std::sync::mpsc::Sender<()>>,
}

pub(super) struct Visibility {
    active: HashSet<usize>,
    hidden: HashSet<usize>,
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

pub(super) struct Queue {
    quota: Arc<Quota>,
    total: Arc<AtomicUsize>,
    book: Mutex<Book>,
    changed: Condvar,
}

pub(super) struct Spill {
    queue: Arc<Queue>,
    worker: Option<JoinHandle<()>>,
    directory: PathBuf,
    limit: usize,
    page_cache: VecDeque<(usize, Arc<CachedPages>)>,
}

impl Spill {
    pub fn new(
        directory: Option<PathBuf>,
        limit: usize,
        quota: usize,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            queue: Arc::new(Queue {
                quota: Quota::new(quota)?,
                total: Arc::default(),
                book: Mutex::default(),
                changed: Condvar::new(),
            }),
            worker: None,
            directory: directory.unwrap_or_else(std::env::temp_dir),
            limit,
            page_cache: VecDeque::new(),
        })
    }
    pub fn resident(&self) -> usize {
        self.queue.total.load(Ordering::Acquire)
    }

    pub fn stats(&self) -> SpillStats {
        let b = self.queue.book.lock().unwrap();
        let cleanup_error = self.queue.quota.cleanup_error();
        SpillStats {
            error: b.stats.error.or(cleanup_error),
            cleanup_error,
            disk: self.queue.quota.usage(),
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
        if q.quota.cleanup().is_ok() {
            b.stats.error = None;
            self.schedule(&mut b);
        }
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

    // No existing object changes during admission. Save the old visibility
    // sets so abort can restore them without I/O or a second allocation.
    pub(super) fn admit_import<M: Asset, G: Asset>(
        &mut self,
        state: &State<M, G>,
    ) -> Result<Visibility, Fault> {
        let before = {
            let book = self
                .queue
                .book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Visibility {
                active: (*book.active).clone(),
                hidden: book.hidden.clone(),
            }
        };
        self.switch_inner(state, 0, None, true, |_| Ok(()))?;
        Ok(before)
    }

    pub(super) fn abort_import(&mut self, before: Visibility) {
        let mut book = self
            .queue
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        book.active = Arc::new(before.active);
        book.hidden = before.hidden;
    }

    // Build the two disjoint sets from the current scene only. Historical
    // pages are already registered, with last-owner refunds even after a fork.
    pub fn switch<M: Asset, G: Asset, T>(
        &mut self,
        state: &State<M, G>,
        reserved: usize,
        history: Option<(&[Handle], &mut Recovery)>,
        prepare: impl FnOnce(Recovery) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        self.switch_inner(state, reserved, history, false, prepare)
    }

    fn cached_pages<M: Asset, G: Asset>(
        &mut self,
        state: &State<M, G>,
    ) -> Result<Arc<CachedPages>, Fault> {
        let key = state.page_cache_key();
        if let Some(index) = self.page_cache.iter().position(|(cached, pages)| {
            *cached == key && Arc::ptr_eq(&pages.identity, &state.page_identity)
        }) && let Some(entry) = self.page_cache.remove(index)
        {
            self.page_cache.push_front(entry);
            return self
                .page_cache
                .front()
                .map(|(_, pages)| Arc::clone(pages))
                .ok_or(Fault::ResourceLimit);
        }

        let mut objects = Vec::new();
        let mut active = HashMap::new();
        let mut hidden = HashMap::new();
        for (name, object) in state.objects().iter() {
            let id = state.objects().resolve(name)?;
            let mut pages = HashSet::new();
            match object {
                Object::Mesh(mesh) => mesh.collect_pages(&mut pages),
                Object::Gaussians(gaussians) => gaussians.collect_pages(&mut pages),
            }
            let pages = pages
                .into_iter()
                .map(|page| PageRef {
                    key: page.key(),
                    page: page.weak(),
                })
                .collect::<Vec<_>>();
            let destination = if state.hidden.contains(&id) {
                &mut hidden
            } else {
                &mut active
            };
            for page in &pages {
                destination.entry(page.key).or_insert_with(|| page.clone());
            }
            objects.push(CachedObjectPages { id, pages });
        }
        let pages = CachedPages {
            identity: state.page_identity.clone(),
            active_keys: Arc::new(active.keys().copied().collect()),
            active: active.into_values().collect(),
            hidden: hidden.into_values().collect(),
            objects,
        };
        let pages = Arc::new(pages);
        self.page_cache.push_front((key, Arc::clone(&pages)));
        while self.page_cache.len() > 4 {
            self.page_cache.pop_back();
        }
        Ok(pages)
    }

    fn switch_inner<M: Asset, G: Asset, T>(
        &mut self,
        state: &State<M, G>,
        reserved: usize,
        history: Option<(&[Handle], &mut Recovery)>,
        importing: bool,
        prepare: impl FnOnce(Recovery) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let cached = self.cached_pages(state)?;
        let active = &cached.active;
        let active_keys = Arc::clone(&cached.active_keys);
        let mut hidden: HashMap<_, PageRef> = cached
            .hidden
            .iter()
            .filter(|page| !active_keys.contains(&page.key))
            .map(|page| (page.key, page.clone()))
            .collect();
        let mut verify: HashMap<_, PageRef> = HashMap::new();
        if let Some((ids, _)) = history.as_ref() {
            for object in &cached.objects {
                if state.hidden.contains(&object.id) && ids.contains(&object.id) {
                    for page in &object.pages {
                        if !active_keys.contains(&page.key) {
                            verify.entry(page.key).or_insert_with(|| page.clone());
                        }
                    }
                }
            }
            hidden.extend(verify.iter().map(|(&key, page)| (key, page.clone())));
        }
        let hidden_keys: HashSet<_> = hidden.keys().copied().collect();
        let q = self.queue.clone();
        let mut b = q.book.lock().unwrap();
        let new: Vec<_> = active
            .iter()
            .chain(hidden.values())
            .filter(|page| !b.pages.contains_key(&page.key))
            .map(|page| (page.key, page.page.clone()))
            .collect();
        let publication;
        let mut planned = Vec::new();
        let mut leases = Vec::new();
        loop {
            // A pending job may have finished while waiting. Recompute both
            // the incoming cold set and the pre-publication allocation peak.
            let cold: Vec<_> = active
                .iter()
                .filter_map(|page| b.pages.get(&page.key)?.upgrade().filter(|p| !p.hot()))
                .collect();
            let total = self.resident();
            let growth = (new.len() + cold.len()) * PAGE_BYTES;
            let projected = total.saturating_add(growth).saturating_add(reserved);
            // New baseline objects add active bytes, just like Store::new.
            // They replace no pages. Charge all growth to the store limit,
            // but only actual retained pages to the history ceiling.
            let transient = if importing {
                projected.saturating_sub(active.len() * PAGE_BYTES)
            } else {
                b.retained(total)
                    .saturating_add(growth)
                    .saturating_add(reserved)
            };
            if projected > self.limit
                || projected.saturating_sub(active.len() * PAGE_BYTES) > HISTORY_SPILL_LIMIT
                || (!b.pages.is_empty() && transient > HISTORY_SPILL_LIMIT)
            {
                self.schedule(&mut b);
                b.pending_wait()?;
                b = q.changed.wait(b).unwrap();
                continue;
            }
            // Pending jobs already hold actual reservations. Every other
            // eligible victim needs a lease before we can change residency.
            let retained = (total + growth).saturating_sub(active.len() * PAGE_BYTES);
            if retained >= HISTORY_SPILL_TRIGGER {
                let needed = deficit(retained).saturating_sub(b.pending.len());
                if let Some(error) = b.stats.error
                    && (history.is_none() || needed > 0)
                {
                    return Err(error.into());
                }
                if needed != 0 {
                    self.ensure_worker()?;
                    let old = b.pages.iter().filter_map(|(&key, page)| {
                        (!active_keys.contains(&key)
                            && !b.pending.contains(&key)
                            && page.upgrade().is_some_and(|p| p.eligible()))
                        .then_some(key)
                    });
                    let fresh = new
                        .iter()
                        .map(|(k, _)| *k)
                        .filter(|k| !active_keys.contains(k));
                    planned.extend(old.chain(fresh).take(needed));
                }
            }
            // Under the book lock the worker cannot change residency between
            // classification, verification and the final cancellation fence.
            let mut unused = Recovery::default();
            let report = history.map_or(&mut unused, |(_, report)| report);
            // Finish the cold read set before returning an error. Both
            // recovery counts and corruption priority must be independent
            // of the hash iteration order, including hidden targets.
            let mut errors = Vec::new();
            for page_ref in verify.values() {
                let page = page_ref.page.upgrade().ok_or(StorageError::ColdIo)?;
                if !page.hot() {
                    report.attempted += 1;
                    match page.verify() {
                        Ok(()) => report.verified += 1,
                        Err(e) => errors.push(e),
                    }
                }
            }
            let mut installs = Vec::with_capacity(cold.len());
            for page in &cold {
                report.attempted += 1;
                match page.stage() {
                    Ok(staged) => installs.push(staged),
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                }
                report.verified += 1;
                #[cfg(test)]
                if let Some(hook) = &b.after_read {
                    hook(report.verified);
                }
            }
            if let Some(error) = errors
                .into_iter()
                .min_by_key(|e| (*e != StorageError::ColdCorrupt, e.code()))
            {
                return Err(error.into());
            }
            // A failed read must not change even the disk high-water mark.
            // Once the whole batch verifies, reserve free blocks first.
            for _ in &planned {
                match q.quota.reserve(PAGE_BYTES) {
                    Ok(lease) => leases.push(lease),
                    Err(StorageError::ColdQuota) => break,
                    Err(error) => return Err(error.into()),
                }
            }
            let short = planned.len() - leases.len();
            let mut credits: Vec<_> = installs
                .iter_mut()
                .filter_map(|page| page.exclusive())
                .take(short)
                .collect();
            if credits.len() != short {
                return Err(StorageError::ColdQuota.into());
            }
            publication = prepare(*report)?;
            let mut previous_names = Vec::with_capacity(short);
            let mut registered = 0;
            let admission = (|| {
                for (_, weak) in &new {
                    if !weak.upgrade().is_some_and(|p| p.register(&q.total)) {
                        return Err(Fault::ResourceLimit);
                    }
                    registered += 1;
                }
                for cold in &mut credits {
                    previous_names.push(cold.prepare_exchange()?);
                    #[cfg(test)]
                    if let Some(hook) = &b.after_exchange {
                        hook(previous_names.len());
                    }
                }
                Ok(())
            })();
            if let Err(error) = admission {
                // If permissions or FD pressure also prevent restoring an
                // old name, the slot still owns a complete .cold file at
                // its new name. No credit or open descriptor has escaped.
                for (cold, old) in credits.iter_mut().zip(previous_names) {
                    let _ = cold.relocate(old);
                }
                for (_, previous) in &new[..registered] {
                    if let Some(p) = previous.upgrade() {
                        p.unregister(&q.total);
                    }
                }
                return Err(error);
            }
            leases.extend(credits.into_iter().map(ColdPage::transfer));
            for page in installs {
                page.install(&q.total);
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
        let book = &mut *b;
        book.obsolete
            .extend(book.pending.intersection(&active_keys));
        b.active = active_keys;
        if !planned.is_empty() {
            for (key, lease) in planned.into_iter().zip(leases) {
                b.pending.insert(key);
                b.jobs.push_back((key, lease));
            }
            q.changed.notify_all();
        }
        b.hidden = hidden_keys;
        b.observe(self.resident(), reserved);
        Ok(publication)
    }

    fn ensure_worker(&mut self) -> Result<(), StorageError> {
        if self.worker.is_none() {
            let q = self.queue.clone();
            let dir = self.directory.clone();
            self.worker = Some(
                thread::Builder::new()
                    .name("energon-spill".into())
                    .spawn(move || q.run(dir))
                    .map_err(|_| StorageError::ColdIo)?,
            );
        }
        Ok(())
    }

    fn schedule(&mut self, b: &mut Book) {
        let retained = b.retained(self.resident());
        if retained < HISTORY_SPILL_TRIGGER || b.stats.error.is_some() {
            return;
        }
        let needed = deficit(retained);
        if b.pending.len() >= needed {
            return;
        }
        if let Err(error) = self.ensure_worker() {
            b.stats.error = Some(error);
            return;
        }
        self.queue.enqueue(b, needed);
        self.queue.changed.notify_all();
    }
}

fn deficit(retained: usize) -> usize {
    (retained - HISTORY_SPILL_TRIGGER) / PAGE_BYTES + 1
}

impl Queue {
    fn enqueue(&self, b: &mut Book, needed: usize) {
        for (&key, page) in &b.pages {
            if b.active.contains(&key) || b.pending.contains(&key) {
                continue;
            }
            if page.upgrade().is_some_and(|p| p.eligible()) {
                let lease = match self.quota.reserve(PAGE_BYTES) {
                    Ok(lease) => lease,
                    Err(error) => {
                        b.stats.error = Some(error);
                        break;
                    }
                };
                b.pending.insert(key);
                b.jobs.push_back((key, lease));
                if b.pending.len() >= needed {
                    break;
                }
            }
        }
    }

    pub fn drain(&self) -> Result<(), StorageError> {
        self.drain_after(|| {})
    }

    pub fn drain_after(&self, release: impl FnOnce()) -> Result<(), StorageError> {
        let b = self
            .changed
            .wait_while(self.book.lock().unwrap(), |b| !b.pending.is_empty())
            .unwrap();
        let writes = b.stats.error.map_or(Ok(()), Err);
        drop(b);
        // Closing a Store joins the worker (which needs the book lock)
        // and may add new failed unlinks while releasing roots and history.
        release();
        self.quota.cleanup().and(writes)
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
            let Some((key, lease)) = b.jobs.pop_front() else {
                continue;
            };
            let page = b.pages.get(&key).cloned();
            let active = b.active.contains(&key) || b.obsolete.contains(&key);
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
                        lease,
                        #[cfg(test)]
                        &*hook,
                    )
                })
                .transpose();

            let mut b = self.book.lock().unwrap();
            b.pending.remove(&key);
            if !b.obsolete.remove(&key)
                && !b.active.contains(&key)
                && !b.closing
                && let Some(p) = page.and_then(|p| p.upgrade()).filter(|p| p.eligible())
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
                        b.obsolete.clear();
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
                    let needed = deficit(retained);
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
