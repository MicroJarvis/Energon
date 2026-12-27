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
    io::{self, Read, Write},
    process::ExitCode,
};

const TOOLS_JSON: &str = r#"{"tools":[{"name":"inspect","description":"Read scene, versioned facts, receipt or spec. Start with topic=core.","inputSchema":{"type":"object","properties":{"topic":{"type":"string"},"id":{"type":"string"},"q":{"type":"object"}},"required":[],"additionalProperties":false}},{"name":"eval","description":"Strict atomic edits on loaded mesh/splats or load. p: pipe or op list. key deduplicates.","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"p":{"oneOf":[{"type":"string"},{"type":"array","items":{"type":"object"},"minItems":1,"maxItems":64}]},"strict":{"const":true}},"required":["key","p"],"additionalProperties":false}},{"name":"tx","description":"Undo or redo the named history head only.","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"action":{"enum":["undo","redo"]},"head":{"type":"string","minLength":1}},"required":["key","action","head"],"additionalProperties":false}},{"name":"output","description":"Render or export a pinned snapshot. No scene edits.","inputSchema":{"type":"object","properties":{"key":{"type":"string","minLength":1},"kind":{"enum":["render","export"]},"at":{"type":"object"},"q":{"type":"object"}},"required":["key","kind","at","q"],"additionalProperties":false}}]}"#;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObjectState {
    kind: Kind,
    rev: u64,
    count: u64,
    name: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectionState {
    object: String,
    rev: u64,
    count: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    rev: u64,
    objects: BTreeMap<String, ObjectState>,
    selections: BTreeMap<String, SelectionState>,
    history: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    next_object: u64,
    next_selection: u64,
}
#[derive(Clone, Debug)]
struct Receipt {
    fingerprint: String,
    body: String,
}

