//! Run the same dialogue through both front ends. No stdin batching.
//! Read the actual selection before constructing the next request.
mod arap;
mod deform_ffd;
mod deform_rbf;
mod dual_asset;
mod glb;
#[allow(dead_code)]
#[path = "../../src/json.rs"]
mod json;
mod mesh_clip;
mod mesh_fill;
mod mesh_health;
mod mesh_orientation;
mod mesh_remesh;
mod mesh_samples;
mod mesh_simplify;
mod obj_bundle;
mod soft_clip;
mod spz;
mod weight_field;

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
            let summary = parse(msg["text"].text().unwrap());
            let receipt = result["structuredContent"].clone();
            let summary_object = summary.object().unwrap();
            assert_eq!(summary_object["summary"], Value::Bool(true));
            assert_eq!(summary_object["ok"], receipt.object().unwrap()["ok"]);
            if let Some(scene) = summary_object.get("scene") {
                assert_eq!(Some(scene), receipt.object().unwrap().get("scene"));
            }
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
    let output_success = if c.mcp {
        parse(
            r#"{"changed":0,"file":"published","ok":true,"path":"clean.ply","readback":"passed","scene":"unchanged","staged_readback":"passed","verify":"gs-v1"}"#,
        )
    } else {
        file.clone()
    };
    assert_eq!(
        c.call("output", &output("file", "clean.ply", 1, 2)),
        &output_success
    );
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
        r#"{"changed":0,"file":"published","ok":true,"path":"retry.ply","readback":"passed","scene":"unchanged","staged_readback":"passed","verify":"gs-v1"}"#,
    );
    let success_receipt = parse(
        r#"{"ok":true,"scene":"unchanged","changed":0,"scene_rev":2,"at":{"g1":3},"key":"retry","path":"retry.ply","verify":"gs-v1","file":"published","staged_readback":"passed","readback":"passed"}"#,
    );
    let output_success = if c.mcp {
        success.clone()
    } else {
        success_receipt.clone()
    };
    assert_eq!(c.call("output", &attempt), &output_success);
    for row in retained.as_chunks_mut::<STRIDE>().0 {
        row[51 * 4..52 * 4].copy_from_slice(&0f32.to_le_bytes());
    }
    let delivered = readback(&retry, &retained);
    c.core(2, 38);
    assert_eq!(c.receipt("blocked"), &failed);
    assert_eq!(c.receipt("retry"), &success_receipt);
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
        r#"{"ok":true,"scene":"committed","tx":"t3","rev":3,"changed":1,"revisions":{"g1":4},"source":"hot","cold_pages":0,"verified_pages":0}"#,
    );
    assert_eq!(c.call("tx", undo), &undone);
    assert_eq!(c.call("tx", undo), &undone);
    assert_eq!(c.eval("edit", &edit, &publish), &committed);
    let output_success = if c.mcp {
        success.clone()
    } else {
        success_receipt.clone()
    };
    assert_eq!(c.call("output", &attempt), &output_success);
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

