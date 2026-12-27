use std::{
    fs,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

fn mesh_ply() -> Vec<u8> {
    let mut bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
    for value in [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.push(3);
    for index in [0_i32, 1, 2] {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    bytes
}

#[test]
fn mcp_lists_exactly_four_tools_and_keeps_images_explicit() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        child.stdin.as_mut().unwrap(),
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"inspect\",\"arguments\":{\"topic\":\"core\"}}}\n",
    )
    .unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let first = text.lines().next().unwrap();
    assert_eq!(first.matches("\"name\":").count(), 4);
    assert!(text.contains("\"isError\":false"));
    assert!(!text.contains("\"images\""));
}

#[test]
fn mcp_real_load_and_edit_matches_cli_semantics() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let input = std::env::temp_dir().join(format!("energon-mcp-{nonce}.ply"));
    fs::write(&input, mesh_ply()).unwrap();
    let pipe = format!("load({:?},\"mesh\") | move_x(\"1mm\")", input.display());
    let request = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"session\":\"same\",\"name\":\"eval\",\"arguments\":{{\"key\":\"load\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"move_x\",\"args\":[\"1mm\"]}}]}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"session\":\"same\",\"name\":\"inspect\",\"arguments\":{{\"topic\":\"core\"}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{{\"session\":\"pipe\",\"name\":\"eval\",\"arguments\":{{\"key\":\"pipe\",\"p\":{:?}}}}}}}\n",
        input.display(),
        pipe
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), request.as_bytes()).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"scene\":\"committed\""));
    assert!(text.contains("\"count\":3"));
    assert_eq!(text.matches("\"scene\":\"committed\"").count(), 2);
    let _ = fs::remove_file(input);
}