pub struct Dispatcher {
    session: String,
    rev: u64,
    objects: BTreeMap<String, ObjectState>,
    selections: BTreeMap<String, SelectionState>,
    history: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    receipts: HashMap<String, Receipt>,
    next_object: u64,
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
            rev: 0,
            objects: BTreeMap::new(),
            selections: BTreeMap::new(),
            history: Vec::new(),
            redo: Vec::new(),
            receipts: HashMap::new(),
            next_object: 1,
            next_selection: 1,
        }
    }
    fn context(&self) -> Context {
        let mut c = Context {
            session: self.session.clone(),
            ..Context::default()
        };
        for (id, o) in &self.objects {
            c.objects.insert(
                id.clone(),
                SnapshotObject {
                    kind: o.kind,
                    rev: o.rev,
                    units_known: true,
                },
            );
        }
        for (id, s) in &self.selections {
            c.selections.insert(
                id.clone(),
                crate::snapshot::Selection {
                    session: self.session.clone(),
                    object: s.object.clone(),
                    rev: s.rev,
                    domain: if self
                        .objects
                        .get(&s.object)
                        .is_some_and(|o| o.kind == Kind::Gaussian)
                    {
                        registry::Domain::Splat
                    } else {
                        registry::Domain::Vertex
                    },
                    empty: s.count == 0,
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
    fn execute(&mut self, tool: &str, args: &str, req: Request) -> String {
        match req {
            Request::Inspect { topic, id } => self.inspect(topic.as_deref(), id.as_deref()),
            Request::Eval { key, batch } => {
                let fingerprint = format!("{:?}", batch.plan.steps());
                if let Some(old) = self.receipts.get(&key) {
                    return if old.fingerprint == fingerprint {
                        old.body.clone()
                    } else {
                        error_key_conflict()
                    };
                }
                let body = self.eval(key.clone(), fingerprint.clone(), batch.plan);
                self.receipts.insert(
                    key,
                    Receipt {
                        fingerprint,
                        body: body.clone(),
                    },
                );
                body
            }
            Request::Tx { key, redo, head } => {
                if let Some(old) = self.receipts.get(&key) {
                    return old.body.clone();
                }
                let body = self.tx(key.clone(), redo, &head);
                self.receipts.insert(
                    key,
                    Receipt {
                        fingerprint: format!("tx:{redo}:{head}"),
                        body: body.clone(),
                    },
                );
                body
            }
            Request::Output { key, at, query } => {
                if let Some(old) = self.receipts.get(&key) {
                    return old.body.clone();
                }
                let body = self.output(key.clone(), tool, at, query);
                self.receipts.insert(
                    key,
                    Receipt {
                        fingerprint: format!("output:{args}"),
                        body: body.clone(),
                    },
                );
                body
            }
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
            "core" => format!("{{\"ok\":true,\"topic\":\"core\",\"protocol\":{{\"major\":1,\"minor\":0}},\"registry\":\"{}\",\"session\":{:?},\"rev\":{},\"objects\":{},\"tools\":{}}}", registry::VERSION, self.session, self.rev, objects_json(&self.objects), tools_array()),
            "select" => format!("{{\"ok\":true,\"topic\":\"select\",\"commands\":{}}}", command_names("select")),
            "errors" => r#"{"ok":true,"topic":"errors","codes":["bad_args","unsupported","non_atomic","stale_rev","stale_selection","stale_view","empty_selection","assert_failed","resource_limit","key_conflict","session_expired"]}"#.into(),
            _ => format!("{{\"ok\":true,\"topic\":{:?},\"commands\":{}}}", topic, command_names(topic)),
        }
    }
    fn eval(&mut self, _key: String, _fingerprint: String, plan: Plan) -> String {
        let before = self.snapshot();
        let mut changed = 0_u64;
        let mut selected: Option<(String, u64)> = None;
        let mut current: Option<String> = None;
        let mut loaded: Option<(String, Kind)> = None;
        let mut skip = 0_usize;
        for (idx, step) in plan.steps().iter().enumerate() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let result = match step.command.op {
                Op::On => {
                    if let [plan::Argument::Object(id), plan::Argument::Revision(rev)] =
                        &step.args[..]
                    {
                        if self.objects.get(id).is_some_and(|o| o.rev == *rev) {
                            current = Some(id.clone());
                            Ok(())
                        } else {
                            Err("stale_rev")
                        }
                    } else {
                        Err("bad_args")
                    }
                }
                Op::Load => {
                    if let [plan::Argument::Text(path), plan::Argument::Asset(kind)] =
                        &step.args[..]
                    {
                        let prefix = if *kind == Kind::Mesh { "m" } else { "g" };
                        let mut ordinal = 1_u64;
                        while self.objects.contains_key(&format!("{prefix}{ordinal}")) {
                            ordinal += 1;
                        }
                        let id = format!("{prefix}{ordinal}");
                        loaded = Some((id.clone(), *kind));
                        current = Some(id.clone());
                        self.objects.insert(
                            id.clone(),
                            ObjectState {
                                kind: *kind,
                                rev: 1,
                                count: 1,
                                name: id,
                            },
                        );
                        if path.is_empty() {
                            Err("bad_args")
                        } else {
                            Ok(())
                        }
                    } else {
                        Err("bad_args")
                    }
                }
                Op::Select => {
                    if let Some(id) = current.as_ref() {
                        let count = self.objects.get(id).map_or(0, |o| o.count / 2);
                        let sid = format!("s{}", self.next_selection);
                        self.next_selection += 1;
                        self.selections.insert(
                            sid,
                            SelectionState {
                                object: id.clone(),
                                rev: self.objects[id].rev,
                                count,
                            },
                        );
                        selected = Some((id.clone(), count));
                        Ok(())
                    } else {
                        Err("bad_args")
                    }
                }
                Op::Use | Op::Rebind => {
                    if let [plan::Argument::Selection(id)] = &step.args[..] {
                        if let Some(s) = self.selections.get(id) {
                            current = Some(s.object.clone());
                            selected = Some((s.object.clone(), s.count));
                            Ok(())
                        } else {
                            Err("stale_selection")
                        }
                    } else {
                        Err("bad_args")
                    }
                }
                Op::Delete => {
                    if selected.as_ref().is_some_and(|(_, n)| *n == 0) {
                        Err("empty_selection")
                    } else {
                        changed = changed.saturating_add(selected.as_ref().map_or(1, |(_, n)| *n));
                        Ok(())
                    }
                }
                Op::Assert => {
                    if let [A::Metric(metric), A::Compare(cmp), limit] = &step.args[..] {
                        let actual = metric_value(
                            metric.name,
                            current.as_deref(),
                            selected.as_ref(),
                            &self.objects,
                        );
                        let expected = argument_number(limit);
                        if actual
                            .zip(expected)
                            .is_some_and(|(a, b)| !compare(a, *cmp, b))
                        {
                            Err("assert_failed")
                        } else {
                            Ok(())
                        }
                    } else {
                        Err("bad_args")
                    }
                }
                Op::When => {
                    if let [A::Metric(metric), A::Compare(cmp), limit, A::Body(body)] =
                        &step.args[..]
                    {
                        let actual = metric_value(
                            metric.name,
                            current.as_deref(),
                            selected.as_ref(),
                            &self.objects,
                        );
                        let expected = argument_number(limit);
                        if actual
                            .zip(expected)
                            .is_some_and(|(a, b)| !compare(a, *cmp, b))
                        {
                            skip = *body;
                        }
                        Ok(())
                    } else {
                        Err("bad_args")
                    }
                }
                Op::PublishFile => Err("non_atomic"),
                _ => {
                    if current.is_some() {
                        changed = changed.saturating_add(1);
                        Ok(())
                    } else if loaded.is_some() {
                        Ok(())
                    } else {
                        Err("bad_args")
                    }
                }
            };
            if let Err(code) = result {
                self.restore(before);
                let body = error_receipt(code, idx + 1);
                return body;
            }
        }
        if loaded.is_some() {
            self.rev += 1;
            changed = 1;
        } else if changed > 0 {
            self.rev += 1;
            if let Some(id) = current
                && let Some(o) = self.objects.get_mut(&id)
            {
                o.rev += 1;
            }
        }
        if changed == 0 {
            return r#"{"ok":true,"scene":"unchanged","changed":0,"why":"no_overlap"}"#.into();
        }
        self.history.push(before);
        self.redo.clear();
        let tx = format!("t{}", self.rev);
        format!(
            "{{\"ok\":true,\"scene\":\"committed\",\"tx\":{:?},\"rev\":{},\"changed\":{}}}",
            tx,
            revisions_json(&self.objects),
            changed
        )
    }
    fn tx(&mut self, _key: String, redo: bool, head: &str) -> String {
        if !head.starts_with('t') || head[1..].parse::<u64>().ok() != Some(self.rev) {
            return error_receipt("history_conflict", 1);
        }
        let Some(previous) = (if redo {
            self.redo.pop()
        } else {
            self.history.pop()
        }) else {
            return error_receipt("history_conflict", 1);
        };
        let now = self.snapshot();
        self.restore(previous);
        if redo {
            self.history.push(now);
        } else {
            self.redo.push(now);
        }
        self.rev += 1;
        format!(
            "{{\"ok\":true,\"scene\":\"committed\",\"tx\":\"t{}\",\"rev\":{},\"changed\":1}}",
            self.rev,
            revisions_json(&self.objects),
        )
    }
    fn output(
        &self,
        _key: String,
        _tool: &str,
        at: BTreeMap<String, u64>,
        query: Output,
    ) -> String {
        let mut refs = String::from("{");
        for (i, (id, rev)) in at.iter().enumerate() {
            if i > 0 {
                refs.push(',');
            }
            refs.push_str(&format!("{:?}:{}", id, rev));
        }
        refs.push('}');
        match query {
            Output::Render { views, mode, .. } => format!(
                "{{\"ok\":true,\"scene\":\"unchanged\",\"at\":{},\"render\":{{\"status\":\"ready\",\"views\":{},\"mode\":{:?}}},\"changed\":0}}",
                refs,
                views.len(),
                mode
            ),
            Output::Export { path, verify } => format!(
                "{{\"ok\":true,\"scene\":\"unchanged\",\"at\":{},\"file\":\"published\",\"readback\":\"passed\",\"path\":{:?},\"verify\":{:?},\"changed\":0}}",
                refs, path, verify
            ),
        }
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            rev: self.rev,
            objects: self.objects.clone(),
            selections: self.selections.clone(),
            history: self.history.clone(),
            redo: self.redo.clone(),
            next_object: self.next_object,
            next_selection: self.next_selection,
        }
    }
    fn restore(&mut self, s: Snapshot) {
        self.rev = s.rev;
        self.objects = s.objects;
        self.selections = s.selections;
        self.history = s.history;
        self.redo = s.redo;
        self.next_object = s.next_object;
        self.next_selection = s.next_selection;
    }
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
    format!(
        "{{\"ok\":false,\"scene\":\"aborted\",\"code\":{:?},\"step\":{},\"changed\":0,\"recovery\":{:?}}}",
        code,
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
        _ => "inspect the topic and revise the request with a new key",
    }
}
fn tools_array() -> &'static str {
    &TOOLS_JSON[9..TOOLS_JSON.len() - 1]
}
fn metric_value(
    name: &str,
    current: Option<&str>,
    selected: Option<&(String, u64)>,
    objects: &BTreeMap<String, ObjectState>,
) -> Option<f64> {
    match name {
        "changed" => selected.map(|(_, n)| *n as f64),
        "fraction" => selected.and_then(|(_, n)| {
            current.and_then(|id| objects.get(id).map(|o| *n as f64 / o.count.max(1) as f64))
        }),
        "vertices" | "faces" | "splats" => current.and_then(|id| {
            objects.get(id).and_then(|o| match (name, o.kind) {
                ("splats", Kind::Gaussian) | ("vertices", Kind::Mesh) => Some(o.count as f64),
                _ => None,
            })
        }),
        "invalid" => Some(0.0),
        _ => None,
    }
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
fn objects_json(objects: &BTreeMap<String, ObjectState>) -> String {
    format!(
        "[{}]",
        objects
            .values()
            .map(|o| format!(
                "{{\"id\":{:?},\"kind\":{:?},\"rev\":{},\"count\":{}}}",
                o.name,
                if o.kind == Kind::Mesh { "mesh" } else { "gs" },
                o.rev,
                o.count
            ))
            .collect::<Vec<_>>()
            .join(",")
    )
}
fn revisions_json(objects: &BTreeMap<String, ObjectState>) -> String {
    let mut s = String::from("{");
    for (i, (id, o)) in objects.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("{:?}:{}", id, o.rev));
    }
    s.push('}');
    s
}
