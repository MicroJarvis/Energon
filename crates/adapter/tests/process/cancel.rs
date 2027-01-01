//! Shared CLI JSONL and MCP JSON-RPC real-process cancellation dialogue.
//! Every test directly launches the delivered binary (`energon` or `energon-mcp`).
#[allow(dead_code)]
#[path = "../../src/json.rs"]
mod json;
use json::{Reader, Value};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    BeforeWrite,
    Staged,
    Committed,
}

const QUEUED_MESH_VERTICES: usize = 100_000;
const STAGED_WORK_VERTICES: usize = 250_000;
const STAGED_CPU_DELTA_MS: u64 = 30;
const STAGED_WAIT_TIMEOUT: Duration = Duration::from_secs(15);

static UNIQUE: AtomicU64 = AtomicU64::new(0);

fn unique_path(label: &str, ext: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = UNIQUE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "energon-cancel-{label}-{}-{nonce}-{seq}.{ext}",
        std::process::id()
    ))
}

fn mesh_ply_vertices(count: usize) -> Vec<u8> {
    assert!(count >= 3);
    let header = format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {count}\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n"
    );
    let mut bytes = Vec::with_capacity(header.len() + count * 12 + 13);
    bytes.extend_from_slice(header.as_bytes());
    for value in [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.resize(bytes.len() + (count - 3) * 12, 0);
    bytes.push(3);
    for index in [0_i32, 1, 2] {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    bytes
}

fn parse_ps_time_ms(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (days, rest) = match trimmed.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, trimmed),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (hours, minutes, sec_str) = match parts.as_slice() {
        [m, s] => (0, m.parse::<u64>().ok()?, *s),
        [h, m, s] => (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?, *s),
        _ => return None,
    };
    let (secs, millis) = match sec_str.split_once('.') {
        Some((s, frac)) => {
            let s = s.parse::<u64>().ok()?;
            let mut ms_str: String = frac.chars().take(3).collect();
            while ms_str.len() < 3 {
                ms_str.push('0');
            }
            (s, ms_str.parse::<u64>().ok()?)
        }
        None => (sec_str.parse::<u64>().ok()?, 0),
    };
    Some((((days * 24 + hours) * 60 + minutes) * 60 + secs) * 1000 + millis)
}

fn child_cpu_ms(pid: u32) -> Option<u64> {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "time="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    parse_ps_time_ms(&text)
}

fn wait_for_cpu_progress(pid: u32, baseline_ms: u64, delta_ms: u64) {
    let start = Instant::now();
    loop {
        if let Some(now) = child_cpu_ms(pid)
            && now >= baseline_ms.saturating_add(delta_ms)
        {
            return;
        }
        assert!(
            start.elapsed() < STAGED_WAIT_TIMEOUT,
            "timed out waiting for child {pid} to execute >= {delta_ms}ms CPU"
        );
        thread::yield_now();
    }
}

#[cfg(unix)]
fn create_fifo(path: &Path) {
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success(), "mkfifo failed for {}", path.display());
}

struct Client {
    child: Child,
    out: BufReader<ChildStdout>,
    mcp: bool,
    cleanup: Vec<PathBuf>,
    id: usize,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for path in &self.cleanup {
            let _ = fs::remove_file(path);
        }
    }
}

impl Client {
    fn new(bin: &str) -> Self {
        let mcp = bin.ends_with("-mcp");
        let mut child = Command::new(bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            out,
            mcp,
            cleanup: Vec::new(),
            id: 0,
        }
    }

    fn track(&mut self, path: PathBuf) -> PathBuf {
        self.cleanup.push(path.clone());
        path
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        assert_ne!(self.out.read_line(&mut line).unwrap(), 0);
        line.trim_end().to_owned()
    }

