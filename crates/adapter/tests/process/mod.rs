//! Run the same dialogue through both front ends. No stdin batching.
//! Read the actual selection before constructing the next request.
#[allow(dead_code)]
#[path = "../../src/json.rs"]
mod json;

use json::{Reader, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

fn parse(text: &str) -> Value {
    let mut r = Reader(text);
    let value = r.value(0).unwrap_or_else(|_| panic!("invalid JSON {text}"));
    r.end().unwrap();
    value
}

fn check_no_images(v: &Value) {
    match v {
        Value::Object(obj) => {
            for (k, v) in obj {
                assert!(!matches!(k.as_str(), "image" | "images" | "render" | "png"));
                check_no_images(v);
            }
        }
        Value::Array(a) => a.iter().for_each(check_no_images),
        _ => (),
    }
}

struct Client {
    child: Child,
    reader: BufReader<ChildStdout>,
    dir: PathBuf,
    mcp: bool,
    pipe: bool,
    transcript: Vec<Value>,
}

impl Client {
    fn new(bin: &str, pipe: bool) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("d5-{}-{nonce}-{seq}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut child = Command::new(bin)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            reader,
            dir,
            mcp: bin.ends_with("-mcp"),
            pipe,
            transcript: vec![],
        }
    }

    fn call(&mut self, tool: &str, args: &str) -> &Value {
        let id = self.transcript.len() + 1;
        let wire = if self.mcp {
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"session":"live","name":"{tool}","arguments":{args}}}}}"#
            )
        } else {
            format!(r#"{{"session":"live","tool":"{tool}","args":{args}}}"#)
        };
        writeln!(self.child.stdin.as_mut().unwrap(), "{wire}").unwrap();
        let mut line = String::new();
        assert_ne!(self.reader.read_line(&mut line).unwrap(), 0);
        let value = parse(&line);
        let receipt = if self.mcp {
            let rpc = value.object().unwrap();
            assert_eq!(rpc["id"], Value::Number(id.to_string()));
            assert_eq!(rpc["jsonrpc"].text().unwrap(), "2.0");
            let result = rpc["result"].object().unwrap();
            let content = result["content"].array().unwrap();
            assert_eq!(content.len(), 1);
            let msg = content[0].object().unwrap();
            assert_eq!(msg["type"].text().unwrap(), "text");
            let receipt = parse(msg["text"].text().unwrap());
            assert_eq!(result["structuredContent"], receipt);
            assert_eq!(
                result["isError"],
                Value::Bool(receipt.object().unwrap()["ok"] == Value::Bool(false))
            );
            receipt
        } else {
            value
        };
        check_no_images(&receipt);
        self.transcript.push(receipt);
        self.transcript.last().unwrap()
    }

    fn eval(&mut self, key: &str, ops: &[(&str, String)], child: &str) -> &Value {
        let p = if self.pipe {
            let steps = ops
                .iter()
                .map(|(name, args)| format!("{name}({args})"))
                .collect::<Vec<_>>();
            format!("{:?}", steps.join("|"))
        } else {
            let steps = ops
                .iter()
                .map(|(name, args)| format!(r#"{{"op":"{name}","args":[{args}]}}"#))
                .collect::<Vec<_>>();
            format!("[{}]", steps.join(","))
        };
        self.call("eval", &format!(r#"{{"key":"{key}","p":{p}{child}}}"#))
    }

    fn receipt(&mut self, key: &str) -> &Value {
        self.call("inspect", &format!(r#"{{"topic":"receipt","id":"{key}"}}"#))
    }

    fn core(&mut self, rev: u64, count: usize) {
        let core = self.call("inspect", "{}").object().unwrap();
        assert_eq!(core["rev"], Value::Number(rev.to_string()));
        assert_eq!(
            core["tx"],
            if rev == 0 {
                Value::Null
            } else {
                Value::String(format!("t{rev}"))
            }
        );
        assert_eq!(
            core["objects"],
            parse(&format!(
                r#"[{{"id":"g1","kind":"gs","rev":{},"count":{count}}}]"#,
                rev + 1
            ))
        );
        let names = core["tools"]
            .array()
            .unwrap()
            .iter()
            .map(|t| t.object().unwrap()["name"].text().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(names, ["inspect", "eval", "tx", "output"]);
    }

    fn files(&self, expected: &[&str]) {
        let mut names = fs::read_dir(&self.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, expected);
    }

    fn finish(mut self) -> Vec<Value> {
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success());
        assert_eq!(self.reader.read_line(&mut String::new()).unwrap(), 0);
        std::mem::take(&mut self.transcript)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

// Actual SH3 PLY. Equal low alpha in dense foliage, isolated noise and
// protected tips. Row-specific DC values expose reordering or substitution.
const STRIDE: usize = 59 * 4;
fn fixture(path: &Path) -> Vec<u8> {
    let fields = (0..45)
        .map(|i| format!("property float f_rest_{i}\n"))
        .collect::<String>();
    let mut bytes=format!("ply\nformat binary_little_endian 1.0\nelement vertex 40\nproperty float x\nproperty float y\nproperty float z\nproperty float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n{fields}property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\nproperty float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\nend_header\n").into_bytes();
    let mut rows = vec![];
    for i in 0..40 {
        let mut row = [0f32; 59];
        row[0] = if matches!(i, 7 | 15 | 16 | 33) {
            i as f32
        } else {
            i as f32 / 1024.0
        };
        row[3] = i as f32 / 128.;
        row[51..56].copy_from_slice(&[-4., -4., -5., -6., 1.]);
        rows.extend(row.into_iter().flat_map(f32::to_le_bytes));
    }
    bytes.extend_from_slice(&rows);
    fs::write(path, bytes).unwrap();
    rows
}

fn readback(path: &Path, expected: &[u8]) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    let marker = b"end_header\n";
    let offset = bytes
        .windows(marker.len())
        .position(|s| s == marker)
        .unwrap()
        + marker.len();
    let header = std::str::from_utf8(&bytes[..offset]).unwrap();
    assert_eq!(
        header
            .lines()
            .find_map(|l| l.strip_prefix("element vertex ")),
        Some("38")
    );
    assert_eq!(
        header
            .lines()
            .filter(|l| l.starts_with("property float "))
            .count(),
        59
    );
    assert_eq!(bytes.len() - offset, 38 * STRIDE);
    assert_eq!(&bytes[offset..], expected);
    bytes
}

fn export(key: &str, path: &str) -> String {
    format!(
        r#","output":{{"key":"{key}","kind":"export","q":{{"path":"{path}","verify":"gs-v1"}}}}"#
    )
}
fn output(key: &str, path: &str, scene: u64, rev: u64) -> String {
    format!(
        r#"{{"key":"{key}","kind":"export","scene_rev":{scene},"at":{{"g1":{rev}}},"q":{{"path":"{path}","verify":"gs-v1"}}}}"#
    )
}
fn reject(v: &Value, code: &str, step: usize, scene: &str) {
    let o = v.object().unwrap();
    assert_eq!(o["ok"], Value::Bool(false));
    assert_eq!(o["code"].text().unwrap(), code);
    assert_eq!(o["scene"].text().unwrap(), scene);
    assert_eq!(o["first_error_step"], Value::Number(step.to_string()));
    assert_eq!(o["step"], o["first_error_step"]);
    assert_eq!(o["changed"], Value::Number("0".into()));
    assert!(o["recovery"].text().is_ok());
    assert!(!o.contains_key("output") && !o.contains_key("file"));
}

fn exercise(bin: &str, pipe: bool) -> (Vec<Value>, Vec<u8>, Vec<u8>) {
    let mut c = Client::new(bin, pipe);
    let rows = fixture(&c.dir.join("input.ply"));
    let clean = c.dir.join("clean.ply");
    let retry = c.dir.join("retry.ply");
    let load = ("load", r#""input.ply","gs","world""#.into());
    let preview = [load, ("gs.floaters", "15,17,0.05".into())];
    let first = c.eval("preview", &preview, &export("unused", "never.ply"));
    assert_eq!(
        *first,
        parse(
            r#"{"ok":true,"scene":"unchanged","changed":0,"sel":"s1","src":"g1@1","n":2,"active":40,"protected":2,"fraction":0.05}"#
        )
    );
    let o = first.object().unwrap();
    let (id, rev) = o["src"].text().unwrap().split_once('@').unwrap();
    let edit = [
        ("on", format!("{id:?},{rev}")),
        ("use", format!("{:?}", o["sel"].text().unwrap())),
        ("assert", r#""fraction","<=",0.05"#.into()),
        ("delete", String::new()),
        ("assert", r#""deleted_fraction","<=",0.05"#.into()),
        ("assert", r#""splats","==",38"#.into()),
    ];
    c.files(&["input.ply"]);
    let publish = export("file", "clean.ply");
    let committed = parse(
        r#"{"ok":true,"scene":"committed","rev":1,"revisions":{"g1":2},"tx":"t1","changed":2,"output":{"key":"file","file":"published","staged_readback":"passed","readback":"passed"}}"#,
    );
    assert_eq!(c.eval("edit", &edit, &publish), &committed);
    assert_eq!(c.transcript.len(), 2);
    let mut retained = rows
        .as_chunks::<STRIDE>()
        .0
        .iter()
        .enumerate()
        .filter(|(i, _)| !matches!(i, 7 | 33))
        .flat_map(|(_, r)| r.iter().copied())
        .collect::<Vec<_>>();
    let bytes = readback(&clean, &retained);

    // All inspection and failure probes start AFTER the two-call task.
    assert_eq!(
        c.call("inspect", r#"{"topic":"select","id":"s1"}"#),
        &parse(r#"{"ok":true,"src":"g1@1","sel":"s1","members":[7,33]}"#)
    );
    c.core(1, 38);
    let missing = parse(r#"{"ok":true,"receipt":null}"#);
    assert_eq!(c.receipt("unused"), &missing);
    let file = parse(
        r#"{"ok":true,"scene":"unchanged","changed":0,"scene_rev":1,"at":{"g1":2},"key":"file","path":"clean.ply","verify":"gs-v1","file":"published","staged_readback":"passed","readback":"passed"}"#,
    );
    assert_eq!(c.receipt("file"), &file);
    assert_eq!(c.receipt("edit"), &committed);
    fs::remove_file(&clean).unwrap();
    c.pipe = !pipe;
    assert_eq!(c.eval("edit", &edit, &publish), &committed);
    c.pipe = pipe;
    assert_eq!(c.call("output", &output("file", "clean.ply", 1, 2)), &file);
    assert!(!clean.exists());
    fs::write(&clean, &bytes).unwrap();
    for change in [
        export("file", "new.ply"),
        export("other", "clean.ply"),
        String::new(),
    ] {
        reject(c.eval("edit", &edit, &change), "key_conflict", 1, "aborted");
    }
    let on = ("on", r#""g1",2"#.into());
    let write = ("gs.opacity", r#""whole",0.5"#.into());
    let update = [on.clone(), write.clone()];
    reject(
        c.eval("collision", &update, &publish),
        "key_conflict",
        1,
        "aborted",
    );
    reject(
        c.eval("both", &update, &export("both", "bad.ply")),
        "key_conflict",
        1,
        "aborted",
    );
    reject(
        c.call("tx", r#"{"key":"file","action":"undo","head":"t1"}"#),
        "key_conflict",
        1,
        "aborted",
    );
    reject(
        c.call("output", &output("file", "else.ply", 1, 2)),
        "key_conflict",
        1,
        "aborted",
    );
    reject(
        c.eval("old", &edit, &export("unused", "never.ply")),
        "stale_rev",
        1,
        "aborted",
    );
    reject(
        c.eval("drift", &[on.clone(), edit[1].clone(), edit[3].clone()], ""),
        "stale_selection",
        2,
        "aborted",
    );
    let no_file = export("unused", "never.ply");
    let bad = no_file.replace("gs-v1", "mesh-v1");
    reject(c.eval("bad", &update, &bad), "bad_args", 1, "aborted");
    reject(
        c.eval("bad", &update, &no_file),
        "key_conflict",
        1,
        "aborted",
    );
    let rollback = [
        on.clone(),
        write.clone(),
        ("assert", r#""changed","==",0"#.into()),
    ];
    reject(
        c.eval("rollback", &rollback, &no_file),
        "assert_failed",
        3,
        "rolled_back",
    );
    reject(c.receipt("rollback"), "assert_failed", 3, "rolled_back");
    assert_eq!(
        c.eval("same", &[on], &no_file),
        &parse(r#"{"ok":true,"scene":"unchanged","changed":0,"why":"NoWrites"}"#)
    );
    assert_eq!(c.receipt("unused"), &missing);
    c.files(&["clean.ply", "input.ply"]);
    c.core(1, 38);

    let blocked = export("blocked", "clean.ply");
    let failure = c.eval("update", &update, &blocked);
    let fields = failure.object().unwrap();
    let child = fields["output"].object().unwrap();
    assert_eq!(
        child["recovery"].text().unwrap(),
        "inspect target and receipt, retry only output with a fresh key and the same scene_rev and at"
    );
    let failed = parse(
        r#"{"ok":false,"scene":"unchanged","changed":0,"scene_rev":2,"at":{"g1":3},"key":"blocked","path":"clean.ply","verify":"gs-v1","file":"failed","staged_readback":"passed","readback":"not_requested","code":"io_failed","first_error_step":1,"step":1,"recovery":"inspect target and receipt, retry only output with a fresh key and the same scene_rev and at"}"#,
    );
    assert_eq!(fields["output"], failed);
    assert_eq!(fields["ok"], Value::Bool(false));
    assert_eq!(fields["scene"].text().unwrap(), "committed");
    assert_eq!(fields["tx"].text().unwrap(), "t2");
    assert_eq!(fields["rev"], parse("2"));
    assert_eq!(fields["changed"], parse("38"));
    assert_eq!(fields["revisions"], parse(r#"{"g1":3}"#));
    let scene = child["scene_rev"].positive().unwrap();
    let rev = child["at"].object().unwrap()["g1"].positive().unwrap();
    c.files(&["clean.ply", "input.ply"]);
    assert_eq!(fs::read(&clean).unwrap(), bytes);
    let attempt = output("retry", "retry.ply", scene, rev);
    let success = parse(
        r#"{"ok":true,"scene":"unchanged","changed":0,"scene_rev":2,"at":{"g1":3},"key":"retry","path":"retry.ply","verify":"gs-v1","file":"published","staged_readback":"passed","readback":"passed"}"#,
    );
    assert_eq!(c.call("output", &attempt), &success);
    for row in retained.as_chunks_mut::<STRIDE>().0 {
        row[51 * 4..52 * 4].copy_from_slice(&0f32.to_le_bytes());
    }
    let delivered = readback(&retry, &retained);
    c.core(2, 38);
    assert_eq!(c.receipt("blocked"), &failed);
    assert_eq!(c.receipt("retry"), &success);
    assert_eq!(
        c.eval("update", &update, &blocked).object().unwrap()["output"],
        failed
    );
    reject(
        c.call("output", &output("stale", "else.ply", 1, 3)),
        "stale_rev",
        1,
        "aborted",
    );
    reject(
        c.call("output", &output("wrong", "else.ply", 2, 2)),
        "stale_rev",
        1,
        "aborted",
    );
    let undo = r#"{"key":"undo","action":"undo","head":"t2"}"#;
    let undone = parse(
        r#"{"ok":true,"scene":"committed","tx":"t3","rev":3,"changed":1,"revisions":{"g1":4}}"#,
    );
    assert_eq!(c.call("tx", undo), &undone);
    assert_eq!(c.call("tx", undo), &undone);
    assert_eq!(c.eval("edit", &edit, &publish), &committed);
    assert_eq!(c.call("output", &attempt), &success);
    assert_eq!(
        c.call("output", &output("blocked", "clean.ply", 2, 3)),
        &failed
    );
    reject(
        c.call("output", &output("late", "else.ply", 2, 3)),
        "stale_rev",
        1,
        "aborted",
    );
    c.core(3, 38);
    c.files(&["clean.ply", "input.ply", "retry.ply"]);
    assert_eq!(fs::read(&clean).unwrap(), bytes);
    assert_eq!(fs::read(&retry).unwrap(), delivered);
    (c.finish(), bytes, delivered)
}

#[test]
fn two_round_delivery_and_output_only_retry() {
    compare_routes(exercise);
}

#[test]
fn protected_range_and_exact_cap_are_checked_before_edit() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fixture(&c.dir.join("input.ply"));
        for (i, (args, code)) in [
            ("15,17,0.049999999999999999", "assert_failed"),
            ("15,17,0.050000000000000001", "bad_args"),
            ("15,41,0.05", "bad_args"),
            ("17,15,0.05", "bad_args"),
            ("0,0,0.05", "assert_failed"),
        ]
        .into_iter()
        .enumerate()
        {
            let ops = [
                ("load", r#""input.ply","gs","world""#.into()),
                ("gs.floaters", args.into()),
            ];
            reject(
                c.eval(&format!("bad{i}"), &ops, &export("unused", "none.ply")),
                code,
                2,
                "aborted",
            );
        }
        assert_eq!(
            c.call("inspect", "{}").object().unwrap()["objects"],
            parse("[]")
        );
        c.files(&["input.ply"]);
        c.finish()
    });
}

// Cargo gives each crate only its own executable. The joint gate supplies
// the peer explicitly, so a single-crate run never picks up a stale binary.
fn compare_routes<T: std::fmt::Debug + PartialEq>(run: impl Fn(&str, bool) -> T) {
    let expected = run(super::BIN, false);
    assert_eq!(expected, run(super::BIN, true));
    if let Ok(dir) = std::env::var("ENERGON_D5_BIN_DIR") {
        let peer = Path::new(&dir).join(if super::BIN.ends_with("-mcp") {
            "energon"
        } else {
            "energon-mcp"
        });
        for pipe in [false, true] {
            assert_eq!(expected, run(peer.to_str().unwrap(), pipe));
        }
    }
}
