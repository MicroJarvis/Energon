use std::{
    fs,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

fn run(input: &str) -> Vec<String> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_energon"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), input.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn json_and_pipe_repair_share_transaction_and_history() {
    let path = std::env::temp_dir().join(format!(
        "energon-cli-repair-{}.obj",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::write(
        &path,
        b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\nf 1 3 2\nf 1 1 2\n",
    )
    .unwrap();
    let input = format!(
        "{{\"session\":\"repair\",\"tool\":\"eval\",\"args\":{{\"key\":\"load\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}}]}}}}\n{{\"session\":\"repair\",\"tool\":\"eval\",\"args\":{{\"key\":\"bad\",\"p\":\"m1@1 | mesh.repair() | assert(\\\"faces\\\",\\\"==\\\",2)\"}}}}\n{{\"session\":\"repair\",\"tool\":\"eval\",\"args\":{{\"key\":\"fix\",\"p\":\"m1@1 | mesh.repair()\"}}}}\n{{\"session\":\"repair\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"mesh.repair\",\"id\":\"fix\"}}}}\n{{\"session\":\"repair\",\"tool\":\"tx\",\"args\":{{\"key\":\"undo\",\"action\":\"undo\",\"head\":\"t1\"}}}}\n{{\"session\":\"repair\",\"tool\":\"tx\",\"args\":{{\"key\":\"redo\",\"action\":\"redo\",\"head\":\"t2\"}}}}\n",
        path.display()
    );
    let lines = run(&input);
    let _ = fs::remove_file(path);
    assert!(lines[0].contains("\"scene\":\"unchanged\""));
    assert!(lines[1].contains("\"scene\":\"rolled_back\""));
    assert!(lines[2].contains("\"scene\":\"committed\""));
    assert!(lines[2].contains("\"repairs\":"));
    assert!(lines[3].contains("\"faces\":"));
    assert!(lines[4].contains("\"scene\":\"committed\""));
    assert!(lines[5].contains("\"scene\":\"committed\""));
}
