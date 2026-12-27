//! Shared process adapters for the four-entry protocol.
//! The transport is deliberately small and dependency-free. Both the CLI JSONL
//! loop and the MCP JSON-RPC loop call the same Dispatcher.
use crate::{
    json::{Reader, Result as Check, Value},
    plan::{self, Argument as A, Comparison, Plan},
    registry::{self, Kind, Op},
    request::{self, Output, Request},
    snapshot::{Context, Object as SnapshotObject},
};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use energon_domain::output::{At, FileState, Format, Readback};
use energon_domain::selection::{
    Attribute, Comparison as SelectionComparison, Domain as SelectionDomain, FrozenSelection,
    Predicate, SelectionIndex,
};
use energon_domain::{
    Axis, Direction, Editor, GaussianPlyDocument, GaussianPlyImportOptions, Metadata, Object,
    Scene, SceneStore, SourceTransform, Status, Step,
};

const TOOLS_JSON: &str = r#"{"tools":[{"name":"inspect","description":"Read scene, versioned facts, receipt or spec. Start with topic=core.","inputSchema":{"type":"object","properties":{"topic":{"type":"string"},"id":{"type":"string"},"q":{"type":"object"}},"required":[],"additionalProperties":false}},{"name":"eval","description":"Strict atomic edits on loaded mesh/splats or load. p: pipe or op list. key deduplicates.","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"p":{"oneOf":[{"type":"string"},{"type":"array","items":{"type":"object"},"minItems":1,"maxItems":64}]},"strict":{"const":true}},"required":["key","p"],"additionalProperties":false}},{"name":"tx","description":"Undo or redo the named history head only.","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"action":{"enum":["undo","redo"]},"head":{"type":"string","minLength":1}},"required":["key","action","head"],"additionalProperties":false}},{"name":"output","description":"Render or export a pinned snapshot. No scene edits.","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"kind":{"enum":["render","export"]},"at":{"type":"object"},"q":{"type":"object"}},"required":["key","kind","at","q"],"additionalProperties":false}}]}"#;

#[derive(Clone)]
struct SelectionState {
    object: String,
    rev: u64,
    domain: SelectionDomain,
    frozen: FrozenSelection,
}
#[derive(Clone, Debug)]
struct Receipt {
    fingerprint: String,
    body: String,
}

struct Loaded {
    store: SceneStore,
    object: String,
    gaussian_doc: Option<GaussianPlyDocument>,
}

pub struct Dispatcher {
    session: String,
    store: Option<SceneStore>,
    gaussian_docs: HashMap<String, GaussianPlyDocument>,
    selections: BTreeMap<String, SelectionState>,
    receipts: HashMap<String, Receipt>,
    next_selection: u64,
}

/// Process-local session directory shared by both transports.
#[derive(Default)]
pub struct Hub {
    sessions: HashMap<String, Dispatcher>,
}

impl Hub {
    pub fn dispatch(&mut self, session: &str, tool: &str, args: &str) -> String {
        self.sessions
            .entry(session.to_owned())
            .or_insert_with(|| Dispatcher::new(session))
            .dispatch(session, tool, args)
    }
}

