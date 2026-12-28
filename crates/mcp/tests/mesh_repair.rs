use std::{
    fs,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn mcp_json_and_pipe_repair_share_transaction_and_history() {
    let path = std::env::temp_dir().join(format!(
        "energon-mcp-repair-{}.obj",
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
    let request = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"session\":\"repair\",\"name\":\"eval\",\"arguments\":{{\"key\":\"load\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}}]}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"session\":\"repair\",\"name\":\"eval\",\"arguments\":{{\"key\":\"bad\",\"p\":\"m1@1 | mesh.repair() | assert(\\\"faces\\\",\\\"==\\\",2)\"}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{{\"session\":\"repair\",\"name\":\"eval\",\"arguments\":{{\"key\":\"fix\",\"p\":\"m1@1 | mesh.repair()\"}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{{\"session\":\"repair\",\"name\":\"inspect\",\"arguments\":{{\"topic\":\"mesh.repair\",\"id\":\"fix\"}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{{\"session\":\"repair\",\"name\":\"tx\",\"arguments\":{{\"key\":\"undo\",\"action\":\"undo\",\"head\":\"t1\"}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{{\"session\":\"repair\",\"name\":\"tx\",\"arguments\":{{\"key\":\"redo\",\"action\":\"redo\",\"head\":\"t2\"}}}}}}\n",
        path.display()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), request.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let _ = fs::remove_file(path);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.matches("\"scene\":\"committed\"").count(), 3);
    assert!(text.contains("\"scene\":\"rolled_back\""));
    assert!(text.contains("\"repairs\":"));
    assert!(text.contains("\"faces\":"));
}
