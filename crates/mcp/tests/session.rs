//! Black-box stdio tests. The second process has no access to the inputs.
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

type Test = Result<(), Box<dyn std::error::Error>>;

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_energon-mcp"));
    cmd.current_dir(dir).args(["--session-dir", "session"]);
    cmd
}

fn request(name: &str, args: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#
    )
}

fn run(dir: &Path, calls: &[(&str, &str)]) -> io::Result<Vec<String>> {
    let mut child = command(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("stdin"))?;
    let mut replies = BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("stdout"))?,
    )
    .lines();
    let mut lines = Vec::new();
    for (tool, args) in calls {
        writeln!(input, "{}", request(tool, args))?;
        lines.push(
            replies
                .next()
                .ok_or_else(|| io::Error::other("missing response"))??,
        );
    }
    let other = command(dir).stdin(Stdio::null()).output()?;
    assert!(!other.status.success() && other.stdout.is_empty());
    assert!(String::from_utf8_lossy(&other.stderr).contains("session lock"));
    drop(input);
    assert!(child.wait()?.success());
    Ok(lines)
}

#[test]
fn restart_restores_names_versions_history_receipts_and_selection() -> Test {
    let dir = std::env::temp_dir().join(format!(
        "mcp-restart-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&dir)?;
    let obj = "v -1 -1 0\nv 1 -1 0\nv 1 1 0\nv -1 1 0\nf 1 2 3\nf 1 3 4\n";
    fs::write(dir.join("a.obj"), obj)?;
    let first = r#"{"key":"a","p":[{"op":"load","args":["a.obj","mesh"]}]}"#;
    let rejected =
        r#"{"key":"bad","p":"load(\"a.obj\",\"mesh\")|move_x(1)|assert(\"vertices\",\"==\",5)"}"#;
    let before = run(
        &dir,
        &[
            ("eval", first),
            ("eval", r#"{"key":"edit","p":"m1@1|move_x(1)"}"#),
            ("eval", r#"{"key":"b","p":"load(\"a.obj\",\"mesh\")"}"#),
            (
                "eval",
                r#"{"key":"sel","p":"m2@1|select(\"face\",\"row<1\")"}"#,
            ),
            ("eval", rejected),
            ("inspect", "{}"),
        ],
    )?;
    assert!(before[0].contains(r#""loaded":["m1"]"#));
    assert!(before[2].contains(r#""loaded":["m2"]"#));
    assert!(before[3].contains(r#""sel":"s1""#));
    assert!(before[4].contains("rolled_back"));
    fs::rename(dir.join("a.obj"), dir.join("new.obj"))?;
    let after = run(
        &dir,
        &[
            ("inspect", "{}"),
            ("eval", r#"{"key":"a","p":"load(\"a.obj\",\"mesh\")"}"#),
            ("eval", rejected),
            ("eval", r#"{"key":"b","p":"load(\"new.obj\",\"mesh\")"}"#),
            ("tx", r#"{"key":"undo","head":"t1","action":"undo"}"#),
            ("eval", r#"{"key":"stale","p":"m1@2|move_x(1)"}"#),
            (
                "eval",
                r#"{"key":"oldsel","p":"m2@1|use(\"s1\")|delete()"}"#,
            ),
            (
                "eval",
                r#"{"key":"cut","p":"m2@1|rebind(\"s1\")|delete()|assert(\"faces\",\"==\",1)"}"#,
            ),
            ("eval", r#"{"key":"next","p":"load(\"new.obj\",\"mesh\")"}"#),
            ("inspect", "{}"),
        ],
    )?;
    assert_eq!(after[0], before[5]);
    assert_eq!(after[1], before[0]);
    assert_eq!(after[2], before[4]);
    assert!(after[3].contains("key_conflict"));
    assert!(after[4].contains(r#""m1":3"#));
    assert!(after[5].contains("stale_rev"));
    assert!(after[6].contains("stale_selection"));
    assert!(after[7].contains(r#""m2":2"#), "{}", after[7]);
    assert!(after[8].contains(r#""loaded":["m4"]"#));
    assert_eq!(run(&dir, &[("inspect", "{}")])?[0], after[9]);
    let db = dir.join("session");
    let head = fs::read(db.join("HEAD"))?;
    let asset = fs::read_dir(&db)?
        .filter_map(Result::ok)
        .map(|e| e.path().join("0/a.obj"))
        .find(|p| p.is_file())
        .ok_or("no snapshot")?;
    fs::write(&asset, b"corrupt")?;
    assert!(
        !command(&dir)
            .stdin(Stdio::null())
            .output()?
            .status
            .success()
    );
    fs::remove_file(asset)?;
    assert!(
        !command(&dir)
            .stdin(Stdio::null())
            .output()?
            .status
            .success()
    );
    assert_eq!(head, fs::read(db.join("HEAD"))?);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn array_schema_and_invalid_envelopes_are_closed() -> Test {
    let mut input = String::from("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n");
    for args in [
        r#"{"key":"a","p":[]}"#,
        r#"{"key":"b","p":[{"op":"load","args":["missing","mesh"]},"delete()"]}"#,
        r#"{"key":"c","p":[{"op":"load","path":"x"}]}"#,
        r#"{"key":"d","p":[{"op":"load","args":["x","mesh"]}],"steps":[]}"#,
        r#"{"key":"e","p":[{"op":"load","args":["x","mesh"],"other":0}]}"#,
    ] {
        input.push_str(&request("eval", args));
        input.push('\n');
    }
    input.push_str(&request("inspect", "{}"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("stdin")?
        .write_all(input.as_bytes())?;
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 7);
    assert!(lines[0].contains(r#""required":["op","args"],"additionalProperties":false"#));
    for reply in &lines[1..6] {
        assert!(
            reply.contains(r#""isError":true"#)
                && reply.contains(r#""code":"bad_args""#)
                && reply.contains(r#""example":[{"op":"load""#)
        );
    }
    assert!(lines[6].contains(r#""objects":[]"#));
    Ok(())
}