#[test]
fn empty_delete_preserves_the_batch_disposition_and_leaves_the_child_free() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        // One SH0 splat with logit 0 (alpha 0.5), unit scales and identity rotation.
        let fields =
            "x y z f_dc_0 f_dc_1 f_dc_2 opacity scale_0 scale_1 scale_2 rot_0 rot_1 rot_2 rot_3"
                .split_whitespace()
                .map(|field| format!("property float {field}\n"))
                .collect::<String>();
        let mut input =
            format!("ply\nformat binary_little_endian 1.0\nelement vertex 1\n{fields}end_header\n")
                .into_bytes();
        let mut row = [0f32; 14];
        row[10] = 1.;
        let original = row
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        input.extend_from_slice(&original);
        fs::write(c.dir.join("in.ply"), &input).unwrap();
        assert_eq!(
            c.eval("load", &[("load", r#""in.ply","gs","world""#.into())], ""),
            &parse(r#"{"ok":true,"scene":"unchanged","changed":0}"#)
        );
        let on = ("on", r#""g1",1"#.to_owned());
        let empty = ("select", r#""splat","opacity<0""#.to_owned());
        let preview = c.eval("preview", &[on.clone(), empty.clone()], "");
        let preview = preview.object().unwrap();
        assert_eq!(preview["n"], parse("0"));
        let frozen = ("use", format!("{:?}", preview["sel"].text().unwrap()));
        let delete = ("delete", String::new());
        let pass = ("assert", r#""fraction","==",0"#.to_owned());
        let fail = ("assert", r#""changed","==",0"#.to_owned());
        let write = ("gs.opacity", r#""whole",0.25"#.to_owned());
        let guard = |cmp: &str| {
            (
                "when",
                format!(r#""fraction","{cmp}",0,[{{"op":"delete","args":[]}}]"#),
            )
        };
        let selection = "inspect the selection and choose a non-empty target";
        let assertion = "inspect witness and revise the assertion";
        let mut proofs = Vec::new();
        for (key, tail, expected) in [
            (
                "dynamic",
                vec![empty.clone(), delete.clone()],
                Some(("empty_selection", "aborted", selection)),
            ),
            (
                "passed",
                vec![empty.clone(), pass.clone(), delete.clone()],
                Some(("empty_selection", "aborted", selection)),
            ),
            (
                "entered",
                vec![empty.clone(), guard("==")],
                Some(("empty_selection", "aborted", selection)),
            ),
            (
                "frozen-entered",
                vec![frozen.clone(), guard("==")],
                Some(("empty_selection", "aborted", selection)),
            ),
            (
                "staged",
                vec![write.clone(), empty.clone(), delete.clone()],
                Some(("empty_selection", "rolled_back", selection)),
            ),
            (
                "plain",
                vec![empty.clone(), delete.clone()],
                Some(("empty_selection", "aborted", selection)),
            ),
            (
                "frozen",
                vec![frozen.clone(), pass, delete],
                Some(("empty_selection", "aborted", selection)),
            ),
            (
                "assertion",
                vec![empty.clone(), ("assert", r#""fraction",">",0"#.into())],
                Some(("assert_failed", "aborted", assertion)),
            ),
            (
                "staged-assertion",
                vec![write.clone(), fail],
                Some(("assert_failed", "rolled_back", assertion)),
            ),
            ("skip", vec![frozen, guard(">")], None),
            (
                "empty-opacity",
                vec![empty, ("gs.opacity", r#""selection",0.25"#.into())],
                None,
            ),
            (
                "net-zero",
                vec![write, ("gs.opacity", r#""whole",0.5"#.into())],
                None,
            ),
        ] {
            let ops = [vec![on.clone()], tail].concat();
            let child = format!("child-{key}");
            let request = if key == "plain" {
                String::new()
            } else {
                export(&child, "out.ply")
            };
            let index = c.transcript.len();
            let result = c.eval(key, &ops, &request);
            if let Some((code, scene, recovery)) = expected {
                // Each when contains exactly one additional flattened step.
                let step = ops.len() + usize::from(ops.last().unwrap().0 == "when");
                reject(result, code, step, scene);
                assert_eq!(
                    result.object().unwrap()["recovery"].text().unwrap(),
                    recovery
                );
            } else {
                let obj = result.object().unwrap();
                assert_eq!(obj["ok"], Value::Bool(true));
                assert_eq!(obj["scene"].text().unwrap(), "unchanged");
                assert_eq!(obj["changed"], parse("0"));
                assert!(!obj.contains_key("output"));
                if key == "net-zero" {
                    assert_eq!(obj["why"].text().unwrap(), "Reverted");
                }
            }
            c.files(&["in.ply"]);
            assert_eq!(c.receipt(&child), &parse(r#"{"ok":true,"receipt":null}"#));
            c.receipt(key);
            assert_eq!(c.transcript[index], *c.transcript.last().unwrap());
            c.core(0, 1);
            assert_eq!(fs::read(c.dir.join("in.ply")).unwrap(), input);
            // Publishing the original pinned row under the unused key proves
            // both that no reservation survived and that the draft was lost.
            let is_mcp = c.mcp;
            let proof = c.call("output", &output(&child, "proof.ply", 0, 1));
            let expected_proof = if is_mcp {
                parse(
                    r#"{"changed":0,"file":"published","ok":true,"path":"proof.ply","readback":"passed","scene":"unchanged","staged_readback":"passed","verify":"gs-v1"}"#,
                )
            } else {
                parse(&format!(
                    r#"{{"ok":true,"scene":"unchanged","changed":0,"key":"{child}","at":{{"g1":1}},"scene_rev":0,"path":"proof.ply","verify":"gs-v1","file":"published","staged_readback":"passed","readback":"passed"}}"#
                ))
            };
            assert_eq!(proof, &expected_proof);
            c.files(&["in.ply", "proof.ply"]);
            let proof = c.dir.join("proof.ply");
            let bytes = fs::read(&proof).unwrap();
            let marker = b"end_header\n";
            let end = bytes
                .windows(marker.len())
                .position(|s| s == marker)
                .unwrap()
                + marker.len();
            assert_eq!(&bytes[end..], original);
            proofs.push(bytes);
            fs::remove_file(proof).unwrap();
            c.eval(key, &ops, &request);
            assert_eq!(c.transcript[index], *c.transcript.last().unwrap());
            c.core(0, 1);
            c.files(&["in.ply"]);
        }
        (c.finish(), proofs)
    });
}

#[test]
fn crop_and_local_tint_export_exact_rows_through_history() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        let path = c.dir.join("input.ply");
        let mut rows = fixture(&path);
        rows[8..12].copy_from_slice(&1f32.to_le_bytes());
        rows[12..16].copy_from_slice(&1.75f32.to_le_bytes());
        let mut file = fs::read(&path).unwrap();
        file.truncate(file.len() - rows.len());
        file.extend(&rows);
        fs::write(path, file).unwrap();
        let crop = [
            ("load", r#""input.ply","gs","world""#.into()),
            ("crop_world_box", "[-1,-1,-1],[1,1,1]".into()),
        ];
        assert_eq!(
            c.eval("crop", &crop, "").object().unwrap()["changed"],
            parse("4")
        );
        c.core(1, 36);
        let tint = |rev| {
            [
                ("on", format!(r#""g1",{rev}"#)),
                ("tint", r#""-1m","1m",1.1,0.8"#.into()),
            ]
        };
        let edit = c.eval("tint", &tint(2), "").object().unwrap();
        assert_eq!(edit["changed"], parse("1"));
        assert_eq!(edit["clamped_red"], parse("1"));
        for (i, action) in ["undo", "undo", "redo", "redo"].iter().enumerate() {
            let head = i + 2;
            let args = format!(r#"{{"key":"a{head}","action":"{action}","head":"t{head}"}}"#);
            assert_eq!(
                c.call("tx", &args).object().unwrap()["ok"],
                Value::Bool(true)
            );
            let rev = head as u64 + 1;
            let name = format!("r{rev}.ply");
            assert_eq!(
                c.call("output", &output(&name, &name, rev, rev + 1))
                    .object()
                    .unwrap()["readback"]
                    .text()
                    .unwrap(),
                "passed"
            );
            let data = fs::read(c.dir.join(name)).unwrap();
            let expected: Vec<_> = rows
                .as_chunks::<STRIDE>()
                .0
                .iter()
                .enumerate()
                .filter(|(n, _)| i == 1 || !matches!(n, 7 | 15 | 16 | 33))
                .flat_map(|(_, row)| row.iter().copied())
                .collect();
            let actual = &data[data.len() - expected.len()..];
            if i == 3 {
                assert_ne!(&actual[12..16], &expected[12..16]);
                assert_eq!(&actual[16..204], &expected[16..204]);
                assert_eq!(&actual[208..], &expected[208..]);
            } else {
                assert_eq!(actual, expected);
            }
        }
        c.finish()
    });
}

#[test]
fn mixed_shaded_and_flat_check_both_pins_before_render() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fixture(&c.dir.join("input.ply"));
        fs::write(
            c.dir.join("mesh.obj"),
            "v 0 0 0\nv 0 1 0\nv 1 0 0\nf 1 2 3\n",
        )
        .unwrap();
        let load = [
            ("load", r#""mesh.obj","mesh""#.into()),
            ("load", r#""input.ply","gs","world""#.into()),
        ];
        assert_eq!(
            c.eval("load", &load, "").object().unwrap()["ok"],
            Value::Bool(true)
        );
        for (mode, m, g) in [("shaded", 1, 2), ("flat", 2, 1)] {
            let args = format!(
                r#"{{"key":"{mode}","kind":"render","at":{{"m1":{m},"g1":{g}}},"q":{{"mode":"{mode}","views":["front","right","back","left"]}}}}"#
            );
            reject(c.call("output", &args), "stale_rev", 1, "unchanged");
        }
        c.finish()
    });
}

#[test]
fn deleted_splats_and_fractions_follow_each_target_on_return() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        fixture(&c.dir.join("source.ply"));
        let load = ("load", r#""source.ply","gs","world""#.into());
        assert_eq!(
            c.eval("load", &[load.clone(), load], "").object().unwrap()["ok"],
            Value::Bool(true)
        );
        let pick = [
            ("on", r#""g1",1"#.into()),
            ("gs.floaters", "15,17,0.05".into()),
        ];
        assert_eq!(c.eval("pick", &pick, "").object().unwrap()["n"], parse("2"));
        let pick = [
            ("on", r#""g2",1"#.into()),
            ("gs.floaters", "7,17,0.05".into()),
        ];
        assert_eq!(
            c.eval("pick2", &pick, "").object().unwrap()["n"],
            parse("1")
        );
        let ops = [
            ("on", r#""g1",1"#.into()),
            ("use", r#""s1""#.into()),
            ("delete", String::new()),
            ("on", r#""g2",1"#.into()),
            ("assert", r#""splats","==",40"#.into()),
            ("assert", r#""deleted_fraction","==",0"#.into()),
            ("use", r#""s2""#.into()),
            ("delete", String::new()),
            ("assert", r#""splats","==",39"#.into()),
            ("on", r#""g1",1"#.into()),
            ("assert", r#""splats","==",38"#.into()),
            ("assert", r#""deleted_fraction","==",0.05"#.into()),
            ("assert", r#""changed","==",3"#.into()),
        ];
        let r = c.eval("delete", &ops, "").object().unwrap();
        assert_eq!(r["changed"], parse("3"), "{r:?}");
        assert_eq!(r["revisions"], parse(r#"{"g1":2,"g2":2}"#));
        c.finish()
    });
}
