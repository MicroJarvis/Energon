//! Shared process adapters for the four-entry protocol.
//! The transport is deliberately small and dependency-free. Both the CLI JSONL
//! loop and the MCP JSON-RPC loop call the same Dispatcher.
mod arap;
#[cfg(test)]
mod cancel_test;
mod deform_ffd;
mod deform_rbf;
mod diagnostic;
mod journal;
mod mesh_clip;
mod mesh_health;
mod mesh_repair;
mod mesh_samples;
mod mesh_simplify;
mod weight_field;

use crate::{
    condition::{Evidence, Reading},
    json::{Reader, Result as Check, Value},
    plan::{self, Argument as A, Comparison, Prepared},
    registry::{self, Kind, Op},
    request::{self, Output, Request},
    snapshot::{Context, Object as SnapshotObject},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque, hash_map::Entry},
    fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use energon_domain::obj::{ObjBundle, read_obj_bundle};
use energon_domain::output::version_bundle::{BundleReadback, BundleState};
use energon_domain::output::{At, FileState, Format, Readback};
use energon_domain::selection::{
    Attribute, Comparison as SelectionComparison, Domain as SelectionDomain, FrozenSelection,
    ObjectHandle, Predicate, SelectionError, SelectionIndex, View,
};
use energon_domain::{
    Axis, Direction, Editor, GaussianPlyDocument, GaussianPlyImportOptions, LocalTintConfig,
    LocalTintPreview, Metadata, Object, Scene, SceneStore, SourceTransform, Status, Step,
    preview_local_tint,
    proxy::{self, Driver, ProxyBinding, Registration, Report},
};

use std::sync::atomic::AtomicU64;

const TOOLS_JSON: &str = r##"{"tools":[{"name":"inspect","inputSchema":{"type":"object","properties":{"topic":{"type":"string"},"id":{"type":"string"},"q":{"type":"object"}},"additionalProperties":false}},{"name":"eval","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"p":{"oneOf":[{"type":"string"},{"type":"array","items":{"type":"object","properties":{"op":{"$ref":"#/properties/key"},"args":{"type":"array"}},"required":["op","args"],"additionalProperties":false},"minItems":1,"maxItems":64}],"examples":[[{"op":"load","args":["a","mesh"]}],"load(\"a\",\"mesh\")"]},"strict":{"const":true},"output":{"type":"object","properties":{"key":{"$ref":"#/properties/key"},"kind":{"const":"export"},"q":{"type":"object","properties":{"path":{"$ref":"#/properties/key"},"verify":{"enum":["mesh-v1","gs-v1","gs-spz-v1","obj-bundle-v1"]}},"required":["path","verify"],"maxProperties":2}},"required":["key","kind","q"],"maxProperties":3}},"required":["key","p"],"additionalProperties":false}},{"name":"tx","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"action":{"enum":["undo","redo"]},"head":{"$ref":"#/properties/key"}},"required":["key","action","head"],"additionalProperties":false}},{"name":"output","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"kind":{"enum":["render","export"]},"at":{"type":"object"},"q":{"type":"object"},"scene_rev":{"type":"integer","minimum":0}},"required":["key","kind","at","q"],"additionalProperties":false}}]}"##;

#[derive(Clone)]
struct SelectionState {
    object: String,
    rev: u64,
    domain: SelectionDomain,
    frozen: FrozenSelection,
    source_scene: u64,
}
#[derive(Clone, Debug)]
struct Receipt {
    fingerprint: String,
    body: String,
}

struct ExportParams<'a> {
    path: &'a str,
    verify: &'a str,
    overwrite: bool,
    package_version: Option<u32>,
    package_revision: Option<u64>,
    max_distance_m: Option<f64>,
}

enum LoadError {
    Code(&'static str),
    Bundle(energon_domain::MeshObjError),
    Glb(energon_domain::GlbIoError),
}

impl From<&'static str> for LoadError {
    fn from(code: &'static str) -> Self {
        Self::Code(code)
    }
}