impl Default for Dispatcher {
    fn default() -> Self {
        Self::new("u1")
    }
}
impl Dispatcher {
    pub fn new(session: impl Into<String>) -> Self {
        Self {
            session: session.into(),
            store: None,
            gaussian_docs: HashMap::new(),
            selections: BTreeMap::new(),
            receipts: HashMap::new(),
            next_selection: 1,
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
    pub fn dispatch(&mut self, session: &str, tool: &str, args: &str) -> String {
        if session != self.session {
            self.session = session.to_owned();
        }
        match request::preflight(tool, args, &self.context()) {
            Ok(req) => self.execute(tool, args, req),
            Err(e) => error_receipt(e.code.as_str(), e.first_error_step),
        }
    }
    fn execute(&mut self, _tool: &str, args: &str, req: Request) -> String {
        match req {
            Request::Inspect { topic, id } => self.inspect(topic.as_deref(), id.as_deref()),
            Request::Eval { key, batch } => self.eval(args, key, batch.plan),
            Request::Tx { key, redo, head } => self.tx(key, redo, &head),
            Request::Output { key, at, query } => self.output(args, key, at, query),
        }
    }
    fn inspect(&self, topic: Option<&str>, id: Option<&str>) -> String {
        if let Some("receipt") = topic {
            let Some(id) = id else {
                return error_receipt("bad_args", 1);
            };
            return self.receipts.get(id).map_or_else(
                || json_obj(&[("ok", "true"), ("receipt", "null")]),
                |r| r.body.clone(),
            );
        }
        if let Some(topic) = topic
            && !matches!(
                topic,
                "core"
                    | "select"
                    | "mesh.simplify"
                    | "gs"
                    | "deform"
                    | "metrics"
                    | "render"
                    | "export"
                    | "errors"
            )
        {
            return error_receipt("unsupported", 1);
        }
        let topic = topic.unwrap_or("core");
        match topic {
            "core" => self.core_json(),
            "select" => format!("{{\"ok\":true,\"topic\":\"select\",\"commands\":{}}}", command_names("select")),
            "errors" => r#"{"ok":true,"topic":"errors","codes":["bad_args","unsupported","non_atomic","stale_rev","stale_selection","stale_view","empty_selection","assert_failed","resource_limit","key_conflict","session_expired"]}"#.into(),
            _ => format!("{{\"ok\":true,\"topic\":{:?},\"commands\":{}}}", topic, command_names(topic)),
        }
    }

    fn core_json(&self) -> String {
        let Some(store) = &self.store else {
            return format!(
                "{{\"ok\":true,\"topic\":\"core\",\"protocol\":{{\"major\":1,\"minor\":0}},\"registry\":\"{}\",\"session\":{:?},\"rev\":0,\"objects\":[],\"tools\":{}}}",
                registry::VERSION,
                self.session,
                tools_array()
            );
        };
        let root = store.snapshot();
        let objects = root
            .state()
            .objects()
            .iter()
            .map(|(id, object)| {
                let handle = root.state().objects().resolve(id).expect("live object");
                let metadata = root.state().metadata(handle).expect("live metadata");
                let count = root.state().active_count(handle).unwrap_or(0);
                let kind = if matches!(object, Object::Mesh(_)) {
                    "mesh"
                } else {
                    "gs"
                };
                format!(
                    "{{\"id\":{:?},\"kind\":{:?},\"rev\":{},\"count\":{}}}",
                    id, kind, metadata.rev, count
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let tx = root
            .tx_id()
            .map(|tx| format!("{tx:?}", tx = tx.to_string()))
            .unwrap_or_else(|| "null".into());
        format!(
            "{{\"ok\":true,\"topic\":\"core\",\"protocol\":{{\"major\":1,\"minor\":0}},\"registry\":\"{}\",\"session\":{:?},\"rev\":{},\"tx\":{},\"objects\":[{}],\"tools\":{}}}",
            registry::VERSION,
            self.session,
            root.state().rev(),
            tx,
            objects,
            tools_array()
        )
    }
    fn eval(&mut self, args: &str, key: String, plan: Plan) -> String {
        self.eval_real(args, key, plan)
    }

    fn eval_real(&mut self, _args: &str, key: String, plan: Plan) -> String {
        let fingerprint = format!("{plan:?}");
        if let Some(old) = self.receipts.get(&key) {
            return if old.fingerprint == fingerprint {
                old.body.clone()
            } else {
                error_key_conflict()
            };
        }

        let mut loaded = None;
        if self.store.is_none() {
            let Some(first) = plan.steps().first() else {
                let body = error_receipt("bad_args", 1);
                return body;
            };
            let (path, kind) = match first.args.as_slice() {
                [A::Text(path), A::Asset(kind)] if first.command.op == Op::Load => {
                    (path.clone(), *kind)
                }
                _ => {
                    let body = error_receipt("bad_args", 1);
                    return body;
                }
            };
            loaded = Some(match self.load_asset(&path, kind) {
                Ok(loaded) => loaded,
                Err(code) => {
                    let body = error_receipt(code, 1);
                    return body;
                }
            });
        } else if plan.steps().iter().any(|step| step.command.op == Op::Load) {
            return error_receipt("unsupported", first_step(plan.steps(), Op::Load));
        }
        if plan
            .steps()
            .iter()
            .any(|step| matches!(step.command.op, Op::Simplify | Op::Tint))
        {
            let body = error_receipt("unsupported", first_unsupported_step(plan.steps()));
            return body;
        }
        let store = self
            .store
            .as_ref()
            .or_else(|| loaded.as_ref().map(|loaded| &loaded.store))
            .expect("loaded store");
        let root = store.snapshot();
        let effective = plan
            .steps()
            .iter()
            .enumerate()
            .map(|(index, step)| match step.args.as_slice() {
                [A::Object(name), A::Revision(rev)] if step.command.op == Op::On => root
                    .state()
                    .objects()
                    .resolve(name.as_str())
                    .map(|handle| Step::On(handle, *rev))
                    .map_err(|_| ("stale_rev", index + 1)),
                [A::Text(_), A::Asset(_)] if step.command.op == Op::Load => root
                    .state()
                    .objects()
                    .iter()
                    .next()
                    .and_then(|(id, _)| root.state().objects().resolve(id).ok())
                    .map(|handle| Step::On(handle, 1))
                    .ok_or(("bad_args", index + 1)),
                _ => Ok(Step::Action),
            })
            .collect::<Result<Vec<_>, _>>();
        let effective = match effective {
            Ok(effective) => effective,
            Err((code, step)) => {
                let body = error_receipt(code, step);
                return body;
            }
        };
        let canonical = energon_domain::CanonicalPlan {
            tool: "eval".into(),
            parameters: fingerprint.as_bytes().to_vec(),
            steps: effective,
            options: energon_domain::Options {
                if_rev: None,
                reserve_bytes: 0,
                budget_bytes: usize::MAX,
            },
        };
        let mut batch = match store.begin_request(&self.session, &key, canonical) {
            Ok(batch) => batch,
            Err(status) => {
                let body = self.status_body(status, 1);
                return body;
            }
        };
        let mut current = None;
        let mut selection = None;
        let mut pending = Vec::new();
        let mut skip = 0usize;
        let mut changed = 0u64;
        for (index, step) in plan.steps().iter().enumerate() {
            let step_number = index + 1;
            if step.command.op == Op::Load {
                let Some((id, handle)) =
                    root.state().objects().iter().next().and_then(|(id, _)| {
                        root.state().objects().resolve(id).ok().map(|h| (id, h))
                    })
                else {
                    let body = error_receipt("bad_args", step_number);
                    return body;
                };
                current = Some((id.to_owned(), handle));
                batch = match batch.step(|_| Ok(())) {
                    Ok(next) => next,
                    Err(failure) => {
                        let step = failure.step;
                        let body = self.status_body(Status::Rejected(failure), step);
                        return body;
                    }
                };
                continue;
            }
            if step.command.op == Op::On {
                let [A::Object(name), A::Revision(_)] = step.args.as_slice() else {
                    let body = error_receipt("bad_args", step_number);
                    return body;
                };
                let Ok(handle) = root.state().objects().resolve(name.as_str()) else {
                    let body = error_receipt("stale_rev", step_number);
                    return body;
                };
                current = Some((name.clone(), handle));
                batch = match batch.step(|_| Ok(())) {
                    Ok(next) => next,
                    Err(failure) => {
                        let step = failure.step;
                        let body = self.status_body(Status::Rejected(failure), step);
                        return body;
                    }
                };
                continue;
            }
            if skip > 0 {
                skip -= 1;
                batch = match batch.step(|_| Ok(())) {
                    Ok(next) => next,
                    Err(failure) => {
                        let step = failure.step;
                        let body = self.status_body(Status::Rejected(failure), step);
                        return body;
                    }
                };
                continue;
            }
            let Some((object_name, handle)) = current.as_ref() else {
                let body = error_receipt("bad_args", step_number);
                return body;
            };
            if step.command.op == Op::When
                && let [A::Metric(metric), A::Compare(cmp), limit, A::Body(body)] =
                    step.args.as_slice()
            {
                let actual = metric_value_real(
                    &root,
                    *handle,
                    metric.name,
                    selection.as_ref().map(|(_, frozen)| frozen),
                    changed,
                );
                if actual
                    .zip(argument_number(limit))
                    .is_some_and(|(actual, expected)| !compare(actual, *cmp, expected))
                {
                    skip = *body;
                }
            }
            if step.command.op == Op::Select {
                let frozen = match make_selection(&root, *handle, step) {
                    Ok(frozen) => frozen,
                    Err(code) => {
                        let body = error_receipt(code, step_number);
                        return body;
                    }
                };
                let id = format!("s{}", self.next_selection + pending.len() as u64);
                selection = Some((id.clone(), frozen.clone()));
                pending.push((id, (*object_name).clone(), frozen));
            } else if matches!(step.command.op, Op::Use | Op::Rebind) {
                let [A::Selection(id)] = step.args.as_slice() else {
                    let body = error_receipt("bad_args", step_number);
                    return body;
                };
                let Some(entry) = self.selections.get(id) else {
                    let body = error_receipt("stale_selection", step_number);
                    return body;
                };
                let Ok(indexer) = SelectionIndex::at(&root, *handle, entry.domain) else {
                    let body = error_receipt("stale_selection", step_number);
                    return body;
                };
                if indexer.validate(&entry.frozen).is_err() {
                    let body = error_receipt("stale_selection", step_number);
                    return body;
                }
                selection = Some((id.clone(), entry.frozen.clone()));
            }
            let result = batch.step(|editor| {
                execute_real_step(
                    editor,
                    step,
                    *handle,
                    selection.as_ref().map(|(_, frozen)| frozen),
                    &root,
                    changed,
                )
            });
            match result {
                Ok(next) => {
                    batch = next;
                    changed += changed_count(
                        step,
                        selection.as_ref().map(|(_, frozen)| frozen),
                        &root,
                        *handle,
                    );
                }
                Err(failure) => {
                    let step = failure.step;
                    let body = self.status_body(Status::Rejected(failure), step);
                    return body;
                }
            }
        }
        let status = batch.commit(changed);
        let committed = matches!(
            status,
            Status::Committed(_) | Status::TimedOutAfterCommit(_)
        );
        let accepted = matches!(
            status,
            Status::Committed(_) | Status::TimedOutAfterCommit(_) | Status::Unchanged(_)
        );
        drop(root);
        let _ = store;
        if accepted && self.store.is_none() {
            let loaded = loaded.expect("fresh load");
            self.store = Some(loaded.store);
            if let Some(document) = loaded.gaussian_doc {
                self.gaussian_docs.insert(loaded.object, document);
            }
        }
        let body = self.status_body(status, 1);
        self.remember(key, fingerprint, body.clone());
        if committed {
            for (id, object, frozen) in pending {
                self.selections.insert(
                    id,
                    SelectionState {
                        object,
                        rev: frozen.binding().rev,
                        domain: frozen.binding().domain,
                        frozen,
                    },
                );
                self.next_selection += 1;
            }
        }
        body
    }

    fn load_asset(&self, path: &str, kind: Kind) -> Result<Loaded, &'static str> {
        let path = Path::new(path);
        let bytes = fs::read(path).map_err(|_| "io_failed")?;
        let mut scene = Scene::default();
        let mut gaussian_doc = None;
        let handle = match kind {
            Kind::Mesh => {
                let mesh = if path.extension().and_then(|ext| ext.to_str()) == Some("obj") {
                    energon_domain::read_mesh_obj_bytes(&bytes, &SourceTransform::identity())
                        .map_err(|_| "bad_args")?
                } else {
                    energon_domain::read_mesh_ply_bytes(&bytes, &SourceTransform::identity())
                        .map_err(|_| "bad_args")?
                };
                scene
                    .insert(Object::Mesh(mesh))
                    .map_err(|_| "resource_limit")?
            }
            Kind::Gaussian => {
                let document = energon_domain::read_gaussian_ply_bytes(
                    &bytes,
                    &GaussianPlyImportOptions::default(),
                )
                .map_err(|_| "bad_args")?;
                let handle = scene
                    .insert(Object::Gaussians(document.gaussians.clone()))
                    .map_err(|_| "resource_limit")?;
                gaussian_doc = Some(document);
                handle
            }
        };
        let object = scene.short_id(handle).map_err(|_| "bad_args")?.to_owned();
        let store = SceneStore::new(scene, 0, usize::MAX, |id| Metadata {
            name: id.to_owned(),
            rev: 1,
        })
        .map_err(|_| "resource_limit")?;
        Ok(Loaded {
            store,
            object,
            gaussian_doc,
        })
    }

    fn tx(&mut self, key: String, redo: bool, head: &str) -> String {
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
        let status = store.tx_request(&self.session, &key, direction, head_id);
        let body = self.status_body(status, 1);
        self.remember(key, format!("tx:{redo}:{head}"), body.clone());
        body
    }

    fn output(
        &mut self,
        _args: &str,
        key: String,
        at: BTreeMap<String, u64>,
        query: Output,
    ) -> String {
        let fingerprint = format!("output:{at:?}:{query:?}");
        if let Some(old) = self.receipts.get(&key) {
            return if old.fingerprint == fingerprint {
                old.body.clone()
            } else {
                error_key_conflict()
            };
        }
        let body = match query {
            Output::Render { .. } => error_receipt("unsupported", 1),
            Output::Export { path, verify } => self.publish(at, &path, &verify),
        };
        self.remember(key, fingerprint, body.clone());
        body
    }

    fn publish(&self, at: BTreeMap<String, u64>, path: &str, verify: &str) -> String {
        let Some(store) = &self.store else {
            return error_receipt("stale_rev", 1);
        };
        if at.len() != 1 {
            return error_receipt("bad_args", 1);
        }
        let (id, rev) = at.into_iter().next().unwrap();
        let root = store.snapshot();
        let Ok(handle) = root.state().objects().resolve(id.as_str()) else {
            return error_receipt("stale_rev", 1);
        };
        if root.state().metadata(handle).map(|m| m.rev) != Some(rev) {
            return error_receipt("stale_rev", 1);
        }
        let path = PathBuf::from(path);
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        let Some(name) = path.file_name() else {
            return error_receipt("bad_args", 1);
        };
        let format = match (verify, root.state().objects().get(handle)) {
            ("mesh-v1", Ok(Object::Mesh(_)))
                if path.extension().and_then(|e| e.to_str()) == Some("obj") =>
            {
                Format::MeshObj
            }
            ("mesh-v1", Ok(Object::Mesh(_))) => Format::MeshPly,
            ("gs-v1", Ok(Object::Gaussians(_))) => {
                let Some(document) = self.gaussian_docs.get(&id) else {
                    return error_receipt("bad_args", 1);
                };
                Format::GaussianPly(document)
            }
            _ => return error_receipt("bad_args", 1),
        };
        let receipt = energon_domain::output::publish(
            store,
            At {
                object: handle,
                rev,
            },
            format,
            directory,
            Path::new(name),
        );
        let code = receipt.code();
        let file = file_state_name(receipt.file);
        let staged = readback_name(receipt.staged_readback);
        let readback = readback_name(receipt.readback);
        let accepted = receipt.file == FileState::Published
            && receipt.staged_readback == Readback::Passed
            && receipt.readback == Readback::Passed
            && code.is_none();
        if !accepted {
            return format!(
                "{{\"ok\":false,\"scene\":\"unchanged\",\"code\":{:?},\"first_error_step\":1,\"step\":1,\"changed\":0,\"file\":{:?},\"staged_readback\":{:?},\"readback\":{:?},\"recovery\":{:?}}}",
                code.unwrap_or("io_failed"),
                file,
                staged,
                readback,
                recovery(code.unwrap_or("io_failed"))
            );
        }
        format!(
            "{{\"ok\":true,\"scene\":\"unchanged\",\"changed\":0,\"at\":{{{:?}: {}}},\"file\":{:?},\"staged_readback\":{:?},\"readback\":{:?},\"path\":{:?},\"verify\":{:?}}}",
            id,
            rev,
            file,
            staged,
            readback,
            path.display(),
            verify
        )
    }

    fn status_body(&self, status: Status, fallback_step: usize) -> String {
        match status {
            Status::Committed(commit) | Status::TimedOutAfterCommit(commit) => {
                let tx = commit.tx_id.to_string();
                let revisions = commit
                    .revisions
                    .iter()
                    .filter_map(|(handle, rev)| {
                        self.store
                            .as_ref()?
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
        self.receipts.insert(key, Receipt { fingerprint, body });
    }
}

fn first_unsupported_step(steps: &[plan::Step]) -> usize {
    steps
        .iter()
        .position(|step| matches!(step.command.op, Op::Simplify | Op::Tint))
        .map_or(1, |index| index + 1)
}

fn first_step(steps: &[plan::Step], op: Op) -> usize {
    steps
        .iter()
        .position(|step| step.command.op == op)
        .map_or(1, |index| index + 1)
}

fn make_selection(
    root: &std::sync::Arc<energon_domain::Root<energon_domain::Mesh, energon_domain::Gaussians>>,
    handle: energon_domain::selection::ObjectHandle,
    step: &plan::Step,
) -> Result<FrozenSelection, &'static str> {
    let [A::Domain(domain), A::Predicate { field, cmp, value }] = step.args.as_slice() else {
        return Err("bad_args");
    };
    let domain = match domain {
        registry::Domain::Vertex => SelectionDomain::Vertex,
        registry::Domain::Face => SelectionDomain::Face,
        registry::Domain::Splat => SelectionDomain::Gaussian,
        registry::Domain::Edge => return Err("unsupported"),
    };
    let mut index = SelectionIndex::at(root, handle, domain).map_err(|_| "bad_args")?;
    let attribute = match (field.as_str(), domain) {
        ("opacity", SelectionDomain::Gaussian) => Attribute::Opacity,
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
    index
        .preview(&Predicate::Compare(attribute, cmp, *value))
        .map_err(|_| "bad_args")
}

fn execute_real_step(
    editor: &mut Editor<'_, '_, energon_domain::Mesh, energon_domain::Gaussians>,
    step: &plan::Step,
    handle: energon_domain::selection::ObjectHandle,
    selection: Option<&FrozenSelection>,
    root: &std::sync::Arc<energon_domain::Root<energon_domain::Mesh, energon_domain::Gaussians>>,
    changed: u64,
) -> Result<(), energon_domain::Fault> {
    match step.command.op {
        Op::On | Op::Load | Op::Select | Op::Use | Op::Rebind | Op::When => Ok(()),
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
            let Object::Mesh(mesh) = root
                .state()
                .objects()
                .get(handle)
                .map_err(energon_domain::Fault::Storage)?
            else {
                return Err(energon_domain::Fault::InvalidField);
            };
            for row in mesh.vertices().iter() {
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
            let mut deleted = 0;
            for row in selection.members().iter() {
                if editor.delete_splat(row)? {
                    deleted += 1;
                }
            }
            if deleted == 0 {
                return Err(energon_domain::Fault::AssertFailed);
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
                    Object::Gaussians(g) => g.active().iter().collect(),
                    Object::Mesh(_) => return Err(energon_domain::Fault::InvalidField),
                }
            };
            for row in rows {
                editor.write(energon_domain::Field::OpacityLogit, row, logit)?;
            }
            Ok(())
        }
        Op::Assert => {
            let [A::Metric(metric), A::Compare(cmp), limit] = step.args.as_slice() else {
                return Err(energon_domain::Fault::InvalidPlan);
            };
            let actual = metric_value_real(root, handle, metric.name, selection, changed);
            if actual
                .zip(argument_number(limit))
                .is_some_and(|(a, b)| !compare(a, *cmp, b))
            {
                Err(energon_domain::Fault::AssertFailed)
            } else if actual.is_none() {
                Err(energon_domain::Fault::InvalidField)
            } else {
                Ok(())
            }
        }
        Op::Simplify | Op::Tint | Op::PublishFile => Err(energon_domain::Fault::InvalidField),
    }
}

fn metric_value_real(
    root: &std::sync::Arc<energon_domain::Root<energon_domain::Mesh, energon_domain::Gaussians>>,
    handle: energon_domain::selection::ObjectHandle,
    name: &str,
    selection: Option<&FrozenSelection>,
    changed: u64,
) -> Option<f64> {
    let object = root.state().objects().get(handle).ok()?;
    let count = root.state().active_count(handle)? as f64;
    let selected = selection.map(|s| s.members().len() as f64);
    match (name, object) {
        ("vertices", Object::Mesh(_)) | ("splats", Object::Gaussians(_)) => Some(count),
        ("faces", Object::Mesh(mesh)) => Some(mesh.faces().iter().count() as f64),
        ("changed", _) => Some(changed as f64),
        ("fraction", _) => selected.map(|n| n / count.max(1.0)),
        _ => None,
    }
}

fn changed_count(
    step: &plan::Step,
    selection: Option<&FrozenSelection>,
    root: &std::sync::Arc<energon_domain::Root<energon_domain::Mesh, energon_domain::Gaussians>>,
    handle: energon_domain::selection::ObjectHandle,
) -> u64 {
    match step.command.op {
        Op::MoveSelectionX | Op::Delete => selection.map_or(0, |s| s.members().len() as u64),
        Op::MoveX => root.state().active_count(handle).unwrap_or(0) as u64,
        Op::Opacity => {
            if matches!(
                step.args.first(),
                Some(A::Scope(registry::Scope::Selection))
            ) {
                selection.map_or(0, |s| s.members().len() as u64)
            } else {
                root.state().active_count(handle).unwrap_or(0) as u64
            }
        }
        Op::Rename => 1,
        _ => 0,
    }
}

fn failure_code(failure: &energon_domain::Failure) -> (&'static str, usize) {
    let code = match failure.fault {
        energon_domain::Fault::History(error) => error.protocol_code(),
        energon_domain::Fault::KeyConflict => "key_conflict",
        energon_domain::Fault::SessionExpired => "session_expired",
        energon_domain::Fault::NonAtomic => "non_atomic",
        energon_domain::Fault::StaleRev => "stale_rev",
        energon_domain::Fault::ResourceLimit => "resource_limit",
        energon_domain::Fault::Cancelled => "cancelled",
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
            ExitCode::SUCCESS
        }
        (None, None) => cli_jsonl(),
        _ => {
            eprintln!("Usage: {name} --version | --self-check | [inspect|eval|tx|output] JSON");
            ExitCode::FAILURE
        }
    }
}
fn cli_jsonl() -> ExitCode {
    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        return ExitCode::FAILURE;
    }
    let mut d = Hub::default();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in input.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(v) = parse_value(line) else {
            let _ = writeln!(out, "{}", error_receipt("bad_args", 1));
            continue;
        };
        let Ok(obj) = v.object() else {
            let _ = writeln!(out, "{}", error_receipt("bad_args", 1));
            continue;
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
        let _ = writeln!(out, "{}", d.dispatch(session, tool, &args));
    }
    ExitCode::SUCCESS
}
pub fn run_mcp() -> ExitCode {
    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        return ExitCode::FAILURE;
    }
    let mut d = Hub::default();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in input.lines().filter(|line| !line.trim().is_empty()) {
        let reply = mcp_line(&mut d, line);
        if !reply.is_empty() {
            let _ = writeln!(out, "{reply}");
        }
    }
    ExitCode::SUCCESS
}
fn mcp_line(d: &mut Hub, line: &str) -> String {
    let Ok(v) = parse_value(line) else {
        return rpc_error("null", -32700, "Parse error");
    };
    let Ok(o) = v.object() else {
        return rpc_error("null", -32600, "Invalid Request");
    };
    let id = o.get("id").map(value_json).unwrap_or_else(|| "null".into());
    let method = o.get("method").and_then(|v| v.text().ok()).unwrap_or("");
    let params = o.get("params").and_then(|v| v.object().ok());
    let session = params
        .and_then(|p| p.get("session").or_else(|| p.get("sessionId")))
        .and_then(|v| v.text().ok())
        .unwrap_or("mcp");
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
            let is_error = body.contains("\"ok\":false");
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"isError\":{},\"structuredContent\":{},\"content\":[{{\"type\":\"text\",\"text\":{:?}}}]}}}}",
                id, is_error, body, body
            )
        }
        _ => rpc_error(&id, -32601, "Method not found"),
    }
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
fn value_json(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut s = String::from("{");
            for (i, (k, v)) in o.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&format!("{:?}:{}", k, value_json(v)));
            }
            s.push('}');
            s
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(value_json).collect::<Vec<_>>().join(",")
        ),
        Value::String(s) => format!("{:?}", s),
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
    format!(
        "{{\"ok\":false,\"scene\":{:?},\"code\":{:?},\"first_error_step\":{},\"step\":{},\"changed\":0,\"recovery\":{:?}}}",
        scene,
        code,
        step,
        step,
        recovery(code)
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
        "assert_failed" => "inspect witness and revise the assertion",
        "key_conflict" => "inspect the original receipt and choose a new key",
        "resource_limit" => "reduce the plan or available budget",
        "empty_selection" => "inspect the selection and choose a non-empty target",
        "history_conflict" => "inspect the current history head and retry with a new key",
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
fn tools_array() -> &'static str {
    &TOOLS_JSON[9..TOOLS_JSON.len() - 1]
}
fn argument_number(value: &A) -> Option<f64> {
    match value {
        A::Count(n) => Some(*n as f64),
        A::Metres(n) | A::Scalar(n) => Some(*n),
        A::Ratio {
            numerator,
            denominator,
        } => Some(*numerator as f64 / *denominator as f64),
        _ => None,
    }
}
fn compare(actual: f64, cmp: Comparison, expected: f64) -> bool {
    match cmp {
        Comparison::Eq => actual == expected,
        Comparison::Ne => actual != expected,
        Comparison::Lt => actual < expected,
        Comparison::Le => actual <= expected,
        Comparison::Gt => actual > expected,
        Comparison::Ge => actual >= expected,
    }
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

#[cfg(test)]
mod output_state_tests {
    use super::{file_state_name, readback_name};
    use energon_domain::output::{FileState, Readback};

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
}
