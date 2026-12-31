//! Shared CLI JSONL and MCP JSON-RPC cancellation dialogue.
#[allow(dead_code)]
#[path = "../../src/json.rs"]
mod json;
use json::{Reader, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::OnceLock,
};

#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    BeforeWrite,
    Staged,
    Committed,
}

// Cargo compiles dependencies without cfg(test), even for integration tests.
// Ask Cargo for the matching test executable instead of scanning stale hashes.
fn server(bin: &str) -> &'static Path {
    static SERVER: OnceLock<PathBuf> = OnceLock::new();
    SERVER.get_or_init(|| {
        let profile = Path::new(bin).parent().unwrap();
        let mut cargo = Command::new(env!("CARGO"));
        cargo
            .args([
                "test",
                "--locked",
                "--offline",
                "-p",
                "energon-adapter",
                "--lib",
                "--no-run",
                "--message-format=json",
                "--target-dir",
            ])
            .arg(profile.parent().unwrap());
        if profile.ends_with("release") {
            cargo.arg("--release");
        }
        let output = cargo.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let messages = String::from_utf8(output.stdout).unwrap();
        messages
            .lines()
            .find_map(|line| {
                let message = Reader(line).value(0).ok()?;
                let object = message.object().ok()?;
                Some(PathBuf::from(object.get("executable")?.text().ok()?))
            })
            .unwrap()
    })
}

struct Client {
    child: Child,
    out: BufReader<ChildStdout>,
    mcp: bool,
    input: PathBuf,
    id: usize,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.input);
    }
}

impl Client {
    fn new(bin: &str, phase: Phase) -> Self {
        let mcp = bin.ends_with("-mcp");
        let mut command = if phase == Phase::Committed {
            Command::new(bin)
        } else {
            let mut cmd = Command::new(server(bin));
            cmd.args([
                "--exact",
                "engine::cancel_test::transport",
                "--nocapture",
                "--quiet",
            ])
            .env("ENERGON_TEST_TRANSPORT", if mcp { "mcp" } else { "cli" })
            .env(
                "ENERGON_TEST_STEP",
                if phase == Phase::Staged { "3" } else { "1" },
            );
            cmd
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            out,
            mcp,
            input: super::fixture_path("cancel"),
            id: 0,
        };
        if phase != Phase::Committed {
            // Skip libtest's banner, which is not part of either protocol.
            while client.line() != "transport ready" {}
        }
        client
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        assert_ne!(self.out.read_line(&mut line).unwrap(), 0);
        line.trim_end().to_owned()
    }

    fn send(&mut self, tool: &str, args: &str) {
        self.id += 1;
        let stdin = self.child.stdin.as_mut().unwrap();
        if self.mcp {
            writeln!(stdin, r#"{{"jsonrpc":"2.0","id":{},"method":"tools/call","params":{{"session":"cancel","name":"{tool}","arguments":{args}}}}}"#, self.id).unwrap();
        } else {
            writeln!(
                stdin,
                r#"{{"session":"cancel","tool":"{tool}","args":{args}}}"#
            )
            .unwrap();
        }
    }

    fn cancel(&mut self) {
        let stdin = self.child.stdin.as_mut().unwrap();
        if self.mcp {
            writeln!(stdin, r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"session":"cancel","requestId":{},"reason":{{"code":"cancelled"}}}}}}"#, self.id).unwrap();
        } else {
            writeln!(
                stdin,
                r#"{{"session":"cancel","control":{{"key":"cancel-key","action":"cancel"}}}}"#
            )
            .unwrap();
        }
    }

    fn read(&mut self) -> Value {
        let line = self.line();
        let value = Reader(&line)
            .envelope()
            .unwrap_or_else(|e| panic!("{e:?} {line}"));
        if !self.mcp {
            return value;
        }
        let rpc = value.object().unwrap();
        assert_eq!(rpc["id"], Value::Number(self.id.to_string()));
        let result = rpc["result"].object().unwrap();
        let body = &result["structuredContent"];
        if body.object().unwrap()["ok"] == Value::Bool(false) {
            assert_eq!(result["isError"], Value::Bool(true));
        }
        body.clone()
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

pub fn check(bin: &str, phase: Phase) {
    for pipe in [false, true] {
        let mut c = Client::new(bin, phase);
        let path = c.input.display();
        let (load, edit) = if pipe {
            (
                format!("{:?}", format!(r#"load({path:?},"mesh")"#)),
                format!("{:?}", r#"on("m1",1)|move_x("1mm")|move_x("1mm")"#),
            )
        } else {
            let load = format!(r#"[{{"op":"load","args":[{path:?},"mesh"]}}]"#);
            let edit = r#"[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]},{"op":"move_x","args":["1mm"]}]"#;
            (load, edit.to_owned())
        };
        c.send("eval", &format!(r#"{{"key":"load","p":{load}}}"#));
        assert_eq!(c.read().object().unwrap()["scene"].text(), Ok("unchanged"));
        let before = c.snapshot();
        c.send("eval", &format!(r#"{{"key":"cancel-key","p":{edit}}}"#));
        let commit = if phase == Phase::Committed {
            let committed = c.read();
            c.cancel();
            assert_eq!(
                c.inspect(r#"{"topic":"receipt","id":"cancel-key"}"#),
                committed
            );
            committed
        } else {
            let (ready, scene, step) = if phase == Phase::Staged {
                ("ready 3 3", "rolled_back", "3")
            } else {
                ("ready 1 0", "aborted", "1")
            };
            assert_eq!(c.line(), ready);
            c.cancel();
            let rejected = c.read();
            let body = rejected.object().unwrap();
            assert_eq!(body["ok"], Value::Bool(false));
            assert_eq!(body["scene"].text(), Ok(scene));
            assert_eq!(body["code"].text(), Ok("cancelled"));
            assert_eq!(body["changed"].number(), Ok("0"));
            assert_eq!(body["first_error_step"].number(), Ok(step));
            assert_eq!(body["step"].number(), Ok(step));
            assert_eq!(
                c.inspect(r#"{"topic":"receipt","id":"cancel-key"}"#),
                rejected
            );
            assert_eq!(c.snapshot(), before);
            c.send("eval", &format!(r#"{{"key":"fresh","p":{edit}}}"#));
            c.read()
        };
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