impl LoadError {
    fn receipt(self, step: usize) -> String {
        use energon_domain::{MeshObjError, ObjProblem};
        let (code, detail) = match self {
            Self::Code(code) => return error_receipt(code, step),
            Self::Bundle(ref err) if obj_normal_error(err) => {
                return error_receipt("normal_mismatch", step);
            }
            Self::Bundle(MeshObjError::Io(_)) => ("io_failed", "cannot read OBJ, MTL or texture"),
            Self::Bundle(
                MeshObjError::Input {
                    problem: ObjProblem::InvalidRecord(reason),
                    ..
                }
                | MeshObjError::Unsupported(reason),
            ) => ("bad_args", reason),
            Self::Bundle(MeshObjError::Input {
                problem: ObjProblem::Index { .. },
                ..
            }) => ("bad_args", "invalid OBJ corner index"),
            Self::Bundle(_) => ("bad_args", "invalid OBJ or MTL data"),
            Self::Glb(error) => {
                let code = if matches!(error, energon_domain::GlbIoError::Unsupported(_)) {
                    "unsupported"
                } else {
                    "bad_args"
                };
                let mut body = error_receipt(code, step);
                body.pop();
                body.push_str(&format!(r#","detail":{}}}"#, quote(&error.to_string())));
                return body;
            }
        };
        let mut body = error_receipt(code, step);
        body.pop();
        body.push_str(&format!(r#","detail":{}}}"#, quote(detail)));
        body
    }
}

struct Loaded {
    object: Object<energon_domain::Mesh, energon_domain::Gaussians>,
    gaussian_doc: Option<GaussianPlyDocument>,
    mesh_baseline: Option<energon_domain::Mesh>,
    bundle: Option<ObjBundle>,
}

#[derive(Default)]
struct Admission {
    accepted: bool,
    child: Option<Request>,
    names: Vec<String>,
}

fn import_failure(fault: energon_domain::Fault) -> String {
    let code = match fault {
        energon_domain::Fault::Storage(e) => e.code(),
        _ => "resource_limit",
    };
    error_receipt(code, 1)
}

pub struct Dispatcher {
    recording: Option<journal::Recording>,
    session: String,
    store: Option<SceneStore>,
    obj_bundles: HashMap<String, ObjBundle>,
    gaussian_docs: HashMap<String, GaussianPlyDocument>,
    dual_bindings: HashMap<String, ProxyBinding>,
    dual_reports: HashMap<String, Report>,
    dual_bind_calls: u64,
    dual_follow_calls: u64,
    mesh_baselines: HashMap<String, energon_domain::Mesh>,
    selections: BTreeMap<String, SelectionState>,
    lineage: energon_domain::selection::Lineage,
    views: BTreeMap<u64, u64>,
    receipts: HashMap<String, Receipt>,
    clip_maps: HashMap<String, String>,
    remesh_reports: HashMap<String, String>,
    repair_maps: HashMap<String, String>,
    simplify_maps: HashMap<String, String>,
    topic_cache: BTreeMap<String, String>,
    arap: energon_domain::arap::Solver,
    next_selection: u64,
    controls: Arc<ControlRegistry>,
    budget_bytes: usize,
}

/// Process-local session directory shared by both transports.
pub struct Hub {
    journal: Option<journal::Journal>,
    failed: bool,
    sessions: HashMap<String, Dispatcher>,
    controls: Arc<ControlRegistry>,
    expired: HashSet<String>,
    started: HashMap<String, Instant>,
    session_ttl: Option<Duration>,
}

fn lock_or_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const TIMER_MAX_WAIT_SLICE: Duration = Duration::from_secs(3600);

struct DeadlineEntry {
    deadline: Instant,
    token: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

#[derive(Default)]
struct TimerState {
    deadlines: HashMap<u64, DeadlineEntry>,
    worker: Option<thread::JoinHandle<()>>,
    worker_gen: u64,
    active_gen: u64,
}

#[derive(Default)]
struct TimerScheduler {
    state: Mutex<TimerState>,
    wake: Condvar,
}

impl TimerScheduler {
    fn schedule(
        self: &Arc<Self>,
        seq: u64,
        deadline: Instant,
        token: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
    ) {
        let mut stale_worker = None;
        {
            let mut state = lock_or_recover(&self.state);
            if token.load(Ordering::Acquire) || done.load(Ordering::Acquire) {
                return;
            }
            match state.deadlines.entry(seq) {
                Entry::Occupied(mut existing) => {
                    if deadline < existing.get().deadline {
                        existing.get_mut().deadline = deadline;
                    }
                }
                Entry::Vacant(slot) => {
                    slot.insert(DeadlineEntry {
                        deadline,
                        token,
                        done,
                    });
                }
            }
            if state.active_gen == 0 {
                stale_worker = state.worker.take();
                state.worker_gen = state.worker_gen.wrapping_add(1);
                if state.worker_gen == 0 {
                    state.worker_gen = 1;
                }
                let generation = state.worker_gen;
                state.active_gen = generation;
                let scheduler = Arc::clone(self);
                match thread::Builder::new().spawn(move || {
                    scheduler.run_loop(generation);
                }) {
                    Ok(handle) => state.worker = Some(handle),
                    Err(_) => state.active_gen = 0,
                }
            }
            self.wake.notify_all();
        }
        if let Some(worker) = stale_worker {
            let _ = worker.join();
        }
    }

    fn cancel_seq(&self, seq: u64) {
        let finished_worker = {
            let mut state = lock_or_recover(&self.state);
            let removed = state.deadlines.remove(&seq).is_some();
            if state.deadlines.is_empty() {
                state.active_gen = 0;
                self.wake.notify_all();
                state.worker.take()
            } else {
                if removed {
                    self.wake.notify_all();
                }
                None
            }
        };
        if let Some(worker) = finished_worker {
            let _ = worker.join();
        }
    }

    fn shutdown(&self) {
        let finished_worker = {
            let mut state = lock_or_recover(&self.state);
            state.deadlines.clear();
            state.active_gen = 0;
            self.wake.notify_all();
            state.worker.take()
        };
        if let Some(worker) = finished_worker {
            let _ = worker.join();
        }
    }

    fn run_loop(&self, generation: u64) {
        let mut state = lock_or_recover(&self.state);
        loop {
            if state.active_gen != generation {
                return;
            }
            let now = Instant::now();
            let mut expired = Vec::new();
            let mut next_deadline: Option<Instant> = None;
            state.deadlines.retain(|_, entry| {
                if entry.token.load(Ordering::Acquire) || entry.done.load(Ordering::Acquire) {
                    return false;
                }
                if entry.deadline <= now {
                    expired.push(Arc::clone(&entry.token));
                    return false;
                }
                next_deadline = Some(match next_deadline {
                    Some(current) => current.min(entry.deadline),
                    None => entry.deadline,
                });
                true
            });
            for token in expired {
                token.store(true, Ordering::Release);
            }
            let Some(deadline) = next_deadline else {
                if state.active_gen == generation {
                    state.active_gen = 0;
                }
                return;
            };
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(TIMER_MAX_WAIT_SLICE);
            if wait.is_zero() {
                continue;
            }
            let (next_state, _) = self
                .wake
                .wait_timeout(state, wait)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = next_state;
        }
    }
}

struct McpRequest {
    seq: u64,
    token: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

struct RequestTicket {
    controls: Arc<ControlRegistry>,
    request_id: String,
    seq: u64,
    token: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

impl Drop for RequestTicket {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.controls.finish_request(&self.request_id, self.seq);
    }
}

struct ActiveMcpRequest {
    controls: Arc<ControlRegistry>,
}

impl Drop for ActiveMcpRequest {
    fn drop(&mut self) {
        *lock_or_recover(&self.controls.current_request) = None;
    }
}

struct QueuedLine {
    line: String,
    ticket: Option<RequestTicket>,
}

#[derive(Default)]
struct ControlRegistry {
    active: Mutex<HashMap<(String, String), Arc<AtomicBool>>>,
    pending: Mutex<HashSet<(String, String)>>,
    requests: Mutex<HashMap<String, VecDeque<McpRequest>>>,
    current_request: Mutex<Option<Arc<AtomicBool>>>,
    timers: Arc<TimerScheduler>,
    next_seq: AtomicU64,
}

impl Drop for ControlRegistry {
    fn drop(&mut self) {
        self.timers.shutdown();
    }
}

impl ControlRegistry {
    fn register(&self, session: &str, key: &str) -> Arc<AtomicBool> {
        if let Some(token) = lock_or_recover(&self.current_request).as_ref() {
            return Arc::clone(token);
        }
        let token = Arc::new(AtomicBool::new(false));
        let mut active = lock_or_recover(&self.active);
        if lock_or_recover(&self.pending).remove(&(session.to_owned(), key.to_owned())) {
            token.store(true, Ordering::Release);
        }
        active.insert((session.to_owned(), key.to_owned()), token.clone());
        token
    }

    fn unregister(&self, session: &str, key: &str) {
        lock_or_recover(&self.active).remove(&(session.to_owned(), key.to_owned()));
    }

    fn cancel(&self, session: &str, key: &str) {
        let id = (session.to_owned(), key.to_owned());
        if let Some(token) = lock_or_recover(&self.active).get(&id) {
            token.store(true, Ordering::Release);
        } else {
            lock_or_recover(&self.pending).insert(id);
        }
    }

    fn enqueue_request(self: &Arc<Self>, request_id: &str) -> RequestTicket {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let token = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        lock_or_recover(&self.requests)
            .entry(request_id.to_owned())
            .or_default()
            .push_back(McpRequest {
                seq,
                token: Arc::clone(&token),
                done: Arc::clone(&done),
            });
        RequestTicket {
            controls: Arc::clone(self),
            request_id: request_id.to_owned(),
            seq,
            token,
            done,
        }
    }

    fn enter_request(self: &Arc<Self>, token: Arc<AtomicBool>) -> ActiveMcpRequest {
        *lock_or_recover(&self.current_request) = Some(token);
        ActiveMcpRequest {
            controls: Arc::clone(self),
        }
    }

    fn finish_request(&self, request_id: &str, seq: u64) {
        let mut requests = lock_or_recover(&self.requests);
        let remove_key = if let Some(queue) = requests.get_mut(request_id) {
            if let Some(pos) = queue.iter().position(|entry| entry.seq == seq) {
                queue.remove(pos);
            }
            queue.is_empty()
        } else {
            false
        };
        if remove_key {
            requests.remove(request_id);
        }
        drop(requests);
        self.timers.cancel_seq(seq);
    }

    fn request_entry(&self, request_id: &str) -> Option<(u64, Arc<AtomicBool>, Arc<AtomicBool>)> {
        lock_or_recover(&self.requests)
            .get(request_id)
            .and_then(|queue| queue.front())
            .map(|entry| (entry.seq, Arc::clone(&entry.token), Arc::clone(&entry.done)))
    }

    fn cancel_request(&self, request_id: &str) {
        if let Some((seq, token, _)) = self.request_entry(request_id) {
            token.store(true, Ordering::Release);
            self.timers.cancel_seq(seq);
        }
    }

    fn timeout_request(&self, request_id: &str, millis: u64) {
        let Some((seq, token, done)) = self.request_entry(request_id) else {
            return;
        };
        if token.load(Ordering::Acquire) || done.load(Ordering::Acquire) {
            return;
        }
        if millis == 0 {
            token.store(true, Ordering::Release);
            self.timers.cancel_seq(seq);
            return;
        }
        let Some(deadline) = Instant::now().checked_add(Duration::from_millis(millis)) else {
            return;
        };
        self.timers.schedule(seq, deadline, token, done);
    }

    fn timeout_after(self: &Arc<Self>, session: String, key: String, millis: u64) {
        let controls = Arc::clone(self);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(millis));
            controls.cancel(&session, &key);
        });
    }
}

struct ActiveRequest {
    controls: Arc<ControlRegistry>,
    session: String,
    key: String,
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.controls.unregister(&self.session, &self.key);
    }
}

impl Hub {
    fn with_controls(controls: Arc<ControlRegistry>) -> Self {
        let session_ttl = std::env::var("ENERGON_H1_SESSION_TTL_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_millis);
        Self {
            journal: None,
            failed: false,
            sessions: HashMap::new(),
            controls,
            expired: HashSet::new(),
            started: HashMap::new(),
            session_ttl,
        }
    }

    fn close(self) -> ExitCode {
        let mut status = ExitCode::SUCCESS;
        for mut dispatcher in self.sessions.into_values() {
            let store = dispatcher.store.take();
            // Baseline assets and documents may still share cold allocations.
            drop(dispatcher);
            if let Some(store) = store
                && let Err(error) = store.close()
            {
                status = ExitCode::FAILURE;
                let _ = writeln!(
                    io::stderr(),
                    "{}: session spill shutdown failed",
                    error.code()
                );
            }
        }
        status
    }

    pub fn dispatch(&mut self, session: &str, tool: &str, args: &str) -> String {
        if self.expired.contains(session) {
            return error_receipt("session_expired", 1);
        }
        let now = Instant::now();
        let started = self.started.entry(session.to_owned()).or_insert(now);
        if self
            .session_ttl
            .is_some_and(|ttl| now.duration_since(*started) >= ttl)
        {
            if let Some(dispatcher) = self.sessions.get_mut(session)
                && let Some(store) = &dispatcher.store
            {
                let _ = store.expire_session(session);
            }
            self.expired.insert(session.to_owned());
            return error_receipt("session_expired", 1);
        }
        let dispatcher = self
            .sessions
            .entry(session.to_owned())
            .or_insert_with(|| Dispatcher::with_controls(session, Arc::clone(&self.controls)));
        if let Some(journal) = &mut self.journal
            && tool != "inspect"
        {
            return match journal.dispatch(dispatcher, tool, args) {
                Ok(reply) => reply,
                Err(e) => {
                    self.failed = true;
                    eprintln!("session write failed: {e}");
                    error_receipt("io_failed", 1)
                }
            };
        }
        dispatcher.dispatch(tool, args)
    }
}

impl Default for Hub {
    fn default() -> Self {
        Self::with_controls(Arc::new(ControlRegistry::default()))
    }
}

impl Default for Dispatcher {
    fn default() -> Self {
        Self::new("u1")
    }
}
impl Dispatcher {
    pub fn new(session: impl Into<String>) -> Self {
        Self::with_controls(session, Arc::new(ControlRegistry::default()))
    }

    fn with_controls(session: impl Into<String>, controls: Arc<ControlRegistry>) -> Self {
        let budget_bytes = std::env::var("ENERGON_H1_BUDGET_BYTES")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(usize::MAX);
        Self {
            recording: None,
            session: session.into(),
            store: None,
            obj_bundles: HashMap::new(),
            gaussian_docs: HashMap::new(),
            dual_bindings: HashMap::new(),
            dual_reports: HashMap::new(),
            dual_bind_calls: 0,
            dual_follow_calls: 0,
            mesh_baselines: HashMap::new(),
            selections: BTreeMap::new(),
            lineage: Default::default(),
            views: BTreeMap::new(),
            receipts: HashMap::new(),
            clip_maps: HashMap::new(),
            remesh_reports: HashMap::new(),
            repair_maps: HashMap::new(),
            simplify_maps: HashMap::new(),
            topic_cache: BTreeMap::new(),
            arap: Default::default(),
            next_selection: 1,
            controls,
            budget_bytes,
        }
    }
    fn context(&self) -> Context {
        let mut c = Context {
            session: self.session.clone(),
            ..Context::default()
        };
        if let Some(store) = &self.store {
            let root = store.snapshot();
            for (id, object) in root.state().objects().iter() {
                let handle = root.state().objects().resolve(id).expect("live object");
                let metadata = root.state().metadata(handle).expect("live metadata");
                c.objects.insert(
                    id.to_owned(),
                    SnapshotObject {
                        kind: match object {
                            Object::Mesh(_) => Kind::Mesh,
                            Object::Gaussians(_) => Kind::Gaussian,
                        },
                        rev: metadata.rev,
                        units_known: true,
                    },
                );
            }
        }
        for (id, s) in &self.selections {
            c.selections.insert(
                id.clone(),
                crate::snapshot::Selection {
                    session: self.session.clone(),
                    object: s.object.clone(),
                    rev: s.rev,
                    domain: match s.domain {
                        SelectionDomain::Gaussian => registry::Domain::Splat,
                        SelectionDomain::Vertex => registry::Domain::Vertex,
                        SelectionDomain::Face => registry::Domain::Face,
                        SelectionDomain::Component => registry::Domain::Vertex,
                    },
                    empty: s.frozen.members().is_empty(),
                    screen: None,
                },
            );
        }
        c
    }
    fn dispatch(&mut self, tool: &str, args: &str) -> String {
        match request::compile(tool, args, None) {
            Ok(req) => self.execute(req),
            Err(error) => {
                let mut body = error_receipt(error.code.as_str(), error.first_error_step);
                if tool == "eval" && error.code == plan::Code::BadArgs {
                    body.pop();
                    body.push_str(r#","hint":"Use key and p (pipe or 1-64 steps)","example":[{"op":"load","args":["file.ply","mesh"]}]}"#);
                }
                // A malformed plan has no canonical IR. Bind the rejected
                // envelope (including its tool) only if its key is valid.
                if matches!(tool, "eval" | "output" | "tx")
                    && let Ok(Value::Object(obj)) = Reader(args).envelope()
                    && let Some(key) = obj.get("key").and_then(|v| v.text().ok())
                {
                    let fingerprint = format!("invalid:{tool}:{obj:?}");
                    if let Some(old) = self.replay(key, &fingerprint) {
                        return old;
                    }
                    self.remember(key.into(), fingerprint, body.clone());
                }
                body
            }
        }
    }

    fn replay(&self, key: &str, fingerprint: &str) -> Option<String> {
        self.receipts.get(key).map(|old| {
            if old.fingerprint == fingerprint {
                old.body.clone()
            } else {
                error_key_conflict()
            }
        })
    }

    // One session key space, including failed attempts and child exports.
    // This dispatcher exclusively owns the store throughout the call.
    fn execute(&mut self, req: Request) -> String {
        let key = match &req {
            Request::Inspect {
                topic,
                id,
                reference,
            } => {
                if let Some(name @ (registry::MESH_WALL | registry::MESH_DISTANCE)) =
                    topic.as_deref()
                {
                    return mesh_samples::inspect(self, name, id.as_deref(), reference.as_deref());
                }
                return self.inspect(topic.as_deref(), id.as_deref());
            }
            Request::Eval { key, .. } | Request::Tx { key, .. } | Request::Output { key, .. } => {
                key.clone()
            }
        };
        let fingerprint = format!("{}:{req:?}", registry::VERSION);
        if let Some(old) = self.replay(&key, &fingerprint) {
            return old;
        }
        let body =
            match req {
                Request::Inspect { .. } => unreachable!(),
                Request::Eval { batch, .. } => {
                    if batch.output.as_ref().is_some_and(|child| {
                        child.key == key || self.receipts.contains_key(&child.key)
                    }) {
                        error_key_conflict()
                    } else if let Err(e) = batch.plan.check(&self.context()) {
                        error_receipt(e.code.as_str(), e.first_error_step)
                    } else {
                        self.eval(&key, &fingerprint, batch)
                    }
                }
                Request::Tx { redo, head, .. } => self.tx(&key, redo, &head),
                Request::Output {
                    at,
                    scene_rev,
                    query,
                    ..
                } => match query {
                    Output::Render { views, mode, tile } => {
                        self.render(&key, scene_rev, at, views, mode, tile)
                    }
                    Output::Export {
                        path,
                        verify,
                        overwrite,
                        package_version,
                        package_revision,
                        max_distance_m,
                    } => self.publish(
                        &key,
                        scene_rev,
                        at,
                        ExportParams {
                            path: &path,
                            verify: &verify,
                            overwrite,
                            package_version,
                            package_revision,
                            max_distance_m,
                        },
                    ),
                },
            };
        self.remember(key, fingerprint, body.clone());
        body
    }
    fn inspect(&mut self, topic: Option<&str>, id: Option<&str>) -> String {
        if let (Some(topic), None) = (topic, id)
            && topic_is_static(topic)
        {
            if let Some(body) = self.topic_cache.get(topic) {
                return body.clone();
            }
            let body = self.inspect_uncached(Some(topic), None);
            self.topic_cache.insert(topic.to_owned(), body.clone());
            return body;
        }
        self.inspect_uncached(topic, id)
    }

    fn inspect_uncached(&self, topic: Option<&str>, id: Option<&str>) -> String {
        if let Some("receipt") = topic {
            let Some(id) = id else {
                return error_receipt("bad_args", 1);
            };
            return self.receipts.get(id).map_or_else(
                || json_obj(&[("ok", "true"), ("receipt", "null")]),
                |r| r.body.clone(),
            );
        }
        if topic == Some("mesh.clip_box") {
            return match id {
                None => mesh_clip::HELP.into(),
                Some(key) => self
                    .clip_maps
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| error_receipt("bad_args", 1)),
            };
        }
        if topic == Some("mesh.remesh") {
            return match id {
                None => r#"{"ok":true,"topic":"mesh.remesh","args":["positive target length in metres"],"scope":"selected triangles (all three vertices selected)","report":"inspect mesh.remesh with eval key as id"}"#.into(),
                Some(key) => self
                    .remesh_reports
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| error_receipt("bad_args", 1)),
            };
        }
        if matches!(
            topic,
            Some("mesh.repair" | "mesh.orient" | "mesh.split_nonmanifold" | "mesh.fill_holes")
        ) {
            return match id {
                None if topic == Some("mesh.fill_holes") => mesh_repair::FILL_HELP.into(),
                None if topic == Some("mesh.orient") => mesh_repair::ORIENT_HELP.into(),
                None if topic == Some("mesh.split_nonmanifold") => {
                    mesh_repair::SPLIT_NONMANIFOLD_HELP.into()
                }
                None => mesh_repair::HELP.into(),
                Some(key) => self
                    .repair_maps
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| error_receipt("bad_args", 1)),
            };
        }
        if topic == Some("mesh.simplify") {
            return match id {
                None => mesh_simplify::HELP.into(),
                Some(key) => self
                    .simplify_maps
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| error_receipt("bad_args", 1)),
            };
        }
        if topic == Some(registry::MESH_HEALTH) {
            return mesh_health::inspect(
                self.store.as_ref(),
                id,
                id.and_then(|id| self.mesh_baselines.get(id)),
            );
        }
        if let (Some("select"), Some(id)) = (topic, id) {
            let Some(state) = self.selections.get(id) else {
                return error_receipt("stale_selection", 1);
            };
            let members = state.frozen.members().iter().collect::<Vec<_>>();
            return format!(
                r#"{{"ok":true,"sel":{},"src":"{}@{}","members":{members:?}}}"#,
                quote(id),
                state.object,
                state.rev
            );
        }
        let topic = topic.unwrap_or("core");
        match topic {
            "core" => self.core_json(),
            "ops" => ops_json(),
            "history" => self.history_json(),
            "render" => diagnostic::HELP.into(),
            "select" => format!("{{\"ok\":true,\"topic\":\"select\",\"commands\":{}}}", command_names("select")),
            "export" => r#"{"ok":true,"topic":"export","commands":["output"],"unsupported":["publish_file"],"overwrite":"optional bool on output(kind=export), default false; existing target fails with already_exists","eval.output":{"key":"unique child","kind":"export","q":{"path":"new file","verify":"mesh-v1, gs-v1, gs-spz-v1 or obj-bundle-v1"}},"dual-asset-v1":{"at":["mesh@rev","gaussians@rev"],"path":"existing publication directory","q":{"package_version":"positive integer","package_revision":"positive integer","max_distance_m":"finite metres"}},"obj-bundle-v1":{"load":["file.obj","mesh","obj-bundle-v1"],"path":"new directory containing model.obj, materials.mtl and textures/"},"pin":"single changed object on commit","retry":"output only with fresh key, scene_rev and at from child","lookup":"inspect topic=receipt id=key"}"#.into(),
            "gs" => format!(r#"{{"ok":true,"topic":"gs","commands":{},"preview":"load(path,\"gs\"[,\"world\"]) or g1@rev | gs.floaters(protect_start,protect_end,max_ratio)","protected":"active row IDs [start,end)","detector":"F4 defaults, actual alpha cutoff 0.005","max_ratio":[0,0.05],"soft_clip":"g1@rev | gs.soft_clip(min_xyz,max_xyz,sigma,tolerance)","edit":"on + use(sel) + assert fraction + delete","members":"inspect topic=select id=sel"}}"#,command_names("gs")),
            "mesh.arap" => arap::HELP.into(),
            "deform" => format!(r#"{{"ok":true,"topic":"deform","commands":{},"signature":"deform(scope,params)","params":["kind=ffd","space","cage","mode","radius","controls","fixed"],"details":"deform.ffd"}}"#,command_names("deform")),
            "deform.ffd" => deform_ffd::HELP.into(),
            "weight.field" => weight_field::HELP.into(),
            "deform.rbf" => deform_rbf::HELP.into(),
            "errors" => r#"{"ok":true,"topic":"errors","codes":["underconstrained","ill_conditioned","fold","foldover","self_intersection","not_converged","precision_loss","constraint_conflict","invalid_radius","invalid_surface","non_finite","missing_binding","target_conflict","bad_args","unsupported","non_atomic","stale_rev","stale_selection","ambiguous_mapping","stale_view","empty_selection","assert_failed","undefined_metric","indeterminate","unit_unknown","resource_limit","key_conflict","session_expired","already_exists","normal_mismatch","io_failed","cold_io","cold_corrupt","cold_quota","cancelled","roundtrip_mismatch","history_conflict"]}"#.into(),
            _ => format!("{{\"ok\":true,\"topic\":{:?},\"commands\":{}}}", topic, command_names(topic)),
        }
    }

    fn history_json(&self) -> String {
        let Some(store) = &self.store else {
            return r#"{"ok":true,"topic":"history","loaded":false}"#.into();
        };
        let root = store.snapshot();
        let stats = store.spill_stats();
        let h = store.history_stats();
        let disk = stats.disk;
        let tx = root
            .tx_id()
            .map_or_else(|| "null".into(), |t| quote(&t.to_string()));
        let error = stats
            .error
            .map_or_else(|| "null".into(), |e| quote(e.code()));
        let guidance = stats
            .error
            .map_or_else(|| "null".into(), |e| quote(recovery(e.code())));
        format!(
            concat!(
                r#"{{"ok":true,"topic":"history","loaded":true,"rev":{},"tx":{},"undo":{},"redo":{},"#,
                r#""hot_undo":{},"hot_redo":{},"cold_undo":{},"cold_redo":{},"failed":{},"cold_failed":{},"#,
                r#""pending_pages":{},"writes":{},"restores":{},"error":{},"recovery":{},"cleanup_error":{},"#,
                r#""disk":{{"limit":{},"reserved":{},"live":{},"peak":{}}}}}"#
            ),
            root.state().rev(),
            tx,
            root.undo_len(),
            root.redo_len(),
            h.hot_undo,
            h.hot_redo,
            h.cold_undo,
            h.cold_redo,
            h.failed,
            h.cold_failed,
            stats.pending_pages,
            stats.writes,
            stats.restores,
            error,
            guidance,
            stats
                .cleanup_error
                .map_or_else(|| "null".into(), |e| quote(e.code())),
            disk.limit,
            disk.reserved,
            disk.live,
            disk.peak,
        )
    }

    fn core_json(&self) -> String {
        let Some(store) = &self.store else {
            return format!(
                "{{\"ok\":true,\"topic\":\"core\",\"protocol\":{{\"major\":1,\"minor\":1}},\"capabilities\":{:?},\"registry\":\"{}\",\"session\":{},\"rev\":0,\"objects\":[],\"tools\":{}}}",
                registry::CAPABILITIES,
                registry::VERSION,
                quote(&self.session),
                tools_array()
            );
        };
        let root = store.snapshot();
        let mut objects = Vec::new();
        for (id, object) in root.state().objects().iter() {
            let handle = root.state().objects().resolve(id).expect("live object");
            let metadata = root.state().metadata(handle).expect("live metadata");
            let count = match live_count(&root, handle) {
                Ok(n) => n,
                Err(e) => return error_receipt(e, 1),
            };
            let kind = if matches!(object, Object::Mesh(_)) {
                "mesh"
            } else {
                "gs"
            };
            objects.push(format!(
                "{{\"id\":{:?},\"kind\":{:?},\"rev\":{},\"count\":{}}}",
                id, kind, metadata.rev, count
            ));
        }
        let objects = objects.join(",");
        let tx = root
            .tx_id()
            .map(|tx| format!("{tx:?}", tx = tx.to_string()))
            .unwrap_or_else(|| "null".into());
        format!(
            "{{\"ok\":true,\"topic\":\"core\",\"protocol\":{{\"major\":1,\"minor\":1}},\"capabilities\":{:?},\"registry\":\"{}\",\"session\":{},\"rev\":{},\"tx\":{},\"objects\":[{}],\"tools\":{}}}",
            registry::CAPABILITIES,
            registry::VERSION,
            quote(&self.session),
            root.state().rev(),
            tx,
            objects,
            tools_array()
        )
    }
    fn eval(&mut self, key: &str, fingerprint: &str, prepared: Prepared) -> String {
        let initial = self.store.is_none();
        let mut store = match self.store.take() {
            Some(store) => store,
            None => match SceneStore::new(Scene::default(), 0, usize::MAX, |id| Metadata {
                name: id.into(),
                rev: 1,
            }) {
                Ok(store) => store,
                Err(e) => return import_failure(e),
            },
        };
        let mut admission = Admission::default();
        let mut body = self.eval_in(&mut store, key, fingerprint, prepared, &mut admission);
        if !initial || admission.accepted {
            self.store = Some(store);
        }
        if let Some(child) = admission.child {
            let result = if let Some(record) = &self.recording
                && record.restoring
            {
                record
                    .child
                    .clone()
                    .unwrap_or_else(|| error_receipt("io_failed", 1))
            } else {
                self.execute(child)
            };
            body = combine(body, result);
        }
        // Preserve the original first-load CLI receipt. Subsequent loads
        // report exactly the new names, in input order.
        if admission.accepted
            && !admission.names.is_empty()
            && (!initial || self.recording.is_some())
        {
            body.pop();
            body.push_str(&format!(r#","loaded":{:?}}}"#, admission.names));
        }
        body
    }

    fn eval_in(
        &mut self,
        scene: &mut SceneStore,
        key: &str,
        fingerprint: &str,
        prepared: Prepared,
        admission: &mut Admission,
    ) -> String {
        let token = self.controls.register(&self.session, key);
        let _active = ActiveRequest {
            controls: Arc::clone(&self.controls),
            session: self.session.clone(),
            key: key.to_owned(),
        };
        let Prepared { plan, output, .. } = prepared;
        let mut saw_operation = false;
        for (i, step) in plan.steps().iter().enumerate() {
            match step.command.op {
                Op::Load | Op::LoadWorld if saw_operation => {
                    return error_receipt("unsupported", i + 1);
                }
                Op::Load | Op::LoadWorld => (),
                _ => saw_operation = true,
            }
        }
        // A fresh edit retries a previously failed background write. Keep
        // the original error visible to inspect and to all key replays.
        if scene.spill_stats().error.is_some() {
            scene.retry_spills();
            if let Err(error) = scene.flush_spills() {
                return error_receipt(error.code(), 1);
            }
        }
        let loaded = match self.load_assets(&plan) {
            Ok(loaded) => loaded,
            Err((step, error)) => return error.receipt(step),
        };
        let assets = loaded.iter().map(|asset| asset.object.clone()).collect();
        let imports = match scene.stage_imports(assets) {
            Ok(imports) => imports,
            Err(e) => return import_failure(e),
        };
        admission.names = imports.names().to_vec();
        let store = imports.store();
        let root = store.snapshot();
        // Resolve each target once against the entry root. Both the
        // transaction and the step executor must use the same handles.
        let mut effective = Vec::with_capacity(plan.steps().len());
        for (i, step) in plan.steps().iter().enumerate() {
            let (name, rev) = match step.args.as_slice() {
                [A::Object(name), A::Revision(rev)] => (name, *rev),
                [A::Text(_), A::Asset(_), ..] => {
                    let Some(name) = admission.names.get(i) else {
                        return error_receipt("bad_args", i + 1);
                    };
                    (name, 1)
                }
                _ => {
                    effective.push(Step::Action);
                    continue;
                }
            };
            let Ok(handle) = root.state().objects().resolve(name.as_str()) else {
                return error_receipt("stale_rev", i + 1);
            };
            effective.push(Step::On(handle, rev));
        }
        let canonical = energon_domain::CanonicalPlan {
            tool: "eval".into(),
            parameters: fingerprint.as_bytes().to_vec(),
            steps: effective.clone(),
            options: energon_domain::Options {
                if_rev: Some(root.state().rev()),
                reserve_bytes: 0,
                budget_bytes: self.budget_bytes,
            },
        };
        let mut batch = match store.begin_request(&self.session, key, canonical) {
            Ok(batch) => batch,
            Err(status) => {
                let body = Self::status_body(Some(store), status, 1);
                return body;
            }
        };
        let mut current = None;
        let mut selection: Option<FrozenSelection> = None;
        let mut preview = None;
        let mut pending = Vec::new();
        let mut lineage = energon_domain::selection::Lineage::default();
        let mut rebindings = Vec::new();
        let mut last_write = HashMap::new();
        let mut skip = 0usize;
        let mut progress = Progress::default();
        let mut clips = mesh_clip::Receipts::default();
        let mut remeshes = Vec::new();
        let mut repairs = mesh_repair::Receipts::default();
        // Stage factor and counters with the draft. No cache publication on rollback.
        let mut arap = self.arap.clone();
        let mut simplifications = mesh_simplify::Receipts::default();
        let mut conflict = false;
        let mut measurements = Vec::new();
        let mut clamped = None;
        for (index, (step, target)) in plan.steps().iter().zip(effective).enumerate() {
            let step_number = index + 1;
            #[cfg(test)]
            cancel_test::checkpoint(key, step_number, progress.changed, &token);
            if token.load(Ordering::Acquire) {
                let _ = store.interrupt(&self.session, key, energon_domain::Interrupt::Cancel);
                return Self::status_body(
                    Some(store),
                    Status::Rejected(batch.cancel()),
                    step_number,
                );
            }
            if matches!(target, Step::On(..)) || skip > 0 {
                if let Step::On(handle, _) = target {
                    current = Some(handle);
                    selection = None;
                    preview = None;
                } else {
                    skip -= 1;
                }
                batch = match batch.step(|_| Ok(())) {
                    Ok(next) => next,
                    Err(failure) => {
                        return Self::status_body(
                            Some(store),
                            Status::Rejected(failure),
                            step_number,
                        );
                    }
                };
                continue;
            }
            let handle = current.expect("preflight requires an active target");
            if step.command.op == Op::WeightField {
                let mut rejected = None;
                batch = match batch.step(|editor| {
                    match weight_field::measure(editor, &root, handle, step_number, &step.args)? {
                        Ok(value) => measurements.push(value),
                        Err(error) => rejected = Some(error),
                    }
                    Ok(())
                }) {
                    Ok(next) => next,
                    Err(failure) => {
                        return Self::status_body(
                            Some(store),
                            Status::Rejected(failure),
                            step_number,
                        );
                    }
                };
                if let Some(error) = rejected {
                    let scene = Status::Rejected(batch.cancel())
                        .scene()
                        .unwrap_or("aborted");
                    return weight_field::failure(scene, error, step_number);
                }
                continue;
            }
            // Materialize guards on the private working mesh, including
            // scalar patches, clips and repairs. Never consult cached reports.
            if let [A::Metric(metric), args @ ..] = step.args.as_slice() {
                let baseline = root.state().objects().short_id(handle).ok().and_then(|id| {
                    self.mesh_baselines.get(id).or_else(|| {
                        let index = admission.names.iter().position(|name| name == id)?;
                        loaded.get(index)?.mesh_baseline.as_ref()
                    })
                });
                if step.command.op == Op::Measure {
                    let mut value = Err(plan::Code::BadArgs);
                    batch = match batch.step(|editor| {
                        value = mesh_samples::deviation(&editor.mesh()?, baseline);
                        Ok(())
                    }) {
                        Ok(next) => next,
                        Err(failure) => {
                            return Self::status_body(
                                Some(store),
                                Status::Rejected(failure),
                                step_number,
                            );
                        }
                    };
                    match value {
                        Ok(evidence) => measurements.push(format!(
                            r#"{{"step":{step_number},"deviation_max":{}}}"#,
                            mesh_health::deviation_json(evidence)
                        )),
                        Err(code) => {
                            return error_receipt_scene(
                                Status::Rejected(batch.cancel())
                                    .scene()
                                    .unwrap_or("aborted"),
                                code.as_str(),
                                step_number,
                            );
                        }
                    }
                    continue;
                }
                let [A::Compare(cmp), limit, tail @ ..] = args else {
                    return error_receipt("bad_args", step_number);
                };
                let mut result = Err(plan::Code::BadArgs);
                batch = match batch.step(|editor| {
                    result = match metric.name {
                        // Keep Q2's same-batch restriction after a topology replacement.
                        "deviation_max"
                            if progress
                                .objects
                                .get(&handle)
                                .is_some_and(|local| local.remeshed) =>
                        {
                            Err(plan::Code::Indeterminate)
                        }
                        "wall_min_m" | "hausdorff_max" | "deviation_max" => {
                            mesh_samples::guard(&editor.mesh()?, baseline, metric.name, *cmp, limit)
                        }
                        _ => satisfies(
                            &root,
                            handle,
                            metric.name,
                            selection.as_ref(),
                            &progress,
                            (*cmp, limit),
                        ),
                    };
                    Ok(())
                }) {
                    Ok(next) => next,
                    Err(failure) => {
                        return Self::status_body(
                            Some(store),
                            Status::Rejected(failure),
                            step_number,
                        );
                    }
                };
                let code = match (result, tail) {
                    (Ok(false), [A::Body(body)]) => {
                        skip = *body;
                        continue;
                    }
                    (Ok(false), _) => plan::Code::AssertFailed,
                    (Ok(true), _) => {
                        if metric.name == "deviation_max" {
                            progress.objects.entry(handle).or_default().guarded = true;
                        }
                        continue;
                    }
                    (Err(code), _) => code,
                };
                let scene = Status::Rejected(batch.cancel())
                    .scene()
                    .unwrap_or("aborted");
                return error_receipt_scene(scene, code.as_str(), step_number);
            }
            let local = progress.objects.entry(handle).or_default();
            // A later write invalidates an earlier proof, even across on().
            if local.guarded
                && !step.lists_boundaries()
                && matches!(
                    step.command.op,
                    Op::Arap
                        | Op::MoveX
                        | Op::DeformRbf
                        | Op::DeformFfd
                        | Op::MoveSelectionX
                        | Op::ClipBox
                        | Op::Repair
                        | Op::Orient
                        | Op::SplitNonManifold
                        | Op::Remesh
                        | Op::FillHoles
                        | Op::FillById
                        | Op::Simplify
                        | Op::Delete
                )
            {
                let scene = Status::Rejected(batch.cancel())
                    .scene()
                    .unwrap_or("aborted");
                return error_receipt_scene(scene, "indeterminate", step_number);
            }
            if matches!(step.command.op, Op::Select | Op::Floaters) {
                let result = if step.command.op == Op::Floaters {
                    floaters(&root, handle, step, local.splats.as_ref())
                } else {
                    make_selection(
                        &root,
                        handle,
                        step,
                        local.draft.as_ref(),
                        local.splats.as_ref(),
                    )
                    .map(|f| (f, 0))
                };
                let (frozen, protected) = match result {
                    Ok(result) => result,
                    Err(code) => {
                        return error_receipt_scene(
                            Status::Rejected(batch.cancel()).scene().unwrap(),
                            code,
                            step_number,
                        );
                    }
                };
                let object_name = root
                    .state()
                    .objects()
                    .short_id(handle)
                    .expect("resolved target");
                let id = format!("s{}", self.next_selection + pending.len() as u64);
                let (n, active) =
                    match selection_counts(&root, handle, local.draft.as_ref(), &frozen) {
                        Ok(counts) => counts,
                        Err(code) => {
                            return error_receipt_scene(
                                Status::Rejected(batch.cancel())
                                    .scene()
                                    .unwrap_or("aborted"),
                                code.as_str(),
                                step_number,
                            );
                        }
                    };
                let fraction = if active == 0 {
                    "null".into()
                } else {
                    (n as f64 / active as f64).to_string()
                };
                preview = Some(format!(
                    r#"{{"ok":true,"scene":"unchanged","changed":0,"sel":"{id}","src":"{object_name}@{}","n":{n},"active":{active},"protected":{protected},"fraction":{fraction}}}"#,
                    frozen.binding().rev
                ));
                selection = Some(frozen.clone());
                // A selection of private draft rows is valid only in this batch.
                if local.modified && local.draft.is_some() {
                    preview = None;
                } else {
                    pending.push((id, object_name.to_owned(), frozen, step_number));
                }
            } else if matches!(step.command.op, Op::Use | Op::Rebind) {
                let [A::Selection(id)] = step.args.as_slice() else {
                    let body = error_receipt("bad_args", step_number);
                    return body;
                };
                let Some(entry) = self.selections.get(id) else {
                    return error_receipt_scene(
                        Status::Rejected(batch.cancel())
                            .scene()
                            .unwrap_or("aborted"),
                        "stale_selection",
                        step_number,
                    );
                };
                let Ok(mut indexer) = SelectionIndex::at(&root, handle, entry.domain) else {
                    return error_receipt_scene(
                        Status::Rejected(batch.cancel())
                            .scene()
                            .unwrap_or("aborted"),
                        "stale_selection",
                        step_number,
                    );
                };
                if let Some(view) = entry.frozen.view() {
                    let Some(&view_rev) = self.views.get(&view.camera) else {
                        return error_receipt("stale_view", step_number);
                    };
                    let Some(occluders) = entry.frozen.occluders() else {
                        return error_receipt("stale_view", step_number);
                    };
                    let handles = occluders.iter().map(|(id, _)| *id).collect::<Vec<_>>();
                    indexer = match indexer.with_view(
                        View {
                            camera: view.camera,
                            view_rev,
                            layer: view.layer,
                            depth_policy: view.depth_policy,
                        },
                        &handles,
                    ) {
                        Ok(indexer) => indexer,
                        Err(_) => return error_receipt("stale_rev", step_number),
                    };
                }
                let rebind = step.command.op == Op::Rebind;
                if rebind
                    && let Ok(Object::Mesh(base)) = root.state().objects().get(handle)
                    && let Err(error) = local.draft.as_ref().unwrap_or(base).verify_pages()
                {
                    return error_receipt_scene(
                        Status::Rejected(batch.cancel())
                            .scene()
                            .unwrap_or("aborted"),
                        error.code(),
                        step_number,
                    );
                }
                let resolve = |index: &mut SelectionIndex<'_>| {
                    if rebind {
                        index
                            .rebind_through(&entry.frozen, &self.lineage, &lineage)
                            .map(|r| r.selection)
                    } else {
                        if entry.source_scene != root.state().rev() && entry.frozen.view().is_none()
                        {
                            return Err(SelectionError::StaleSelection);
                        }
                        index.validate(&entry.frozen)?;
                        Ok(entry.frozen.clone())
                    }
                };
                let result = match local.draft.as_ref() {
                    Some(mesh) => indexer.with_mesh_draft(mesh, resolve),
                    None => match local.splats.as_ref() {
                        Some(g) => indexer.with_gaussian_draft(g, resolve),
                        None => resolve(&mut indexer),
                    },
                };
                selection = match result {
                    Ok(frozen) => {
                        if rebind {
                            let sel = format!("s{}", self.next_selection + pending.len() as u64);
                            let retained = frozen.members().len();
                            rebindings.push(format!(r#"{{"step":{step_number},"source":"{id}","sel":"{sel}","retained":{retained},"lost":0,"added":0}}"#));
                            pending.push((sel, entry.object.clone(), frozen.clone(), step_number));
                        }
                        Some(frozen)
                    }
                    Err(error) => {
                        let code = match error {
                            SelectionError::Storage(e) => e.code(),
                            SelectionError::AmbiguousMapping if rebind => "ambiguous_mapping",
                            SelectionError::StaleView => "stale_view",
                            SelectionError::StaleRev if !rebind => "stale_rev",
                            SelectionError::StaleTopology
                            | SelectionError::StaleSelection
                            | SelectionError::StaleRev
                            | SelectionError::AmbiguousMapping => "stale_selection",
                            _ => "bad_args",
                        };
                        return error_receipt_scene(
                            Status::Rejected(batch.cancel())
                                .scene()
                                .unwrap_or("aborted"),
                            code,
                            step_number,
                        );
                    }
                };
            }
            // Dynamic and guarded selections are known only on the executed
            // path. Let the draft report whether earlier writes rolled back.
            if let Some(active) = &selection
                && (matches!(
                    step.command.op,
                    Op::Arap
                        | Op::ClipBox
                        | Op::CropWorldBox
                        | Op::SoftClip
                        | Op::Repair
                        | Op::SplitNonManifold
                        | Op::DeformRbf
                ) || (step.command.op == Op::MoveSelectionX
                    && active.binding().domain != SelectionDomain::Vertex)
                    || (step.command.op == Op::FillById && !step.lists_boundaries())
                    || (matches!(step.command.op, Op::Delete | Op::FillHoles)
                        && active.members().is_empty()))
            {
                let code = if active.members().is_empty() {
                    plan::Code::EmptySelection
                } else {
                    plan::Code::BadArgs
                };
                return error_receipt_scene(
                    Status::Rejected(batch.cancel()).scene().unwrap(),
                    code.as_str(),
                    step_number,
                );
            }
            let soft_clip_plan = if step.command.op == Op::SoftClip {
                match soft_clip_plan(&root, handle, local.splats.as_ref(), step) {
                    Ok(plan) => Some(plan),
                    Err(code) => {
                        return error_receipt_scene(
                            Status::Rejected(batch.cancel()).scene().unwrap(),
                            code,
                            step_number,
                        );
                    }
                }
            } else {
                None
            };
            let crop_rows = if step.command.op == Op::CropWorldBox {
                match crop_rows(&root, handle, local.splats.as_ref(), step) {
                    Ok(rows) => Some(rows),
                    Err(code) => {
                        return error_receipt_scene(
                            Status::Rejected(batch.cancel()).scene().unwrap(),
                            code,
                            step_number,
                        );
                    }
                }
            } else {
                None
            };
            let tint_preview = if step.command.op == Op::Tint {
                match make_tint_preview(
                    store,
                    &root,
                    handle,
                    local.splats.as_ref(),
                    step,
                    selection.as_ref(),
                ) {
                    Ok(preview) => Some(preview),
                    Err(code) => {
                        return error_receipt_scene(
                            Status::Rejected(batch.cancel()).scene().unwrap(),
                            code,
                            step_number,
                        );
                    }
                }
            } else {
                None
            };
            let mut rbf_error = None;
            let mut mesh_changes = None;
            let mut ffd_error = None;
            let mut arap_error = None;
            let result = if step.command.op == Op::Arap {
                batch.step(|editor| {
                    match arap::edit(editor, &mut arap, handle, step_number, &step.args)? {
                        Ok((count, report)) => {
                            mesh_changes = Some(count);
                            if count != 0 {
                                local.update_mesh(editor.mesh()?)?;
                            }
                            measurements.push(report);
                        }
                        Err(error) => arap_error = Some(error),
                    }
                    Ok(())
                })
            } else if step.command.op == Op::DeformFfd {
                batch.step(|editor| {
                    match deform_ffd::apply(
                        editor,
                        &root,
                        handle,
                        &step.args,
                        selection.as_ref(),
                        local,
                    ) {
                        Ok(report) => {
                            mesh_changes = Some(report.changed);
                            if report.max_stretch > 5. {
                                measurements.push(format!(
                                    r#"{{"step":{step_number},"warning":"max_stretch_ratio","max_stretch_ratio":{:?}}}"#, report.max_stretch));
                            }
                        }
                        Err(deform_ffd::Failure::Fault(fault)) => return Err(fault),
                        Err(deform_ffd::Failure::Field(error)) => {
                            ffd_error = Some(error);
                            return Err(energon_domain::Fault::AssertFailed);
                        }
                    }
                    Ok(())
                })
            } else if step.command.op == Op::ClipBox
                && let [A::Point(lo), A::Point(hi)] = step.args.as_slice()
            {
                batch.step(|editor| {
                    // Test and clip the same working surface, including scalar
                    // edits since the last topology replacement on this target.
                    let report = editor.edit_mesh(|mesh| {
                        if mesh_clip_no_overlap(mesh, *lo, *hi)? {
                            // A disjoint box is read-only. A touching box that
                            // leaves no triangles must still fail in clip_box.
                            return Ok((None, None));
                        }
                        let (replacement, report) =
                            energon_domain::mesh_clip::clip_box(mesh, *lo, *hi)?;
                        Ok((replacement, Some(report)))
                    })?;
                    if let Some(report) = report {
                        mesh_changes = Some(report.changed() as u64);
                        if report.changed() != 0 {
                            local.mesh_counts =
                                Some((report.vertices as u64, report.face_sources.len() as u64));
                            local.draft = Some(editor.mesh()?);
                        }
                        clips.push(step_number, report);
                    }
                    Ok(())
                })
            } else {
                batch.step(|editor| {
                    if step.command.op == Op::DeformRbf {
                        match deform_rbf::apply(
                            editor,
                            &root,
                            handle,
                            step_number,
                            &step.args,
                            local,
                        ) {
                            Ok((changed, report)) => {
                                mesh_changes = Some(changed);
                                measurements.push(report);
                                preview = None;
                            }
                            Err(deform_rbf::Error::Fault(error)) => return Err(error),
                            Err(error) => {
                                rbf_error = Some(error);
                                return Err(energon_domain::Fault::AssertFailed);
                            }
                        }
                    } else if let Some(plan) = &soft_clip_plan {
                        for row in plan.rows() {
                            if row.removed {
                                editor.delete_splat(row.id)?;
                            }
                        }
                        for row in plan.rows() {
                            if row.changed {
                                for (axis, value) in row.after_log_scale.into_iter().enumerate() {
                                    let axis = match axis {
                                        0 => Axis::X,
                                        1 => Axis::Y,
                                        _ => Axis::Z,
                                    };
                                    editor.write(
                                        energon_domain::Field::LogScale(axis),
                                        row.id,
                                        value,
                                    )?;
                                }
                            }
                        }
                    } else if let Some(rows) = &crop_rows {
                        for row in rows {
                            editor.delete_splat(*row)?;
                        }
                    } else if let Some(preview) = &tint_preview {
                        for edit in preview.edits() {
                            for (axis, value) in
                                [Axis::X, Axis::Y, Axis::Z].into_iter().zip(edit.sh_dc)
                            {
                                if let Some(value) = value {
                                    editor.write(
                                        energon_domain::Field::ShDc(axis),
                                        edit.row,
                                        value,
                                    )?;
                                }
                            }
                            if let Some(value) = edit.opacity_logit {
                                editor.write(
                                    energon_domain::Field::OpacityLogit,
                                    edit.row,
                                    value,
                                )?;
                            }
                        }
                    } else if matches!(step.command.op, Op::FillHoles | Op::FillById) {
                        use energon_domain::mesh_repair::{FillScope, fill_holes};
                        let scope = match (step.args.as_slice(), selection.as_ref()) {
                            _ if step.lists_boundaries() => FillScope::List,
                            ([A::Text(id)], None) => FillScope::Id(id.clone()),
                            ([], Some(s)) => match s.binding().domain {
                                SelectionDomain::Vertex => {
                                    FillScope::Vertices(s.members().iter().collect())
                                }
                                SelectionDomain::Face => {
                                    FillScope::Faces(s.members().iter().collect())
                                }
                                _ => return Err(energon_domain::Fault::InvalidPlan),
                            },
                            _ => return Err(energon_domain::Fault::InvalidPlan),
                        };
                        let report = editor.edit_mesh(|mesh| fill_holes(mesh, scope))?;
                        if report.added_faces > 0 {
                            local.update_mesh(editor.mesh()?)?;
                        }
                        mesh_changes = Some(report.added_faces as u64);
                        repairs.push_fill(step_number, report);
                    } else if step.command.op == Op::Orient {
                        use energon_domain::mesh_repair::{OrientationScope, orient_mesh};
                        let scope = match &selection {
                            None => OrientationScope::Whole,
                            Some(s) => match s.binding().domain {
                                SelectionDomain::Vertex => {
                                    OrientationScope::Vertices(s.members().iter().collect())
                                }
                                SelectionDomain::Face => {
                                    OrientationScope::Faces(s.members().iter().collect())
                                }
                                _ => return Err(energon_domain::Fault::InvalidPlan),
                            },
                        };
                        let report = editor.edit_mesh(|mesh| orient_mesh(mesh, scope))?;
                        if !report.flipped_faces.is_empty() {
                            local.draft = Some(editor.mesh()?);
                        }
                        mesh_changes = Some(report.flipped_faces.len() as u64);
                        repairs.push_orientation(step_number, report);
                    } else if step.command.op == Op::Remesh {
                        let [A::Metres(length)] = step.args.as_slice() else {
                            return Err(energon_domain::Fault::InvalidPlan);
                        };
                        let frozen = selection
                            .as_ref()
                            .ok_or(energon_domain::Fault::EmptySelection)?;
                        let report = editor.edit_mesh(|mesh| {
                            energon_domain::mesh_remesh::remesh_selection(
                                local.draft.as_ref().unwrap_or(mesh),
                                frozen,
                                *length,
                            )
                        })?;
                        local.update_mesh(editor.mesh()?)?;
                        mesh_changes = Some(report.changed() as u64);
                        local.remeshed |= report.changed() > 0;
                        remeshes.push(remesh_summary(step_number, report));
                        preview = None;
                    } else if let (Op::Simplify, [A::Count(target)]) =
                        (step.command.op, step.args.as_slice())
                    {
                        let report = editor.edit_mesh(|mesh| {
                            // Applying scalar patches again creates a fresh data ticket.
                            // Use the exact materialization that select inspected.
                            energon_domain::mesh_simplify::simplify(
                                local.draft.as_ref().unwrap_or(mesh),
                                *target as u32,
                                selection.as_ref(),
                            )
                        })?;
                        conflict = report.conflict();
                        mesh_changes = Some(report.changed() as u64);
                        simplifications.push(step_number, report);
                        if conflict {
                            return Err(energon_domain::Fault::AssertFailed);
                        }
                        local.update_mesh(editor.mesh()?)?;
                    } else if step.command.op == Op::Delete
                        && let Some(faces) = selection
                            .as_ref()
                            .filter(|s| s.binding().domain == SelectionDomain::Face)
                    {
                        editor.edit_mesh(|mesh| {
                            let mut updated = mesh.clone();
                            for row in faces.members().iter() {
                                if !updated.delete_face(row)? {
                                    return Err(energon_domain::Fault::AssertFailed);
                                }
                            }
                            Ok((Some(updated), ()))
                        })?;
                        local.update_mesh(editor.mesh()?)?;
                        mesh_changes = Some(faces.members().len() as u64);
                    } else if step.command.op == Op::SplitNonManifold {
                        let report =
                            editor.edit_mesh(energon_domain::mesh_repair::split_nonmanifold)?;
                        if report.changed_count() != 0 {
                            local.update_mesh(editor.mesh()?)?;
                        }
                        mesh_changes = Some(report.changed_count() as u64);
                        repairs.push_split_nonmanifold(step_number, report);
                    } else if step.command.op == Op::Repair {
                        let report = editor.edit_mesh(|mesh| {
                            energon_domain::mesh_repair::repair_mesh(
                                mesh,
                                energon_domain::mesh_repair::RepairOptions::default(),
                            )
                        })?;
                        if report.changed_count() != 0 {
                            local.update_mesh(editor.mesh()?)?;
                        }
                        mesh_changes = Some(report.changed_count() as u64);
                        repairs.push(step_number, report);
                    } else {
                        execute_real_step(editor, step, handle, selection.as_ref(), &root)?;
                        if matches!(step.command.op, Op::MoveX | Op::MoveSelectionX) {
                            local.draft = Some(editor.mesh()?);
                        }
                    }
                    if mesh_changes.is_none()
                        && matches!(
                            step.command.op,
                            Op::Delete | Op::CropWorldBox | Op::SoftClip | Op::Tint | Op::Opacity
                        )
                        && plan.steps()[index + 1..].iter().any(|s| {
                            matches!(
                                s.command.op,
                                Op::Select
                                    | Op::Rebind
                                    | Op::Use
                                    | Op::CropWorldBox
                                    | Op::SoftClip
                                    | Op::Tint
                                    | Op::Floaters
                            )
                        })
                    {
                        local.splats = Some(editor.gaussians()?);
                    }
                    Ok(())
                })
            };
            match result {
                Ok(next) => {
                    batch = next;
                    if let Some(error) = arap_error {
                        let scene = Status::Rejected(batch.cancel())
                            .scene()
                            .unwrap_or("aborted");
                        return arap::failure(scene, error, step_number);
                    }
                    if let Some(mesh) = local.draft.as_ref() {
                        lineage.record(mesh);
                    }
                    let count = if let Some(count) = mesh_changes {
                        count
                    } else if let Some(plan) = &soft_clip_plan {
                        let report = plan.report();
                        local.deleted += report.removed as u64;
                        (report.changed + report.removed) as u64
                    } else if let Some(rows) = &crop_rows {
                        local.deleted += rows.len() as u64;
                        rows.len() as u64
                    } else if let Some(preview) = &tint_preview {
                        clamped = Some(clamped.unwrap_or(0usize) + preview.stats().clamped_rgba[0]);
                        preview.stats().changed as u64
                    } else if let (Op::MoveX, Some((n, _))) = (step.command.op, local.mesh_counts) {
                        n
                    } else {
                        match changed_count(step, selection.as_ref(), &root, handle) {
                            Ok(n) => n,
                            Err(code) => {
                                return error_receipt_scene(
                                    Status::Rejected(batch.cancel()).scene().unwrap(),
                                    code,
                                    step_number,
                                );
                            }
                        }
                    };
                    progress.changed += count;
                    local.modified |= count != 0;
                    if step.command.op == Op::Delete && mesh_changes.is_none() {
                        local.deleted += count;
                    }
                    if crate::snapshot::consumes_selection(step) {
                        last_write.insert(handle, step_number);
                        selection = None;
                    }
                }
                Err(failure) => {
                    let step = failure.step;
                    if let Some(error) = rbf_error {
                        let scene = Status::Rejected(failure).scene().unwrap_or("aborted");
                        return error.receipt(scene, step);
                    }
                    if let Some(error) = ffd_error {
                        let scene = Status::Rejected(failure).scene().unwrap_or("aborted");
                        return weight_field::failure(scene, error, step);
                    }
                    if conflict && failure.fault == energon_domain::Fault::AssertFailed {
                        if let Some(diag) = simplifications.diagnostic(false) {
                            self.simplify_maps.insert(key.into(), diag);
                        }
                        let scene = Status::Rejected(failure).scene().unwrap_or("aborted");
                        return simplifications.attach(error_receipt_scene(
                            scene,
                            "target_conflict",
                            step,
                        ));
                    }
                    let body = Self::status_body(Some(store), Status::Rejected(failure), step);
                    return body;
                }
            }
        }
        if token.load(Ordering::Acquire) {
            let _ = store.interrupt(&self.session, key, energon_domain::Interrupt::Cancel);
            return Self::status_body(
                Some(store),
                Status::Rejected(batch.cancel()),
                plan.steps().len(),
            );
        }
        let status = batch.commit_with_cancel(progress.changed, token);
        if status.committed().is_none() && !matches!(status, Status::Unchanged(_)) {
            return Self::status_body(Some(store), status, 1);
        }
        if let Err(e) = imports.finish() {
            return import_failure(e);
        }
        admission.accepted = true;
        for (name, asset) in admission.names.iter().zip(loaded) {
            if let Some(bundle) = asset.bundle {
                self.obj_bundles.insert(name.clone(), bundle);
            }
            if let Some(document) = asset.gaussian_doc {
                self.gaussian_docs.insert(name.clone(), document);
            }
            if let Some(mesh) = asset.mesh_baseline {
                self.mesh_baselines.insert(name.clone(), mesh);
            }
        }
        self.arap = arap;
        self.lineage.publish(lineage);
        let store = &*scene;
        let published = Some(store.snapshot());
        for (id, object, mut frozen, step) in pending {
            let binding = frozen.binding();
            let mut source_scene = if status.committed().is_none() {
                store.snapshot().state().rev()
            } else {
                root.state().rev()
            };
            // Only a final draft selection may receive the published version.
            // A later write consumes its proof, even if rows happen to match.
            if let Some(after) = &published
                && status.committed().is_some()
                && last_write
                    .get(&binding.object)
                    .is_some_and(|&write| write < step)
                && let Ok(index) = SelectionIndex::at(after, binding.object, binding.domain)
                && let Ok(rebound) = index.rebind(&frozen)
            {
                source_scene = after.state().rev();
                frozen = rebound.selection;
            }
            self.selections.insert(
                id,
                SelectionState {
                    object,
                    rev: frozen.binding().rev,
                    domain: frozen.binding().domain,
                    frozen,
                    source_scene,
                },
            );
            self.next_selection += 1;
        }
        if let Some(map) = clips.mapping() {
            self.clip_maps.insert(key.into(), map);
        }
        if !remeshes.is_empty() {
            self.remesh_reports.insert(
                key.into(),
                format!(r#"{{"ok":true,"remeshes":[{}]}}"#, remeshes.join(",")),
            );
        }
        if let Some(map) = repairs.mapping() {
            self.repair_maps.insert(key.into(), map);
        }
        if let Some(diag) = simplifications.diagnostic(true) {
            self.simplify_maps.insert(key.into(), diag);
        }
        let attach = |body| {
            let mut body = simplifications.attach(repairs.attach(clips.attach(body)));
            if !measurements.is_empty() {
                body.pop();
                body.push_str(&format!(
                    r#","measurements":[{}]}}"#,
                    measurements.join(",")
                ));
            }
            if !rebindings.is_empty() {
                body.pop();
                body.push_str(&format!(r#","rebindings":[{}]}}"#, rebindings.join(",")));
            }
            body
        };
        let Some(commit) = status.committed() else {
            if let Some(preview) = preview {
                return attach(preview);
            }
            if output.is_some()
                && let Status::Unchanged(reason) = status
            {
                return attach(format!(
                    r#"{{"ok":true,"scene":"unchanged","changed":0,"why":"{reason:?}"}}"#
                ));
            }
            return attach(Self::status_body(Some(store), status, 1));
        };
        let Some(child) = output else {
            let mut body = attach(Self::status_body(Some(store), status, 1));
            if let Some(count) = clamped {
                body.insert_str(body.len() - 1, &format!(r#","clamped_red":{count}"#));
            }
            return body;
        };

        // Use the original handle-to-name
        // mapping, but ONLY the revisions issued by this B4 commit.
        let at = commit
            .revisions
            .iter()
            .map(|(handle, rev)| {
                (
                    root.state()
                        .objects()
                        .short_id(*handle)
                        .expect("committed handle")
                        .to_owned(),
                    *rev,
                )
            })
            .collect();
        admission.child = Some(Request::Output {
            key: child.key,
            scene_rev: Some(commit.rev),
            at,
            query: Output::Export {
                path: child.path,
                verify: child.verify,
                overwrite: false,
                package_version: child.package_version,
                package_revision: child.package_revision,
                max_distance_m: child.max_distance_m,
            },
        });
        attach(Self::status_body(Some(store), status, 1))
    }

    fn load_asset(
        &self,
        path: &Path,
        capture: Option<&Path>,
        kind: Kind,
        world: bool,
        bundle_profile: bool,
    ) -> Result<Loaded, LoadError> {
        let mut gaussian_doc = None;
        let mut mesh_baseline = None;
        let mut bundle = None;
        let object = match kind {
            Kind::Mesh => {
                let frame = SourceTransform::identity();
                let mesh = if bundle_profile {
                    let (mesh, sidecar) = if let Some(dir) = capture {
                        energon_domain::obj::read_obj_bundle_with_files(
                            path,
                            &frame,
                            |relative, bytes| journal::save_file(&dir.join(relative), bytes),
                        )
                    } else {
                        read_obj_bundle(path, &frame)
                    }
                    .map_err(LoadError::Bundle)?;
                    bundle = Some(sidecar);
                    mesh
                } else {
                    let bytes = fs::read(path).map_err(|_| "io_failed")?;
                    if path.extension().and_then(|ext| ext.to_str()) == Some("obj") {
                        energon_domain::read_mesh_obj_bytes(&bytes, &frame).map_err(|e| {
                            if obj_normal_error(&e) {
                                "normal_mismatch"
                            } else {
                                "bad_args"
                            }
                        })?
                    } else if path.extension().and_then(|ext| ext.to_str()) == Some("glb") {
                        energon_domain::read_mesh_glb_bytes(&bytes).map_err(LoadError::Glb)?
                    } else {
                        energon_domain::read_mesh_ply_bytes(&bytes, &frame).map_err(
                            |e| match e {
                                energon_domain::MeshPlyError::ResourceLimit => "resource_limit",
                                energon_domain::MeshPlyError::Storage(e) => e.code(),
                                energon_domain::MeshPlyError::Contract(
                                    energon_domain::ContractError::ZeroDirectionVector { .. }
                                    | energon_domain::ContractError::NonFiniteValue {
                                        field: "nx" | "ny" | "nz",
                                        ..
                                    },
                                ) => "normal_mismatch",
                                _ => "bad_args",
                            },
                        )?
                    }
                };
                validate_mesh_normals(&mesh)?;
                mesh_baseline = Some(mesh.clone());
                Object::Mesh(mesh)
            }
            Kind::Gaussian => {
                if path.extension().and_then(|ext| ext.to_str()) == Some("glb") {
                    return Err("unsupported".into());
                }
                if path.extension().and_then(|ext| ext.to_str()) == Some("spz") {
                    let gaussians = energon_domain::read_spz_path(path).map_err(|e| match e {
                        energon_domain::SpzError::Io(_) => "io_failed",
                        energon_domain::SpzError::UnsupportedVersion { .. } => "unsupported",
                        energon_domain::SpzError::ExcessiveCount { .. } => "resource_limit",
                        _ => "bad_args",
                    })?;
                    Object::Gaussians(gaussians)
                } else {
                    let mut options = GaussianPlyImportOptions::default()
                        .with_sh_policy(energon_domain::PlyShPolicy::CompleteSh0ToSh3);
                    if world {
                        options =
                            options.with_frame(energon_domain::FrameMetadata::canonical_world());
                    }
                    let document = energon_domain::read_gaussian_ply_path(path, &options).map_err(
                        |e| match e {
                            energon_domain::GaussianPlyIoError::Contract(_) => "bad_args",
                            energon_domain::GaussianPlyIoError::Io(_) => "io_failed",
                        },
                    )?;
                    let handle = Object::Gaussians(document.gaussians.clone());
                    gaussian_doc = Some(document);
                    handle
                }
            }
        };
        Ok(Loaded {
            object,
            gaussian_doc,
            mesh_baseline,
            bundle,
        })
    }

    fn load_assets(&self, plan: &plan::Plan) -> Result<Vec<Loaded>, (usize, LoadError)> {
        let mut assets = Vec::new();
        for (index, step) in plan.steps().iter().enumerate() {
            if !matches!(step.command.op, Op::Load | Op::LoadWorld) {
                break;
            }
            let [A::Text(path), A::Asset(kind), rest @ ..] = step.args.as_slice() else {
                return Err((index + 1, "bad_args".into()));
            };
            let profile = rest.first();
            let world = matches!(
                (kind, profile),
                (Kind::Gaussian, Some(A::Text(value))) if value == "world"
            );
            let bundle_profile = matches!(
                (kind, profile),
                (Kind::Mesh, Some(A::Text(value))) if value == "obj-bundle-v1"
            );
            let source = Path::new(path);
            let (file, capture) = match &self.recording {
                Some(record) => record
                    .asset(index, source, bundle_profile)
                    .map_err(|_| (index + 1, LoadError::Code("io_failed")))?,
                None => (source.to_owned(), None),
            };
            assets.push(
                self.load_asset(&file, capture.as_deref(), *kind, world, bundle_profile)
                    .map_err(|e| (index + 1, e))?,
            );
        }
        Ok(assets)
    }

    fn tx(&mut self, key: &str, redo: bool, head: &str) -> String {
        let Some(store) = &self.store else {
            return error_receipt("history_conflict", 1);
        };
        let Some(head_id) = store.snapshot().tx_id().filter(|tx| tx.to_string() == head) else {
            return error_receipt("history_conflict", 1);
        };
        let direction = if redo {
            Direction::Redo
        } else {
            Direction::Undo
        };
        let token = self.controls.register(&self.session, key);
        let _active = ActiveRequest {
            controls: Arc::clone(&self.controls),
            session: self.session.clone(),
            key: key.to_owned(),
        };
        let status =
            store.tx_request_with_cancel(&self.session, key, direction, head_id, Some(token));
        // The dispatcher owns this session exclusively, and replays return
        // the original serialized receipt before entering tx.
        let report = status
            .committed()
            .and_then(|c| c.recovery)
            .unwrap_or_else(|| store.history_stats().last);
        if status.committed().is_some() {
            self.arap.invalidate();
        }
        let mut body = Self::status_body(Some(store), status, 1);
        body.pop();
        body.push_str(&format!(
            r#","source":"{}","cold_pages":{},"verified_pages":{}}}"#,
            report.source(),
            report.attempted,
            report.verified
        ));
        body
    }

    fn publish(
        &mut self,
        key: &str,
        scene_rev: Option<u64>,
        at: BTreeMap<String, u64>,
        params: ExportParams<'_>,
    ) -> String {
        let ExportParams {
            path,
            verify,
            overwrite,
            package_version,
            package_revision,
            max_distance_m,
        } = params;
        let Some(store) = &self.store else {
            return error_receipt("stale_rev", 1);
        };
        if verify == "dual-asset-v1" {
            if overwrite {
                return error_receipt("unsupported", 1);
            }
            return self.publish_dual(
                key,
                scene_rev,
                at,
                ExportParams {
                    path,
                    verify,
                    overwrite,
                    package_version,
                    package_revision,
                    max_distance_m,
                },
            );
        }
        if at.len() != 1 {
            return error_receipt("bad_args", 1);
        }
        let Some((id, rev)) = at.into_iter().next() else {
            return error_receipt("bad_args", 1);
        };
        let root = store.snapshot();
        let Ok(handle) = root.state().objects().resolve(id.as_str()) else {
            return error_receipt("stale_rev", 1);
        };
        if scene_rev.is_some_and(|pin| root.state().rev() != pin)
            || root.state().metadata(handle).map(|m| m.rev) != Some(rev)
        {
            return error_receipt("stale_rev", 1);
        }
        let escaped_path = quote(path);
        let path = Path::new(path);
        let directory = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let Some(name) = path.file_name() else {
            return error_receipt("bad_args", 1);
        };
        let format = match (verify, root.state().objects().get(handle)) {
            ("obj-bundle-v1", Ok(Object::Mesh(_))) => {
                let Some(bundle) = self.obj_bundles.get(&id) else {
                    return error_receipt("bad_args", 1);
                };
                Format::ObjBundle(bundle)
            }
            ("mesh-v1", Ok(Object::Mesh(_)))
                if path.extension().and_then(|e| e.to_str()) == Some("obj") =>
            {
                Format::MeshObj
            }
            ("mesh-v1", Ok(Object::Mesh(_)))
                if path.extension().and_then(|e| e.to_str()) == Some("glb") =>
            {
                Format::MeshGlb
            }
            ("mesh-v1", Ok(Object::Mesh(_))) => Format::MeshPly,
            ("gs-v1", Ok(Object::Gaussians(_))) => {
                if path.extension().and_then(|e| e.to_str()) == Some("glb") {
                    return error_receipt("unsupported", 1);
                }
                let Some(document) = self.gaussian_docs.get(&id) else {
                    return error_receipt("bad_args", 1);
                };
                Format::GaussianPly(document)
            }
            ("gs-spz-v1", Ok(Object::Gaussians(_))) => Format::GaussianSpz,
            _ => return error_receipt("bad_args", 1),
        };
        let receipt = energon_domain::output::publish_with_overwrite(
            store,
            At {
                object: handle,
                rev,
            },
            format,
            directory,
            Path::new(name),
            overwrite,
        );
        let code = receipt.code();
        let file = file_state_name(receipt.file);
        let staged = readback_name(receipt.staged_readback);
        let readback = readback_name(receipt.readback);
        let accepted = receipt.file == FileState::Published
            && receipt.staged_readback == Readback::Passed
            && receipt.readback == Readback::Passed
            && code.is_none();
        let states =
            format!(r#""file":"{file}","staged_readback":"{staged}","readback":"{readback}""#);
        let path = escaped_path;
        let pin = scene_rev
            .map(|rev| format!(r#","key":{},"scene_rev":{rev}"#, quote(key)))
            .unwrap_or_default();
        if !accepted {
            let code = code.unwrap_or("io_failed");
            let (detail, recovery) = if scene_rev.is_some() {
                (
                    format!(r#"{pin},"at":{{"{id}":{rev}}},"path":{path},"verify":"{verify}""#),
                    "inspect target and receipt, retry only output with a fresh key and the same scene_rev and at",
                )
            } else {
                (String::new(), recovery(code))
            };
            return format!(
                r#"{{"ok":false,"scene":"unchanged","code":"{code}","first_error_step":1,"step":1,"changed":0,{states},"recovery":"{recovery}"{detail}}}"#
            );
        }
        format!(
            r#"{{"ok":true,"scene":"unchanged","changed":0,"at":{{"{id}": {rev}}},{states},"path":{path},"verify":"{verify}"{pin}}}"#
        )
    }

    fn publish_dual(
        &mut self,
        key: &str,
        scene_rev: Option<u64>,
        at: BTreeMap<String, u64>,
        params: ExportParams<'_>,
    ) -> String {
        let ExportParams {
            path,
            package_version,
            package_revision,
            max_distance_m,
            ..
        } = params;
        let Some(store) = &self.store else {
            return error_receipt("stale_rev", 1);
        };
        let (Some(package_version), Some(package_revision)) = (package_version, package_revision)
        else {
            return error_receipt("bad_args", 1);
        };
        if at.len() != 2 {
            return error_receipt("bad_args", 1);
        }
        let Some((mesh_name, &mesh_rev)) = at.iter().find(|(id, _)| id.starts_with('m')) else {
            return error_receipt("bad_args", 1);
        };
        let mesh_id = mesh_name.clone();
        let Some((gs_name, &gs_rev)) = at.iter().find(|(id, _)| id.starts_with('g')) else {
            return error_receipt("bad_args", 1);
        };
        let gs_id = gs_name.clone();
        let root = store.snapshot();
        let Ok(mesh) = root.state().objects().resolve(mesh_id.as_str()) else {
            return error_receipt("stale_rev", 1);
        };
        let Ok(gaussians) = root.state().objects().resolve(gs_id.as_str()) else {
            return error_receipt("stale_rev", 1);
        };
        if scene_rev.is_some_and(|pin| root.state().rev() != pin)
            || root.state().metadata(mesh).map(|metadata| metadata.rev) != Some(mesh_rev)
            || root
                .state()
                .metadata(gaussians)
                .map(|metadata| metadata.rev)
                != Some(gs_rev)
            || !matches!(root.state().objects().get(mesh), Ok(Object::Mesh(_)))
            || !matches!(
                root.state().objects().get(gaussians),
                Ok(Object::Gaussians(_))
            )
        {
            return error_receipt("stale_rev", 1);
        }
        let Some(document) = self.gaussian_docs.get(&gs_id) else {
            return error_receipt("bad_args", 1);
        };
        let distance = max_distance_m.unwrap_or(1.0);
        if !distance.is_finite() || distance < 0.0 {
            return error_receipt("bad_args", 1);
        }
        let cache_key = format!("{mesh_id}@{mesh_rev}:{gs_id}@{gs_rev}:{distance:.17e}");
        if !self.dual_bindings.contains_key(&cache_key) {
            self.dual_bind_calls = self.dual_bind_calls.saturating_add(1);
            let registration = Registration {
                mesh,
                mesh_rev,
                gs: gaussians,
                gs_rev,
                max_distance_m: distance,
            };
            let binding = match proxy::bind(&root, registration) {
                Ok(binding) => binding,
                Err(_) => return error_receipt("commit_gate_failed", 1),
            };
            self.dual_follow_calls = self.dual_follow_calls.saturating_add(1);
            let report = match proxy::follow(
                store,
                Some(&binding),
                binding.version(),
                Driver::Rigid {
                    rotation: energon_domain::Mat3::IDENTITY,
                    translation: [0.; 3],
                },
                energon_domain::Options {
                    if_rev: Some(root.state().rev()),
                    reserve_bytes: 0,
                    budget_bytes: usize::MAX,
                },
            ) {
                Ok(followed) => followed.report,
                Err(_) => return error_receipt("commit_gate_failed", 1),
            };
            self.dual_bindings.insert(cache_key.clone(), binding);
            self.dual_reports.insert(cache_key.clone(), report);
        }
        let Some(binding) = self.dual_bindings.get(&cache_key) else {
            return error_receipt("commit_gate_failed", 1);
        };
        let Some(report) = self.dual_reports.get(&cache_key) else {
            return error_receipt("commit_gate_failed", 1);
        };
        let receipt = energon_domain::output::version_bundle::publish_version_bundle(
            store,
            energon_domain::output::version_bundle::VersionBundleSpec {
                mesh: At {
                    object: mesh,
                    rev: mesh_rev,
                },
                gaussians: At {
                    object: gaussians,
                    rev: gs_rev,
                },
                document,
                binding,
                report,
                package_version,
                package_revision,
            },
            Path::new(path),
        );
        let code = receipt.code();
        let staged = bundle_readback_name(receipt.staged_readback);
        let readback = bundle_readback_name(receipt.readback);
        let history_rev = store.snapshot().state().rev();
        let current = receipt
            .current
            .as_ref()
            .map(|path| quote(&path.to_string_lossy()))
            .unwrap_or_else(|| "null".into());
        let compute_stats = format!(
            r#""dual_bind_calls":{},"dual_follow_calls":{},"history_rev":{},"mesh_revision":{},"gaussians_revision":{},"bytes_equal":{},"current":{}"#,
            self.dual_bind_calls,
            self.dual_follow_calls,
            history_rev,
            mesh_rev,
            gs_rev,
            receipt.bytes_equal,
            current,
        );
        let accepted = receipt.state == BundleState::Published
            && receipt.staged_readback == BundleReadback::Passed
            && receipt.readback == BundleReadback::Passed
            && code.is_none();
        let at_json = format!(r#"{{"{mesh_id}":{mesh_rev},"{gs_id}":{gs_rev}}}"#);
        if !accepted {
            return format!(
                r#"{{"ok":false,"scene":"unchanged","code":"{}","first_error_step":1,"step":1,"changed":0,"staged_readback":"{staged}","readback":"{readback}",{compute_stats},"recovery":"inspect target and receipt, retry only output with a fresh key and the same scene_rev and at","at":{at_json},"path":{},"verify":"dual-asset-v1","package_version":{package_version},"package_revision":{package_revision}}}"#,
                code.unwrap_or("io_failed"),
                quote(path),
            );
        }
        let pin = scene_rev
            .map(|rev| format!(r#","key":{},"scene_rev":{rev}"#, quote(key)))
            .unwrap_or_default();
        format!(
            r#"{{"ok":true,"scene":"unchanged","changed":0,"at":{at_json},"staged_readback":"{staged}","readback":"{readback}",{compute_stats},"path":{},"verify":"dual-asset-v1","package_version":{package_version},"package_revision":{package_revision}{pin}}}"#,
            quote(path),
        )
    }

    fn render(
        &self,
        key: &str,
        scene_rev: Option<u64>,
        at: BTreeMap<String, u64>,
        views: Vec<request::View>,
        mode: String,
        tile: u64,
    ) -> String {
        // Keep the single-object renderer for color views outside the X02 grid.
        if mode == "hybrid"
            || (mode == "color"
                && !views.iter().any(|v| {
                    matches!(v, request::View::Preset(s) if matches!(s.as_str(), "top" | "bottom" | "iso"))
                }))
        {
            return self.diagnostic(key, scene_rev, at, views, &mode);
        }
        if matches!(mode.as_str(), "flat" | "shaded") && at.len() == 2 {
            return self.render_mixed(key, scene_rev, at, views, tile, &mode);
        }
        if tile != 384 || at.len() != 1 || views.is_empty() || views.len() > 4 {
            return error_receipt_scene("unchanged", "bad_args", 1);
        }
        if views
            .iter()
            .any(|view| matches!(view, request::View::Camera { .. }))
        {
            return error_receipt_scene("aborted", "stale_view", 1);
        }
        if !matches!(mode.as_str(), "flat" | "shaded" | "wire" | "color") {
            return error_receipt_scene("unchanged", "bad_args", 1);
        }
        let Some(store) = &self.store else {
            return error_receipt_scene("unchanged", "stale_rev", 1);
        };
        let (id, rev) = at.into_iter().next().unwrap();
        let root = store.snapshot();
        let Ok(handle) = root.state().objects().resolve(id.as_str()) else {
            return error_receipt_scene("unchanged", "stale_rev", 1);
        };
        if scene_rev.is_some_and(|pin| root.state().rev() != pin)
            || root.state().metadata(handle).map(|metadata| metadata.rev) != Some(rev)
        {
            return error_receipt_scene("unchanged", "stale_rev", 1);
        }
        let format = match root.state().objects().get(handle) {
            Ok(Object::Mesh(_)) if mode != "color" => Format::RenderMesh {
                shaded: mode == "shaded",
            },
            Ok(Object::Gaussians(_)) if mode == "color" => {
                let Some(doc) = self.gaussian_docs.get(&id) else {
                    return error_receipt_scene("unchanged", "unsupported", 1);
                };
                Format::GaussianPly(doc)
            }
            _ => return error_receipt_scene("unchanged", "bad_args", 1),
        };
        let Some(gpu) = trusted_gpu_sibling() else {
            return error_receipt_scene("unchanged", "render_failed", 1);
        };
        let mut dir = match render_directory(key) {
            Ok(dir) => dir,
            Err(_) => return error_receipt_scene("unchanged", "render_failed", 1),
        };
        let input = dir.path.join("scene.ply");
        let png = dir.path.join("render.png");
        let receipt = energon_domain::output::publish(
            store,
            At {
                object: handle,
                rev,
            },
            format,
            &dir.path,
            Path::new("scene.ply"),
        );
        if let Some(code) = receipt.code() {
            return error_receipt_scene("unchanged", code, 1);
        }
        if receipt.file != FileState::Published
            || receipt.staged_readback != Readback::Passed
            || receipt.readback != Readback::Passed
        {
            return error_receipt_scene("unchanged", "render_failed", 1);
        }
        let names = views
            .iter()
            .map(|view| match view {
                request::View::Preset(name) => name.as_str(),
                request::View::Camera { .. } => unreachable!(),
            })
            .collect::<Vec<_>>();
        let mut child = match Command::new(gpu)
            .args([
                if mode == "color" {
                    "--render-gaussians"
                } else {
                    "--render-mesh"
                },
                input.to_string_lossy().as_ref(),
                png.to_string_lossy().as_ref(),
                &root.state().rev().to_string(),
                &mode,
                &names.join(","),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return error_receipt_scene("unchanged", "render_failed", 1),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return error_receipt_scene("unchanged", "render_failed", 1);
                }
            }
        };
        let mut body = String::new();
        if let Some(mut stdout) = child.stdout.take()
            && std::io::Read::read_to_string(&mut stdout, &mut body).is_err()
        {
            return error_receipt_scene("unchanged", "render_failed", 1);
        }
        let Ok(Value::Object(mut result)) = parse_value(body.trim()) else {
            return error_receipt_scene("unchanged", "render_failed", 1);
        };
        if !status.success()
            || result.get("ok") != Some(&Value::Bool(true))
            || result.get("render") != Some(&Value::String("ready".into()))
            || result.get("backend") != Some(&Value::String("Metal".into()))
            || result.get("mode") != Some(&Value::String(mode.clone()))
            || result.get("views")
                != Some(&Value::Array(
                    names
                        .iter()
                        .map(|name| Value::String((*name).into()))
                        .collect(),
                ))
            || result
                .get("cameras")
                .and_then(|value| value.array().ok())
                .is_none_or(|cameras| cameras.len() != names.len())
            || result.get("staged_readback") != Some(&Value::String("passed".into()))
            || result.get("readback") != Some(&Value::String("passed".into()))
        {
            let code = result
                .get("code")
                .and_then(|value| value.text().ok())
                .unwrap_or("render_failed");
            return error_receipt_scene("unchanged", code, 1);
        }
        result.insert("scene".into(), Value::String("unchanged".into()));
        result.insert("changed".into(), Value::Number("0".into()));
        result.insert(
            "at".into(),
            Value::Object(BTreeMap::from([(id, Value::Number(rev.to_string()))])),
        );
        result.insert(
            "scene_rev".into(),
            Value::Number(root.state().rev().to_string()),
        );
        if result.get("path").and_then(|v| v.text().ok()) != png.to_str() {
            return error_receipt_scene("unchanged", "render_failed", 1);
        }
        let bytes = result.get("png_bytes").and_then(|v| v.positive().ok());
        let body = value_json(&Value::Object(result));
        if dir.deliver(&png, bytes).is_err() {
            return error_receipt_scene("unchanged", "render_failed", 1);
        }
        body
    }

    fn render_mixed(
        &self,
        key: &str,
        scene_rev: Option<u64>,
        at: BTreeMap<String, u64>,
        views: Vec<request::View>,
        tile: u64,
        mode: &str,
    ) -> String {
        if tile != 384 || at.len() != 2 || views.is_empty() || views.len() > 4 {
            return error_receipt_scene("unchanged", "bad_args", 1);
        }
        if views
            .iter()
            .any(|view| matches!(view, request::View::Camera { .. }))
        {
            return error_receipt_scene("aborted", "stale_view", 1);
        }
        let Some(store) = &self.store else {
            return error_receipt_scene("unchanged", "stale_rev", 1);
        };
        let root = store.snapshot();
        let mut mesh = None;
        let mut gaussian = None;
        for (id, rev) in &at {
            let Ok(handle) = root.state().objects().resolve(id.as_str()) else {
                return error_receipt_scene("unchanged", "stale_rev", 1);
            };
            if scene_rev.is_some_and(|pin| root.state().rev() != pin)
                || root.state().metadata(handle).map(|m| m.rev) != Some(*rev)
            {
                return error_receipt_scene("unchanged", "stale_rev", 1);
            }
            match root.state().objects().get(handle) {
                Ok(Object::Mesh(_)) => mesh = Some((id.clone(), handle, *rev)),
                Ok(Object::Gaussians(_)) => gaussian = Some((id.clone(), handle, *rev)),
                _ => return error_receipt_scene("unchanged", "bad_args", 1),
            }
        }
        let Some((_mesh_id, mesh_handle, mesh_rev)) = mesh else {
            return error_receipt_scene("unchanged", "bad_args", 1);
        };
        let Some((gs_id, gs_handle, gs_rev)) = gaussian else {
            return error_receipt_scene("unchanged", "bad_args", 1);
        };
        let Some(document) = self.gaussian_docs.get(&gs_id) else {
            return error_receipt_scene("unchanged", "bad_args", 1);
        };
        let Some(gpu) = trusted_gpu_sibling() else {
            return error_receipt_scene("unchanged", "render_failed", 1);
        };
        let dir = match render_directory(key) {
            Ok(dir) => dir,
            Err(_) => return error_receipt_scene("unchanged", "render_failed", 1),
        };
        let mesh_input = dir.path.join("scene.ply");
        let gaussian_input = dir.path.join("gaussian.ply");

        let mesh_receipt = energon_domain::output::publish(
            store,
            At {
                object: mesh_handle,
                rev: mesh_rev,
            },
            Format::RenderMesh {
                shaded: mode == "shaded",
            },
            &dir.path,
            Path::new("scene.ply"),
        );
        let gs_receipt = energon_domain::output::publish(
            store,
            At {
                object: gs_handle,
                rev: gs_rev,
            },
            Format::GaussianPly(document),
            &dir.path,
            Path::new("gaussian.ply"),
        );
        for receipt in [&mesh_receipt, &gs_receipt] {
            if let Some(code) = receipt.code() {
                return error_receipt_scene("unchanged", code, 1);
            }
        }
        if mesh_receipt.file != FileState::Published
            || mesh_receipt.staged_readback != Readback::Passed
            || mesh_receipt.readback != Readback::Passed
            || gs_receipt.file != FileState::Published
            || gs_receipt.staged_readback != Readback::Passed
            || gs_receipt.readback != Readback::Passed
        {
            return error_receipt_scene("unchanged", "render_failed", 1);
        }
        let names = views
            .iter()
            .map(|view| match view {
                request::View::Preset(name) => name.as_str(),
                request::View::Camera { .. } => unreachable!(),
            })
            .collect::<Vec<_>>();
        if names != ["front", "right", "back", "left"] {
            return error_receipt_scene("unchanged", "bad_args", 1);
        }
        let mut command = Command::new(gpu);
        command.args([
            "--render-four-view",
            mesh_input.to_string_lossy().as_ref(),
            gaussian_input.to_string_lossy().as_ref(),
            &root.state().rev().to_string(),
            &names.join(","),
            "0",
            "100000",
            mode,
            &mesh_rev.to_string(),
            &gs_rev.to_string(),
        ]);
        diagnostic::finish(command, dir, mode, &names, at, root.state().rev())
    }

    fn status_body(store: Option<&SceneStore>, status: Status, fallback_step: usize) -> String {
        match status {
            Status::Committed(commit) | Status::TimedOutAfterCommit(commit) => {
                let tx = commit.tx_id.to_string();
                let revisions = commit
                    .revisions
                    .iter()
                    .filter_map(|(handle, rev)| {
                        store?
                            .snapshot()
                            .state()
                            .objects()
                            .short_id(*handle)
                            .ok()
                            .map(|id| format!("{id:?}:{rev}"))
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                format!(
                    "{{\"ok\":true,\"scene\":\"committed\",\"tx\":{:?},\"rev\":{},\"changed\":{},\"revisions\":{{{}}}}}",
                    tx, commit.rev, commit.changed, revisions
                )
            }
            Status::Unchanged(_) => r#"{"ok":true,"scene":"unchanged","changed":0}"#.into(),
            Status::Rejected(failure) => {
                let (code, step) = failure_code(&failure);
                error_receipt_scene(
                    Status::Rejected(failure).scene().unwrap_or("aborted"),
                    code,
                    step.max(fallback_step),
                )
            }
            Status::InFlight => error_receipt("cancelled", fallback_step),
        }
    }

    fn remember(&mut self, key: String, fingerprint: String, body: String) {
        if let Some(record) = &mut self.recording {
            record.keys.push(key.clone());
        }
        self.receipts.insert(key, Receipt { fingerprint, body });
    }
}

fn trusted_gpu_sibling() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let directory = executable.parent()?;
    let name = if cfg!(windows) {
        "energon-gpu.exe"
    } else {
        "energon-gpu"
    };
    let sibling = directory.join(name);
    sibling.is_file().then_some(sibling)
}

// A new request owns only the directory it created. Until delivery, even
// a PNG already published by the GPU is a private intermediate artifact.
struct RenderDirectory {
    path: PathBuf,
    delivered: bool,
}

impl RenderDirectory {
    fn deliver(&mut self, png: &Path, bytes: Option<u64>) -> io::Result<()> {
        let meta = fs::symlink_metadata(png)?;
        if !meta.is_file() || Some(meta.len()) != bytes {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let data = fs::read(png)?;
        if !data.starts_with(b"\x89PNG\r\n\x1a\n")
            || !data.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
            || data.len() as u64 != meta.len()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::remove_file(self.path.join("scene.ply"))?;
        for entry in fs::read_dir(&self.path)? {
            if entry?.path() != png {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        self.delivered = true;
        Ok(())
    }
}

impl Drop for RenderDirectory {
    fn drop(&mut self) {
        if !self.delivered {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn render_directory(key: &str) -> io::Result<RenderDirectory> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir();
    for _ in 0..32 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let safe_key = key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(32)
            .collect::<String>();
        let directory = root.join(format!(
            "energon-render-{}-{}-{}",
            std::process::id(),
            id,
            if safe_key.is_empty() {
                "request"
            } else {
                &safe_key
            }
        ));
        match fs::create_dir(&directory) {
            Ok(()) => {
                return Ok(RenderDirectory {
                    path: directory,
                    delivered: false,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn mesh_clip_no_overlap(
    mesh: &energon_domain::Mesh,
    lo: [f64; 3],
    hi: [f64; 3],
) -> Result<bool, energon_domain::StorageError> {
    let shift = mesh.source_transform().origin_shift();
    mesh.verify_pages()?;
    let mut bounds = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for vertex in mesh.vertices().iter()? {
        let position = mesh.position(vertex)?;
        for (axis, coordinate) in position.iter().enumerate() {
            let value = f64::from(*coordinate);
            bounds.0[axis] = bounds.0[axis].min(value);
            bounds.1[axis] = bounds.1[axis].max(value);
        }
    }
    Ok((0..3).any(|axis| {
        bounds.1[axis] + shift[axis] < lo[axis] || bounds.0[axis] + shift[axis] > hi[axis]
    }))
}

/// Keep the child output receipt complete so CLI and MCP expose the same
/// protocol evidence, including its pinned object revisions and path.
fn combine(parent: String, child: String) -> String {
    let Value::Object(mut edit) = parse_value(&parent).expect("scene receipt") else {
        unreachable!()
    };
    let Value::Object(output) = parse_value(&child).expect("output receipt") else {
        unreachable!()
    };
    if output.get("ok") != Some(&Value::Bool(true)) {
        edit.insert("ok".into(), Value::Bool(false));
    }
    edit.insert("output".into(), Value::Object(output));
    value_json(&Value::Object(edit))
}

fn floaters(
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
    step: &plan::Step,
    draft: Option<&energon_domain::Gaussians>,
) -> Result<(FrozenSelection, usize), &'static str> {
    use energon_domain::{FloaterCleanupConfig, FloaterError, preview_floating_cleanup_at};
    let [A::Count(start), A::Count(end), limit @ A::Ratio { .. }] = step.args.as_slice() else {
        return Err("bad_args");
    };
    let Ok(Object::Gaussians(gs)) = root.state().objects().get(handle) else {
        return Err("bad_args");
    };
    let gs = draft.unwrap_or(gs);
    if *end > gs.columns().opacity_logits.len() as u64 {
        return Err("bad_args");
    }
    let mut index =
        SelectionIndex::at(root, handle, SelectionDomain::Gaussian).map_err(|_| "bad_args")?;
    let protected = index
        .explicit(*start as u32..*end as u32)
        .map_err(selection_error_code)?;
    let preview = preview_floating_cleanup_at(
        &mut index,
        gs,
        Some(&protected),
        root.state().rev(),
        FloaterCleanupConfig::default(),
    )
    .map_err(|e| match e {
        FloaterError::Storage(e) => e.code(),
        FloaterError::Selection(e) => selection_error_code(e),
        FloaterError::DeleteLimitExceeded { .. } => "assert_failed",
        _ => "bad_args",
    })?;
    // F4 enforces the absolute 5% cap. Apply any tighter user limit
    // exactly, without rounding that decimal through f64.
    if !satisfies(
        root,
        handle,
        "fraction",
        Some(preview.selection()),
        &Progress::default(),
        (Comparison::Le, limit),
    )
    .map_err(|e| e.as_str())?
    {
        return Err("assert_failed");
    }
    Ok((
        preview.selection().clone(),
        preview.statistics().protected_rows,
    ))
}

fn make_selection(
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
    step: &plan::Step,
    draft: Option<&energon_domain::Mesh>,
    splats: Option<&energon_domain::Gaussians>,
) -> Result<FrozenSelection, &'static str> {
    let [A::Domain(domain), argument] = step.args.as_slice() else {
        return Err("bad_args");
    };
    let domain = match domain {
        registry::Domain::Vertex => SelectionDomain::Vertex,
        registry::Domain::Face => SelectionDomain::Face,
        registry::Domain::Splat => SelectionDomain::Gaussian,
        registry::Domain::Edge => return Err("unsupported"),
    };
    let mut index = SelectionIndex::at(root, handle, domain).map_err(selection_error_code)?;
    if let Ok(Object::Mesh(base)) = root.state().objects().get(handle) {
        draft.unwrap_or(base).verify_pages().map_err(|e| e.code())?;
    }
    if let A::Rows(ids) = argument {
        return match draft {
            Some(mesh) => index.with_mesh_draft(mesh, |idx| idx.explicit(ids.iter().copied())),
            None => match splats {
                Some(g) => index.with_gaussian_draft(g, |idx| idx.explicit(ids.iter().copied())),
                None => index.explicit(ids.iter().copied()),
            },
        }
        .map_err(selection_error_code);
    }
    let A::Predicate { field, cmp, value } = argument else {
        return Err("bad_args");
    };
    let attribute = match (field.as_str(), domain) {
        ("row", SelectionDomain::Face) => Attribute::Row,
        ("opacity", SelectionDomain::Gaussian) => Attribute::Opacity,
        ("x", SelectionDomain::Vertex | SelectionDomain::Component | SelectionDomain::Face) => {
            Attribute::Position(Axis::X)
        }
        ("y", SelectionDomain::Vertex | SelectionDomain::Component | SelectionDomain::Face) => {
            Attribute::Position(Axis::Y)
        }
        ("z", SelectionDomain::Vertex | SelectionDomain::Component | SelectionDomain::Face) => {
            Attribute::Position(Axis::Z)
        }
        _ => return Err("unsupported"),
    };
    let cmp = match cmp {
        Comparison::Eq => SelectionComparison::Eq,
        Comparison::Ne => SelectionComparison::Ne,
        Comparison::Lt => SelectionComparison::Lt,
        Comparison::Le => SelectionComparison::Le,
        Comparison::Gt => SelectionComparison::Gt,
        Comparison::Ge => SelectionComparison::Ge,
    };
    let predicate = Predicate::Compare(attribute, cmp, *value);
    match draft {
        Some(mesh) => index.preview_mesh_draft(mesh, &predicate),
        None => match splats {
            Some(g) => index.with_gaussian_draft(g, |idx| idx.preview(&predicate)),
            None => index.preview(&predicate),
        },
    }
    .map_err(selection_error_code)
}

// Only changed spans the batch. Switching targets clears the active
// selection, but returning to a handle must recover its own draft.
#[derive(Default)]
struct Progress {
    changed: u64,
    objects: HashMap<ObjectHandle, ObjectProgress>,
}

#[derive(Default)]
struct ObjectProgress {
    splats: Option<energon_domain::Gaussians>,
    draft: Option<energon_domain::Mesh>,
    guarded: bool,
    remeshed: bool,
    modified: bool,
    deleted: u64,
    mesh_counts: Option<(u64, u64)>,
}

impl ObjectProgress {
    // Cache the same materialization for counts, selection and later edits.
    fn update_mesh(
        &mut self,
        draft: energon_domain::Mesh,
    ) -> Result<(), energon_domain::StorageError> {
        self.mesh_counts = Some((
            draft.vertices().count()? as u64,
            draft.faces().count()? as u64,
        ));
        self.draft = Some(draft);
        Ok(())
    }
}

fn remesh_summary(step: usize, r: energon_domain::mesh_remesh::Report) -> String {
    let status = if r.editable == 0 {
        "no_editable_edges"
    } else if r.in_range == r.editable {
        "in_range"
    } else if r.stationary {
        "constrained"
    } else {
        "round_limit"
    };
    format!(
        r#"{{"step":{step},"status":"{status}","rounds":{},"splits":{},"collapses":{},"flips":{},"moves":{},"in_range":{},"editable":{},"blocked_features":{},"selected_faces":{}}}"#,
        r.rounds,
        r.splits,
        r.collapses,
        r.flips,
        r.moves,
        r.in_range,
        r.editable,
        r.blocked_features,
        r.selected_faces
    )
}

fn execute_real_step(
    editor: &mut Editor<'_, '_, energon_domain::Mesh, energon_domain::Gaussians>,
    step: &plan::Step,
    handle: energon_domain::selection::ObjectHandle,
    selection: Option<&FrozenSelection>,
    root: &SceneRoot,
) -> Result<(), energon_domain::Fault> {
    match step.command.op {
        Op::On
        | Op::Load
        | Op::LoadWorld
        | Op::Floaters
        | Op::Select
        | Op::Use
        | Op::Rebind
        | Op::Measure
        | Op::WeightField
        | Op::DeformRbf
        | Op::Assert
        | Op::When => Ok(()),
        Op::Rename => {
            let [A::Text(name)] = step.args.as_slice() else {
                return Err(energon_domain::Fault::InvalidPlan);
            };
            editor.rename(name);
            Ok(())
        }
        Op::MoveX => {
            let [A::Metres(distance)] = step.args.as_slice() else {
                return Err(energon_domain::Fault::InvalidPlan);
            };
            let mesh = editor.mesh()?;
            for row in mesh.vertices().iter()? {
                let value = editor.read(energon_domain::Field::Position(Axis::X), row)?;
                editor.write(
                    energon_domain::Field::Position(Axis::X),
                    row,
                    value + *distance as f32,
                )?;
            }
            Ok(())
        }
        Op::MoveSelectionX => {
            let [A::Scope(_), A::Metres(distance)] = step.args.as_slice() else {
                return Err(energon_domain::Fault::InvalidPlan);
            };
            let Some(selection) = selection else {
                return Err(energon_domain::Fault::InvalidPlan);
            };
            if selection.binding().domain != SelectionDomain::Vertex {
                return Err(energon_domain::Fault::InvalidPlan);
            }
            for row in selection.members().iter() {
                let value = editor.read(energon_domain::Field::Position(Axis::X), row)?;
                editor.write(
                    energon_domain::Field::Position(Axis::X),
                    row,
                    value + *distance as f32,
                )?;
            }
            Ok(())
        }
        Op::Delete => {
            let Some(selection) = selection else {
                return Err(energon_domain::Fault::InvalidPlan);
            };
            for row in selection.members().iter() {
                if !editor.active(row)? || !editor.delete_splat(row)? {
                    return Err(energon_domain::Fault::AssertFailed);
                }
            }
            Ok(())
        }
        Op::Opacity => {
            let [
                scope,
                A::Ratio {
                    numerator,
                    denominator,
                },
            ] = step.args.as_slice()
            else {
                return Err(energon_domain::Fault::InvalidPlan);
            };
            let value = *numerator as f64 / *denominator as f64;
            let logit = (value / (1.0 - value).max(f64::MIN_POSITIVE)).ln() as f32;
            let rows: Vec<u32> = if matches!(scope, A::Scope(registry::Scope::Selection)) {
                selection
                    .map(|s| s.members().iter().collect())
                    .unwrap_or_default()
            } else {
                match root
                    .state()
                    .objects()
                    .get(handle)
                    .map_err(energon_domain::Fault::Storage)?
                {
                    Object::Gaussians(g) => g.active().iter()?.collect(),
                    Object::Mesh(_) => return Err(energon_domain::Fault::InvalidField),
                }
            };
            for row in rows {
                editor.write(energon_domain::Field::OpacityLogit, row, logit)?;
            }
            Ok(())
        }
        Op::Arap
        | Op::Deform
        | Op::DeformFfd
        | Op::ClipBox
        | Op::Remesh
        | Op::Repair
        | Op::Orient
        | Op::SplitNonManifold
        | Op::FillHoles
        | Op::FillById
        | Op::CropWorldBox
        | Op::SoftClip
        | Op::Simplify
        | Op::Tint
        | Op::PublishFile => Err(energon_domain::Fault::InvalidField),
    }
}

fn soft_clip_plan(
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
    draft: Option<&energon_domain::Gaussians>,
    step: &plan::Step,
) -> Result<energon_domain::SoftClipPlan, &'static str> {
    let [
        A::Point(min),
        A::Point(max),
        A::Scalar(sigma),
        A::Scalar(tolerance),
    ] = step.args.as_slice()
    else {
        return Err("bad_args");
    };
    let Object::Gaussians(source) = root.state().objects().get(handle).map_err(|_| "bad_args")?
    else {
        return Err("bad_args");
    };
    let source = draft.unwrap_or(source);
    energon_domain::SoftClipPlan::preview(
        source,
        energon_domain::SoftClipParams {
            min: *min,
            max: *max,
            sigma: *sigma,
            tolerance: *tolerance,
        },
    )
    .map_err(soft_clip_error_code)
}

fn crop_rows(
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
    draft: Option<&energon_domain::Gaussians>,
    step: &plan::Step,
) -> Result<Vec<u32>, &'static str> {
    let [A::Point(min), A::Point(max)] = step.args.as_slice() else {
        return Err("bad_args");
    };
    let Object::Gaussians(source) = root.state().objects().get(handle).map_err(|_| "bad_args")?
    else {
        return Err("bad_args");
    };
    let source = draft.unwrap_or(source);
    let mut cropped = source.clone();
    cropped
        .crop_world_box(*min, *max)
        .map_err(selection_error_code)?;
    let mut removed = Vec::new();
    for row in source.active().iter().map_err(|e| e.code())? {
        if !cropped.active().is_active(row).map_err(|e| e.code())? {
            removed.push(row);
        }
    }
    Ok(removed)
}

fn make_tint_preview(
    store: &SceneStore,
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
    draft: Option<&energon_domain::Gaussians>,
    step: &plan::Step,
    selected: Option<&FrozenSelection>,
) -> Result<LocalTintPreview, &'static str> {
    let [
        A::Metres(lo),
        A::Metres(hi),
        A::Scalar(red_gain),
        A::Scalar(alpha_gain),
    ] = step.args.as_slice()
    else {
        return Err("bad_args");
    };
    let Object::Gaussians(source) = root.state().objects().get(handle).map_err(|_| "bad_args")?
    else {
        return Err("bad_args");
    };
    let source = draft.unwrap_or(source);
    // Front half-space, bounded by a half-open world-height interval.
    // An explicit selection can only narrow the band.
    let candidates: Box<dyn Iterator<Item = u32> + '_> = match selected {
        Some(sel) => Box::new(sel.members().iter()),
        None => Box::new(source.active().iter().map_err(|e| e.code())?),
    };
    let mut rows = Vec::new();
    for row in candidates {
        let (p, shift) = source.world_parts(row).map_err(|e| e.code())?;
        let y = p[1] + shift[1];
        if *lo <= y && y < *hi && p[2] + shift[2] > 0. {
            rows.push(row);
        }
    }
    let selection = SelectionIndex::at(root, handle, SelectionDomain::Gaussian)
        .map_err(|_| "bad_args")?
        .explicit(rows)
        .map_err(selection_error_code)?;
    preview_local_tint(
        store,
        handle,
        &selection,
        LocalTintConfig {
            linear_rgb_gain: [*red_gain, 1.0, 1.0],
            alpha_gain: *alpha_gain,
        },
    )
    .map_err(|error| match error {
        energon_domain::LocalTintError::InvalidGain
        | energon_domain::LocalTintError::InvalidAlpha { .. }
        | energon_domain::LocalTintError::InvalidValue { .. } => "bad_args",
        energon_domain::LocalTintError::Selection(
            energon_domain::selection::SelectionError::Storage(e),
        ) => e.code(),
        energon_domain::LocalTintError::Selection(_) => "stale_selection",
        energon_domain::LocalTintError::Transaction(_) => "assert_failed",
    })
}

fn soft_clip_error_code(error: energon_domain::SoftClipError) -> &'static str {
    match error {
        energon_domain::SoftClipError::EmptyInput => "empty_selection",
        energon_domain::SoftClipError::InvalidGaussian { .. } => "assert_failed",
        energon_domain::SoftClipError::Storage(e) => e.code(),
        energon_domain::SoftClipError::StalePlan | energon_domain::SoftClipError::StaleHistory => {
            "stale_rev"
        }
        energon_domain::SoftClipError::InvalidBox
        | energon_domain::SoftClipError::InvalidSigma
        | energon_domain::SoftClipError::InvalidTolerance
        | energon_domain::SoftClipError::MissingWorldFrame => "bad_args",
    }
}

type SceneRoot = energon_domain::Root<energon_domain::Mesh, energon_domain::Gaussians>;

fn satisfies(
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
    name: &str,
    selection: Option<&FrozenSelection>,
    progress: &Progress,
    (cmp, limit): (Comparison, &A),
) -> Check<bool> {
    use plan::Code::{BadArgs, Unsupported};
    let object = root.state().objects().get(handle).map_err(|_| BadArgs)?;
    let count = root
        .state()
        .active_count(handle)
        .map_err(plan::Code::Storage)?
        .ok_or(BadArgs)? as u64;
    let expected = match *limit {
        A::Count(n) => Reading::Count(n),
        A::Ratio {
            numerator,
            denominator,
        } => Reading::Ratio {
            numerator,
            denominator,
        },
        A::Metres(v) => Reading::Metres(v),
        _ => return Err(BadArgs),
    };
    let empty = ObjectProgress::default();
    let local = progress.objects.get(&handle).unwrap_or(&empty);
    let actual = match (name, object) {
        ("vertices", Object::Mesh(_)) => Reading::Count(local.mesh_counts.map_or(count, |v| v.0)),
        ("splats", Object::Gaussians(_)) => Reading::Count(count - local.deleted),
        ("faces", Object::Mesh(mesh)) => Reading::Count(match local.mesh_counts {
            Some(v) => v.1,
            None => mesh.faces().count().map_err(plan::Code::Storage)? as u64,
        }),
        ("volume_loss", Object::Mesh(mesh)) => {
            // V0 must be a valid solid even if the draft has since changed.
            // The signed integral alone cannot establish that condition.
            use energon_domain::mesh_diagnostics::{Metric, diagnose};
            return Err(
                match diagnose(mesh)
                    .map_err(|e| match e {
                        energon_domain::ContractError::Storage(e) => plan::Code::Storage(e),
                        _ => BadArgs,
                    })?
                    .volume_m3
                {
                    Metric::Undefined(_) | Metric::Indeterminate(_) => plan::Code::UndefinedMetric,
                    Metric::Unchecked | Metric::Measured(_) => Unsupported,
                },
            );
        }
        ("changed", _) => Reading::Count(progress.changed),
        ("deleted_fraction", Object::Gaussians(_)) => Reading::Ratio {
            numerator: local.deleted,
            denominator: count,
        },
        ("fraction", _) => {
            let (n, active) = selection_counts(
                root,
                handle,
                local.draft.as_ref(),
                selection.ok_or(BadArgs)?,
            )?;
            Reading::Ratio {
                numerator: n as u64,
                denominator: (active as u64).checked_sub(local.deleted).ok_or(BadArgs)?,
            }
        }
        _ => return Err(Unsupported),
    };
    Evidence::Exact(actual).satisfies(cmp, expected)
}

fn selection_counts(
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
    draft: Option<&energon_domain::Mesh>,
    selection: &FrozenSelection,
) -> Check<(usize, usize)> {
    use plan::Code::{BadArgs, StaleSelection, Storage};
    if selection.binding().object != handle {
        return Err(StaleSelection);
    }
    match root.state().objects().get(handle).map_err(Storage)? {
        Object::Mesh(mesh) => selection
            .mesh_counts(draft.unwrap_or(mesh))
            .map_err(|e| match e {
                SelectionError::Storage(e) => Storage(e),
                SelectionError::StaleSelection => StaleSelection,
                _ => BadArgs,
            }),
        Object::Gaussians(_) => Ok((
            selection.members().len(),
            root.state()
                .active_count(handle)
                .map_err(Storage)?
                .ok_or(BadArgs)?,
        )),
    }
}

fn live_count(
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
) -> Result<usize, &'static str> {
    root.state()
        .active_count(handle)
        .map_err(|e| e.code())?
        .ok_or("stale_rev")
}

fn selection_error_code(error: energon_domain::selection::SelectionError) -> &'static str {
    match error {
        energon_domain::selection::SelectionError::Storage(e) => e.code(),
        _ => "bad_args",
    }
}

fn changed_count(
    step: &plan::Step,
    selection: Option<&FrozenSelection>,
    root: &SceneRoot,
    handle: energon_domain::selection::ObjectHandle,
) -> Result<u64, &'static str> {
    Ok(match step.command.op {
        Op::MoveSelectionX | Op::Delete => selection.map_or(0, |s| s.members().len() as u64),
        Op::MoveX => live_count(root, handle)? as u64,
        Op::Opacity => {
            if matches!(
                step.args.first(),
                Some(A::Scope(registry::Scope::Selection))
            ) {
                selection.map_or(0, |s| s.members().len() as u64)
            } else {
                live_count(root, handle)? as u64
            }
        }
        Op::Rename => 1,
        _ => 0,
    })
}

fn failure_code(failure: &energon_domain::Failure) -> (&'static str, usize) {
    let code = match failure.fault {
        energon_domain::Fault::Storage(e) => e.code(),
        energon_domain::Fault::History(error) => error.protocol_code(),
        energon_domain::Fault::KeyConflict => "key_conflict",
        energon_domain::Fault::SessionExpired => "session_expired",
        energon_domain::Fault::NonAtomic => "non_atomic",
        energon_domain::Fault::StaleRev => "stale_rev",
        energon_domain::Fault::ResourceLimit => "resource_limit",
        energon_domain::Fault::Cancelled => "cancelled",
        energon_domain::Fault::EmptySelection => "empty_selection",
        energon_domain::Fault::AssertFailed => "assert_failed",
        _ => "bad_args",
    };
    (code, failure.step)
}

pub fn run_cli(name: &str) -> ExitCode {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some("--version"), None) => {
            println!("{name} {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        (Some("--self-check"), None) => {
            println!("rev=0 mesh_vertices=0 gaussians=0");
            ExitCode::SUCCESS
        }
        (Some(command), rest) if matches!(command, "inspect" | "eval" | "tx" | "output") => {
            let input = rest.unwrap_or_else(|| "{}".into());
            let mut d = Hub::default();
            println!("{}", d.dispatch("u1", command, &input));
            d.close()
        }
        (None, None) => cli_jsonl(),
        _ => {
            let _ = writeln!(
                io::stderr(),
                "Usage: {name} --version | --self-check | [inspect|eval|tx|output] JSON"
            );
            ExitCode::FAILURE
        }
    }
}
fn cli_jsonl() -> ExitCode {
    serve(cli_line, false, None)
}

pub fn run_mcp(path: Option<&Path>) -> ExitCode {
    serve(mcp_line, true, path)
}

// A client must be able to read a preview and send its handle back
// over the same live connection, before EOF.
fn serve(reply: fn(&mut Hub, &str) -> String, mcp: bool, path: Option<&Path>) -> ExitCode {
    let controls = Arc::new(ControlRegistry::default());
    let mut hub = Hub::with_controls(Arc::clone(&controls));
    if let Some(path) = path {
        match journal::Journal::open(path, &mut hub) {
            Ok(journal) => hub.journal = Some(journal),
            Err(e) => {
                eprintln!("cannot open session directory: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    let (sender, receiver) = mpsc::channel();
    let reader_controls = Arc::clone(&controls);
    let stdin = io::stdin();
    thread::spawn(move || {
        for line in stdin.lock().lines() {
            let Ok(line) = line else {
                break;
            };
            if handle_control_line(&reader_controls, &line, mcp) {
                continue;
            }
            let ticket = if mcp {
                queued_mcp_request_id(&line).map(|id| reader_controls.enqueue_request(&id))
            } else {
                None
            };
            if sender.send(QueuedLine { line, ticket }).is_err() {
                break;
            }
        }
    });
    let mut out = io::stdout().lock();
    while let Ok(queued) = receiver.recv() {
        let QueuedLine { line, ticket } = queued;
        if line.trim().is_empty() {
            continue;
        }
        let active_request = ticket
            .as_ref()
            .map(|entry| controls.enter_request(Arc::clone(&entry.token)));
        let response = reply(&mut hub, &line);
        drop(active_request);
        drop(ticket);
        if hub.failed {
            // Do not acknowledge an unsealed mutation or accept a later one.
            let _ = hub.close();
            return ExitCode::FAILURE;
        }
        if !response.is_empty()
            && writeln!(out, "{response}")
                .and_then(|_| out.flush())
                .is_err()
        {
            return ExitCode::FAILURE;
        }
    }
    hub.close()
}

fn queued_mcp_request_id(line: &str) -> Option<String> {
    let value = Reader(line).envelope().ok()?;
    let object = value.object().ok()?;
    let id = object.get("id")?;
    if !matches!(id, Value::Number(_) | Value::String(_)) {
        return None;
    }
    if object.get("method").and_then(|value| value.text().ok()) != Some("tools/call") {
        return None;
    }
    let params = object.get("params").and_then(|value| value.object().ok())?;
    match (params.get("session"), params.get("sessionId")) {
        (None, None) => (),
        (Some(a), Some(b)) if a != b => return None,
        (Some(value), _) | (_, Some(value)) => {
            value.text().ok()?;
        }
    }
    let name = params.get("name").and_then(|value| value.text().ok())?;
    if !registry::TOOLS.contains(&name) {
        return None;
    }
    if let Some(arguments) = params.get("arguments")
        && arguments.object().is_err()
    {
        return None;
    }
    Some(value_json(id))
}

/// Transport controls are deliberately outside the four-tool registry. CLI
/// uses a session/key envelope, while MCP follows JSON-RPC 2.0
/// notifications/cancelled (without a top-level id) and uses queued/active
/// requestId lifecycle entries registered by the reader. Neither route exposes
/// a new tool or a production fault-injection operation.
fn handle_control_line(controls: &Arc<ControlRegistry>, line: &str, mcp: bool) -> bool {
    let Ok(value) = parse_value(line) else {
        return false;
    };
    let Ok(object) = value.object() else {
        return false;
    };
    if mcp {
        if object.get("jsonrpc").and_then(|value| value.text().ok()) != Some("2.0")
            || object.contains_key("id")
            || object.get("method").and_then(|value| value.text().ok())
                != Some("notifications/cancelled")
        {
            return false;
        }
        let Some(params) = object.get("params").and_then(|value| value.object().ok()) else {
            return true;
        };
        let Some(request_id) = params.get("requestId").map(value_json) else {
            return true;
        };
        let timeout = params
            .get("reason")
            .and_then(|value| value.object().ok())
            .and_then(|reason| reason.get("code"))
            .and_then(|value| value.text().ok())
            == Some("timeout");
        if timeout {
            let millis = params
                .get("reason")
                .and_then(|value| value.object().ok())
                .and_then(|reason| reason.get("ms"))
                .and_then(|value| value.number().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            controls.timeout_request(&request_id, millis);
        } else {
            controls.cancel_request(&request_id);
        }
        return true;
    }
    let Some(session) = object.get("session").and_then(|value| value.text().ok()) else {
        return false;
    };
    let Some(control) = object.get("control").and_then(|value| value.object().ok()) else {
        return false;
    };
    let Some(key) = control.get("key").and_then(|value| value.text().ok()) else {
        return true;
    };
    match control.get("action").and_then(|value| value.text().ok()) {
        Some("cancel") => controls.cancel(session, key),
        Some("timeout") => {
            let millis = control
                .get("ms")
                .and_then(|value| value.number().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            controls.timeout_after(session.to_owned(), key.to_owned(), millis);
        }
        _ => (),
    }
    true
}

fn cli_line(d: &mut Hub, line: &str) -> String {
    let Ok(v) = Reader(line).envelope() else {
        return error_receipt("bad_args", 1);
    };
    let Ok(obj) = v.object() else {
        return error_receipt("bad_args", 1);
    };
    let session = obj
        .get("session")
        .and_then(|v| v.text().ok())
        .unwrap_or("u1");
    let tool = obj.get("tool").and_then(|v| v.text().ok()).unwrap_or("");
    let args = obj
        .get("args")
        .map(value_json)
        .unwrap_or_else(|| value_json(&v));
    d.dispatch(session, tool, &args)
}
fn mcp_line(d: &mut Hub, line: &str) -> String {
    let Ok(v) = Reader(line).envelope() else {
        return rpc_error("null", -32700, "Parse error");
    };
    let Ok(o) = v.object() else {
        return rpc_error("null", -32600, "Invalid Request");
    };
    let id = o.get("id").map(value_json).unwrap_or_else(|| "null".into());
    let method = o.get("method").and_then(|v| v.text().ok()).unwrap_or("");
    let params = o.get("params").and_then(|v| v.object().ok());
    match method {
        "initialize" => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"energon-mcp\",\"version\":{:?}}}}}}}",
            id,
            env!("CARGO_PKG_VERSION")
        ),
        "notifications/initialized" => String::new(),
        "tools/list" => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{}}}",
            id, TOOLS_JSON
        ),
        "tools/call" => {
            let Some(p) = params else {
                return rpc_error(&id, -32602, "Invalid params");
            };
            let session = match (p.get("session"), p.get("sessionId")) {
                (None, None) => "mcp",
                (Some(a), Some(b)) if a != b => {
                    return rpc_error(&id, -32602, "Conflicting session names");
                }
                (Some(value), _) | (_, Some(value)) => match value.text() {
                    Ok(name) => name,
                    Err(_) => return rpc_error(&id, -32602, "Invalid session name"),
                },
            };
            let Some(name) = p.get("name").and_then(|v| v.text().ok()) else {
                return rpc_error(&id, -32602, "Invalid params");
            };
            if !registry::TOOLS.contains(&name) {
                return rpc_error(&id, -32602, "Unknown tool");
            }
            let args = p
                .get("arguments")
                .map(value_json)
                .unwrap_or_else(|| "{}".into());
            let body = d.dispatch(session, name, &args);
            let is_error = matches!(parse_value(&body), Ok(Value::Object(ref o)) if o.get("ok") == Some(&Value::Bool(false)));
            let content = if is_error {
                mcp_receipt_summary(&body)
            } else {
                mcp_success_content(&body)
            };
            let error_flag = if is_error { "\"isError\":true," } else { "" };
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{{}\"structuredContent\":{},\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}}}",
                id,
                error_flag,
                body,
                quote(&content)
            )
        }
        _ => rpc_error(&id, -32601, "Method not found"),
    }
}
fn mcp_success_content(body: &str) -> String {
    let Ok(Value::Object(source)) = parse_value(body) else {
        return "ok".into();
    };
    match source.get("scene").and_then(|value| value.text().ok()) {
        Some(scene) => format!("ok:{scene}"),
        None => "ok".into(),
    }
}
fn mcp_receipt_summary(body: &str) -> String {
    let Ok(Value::Object(source)) = parse_value(body) else {
        return body.to_owned();
    };
    let is_error = source.get("ok") == Some(&Value::Bool(false));
    let keys: &[&str] = if is_error {
        &[
            "ok",
            "topic",
            "scene",
            "code",
            "first_error_step",
            "step",
            "changed",
            "file",
            "staged_readback",
            "readback",
            "reason",
            "detail",
            "recovery",
        ]
    } else {
        &[
            "ok",
            "topic",
            "scene",
            "changed",
            "render",
            "tx",
            "rev",
            "revisions",
            "file",
            "staged_readback",
            "readback",
            "path",
            "verify",
        ]
    };
    let mut fields = vec![r#""summary":true"#.to_owned()];
    for &key in keys {
        if let Some(value) = source.get(key) {
            let value = if key == "path" {
                match value {
                    Value::String(path) => path
                        .rsplit(['/', '\\'])
                        .next()
                        .map(quote)
                        .unwrap_or_else(|| value_json(value)),
                    _ => value_json(value),
                }
            } else {
                value_json(value)
            };
            fields.push(format!("{}:{}", quote(key), value));
        }
    }
    format!("{{{}}}", fields.join(","))
}
fn rpc_error(id: &str, code: i64, message: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{},\"message\":{:?}}}}}",
        id, code, message
    )
}
fn parse_value(input: &str) -> Check<Value> {
    let mut r = Reader(input);
    let value = r.value(0)?;
    r.end()?;
    Ok(value)
}
fn quote(s: &str) -> String {
    use std::fmt::Write;
    let mut result = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\0'..='\x1f' => write!(result, "\\u{:04x}", c as u32).unwrap(),
            _ => result.push(c),
        }
    }
    result.push('"');
    result
}
fn value_json(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut s = String::from("{");
            for (i, (k, v)) in o.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&format!("{}:{}", quote(k), value_json(v)));
            }
            s.push('}');
            s
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(value_json).collect::<Vec<_>>().join(",")
        ),
        Value::String(s) => quote(s),
        Value::Number(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
    }
}
fn json_obj(fields: &[(&str, &str)]) -> String {
    let mut s = String::from("{");
    for (i, (k, v)) in fields.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("{:?}:{}", k, v));
    }
    s.push('}');
    s
}
fn error_receipt(code: &str, step: usize) -> String {
    error_receipt_scene("aborted", code, step)
}
fn error_receipt_scene(scene: &str, code: &str, step: usize) -> String {
    let reason = receipt_reason(code)
        .map(|reason| format!(",\"reason\":{:?}", reason))
        .unwrap_or_default();
    format!(
        "{{\"ok\":false,\"scene\":{:?},\"code\":{:?},\"first_error_step\":{},\"step\":{},\"changed\":0{},\"recovery\":{:?}}}",
        scene,
        code,
        step,
        step,
        reason,
        recovery(code)
    )
}

fn receipt_reason(code: &str) -> Option<&'static str> {
    match code {
        "bad_args" => Some("invalid arguments or unsupported parameter shape"),
        "assert_failed" => Some("an assertion over the requested result or selection failed"),
        "cold_io" => Some("the required cold page could not be read"),
        "cold_corrupt" => Some("the required cold page failed integrity validation"),
        "constraint_conflict" | "fold" | "foldover" => {
            Some("deformation determinant or face orientation did not satisfy the gate")
        }
        "commit_gate_failed" => Some("the dual-asset commit gate did not pass all checks"),
        "empty_selection" => Some("the selected target contains no members"),
        "stale_rev" => Some("the pinned scene revision no longer matches the current scene"),
        "already_exists" => Some("the target output path already exists and overwrite is false"),
        "normal_mismatch" => {
            Some("mesh vertex or corner normals are invalid or inconsistent with face geometry")
        }
        _ => None,
    }
}

fn topic_is_static(topic: &str) -> bool {
    !matches!(
        topic,
        "core" | "history" | "receipt" | "mesh.health" | "mesh.wall" | "mesh.distance"
    )
}
fn error_key_conflict() -> String {
    error_receipt("key_conflict", 1)
}
fn recovery(code: &str) -> &'static str {
    match code {
        "stale_rev" | "stale_view" | "stale_selection" => {
            "inspect current state and retry with a new key"
        }
        "indeterminate" => {
            "inspect evidence and obtain a reliable bound before retrying with a new key"
        }
        "undefined_metric" => {
            "inspect coverage and repair invalid geometry before retrying with a new key"
        }
        "target_conflict" => {
            "inspect mesh.simplify with the eval key and choose a reachable target"
        }
        "constraint_conflict" => {
            "resolve duplicate targets, separate control and fixed rows and move controls off seam locks"
        }
        "ill_conditioned" => "separate controls or reduce the radius and retry with a new key",
        "foldover" => "reduce displacement and check the sampled geometry before retrying",
        "missing_binding" => "use a mesh for geodesic distance or choose euclidean",
        "assert_failed" => "inspect witness and revise the assertion",
        "key_conflict" => "inspect the original receipt and choose a new key",
        "resource_limit" => "reduce the plan or available budget",
        "cold_quota" => {
            "inspect history and free session quota explicitly before retrying with a new key"
        }
        "cold_corrupt" => {
            "restore the verified cold block from a trusted copy before retrying with a new key"
        }
        "cold_io" => {
            "restore the missing block or free disk space and check access before retrying with a new key"
        }
        "cancelled" => "inspect the original receipt and head before retrying with a new key",
        "empty_selection" => "inspect the selection and choose a non-empty target",
        "history_conflict" => "inspect the current history head and retry with a new key",
        "already_exists" => "choose a new output path or pass q.overwrite=true with a new key",
        "normal_mismatch" => {
            "recompute valid unit normals aligned with face winding or omit normals before loading"
        }
        "io_failed" | "roundtrip_mismatch" => "inspect the output path and retry with a new key",
        _ => "inspect the topic and revise the request with a new key",
    }
}
fn file_state_name(state: FileState) -> &'static str {
    match state {
        FileState::Failed => "failed",
        FileState::Published => "published",
    }
}
fn readback_name(state: Readback) -> &'static str {
    match state {
        Readback::NotRequested => "not_requested",
        Readback::Passed => "passed",
        Readback::Failed => "failed",
    }
}
fn bundle_readback_name(state: BundleReadback) -> &'static str {
    match state {
        BundleReadback::NotRequested => "not_requested",
        BundleReadback::Passed => "passed",
        BundleReadback::Failed => "failed",
    }
}
fn tools_array() -> &'static str {
    &TOOLS_JSON[9..TOOLS_JSON.len() - 1]
}
fn command_names(topic: &str) -> String {
    format!(
        "[{}]",
        registry::topic(topic)
            .map(|c| format!("{:?}", c.name))
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn ops_json() -> String {
    let mut seen = Vec::new();
    for command in registry::COMMANDS {
        if !seen.contains(&command.name) {
            seen.push(command.name);
        }
    }
    let commands = seen
        .iter()
        .map(|name| format!("{name:?}"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"ok":true,"topic":"ops","commands":[{commands}],"repair":["mesh.repair","mesh.orient","mesh.split_nonmanifold","mesh.fill_holes","mesh.simplify","mesh.remesh"],"pipe_syntax":"m1@1 or on(\"m1\",1) | op(json_args...); arguments are strict JSON literals separated by |"}}"#
    )
}

fn obj_normal_error(error: &energon_domain::MeshObjError) -> bool {
    matches!(
        error,
        energon_domain::MeshObjError::Input {
            problem: energon_domain::ObjProblem::Contract(
                energon_domain::ContractError::ZeroDirectionVector { .. }
                    | energon_domain::ContractError::NonFiniteValue {
                        field: "nx" | "ny" | "nz",
                        ..
                    }
            ),
            ..
        }
    )
}

fn validate_mesh_normals(mesh: &energon_domain::Mesh) -> Result<(), &'static str> {
    let columns = mesh.columns();
    if columns.vertex_normals.is_none() && columns.corner_normals.is_none() {
        return Ok(());
    }
    let mut checked: u64 = 0;
    let mut inverted: u64 = 0;
    let mut dot_sum: f64 = 0.0;
    for face in mesh.faces().iter().map_err(|e| e.code())? {
        let ids = mesh.triangle(face).map_err(|e| e.code())?;
        let p0 = mesh.position(ids[0]).map_err(|e| e.code())?.map(f64::from);
        let p1 = mesh.position(ids[1]).map_err(|e| e.code())?.map(f64::from);
        let p2 = mesh.position(ids[2]).map_err(|e| e.code())?.map(f64::from);
        let u = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let v = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        let fn_vec = energon_domain::coord::cross3(u, v);
        let fn_len = energon_domain::coord::norm3(fn_vec);
        if !(fn_len > 1e-15 && fn_len.is_finite()) {
            continue;
        }
        let fn_unit = fn_vec.map(|c| c / fn_len);
        for (i, id) in ids.into_iter().enumerate() {
            let n = match mesh
                .corner_normal(face * 3 + i as u32)
                .map_err(|e| e.code())?
            {
                Some(n) => Some(n),
                None => mesh.vertex_normal(id).map_err(|e| e.code())?,
            };
            let Some(n) = n else {
                continue;
            };
            let nv = n.map(f64::from);
            let nlen = energon_domain::coord::norm3(nv);
            if !(nlen > 1e-12 && nlen.is_finite()) {
                return Err("normal_mismatch");
            }
            let dp = energon_domain::coord::dot3(nv.map(|c| c / nlen), fn_unit);
            checked += 1;
            dot_sum += dp;
            if dp < -0.5 {
                inverted += 1;
            }
        }
    }
    if checked > 0 && inverted * 2 > checked && dot_sum < 0.0 {
        return Err("normal_mismatch");
    }
    Ok(())
}

#[cfg(test)]
mod output_state_tests {
    use super::{
        Dispatcher, Hub, SelectionState, TOOLS_JSON, error_receipt_scene, file_state_name,
        mcp_line, parse_value, readback_name, request,
    };
    use energon_domain::{
        Axis, CanonicalPlan, Field, FrameMetadata, GaussianPlyImportOptions, Metadata, Object,
        Options, Scene, SceneStore, SourceTransform, Step,
        output::{FileState, Readback},
        read_gaussian_ply_bytes, read_mesh_ply_bytes,
        selection::{Domain, SelectionIndex, View},
    };
    use std::{fs, path::PathBuf};

    fn screen_fixture() -> Dispatcher {
        let mut mesh_bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
        for value in [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            mesh_bytes.extend_from_slice(&value.to_le_bytes());
        }
        mesh_bytes.push(3);
        for index in [0_i32, 1, 2] {
            mesh_bytes.extend_from_slice(&index.to_le_bytes());
        }
        let mut gs_bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nproperty float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\nproperty float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\nproperty float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\nend_header\n".to_vec();
        for value in [
            0.0_f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -2.0, -2.0, -2.0, 1.0, 0.0, 0.0, 0.0,
        ] {
            gs_bytes.extend_from_slice(&value.to_le_bytes());
        }
        let mesh = read_mesh_ply_bytes(&mesh_bytes, &SourceTransform::identity()).unwrap();
        let gs = read_gaussian_ply_bytes(
            &gs_bytes,
            &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
        )
        .unwrap()
        .gaussians;
        let mut scene = Scene::default();
        let mesh_handle = scene.insert(Object::Mesh(mesh)).unwrap();
        let gs_handle = scene.insert(Object::Gaussians(gs)).unwrap();
        let store = SceneStore::new(scene, 0, usize::MAX, |id| Metadata {
            name: id.into(),
            rev: 1,
        })
        .unwrap();
        let root = store.snapshot();
        let frozen = SelectionIndex::at(&root, mesh_handle, Domain::Vertex)
            .unwrap()
            .with_view(
                View {
                    camera: 1,
                    view_rev: 1,
                    layer: 0,
                    depth_policy: 0,
                },
                &[gs_handle],
            )
            .unwrap()
            .explicit([0])
            .unwrap();
        let mut dispatcher = Dispatcher::new("u1");
        dispatcher.store = Some(store);
        dispatcher.views.insert(1, 1);
        dispatcher.selections.insert(
            "s1".into(),
            SelectionState {
                object: "m1".into(),
                rev: 1,
                domain: Domain::Vertex,
                frozen,
                source_scene: 0,
            },
        );
        dispatcher
    }

    fn screen_request(pipe: bool, key: &str) -> String {
        if pipe {
            format!(r#"{{"key":"{key}","p":"m1@1|use(\"s1\")|move_x(\"selection\",\"1um\")"}}"#)
        } else {
            format!(
                r#"{{"key":"{key}","p":[{{"op":"on","args":["m1",1]}},{{"op":"use","args":["s1"]}},{{"op":"move_x","args":["selection","1um"]}}]}}"#
            )
        }
    }

    #[test]
    fn pv3_screen_selection_contract_routes() {
        let out = std::env::var_os("ENERGON_H1_PV3_SCREEN_EVIDENCE").map(PathBuf::from);
        if let Some(dir) = &out {
            fs::create_dir_all(dir).unwrap();
        }
        for (route, pipe, mcp) in [
            ("cli-json", false, false),
            ("cli-pipe", true, false),
            ("mcp-json", false, true),
            ("mcp-pipe", true, true),
        ] {
            let mut camera = screen_fixture();
            camera.views.insert(1, 2);
            let camera_body = if mcp {
                let mut hub = Hub::default();
                hub.sessions.insert("u1".into(), camera);
                let raw = mcp_line(
                    &mut hub,
                    &format!(
                        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"session":"u1","name":"eval","arguments":{}}}}}"#,
                        screen_request(pipe, "pv3-camera")
                    ),
                );
                let v = parse_value(&raw).unwrap();
                value_json_for_test(
                    &v.object().unwrap()["result"].object().unwrap()["structuredContent"],
                )
            } else {
                camera.dispatch("eval", &screen_request(pipe, "pv3-camera"))
            };
            assert!(
                camera_body.contains(r#""code":"stale_view""#)
                    && camera_body.contains(r#""step":2"#),
                "{route} camera {camera_body}"
            );
            let mut occluder = screen_fixture();
            let store = occluder.store.as_ref().unwrap();
            let root = store.snapshot();
            let gs = root.state().objects().resolve("g1").unwrap();
            let plan = CanonicalPlan {
                tool: "eval".into(),
                parameters: b"bump".to_vec(),
                steps: vec![Step::On(gs, 1), Step::Action],
                options: Options {
                    if_rev: None,
                    reserve_bytes: 0,
                    budget_bytes: usize::MAX,
                },
            };
            let mut batch = store.begin_request("u1", "bump", plan).unwrap();
            batch = batch
                .step(|editor| {
                    let x = editor.read(Field::Position(Axis::X), 0)?;
                    editor.write(Field::Position(Axis::X), 0, x + 1.0)
                })
                .unwrap();
            let _ = batch.step(|_| Ok(())).unwrap().commit(1);
            let occluder_body = if mcp {
                let mut hub = Hub::default();
                hub.sessions.insert("u1".into(), occluder);
                let raw = mcp_line(
                    &mut hub,
                    &format!(
                        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"session":"u1","name":"eval","arguments":{}}}}}"#,
                        screen_request(pipe, "pv3-occluder")
                    ),
                );
                let v = parse_value(&raw).unwrap();
                value_json_for_test(
                    &v.object().unwrap()["result"].object().unwrap()["structuredContent"],
                )
            } else {
                occluder.dispatch("eval", &screen_request(pipe, "pv3-occluder"))
            };
            assert!(
                occluder_body.contains(r#""code":"stale_rev""#)
                    && occluder_body.contains(r#""step":2"#),
                "{route} occluder {occluder_body}"
            );
            if let Some(dir) = &out {
                fs::write(dir.join(format!("{route}-camera.json")), format!(r#"{{"route":"{route}","case":"PV3.camera","source":"controlled_test_process","response":{camera_body}}}\n"#)).unwrap();
                fs::write(dir.join(format!("{route}-occluder.json")), format!(r#"{{"route":"{route}","case":"PV3.occluder","source":"controlled_test_process","response":{occluder_body}}}\n"#)).unwrap();
            }
        }
    }

    fn value_json_for_test(value: &crate::json::Value) -> String {
        match value {
            crate::json::Value::Object(obj) => format!(
                "{{{}}}",
                obj.iter()
                    .map(|(k, v)| format!("{:?}:{}", k, value_json_for_test(v)))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            crate::json::Value::Array(a) => format!(
                "[{}]",
                a.iter()
                    .map(value_json_for_test)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            crate::json::Value::String(s) => format!("{:?}", s),
            crate::json::Value::Number(n) => n.clone(),
            crate::json::Value::Bool(b) => b.to_string(),
            crate::json::Value::Null => "null".into(),
        }
    }

    #[test]
    fn maps_every_file_state_to_its_protocol_string() {
        assert_eq!(file_state_name(FileState::Failed), "failed");
        assert_eq!(file_state_name(FileState::Published), "published");
    }

    #[test]
    fn maps_every_readback_state_to_its_protocol_string() {
        assert_eq!(readback_name(Readback::NotRequested), "not_requested");
        assert_eq!(readback_name(Readback::Passed), "passed");
        assert_eq!(readback_name(Readback::Failed), "failed");
    }

    #[test]
    fn schema_and_discovery_agree_on_the_closed_extension() {
        assert!(TOOLS_JSON.is_ascii() && TOOLS_JSON.len() <= 1600);
        let list = parse_value(TOOLS_JSON).unwrap();
        let tools = list.object().unwrap()["tools"].array().unwrap();
        let mut hub = Hub::default();
        let core = parse_value(&hub.dispatch("s", "inspect", "{}")).unwrap();
        let core = core.object().unwrap();
        assert_eq!(core["tools"].array().unwrap(), tools);
        assert_eq!(core["registry"].text(), Ok("1.4"));
        assert_eq!(
            core["protocol"],
            parse_value(r#"{"major":1,"minor":1}"#).unwrap()
        );
        let schema = tools[1].object().unwrap()["inputSchema"].object().unwrap();
        assert_eq!(schema["required"], parse_value(r#"["key","p"]"#).unwrap());
        let properties = schema["properties"].object().unwrap();
        let child = properties["output"].object().unwrap();
        assert_eq!(
            child["required"],
            parse_value(r#"["key","kind","q"]"#).unwrap()
        );
        assert!(
            child["properties"]
                .object()
                .is_ok_and(|fields| fields.keys().map(String::as_str).eq(["key", "kind", "q"]))
        );
        assert_eq!(
            child["maxProperties"],
            crate::json::Value::Number("3".into())
        );
        let q = child["properties"].object().unwrap()["q"].object().unwrap();
        assert_eq!(q["required"], parse_value(r#"["path","verify"]"#).unwrap());
        assert!(
            q["properties"]
                .object()
                .is_ok_and(|fields| fields.keys().map(String::as_str).eq(["path", "verify"]))
        );
        assert_eq!(q["maxProperties"], crate::json::Value::Number("2".into()));
        for topic in [
            "ops",
            "gs",
            "export",
            "errors",
            "weight.field",
            "mesh.arap",
            "mesh.split_nonmanifold",
            "deform.rbf",
            "deform",
            "deform.ffd",
        ] {
            let result = hub.dispatch("s", "inspect", &format!(r#"{{"topic":"{topic}"}}"#));
            assert_eq!(
                parse_value(&result).unwrap().object().unwrap()["topic"]
                    .text()
                    .unwrap(),
                topic
            );
        }
    }

    #[test]
    fn schema_keeps_standard_pointer_examples_and_all_tx_fields() {
        let list = parse_value(TOOLS_JSON).unwrap();
        let tools = list.object().unwrap()["tools"].array().unwrap();
        let eval = tools[1].object().unwrap()["inputSchema"].object().unwrap();
        let p = eval["properties"].object().unwrap()["p"].object().unwrap();
        assert!(p["oneOf"].array().is_ok());
        assert_eq!(
            p["examples"],
            parse_value(r##"[[{"op":"load","args":["a","mesh"]}],"load(\"a\",\"mesh\")"]"##)
                .unwrap()
        );
        let encoded = TOOLS_JSON.as_bytes();
        assert!(
            encoded
                .windows(b"$anchor".len())
                .all(|window| window != b"$anchor")
        );
        assert!(encoded.windows(b"#s".len()).all(|window| window != b"#s"));
        assert!(TOOLS_JSON.contains(r##"$ref":"#/properties/key"##));
        let tx = tools[2].object().unwrap()["inputSchema"].object().unwrap();
        assert_eq!(
            tx["required"],
            parse_value(r#"["key","action","head"]"#).unwrap()
        );
    }

    #[test]
    fn static_topic_details_are_cached_without_caching_scene_state() {
        let mut dispatcher = Dispatcher::new("cache-test");
        let first = dispatcher.inspect(Some("errors"), None);
        let second = dispatcher.inspect(Some("errors"), None);
        assert_eq!(first, second);
        assert_eq!(dispatcher.topic_cache.len(), 1);
        let _ = dispatcher.inspect(None, None);
        assert_eq!(dispatcher.topic_cache.len(), 1);
        let _ = dispatcher.inspect(Some("history"), None);
        assert_eq!(dispatcher.topic_cache.len(), 1);
    }

    #[test]
    fn mcp_content_is_a_summary_of_structured_receipt() {
        let mut hub = Hub::default();
        let expected =
            parse_value(&hub.dispatch("mcp", "inspect", r#"{"topic":"errors"}"#)).unwrap();
        let reply = parse_value(&mcp_line(
            &mut hub,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"inspect","arguments":{"topic":"errors"}}}"#,
        ))
        .unwrap();
        let result = reply.object().unwrap()["result"].object().unwrap();
        let text = result["content"].array().unwrap()[0].object().unwrap()["text"]
            .text()
            .unwrap();
        assert_eq!(text, "ok");
        assert_eq!(result["structuredContent"], expected);
        assert!(result.get("isError").is_none());
    }

    #[test]
    fn guarded_failures_keep_reason_step_state_and_recovery() {
        for (code, scene, reason) in [
            (
                "bad_args",
                "aborted",
                "invalid arguments or unsupported parameter shape",
            ),
            (
                "cold_io",
                "aborted",
                "the required cold page could not be read",
            ),
            (
                "cold_corrupt",
                "aborted",
                "the required cold page failed integrity validation",
            ),
            (
                "foldover",
                "rolled_back",
                "deformation determinant or face orientation did not satisfy the gate",
            ),
            (
                "commit_gate_failed",
                "aborted",
                "the dual-asset commit gate did not pass all checks",
            ),
            (
                "assert_failed",
                "aborted",
                "an assertion over the requested result or selection failed",
            ),
            (
                "stale_rev",
                "aborted",
                "the pinned scene revision no longer matches the current scene",
            ),
            (
                "empty_selection",
                "aborted",
                "the selected target contains no members",
            ),
        ] {
            let body = parse_value(&error_receipt_scene(scene, code, 4)).unwrap();
            let object = body.object().unwrap();
            assert_eq!(object["ok"], crate::json::Value::Bool(false));
            assert_eq!(object["scene"].text(), Ok(scene));
            assert_eq!(object["code"].text(), Ok(code));
            assert_eq!(
                object["first_error_step"],
                crate::json::Value::Number("4".into())
            );
            assert_eq!(object["step"], crate::json::Value::Number("4".into()));
            assert_eq!(object["changed"], crate::json::Value::Number("0".into()));
            assert_eq!(object["reason"].text(), Ok(reason));
            assert!(object["recovery"].text().is_ok());
        }
    }

    #[test]
    fn child_is_part_of_the_plan_and_has_no_input_pin() {
        let args = r#"{"key":"p","p":"m1@2|move_x(1)","output":{"key":"c","kind":"export","q":{"path":"new.ply","verify":"mesh-v1"}}}"#;
        let json = args.replace(
            r#""m1@2|move_x(1)""#,
            r#"[{"op":"on","args":["m1",2]},{"op":"move_x","args":["100cm"]}]"#,
        );
        let parsed = request::compile("eval", args, None).unwrap();
        assert_eq!(parsed, request::compile("eval", &json, None).unwrap());
        for invalid in [
            args.replace(r#""c""#, r#""""#),
            args.replace(r#""c""#, "42"),
            args.replace(r#""c""#, r#""c","at":{"m1":2}"#),
            args.replace(r#""c""#, r#""c","scene_rev":1"#),
            args.replace(r#""c""#, r#""c","key":"duplicate""#),
            args.replace("new.ply", "dir/"),
            args.replace("mesh-v1", "gs-v1"),
            args.replace(
                r#""path":"new.ply""#,
                r#""overwrite":true,"path":"new.ply""#,
            ),
            args.replace(r#""path":"new.ply""#, r#""path":"x","path":"y""#),
            args.replace(r#""path":"new.ply""#, r#""path":false"#),
        ] {
            let err = request::compile("eval", &invalid, None).unwrap_err();
            assert_eq!(
                (err.code.as_str(), err.first_error_step),
                ("bad_args", 1),
                "{invalid}"
            );
        }
        assert_eq!(
            request::compile("eval", &args.replace("export", "render"), None)
                .unwrap_err()
                .code
                .as_str(),
            "unsupported"
        );
    }

    #[test]
    fn preview_cannot_hide_an_edit_or_guess_a_frame() {
        for p in [
            r#"load("f","mesh","world")"#,
            r#"load("f","gs","unknown")"#,
            "g1@1|gs.floaters(1,2,0.05)|delete()",
            "g1@1|rename(\"first\")|gs.floaters(1,2,0.05)",
            "g1@1|gs.floaters(-1,2,0.05)",
            "g1@1|gs.floaters(0,2,0.051)",
            "g1@1|gs.floaters(0,2.5,0.05)",
        ] {
            assert!(crate::plan::parse_pipe(p).is_err(), "{p}");
        }
    }
}