    fn format_call(&self, id: usize, tool: &str, args: &str) -> String {
        if self.mcp {
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"session":"cancel","name":"{tool}","arguments":{args}}}}}"#
            )
        } else {
            format!(r#"{{"session":"cancel","tool":"{tool}","args":{args}}}"#)
        }
    }

    fn format_cancel(&self, request_id: usize, key: &str) -> String {
        if self.mcp {
            format!(
                r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"session":"cancel","requestId":{request_id},"reason":{{"code":"cancelled"}}}}}}"#
            )
        } else {
            format!(r#"{{"session":"cancel","control":{{"key":"{key}","action":"cancel"}}}}"#)
        }
    }

    fn write_raw(&mut self, payload: &str) {
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(payload.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn send(&mut self, tool: &str, args: &str) -> usize {
        self.id += 1;
        let id = self.id;
        let row = self.format_call(id, tool, args);
        self.write_raw(&format!("{row}\n"));
        id
    }

    fn cancel(&mut self, request_id: usize, key: &str) {
        let row = self.format_cancel(request_id, key);
        self.write_raw(&format!("{row}\n"));
    }

    fn read_id(&mut self, expected_id: usize) -> Value {
        let line = self.line();
        let value = Reader(&line)
            .envelope()
            .unwrap_or_else(|e| panic!("{e:?} {line}"));
        if !self.mcp {
            return value;
        }
        let rpc = value.object().unwrap();
        assert_eq!(rpc["id"], Value::Number(expected_id.to_string()));
        let result = rpc["result"].object().unwrap();
        let body = &result["structuredContent"];
        if body.object().unwrap()["ok"] == Value::Bool(false) {
            assert_eq!(result["isError"], Value::Bool(true));
        }
        body.clone()
    }

    fn read(&mut self) -> Value {
        self.read_id(self.id)
    }

    fn inspect(&mut self, args: &str) -> Value {
        self.send("inspect", args);
        self.read()
    }

    fn snapshot(&mut self) -> [Value; 3] {
        let snapshot = [
            self.inspect("{}"),
            self.inspect(r#"{"topic":"history"}"#),
            self.inspect(r#"{"topic":"mesh.health","id":"m1"}"#),
        ];
        for value in &snapshot {
            assert_eq!(
                value.object().unwrap()["ok"],
                Value::Bool(true),
                "{value:?}"
            );
        }
        assert_eq!(snapshot[0].object().unwrap()["topic"].text(), Ok("core"));
        snapshot
    }
}

fn format_plan(pipe: bool, path: &Path) -> (String, String) {
    let display = path.display();
    if pipe {
        (
            format!("{:?}", format!(r#"load({display:?},"mesh")"#)),
            format!("{:?}", r#"on("m1",1)|move_x("1mm")|move_x("1mm")"#),
        )
    } else {
        let load = format!(r#"[{{"op":"load","args":[{display:?},"mesh"]}}]"#);
        let edit = r#"[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]},{"op":"move_x","args":["1mm"]}]"#;
        (load, edit.to_owned())
    }
}

fn check_before_write(bin: &str) {
    let payload_bytes = mesh_ply_vertices(QUEUED_MESH_VERTICES);
    for pipe in [false, true] {
        let mut c = Client::new(bin);
        let source = c.track(unique_path("before", "ply"));
        #[cfg(unix)]
        create_fifo(&source);
        #[cfg(not(unix))]
        fs::write(&source, &payload_bytes).unwrap();

        let (load, edit) = format_plan(pipe, &source);
        let load_id = c.send("eval", &format!(r#"{{"key":"load","p":{load}}}"#));

        // Opening the FIFO write end blocks until the real child binary enters
        // fs::read() inside load_assets, so the queued edit + cancel batch is
        // guaranteed to arrive while the executor is still busy with load.
        #[cfg(unix)]
        let mut fifo_writer = OpenOptions::new().write(true).open(&source).unwrap();

        let edit_id = {
            c.id += 1;
            c.id
        };
        let history_id = {
            c.id += 1;
            c.id
        };
        let batch = format!(
            "{}\n{}\n{}\n",
            c.format_call(
                edit_id,
                "eval",
                &format!(r#"{{"key":"cancel-key","p":{edit}}}"#)
            ),
            c.format_cancel(edit_id, "cancel-key"),
            c.format_call(history_id, "inspect", r#"{"topic":"history"}"#),
        );
        c.write_raw(&batch);

        #[cfg(unix)]
        {
            fifo_writer.write_all(&payload_bytes).unwrap();
            drop(fifo_writer);
        }

        let load_reply = c.read_id(load_id);
        assert_eq!(
            load_reply.object().unwrap()["scene"].text(),
            Ok("unchanged")
        );

        let rejected = c.read_id(edit_id);
        let body = rejected.object().unwrap();
        assert_eq!(body["ok"], Value::Bool(false), "{rejected:?}");
        assert_eq!(body["scene"].text(), Ok("aborted"), "{rejected:?}");
        assert_eq!(body["code"].text(), Ok("cancelled"), "{rejected:?}");
        assert_eq!(body["changed"].number(), Ok("0"), "{rejected:?}");
        assert_eq!(body["first_error_step"].number(), Ok("1"), "{rejected:?}");
        assert_eq!(body["step"].number(), Ok("1"), "{rejected:?}");

        let history = c.read_id(history_id);
        assert_eq!(history.object().unwrap()["ok"], Value::Bool(true));
        assert_eq!(history.object().unwrap()["undo"].number(), Ok("0"));
        assert_eq!(history.object().unwrap()["redo"].number(), Ok("0"));

        assert_eq!(
            c.inspect(r#"{"topic":"receipt","id":"cancel-key"}"#),
            rejected
        );
        let before = c.snapshot();
        assert_eq!(before[0].object().unwrap()["rev"].number(), Ok("0"));
        assert_eq!(before[1].object().unwrap()["undo"].number(), Ok("0"));
        assert_eq!(before[1].object().unwrap()["redo"].number(), Ok("0"));

        c.send("eval", &format!(r#"{{"key":"fresh","p":{edit}}}"#));
        let commit = c.read();
        let commit_body = commit.object().unwrap();
        assert_eq!(commit_body["scene"].text(), Ok("committed"));
        assert_eq!(commit_body["rev"].number(), Ok("1"));
        assert_eq!(commit_body["tx"].text(), Ok("t1"));
        assert_eq!(
            commit_body["revisions"].object().unwrap()["m1"].number(),
            Ok("2")
        );
        let after = c.snapshot();
        assert_eq!(after[1].object().unwrap()["undo"].number(), Ok("1"));
        assert_eq!(after[1].object().unwrap()["redo"].number(), Ok("0"));
        assert_ne!(after[2], before[2]);
        drop(c.child.stdin.take());
        assert!(c.child.wait().unwrap().success());
    }
}

fn check_staged(bin: &str) {
    let small_bytes = mesh_ply_vertices(3);
    let large_bytes = mesh_ply_vertices(STAGED_WORK_VERTICES);
    for pipe in [false, true] {
        let mut c = Client::new(bin);
        let small = c.track(unique_path("staged-small", "ply"));
        let large = c.track(unique_path("staged-large", "ply"));
        fs::write(&small, &small_bytes).unwrap();
        fs::write(&large, &large_bytes).unwrap();

        let (load_plan, heavy_edit, fresh_edit) = if pipe {
            let load = format!(
                "{:?}",
                format!(
                    r#"load({:?},"mesh")|load({:?},"mesh")"#,
                    small.display(),
                    large.display()
                )
            );
            let moves = ["move_x(\"1um\")"; 61].join("|");
            let heavy = format!(
                "{:?}",
                format!(r#"on("m1",1)|move_x("1mm")|on("m2",1)|{moves}"#)
            );
            let fresh = format!("{:?}", r#"on("m1",1)|move_x("1mm")|move_x("1mm")"#);
            (load, heavy, fresh)
        } else {
            let load = format!(
                r#"[{{"op":"load","args":[{:?},"mesh"]}},{{"op":"load","args":[{:?},"mesh"]}}]"#,
                small.display(),
                large.display()
            );
            let mut ops = String::from(
                r#"{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]},{"op":"on","args":["m2",1]}"#,
            );
            for _ in 0..61 {
                ops.push_str(r#",{"op":"move_x","args":["1um"]}"#);
            }
            let heavy = format!("[{ops}]");
            let fresh = r#"[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]},{"op":"move_x","args":["1mm"]}]"#.to_owned();
            (load, heavy, fresh)
        };

        c.send("eval", &format!(r#"{{"key":"load","p":{load_plan}}}"#));
        assert_eq!(c.read().object().unwrap()["scene"].text(), Ok("unchanged"));
        let before = c.snapshot();
        let cpu_before = child_cpu_ms(c.child.id()).unwrap();

        let edit_id = c.send(
            "eval",
            &format!(r#"{{"key":"cancel-key","p":{heavy_edit}}}"#),
        );
        // Step 1+2 mutate the 3-vertex mesh m1 in microseconds; waiting for
        // real child CPU execution guarantees m1's write is staged and the
        // executor is inside m2's multi-second loop before cancelling.
        wait_for_cpu_progress(c.child.id(), cpu_before, STAGED_CPU_DELTA_MS);
        c.cancel(edit_id, "cancel-key");

        let rejected = c.read_id(edit_id);
        let body = rejected.object().unwrap();
        assert_eq!(body["ok"], Value::Bool(false), "{rejected:?}");
        assert_eq!(body["scene"].text(), Ok("rolled_back"), "{rejected:?}");
        assert_eq!(body["code"].text(), Ok("cancelled"), "{rejected:?}");
        assert_eq!(body["changed"].number(), Ok("0"), "{rejected:?}");
        let step: usize = body["first_error_step"].number().unwrap().parse().unwrap();
        assert!(
            step >= 3,
            "expected cancel after staged write, got {rejected:?}"
        );
        assert_eq!(body["step"].number(), Ok(step.to_string().as_str()));

        assert_eq!(
            c.inspect(r#"{"topic":"receipt","id":"cancel-key"}"#),
            rejected
        );
        assert_eq!(c.snapshot(), before);

        c.send("eval", &format!(r#"{{"key":"fresh","p":{fresh_edit}}}"#));
        let commit = c.read();
        let commit_body = commit.object().unwrap();
        assert_eq!(commit_body["scene"].text(), Ok("committed"));
        assert_eq!(commit_body["rev"].number(), Ok("1"));
        assert_eq!(commit_body["tx"].text(), Ok("t1"));
        assert_eq!(
            commit_body["revisions"].object().unwrap()["m1"].number(),
            Ok("2")
        );
        let after = c.snapshot();
        assert_eq!(after[1].object().unwrap()["undo"].number(), Ok("1"));
        assert_eq!(after[1].object().unwrap()["redo"].number(), Ok("0"));
        assert_ne!(after[2], before[2]);
        drop(c.child.stdin.take());
        assert!(c.child.wait().unwrap().success());
    }
}

fn check_committed(bin: &str) {
    for pipe in [false, true] {
        let mut c = Client::new(bin);
        let input = c.track(super::fixture_path("cancel"));
        let (load, edit) = format_plan(pipe, &input);
        c.send("eval", &format!(r#"{{"key":"load","p":{load}}}"#));
        assert_eq!(c.read().object().unwrap()["scene"].text(), Ok("unchanged"));
        let before = c.snapshot();

        let edit_id = c.send("eval", &format!(r#"{{"key":"cancel-key","p":{edit}}}"#));
        let commit = c.read_id(edit_id);
        c.cancel(edit_id, "cancel-key");
        assert_eq!(
            c.inspect(r#"{"topic":"receipt","id":"cancel-key"}"#),
            commit
        );

        let body = commit.object().unwrap();
        assert_eq!(body["scene"].text(), Ok("committed"));
        assert_eq!(body["rev"].number(), Ok("1"));
        assert_eq!(body["tx"].text(), Ok("t1"));
        assert_eq!(body["revisions"].object().unwrap()["m1"].number(), Ok("2"));
        let after = c.snapshot();
        let history = after[1].object().unwrap();
        assert_eq!(history["undo"].number(), Ok("1"));
        assert_eq!(history["redo"].number(), Ok("0"));
        assert_ne!(after[2], before[2]);
        drop(c.child.stdin.take());
        assert!(c.child.wait().unwrap().success());
    }
}

pub fn check(bin: &str, phase: Phase) {
    match phase {
        Phase::BeforeWrite => check_before_write(bin),
        Phase::Staged => check_staged(bin),
        Phase::Committed => check_committed(bin),
    }
}

#[allow(dead_code)]
pub fn check_mcp_request_id_isolation(bin: &str) {
    let payload_bytes = mesh_ply_vertices(QUEUED_MESH_VERTICES);
    for pipe in [false, true] {
        // 1. Unknown requestId before request + late cancel after completion + reused requestId.
        {
            let mut c = Client::new(bin);
            assert!(c.mcp);
            let input = c.track(super::fixture_path("cancel-iso"));
            let (load, _) = format_plan(pipe, &input);
            let step1 = if pipe {
                format!("{:?}", r#"on("m1",1)|move_x("1mm")"#)
            } else {
                r#"[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]}]"#.to_owned()
            };
            let step2 = if pipe {
                format!("{:?}", r#"on("m1",2)|move_x("1mm")"#)
            } else {
                r#"[{"op":"on","args":["m1",2]},{"op":"move_x","args":["1mm"]}]"#.to_owned()
            };

            // Cancel unknown requestId 99 before any request with id 99 exists.
            c.cancel(99, "unused");
            let load_id = c.send("eval", &format!(r#"{{"key":"load","p":{load}}}"#));
            assert_eq!(
                c.read_id(load_id).object().unwrap()["scene"].text(),
                Ok("unchanged")
            );

            // Now send a request with id 99; it must not be cancelled.
            let first_99 = format!(
                "{}\n",
                c.format_call(
                    99,
                    "eval",
                    &format!(r#"{{"key":"after-unknown","p":{step1}}}"#)
                )
            );
            c.write_raw(&first_99);
            let reply1 = c.read_id(99);
            assert_eq!(
                reply1.object().unwrap()["scene"].text(),
                Ok("committed"),
                "{reply1:?}"
            );
            assert_eq!(reply1.object().unwrap()["rev"].number(), Ok("1"));

            // Send late cancel for completed id 99, then reuse id 99 with a fresh key.
            c.cancel(99, "unused");
            let second_99 = format!(
                "{}\n",
                c.format_call(99, "eval", &format!(r#"{{"key":"reused-id","p":{step2}}}"#))
            );
            c.write_raw(&second_99);
            let reply2 = c.read_id(99);
            assert_eq!(
                reply2.object().unwrap()["scene"].text(),
                Ok("committed"),
                "{reply2:?}"
            );
            assert_eq!(reply2.object().unwrap()["rev"].number(), Ok("2"));

            let history = c.inspect(r#"{"topic":"history"}"#);
            assert_eq!(history.object().unwrap()["undo"].number(), Ok("2"));
            drop(c.child.stdin.take());
            assert!(c.child.wait().unwrap().success());
        }

        // 2. Queued pipelined same-ID reuse: first instance cancelled, second instance commits.
        {
            let mut c = Client::new(bin);
            assert!(c.mcp);
            let source = c.track(unique_path("iso-queued", "ply"));
            #[cfg(unix)]
            create_fifo(&source);
            #[cfg(not(unix))]
            fs::write(&source, &payload_bytes).unwrap();

            let (load, _) = format_plan(pipe, &source);
            let edit = if pipe {
                format!("{:?}", r#"on("m1",1)|move_x("1mm")"#)
            } else {
                r#"[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]}]"#.to_owned()
            };

            let load_id = c.send("eval", &format!(r#"{{"key":"load","p":{load}}}"#));
            #[cfg(unix)]
            let mut fifo_writer = OpenOptions::new().write(true).open(&source).unwrap();

            let batch = format!(
                "{}\n{}\n{}\n{}\n",
                c.format_call(
                    2,
                    "eval",
                    &format!(r#"{{"key":"queued-first","p":{edit}}}"#)
                ),
                c.format_cancel(2, "queued-first"),
                c.format_call(
                    2,
                    "eval",
                    &format!(r#"{{"key":"queued-second","p":{edit}}}"#)
                ),
                c.format_call(3, "inspect", r#"{"topic":"history"}"#),
            );
            c.write_raw(&batch);

            #[cfg(unix)]
            {
                fifo_writer.write_all(&payload_bytes).unwrap();
                drop(fifo_writer);
            }

            assert_eq!(
                c.read_id(load_id).object().unwrap()["scene"].text(),
                Ok("unchanged")
            );
            let first = c.read_id(2);
            assert_eq!(
                first.object().unwrap()["ok"],
                Value::Bool(false),
                "{first:?}"
            );
            assert_eq!(
                first.object().unwrap()["scene"].text(),
                Ok("aborted"),
                "{first:?}"
            );
            assert_eq!(
                first.object().unwrap()["code"].text(),
                Ok("cancelled"),
                "{first:?}"
            );
            assert_eq!(
                first.object().unwrap()["changed"].number(),
                Ok("0"),
                "{first:?}"
            );

            let second = c.read_id(2);
            assert_eq!(
                second.object().unwrap()["ok"],
                Value::Bool(true),
                "{second:?}"
            );
            assert_eq!(
                second.object().unwrap()["scene"].text(),
                Ok("committed"),
                "{second:?}"
            );
            assert_eq!(
                second.object().unwrap()["rev"].number(),
                Ok("1"),
                "{second:?}"
            );

            let history = c.read_id(3);
            assert_eq!(history.object().unwrap()["undo"].number(), Ok("1"));
            assert_eq!(history.object().unwrap()["redo"].number(), Ok("0"));
            drop(c.child.stdin.take());
            assert!(c.child.wait().unwrap().success());
        }
    }
}

#[allow(dead_code)]
fn child_thread_count(pid: u32) -> usize {
    let output = Command::new("ps")
        .args(["-M", "-p", &pid.to_string()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    text.lines().count().saturating_sub(1)
}

#[allow(dead_code)]
pub fn check_mcp_control_envelope_and_timeout_cleanup(bin: &str) {
    let small_mesh = mesh_ply_vertices(3);
    let edit = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"eval","arguments":{"key":"edit","p":[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]}]}}}"#;
    let history = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"inspect","arguments":{"topic":"history"}}}"#;
    let cancel = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}"#;
    let timeout_60s = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2,"reason":{"code":"timeout","ms":60000}}}"#;
    let bad_args =
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"eval","arguments":[]}}"#;
    let cancel_with_id =
        r#"{"jsonrpc":"2.0","id":97,"method":"notifications/cancelled","params":{"requestId":2}}"#;
    let cancel_with_null_id = r#"{"jsonrpc":"2.0","id":null,"method":"notifications/cancelled","params":{"requestId":2}}"#;
    let cancel_wrong_ver =
        r#"{"jsonrpc":"1.0","method":"notifications/cancelled","params":{"requestId":2}}"#;
    let pad = " ".repeat(1024 * 1024);

    let run_batch = |rows: &[&str]| -> (Vec<Value>, u64, usize) {
        let mut c = Client::new(bin);
        assert!(c.mcp);
        let source = c.track(unique_path("r3-gate", "ply"));
        #[cfg(unix)]
        create_fifo(&source);
        #[cfg(not(unix))]
        fs::write(&source, &small_mesh).unwrap();

        let load = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"eval","arguments":{{"key":"load","p":[{{"op":"load","args":[{:?},"mesh"]}}]}}}}}}"#,
            source.display()
        );
        c.write_raw(&format!("{load}\n"));
        #[cfg(unix)]
        let mut fifo_writer = OpenOptions::new().write(true).open(&source).unwrap();

        let mut payload = String::new();
        for row in rows {
            payload.push_str(row);
            payload.push('\n');
        }
        payload.push_str(history);
        payload.push('\n');
        payload.push_str(&pad);
        payload.push('\n');
        c.write_raw(&payload);

        #[cfg(unix)]
        {
            fifo_writer.write_all(&small_mesh).unwrap();
            drop(fifo_writer);
        }

        let mut replies = Vec::new();
        let undo;
        loop {
            let line = c.line();
            let value = Reader(&line)
                .envelope()
                .unwrap_or_else(|e| panic!("{e:?} {line}"));
            let rpc = value.object().unwrap();
            if rpc["id"] == Value::Number("3".into()) {
                let body = rpc["result"].object().unwrap()["structuredContent"]
                    .object()
                    .unwrap();
                undo = body["undo"].number().unwrap().parse::<u64>().unwrap();
                break;
            }
            replies.push(value);
        }
        let threads = child_thread_count(c.child.id());
        drop(c.child.stdin.take());
        assert!(c.child.wait().unwrap().success());
        (replies, undo, threads)
    };

    // Baseline valid notification establishes baseline thread count.
    let (valid_replies, valid_undo, base_threads) = run_batch(&[edit, cancel]);
    assert_eq!(valid_undo, 0);
    assert_eq!(
        valid_replies[1].object().unwrap()["result"]
            .object()
            .unwrap()["structuredContent"]
            .object()
            .unwrap()["scene"]
            .text(),
        Ok("aborted")
    );

    // Top-level id (numeric or null) and wrong jsonrpc version must NOT cancel edit.
    for malformed in [cancel_with_id, cancel_with_null_id, cancel_wrong_ver] {
        let (replies, undo, _) = run_batch(&[edit, malformed]);
        assert_eq!(undo, 1, "malformed control cancelled edit: {malformed}");
        let edit_body =
            replies[1].object().unwrap()["result"].object().unwrap()["structuredContent"]
                .object()
                .unwrap();
        assert_eq!(edit_body["scene"].text(), Ok("committed"));
        let err_rpc = replies[2].object().unwrap();
        assert!(
            err_rpc.contains_key("error"),
            "expected JSON-RPC error for {malformed}, got {err_rpc:?}"
        );
    }

    // Invalid arguments: [] before valid same-ID call must not steal cancellation.
    let (bad_replies, bad_undo, _) = run_batch(&[bad_args, edit, cancel]);
    assert_eq!(bad_undo, 0);
    let first_body =
        bad_replies[1].object().unwrap()["result"].object().unwrap()["structuredContent"]
            .object()
            .unwrap();
    assert_eq!(first_body["code"].text(), Ok("bad_args"));
    let second_body =
        bad_replies[2].object().unwrap()["result"].object().unwrap()["structuredContent"]
            .object()
            .unwrap();
    assert_eq!(second_body["scene"].text(), Ok("aborted"));
    assert_eq!(second_body["code"].text(), Ok("cancelled"));

    // 1 and 8 60s timeout notifications followed by cancel immediately reclaim timer threads.
    for count in [1usize, 8] {
        let mut batch = vec![edit];
        batch.extend(std::iter::repeat_n(timeout_60s, count));
        batch.push(cancel);
        let (_, undo, threads) = run_batch(&batch);
        assert_eq!(undo, 0);
        assert!(
            threads <= base_threads,
            "timeout worker leaked after cancel (count={count}): threads={threads} base={base_threads}"
        );
    }

    // 8 60s timeout notifications followed by normal completion also immediately reclaim timer threads.
    {
        let mut batch = vec![edit];
        batch.extend(std::iter::repeat_n(timeout_60s, 8));
        let (_, undo, threads) = run_batch(&batch);
        assert_eq!(undo, 1);
        assert!(
            threads <= base_threads,
            "timeout worker leaked after commit: threads={threads} base={base_threads}"
        );
    }
}
