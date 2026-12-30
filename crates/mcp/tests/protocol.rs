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

fn fixture_path(name: &str) -> std::path::PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("energon-mcp-{name}-{nonce}.ply"));
    fs::write(&path, mesh_ply()).unwrap();
    path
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

fn mcp_run(request: &str) -> Vec<String> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), request.as_bytes()).unwrap();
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
fn mcp_json_and_pipe_export_failure_preserves_independent_states() {
    for (name, pipe) in [("json", false), ("pipe", true)] {
        let expected_input = fixture_path(&format!("output-{name}-expected"));
        let expected_output = expected_input.with_file_name(format!(
            "{}-expected-output.ply",
            expected_input.file_stem().unwrap().to_string_lossy()
        ));
        let expected_plan = if pipe {
            format!("load({:?},\"mesh\")", expected_input.display())
        } else {
            format!(
                "[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}}]",
                expected_input.display()
            )
        };
        let expected_plan = if pipe {
            format!("{expected_plan:?}")
        } else {
            expected_plan
        };
        let expected = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"session\":\"r\",\"name\":\"eval\",\"arguments\":{{\"key\":\"load\",\"p\":{expected_plan}}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"session\":\"r\",\"name\":\"output\",\"arguments\":{{\"key\":\"publish-1\",\"kind\":\"export\",\"at\":{{\"m1\":1}},\"q\":{{\"path\":{:?},\"verify\":\"mesh-v1\"}}}}}}}}\n",
            expected_output.display(),
        );
        let expected_lines = mcp_run(&expected);
        assert_eq!(expected_lines.len(), 2);
        let expected_bytes = fs::read(&expected_output).unwrap();

        let input = fixture_path(&format!("output-{name}-two"));
        let output = input.with_file_name(format!(
            "{}-same.ply",
            input.file_stem().unwrap().to_string_lossy()
        ));
        let plan = if pipe {
            format!("load({:?},\"mesh\")", input.display())
        } else {
            format!(
                "[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}}]",
                input.display()
            )
        };
        let plan = if pipe { format!("{plan:?}") } else { plan };
        let request = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"session\":\"r\",\"name\":\"eval\",\"arguments\":{{\"key\":\"load\",\"p\":{plan}}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"session\":\"r\",\"name\":\"output\",\"arguments\":{{\"key\":\"publish-1\",\"kind\":\"export\",\"at\":{{\"m1\":1}},\"q\":{{\"path\":{:?},\"verify\":\"mesh-v1\"}}}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{{\"session\":\"r\",\"name\":\"output\",\"arguments\":{{\"key\":\"publish-2\",\"kind\":\"export\",\"at\":{{\"m1\":1}},\"q\":{{\"path\":{:?},\"verify\":\"mesh-v1\"}}}}}}}}\n",
            output.display(),
            output.display(),
        );
        let lines = mcp_run(&request);
        assert_eq!(lines.len(), 3);
        let expected_failure = r#"{"ok":false,"scene":"unchanged","code":"io_failed","first_error_step":1,"step":1,"changed":0,"file":"failed","staged_readback":"passed","readback":"not_requested","recovery":"inspect the output path and retry with a new key"}"#;
        assert!(
            lines[1].contains("\"structuredContent\":{\"changed\":0"),
            "line={}",
            lines[1]
        );
        assert!(
            lines[1].contains("\"file\":\"published\""),
            "line={}",
            lines[1]
        );
        assert!(lines[1].contains("\"path\":"), "line={}", lines[1]);
        assert!(lines[1].contains(r#""content":[{"type":"text","text":"{\"summary\":true,\"ok\":true,\"scene\":\"unchanged\"}"}]"#), "line={}", lines[1]);
        assert!(
            lines[2].contains(&format!("\"structuredContent\":{expected_failure}")),
            "line={}",
            lines[2]
        );
        assert!(
            lines[1].contains("\"structuredContent\":{\"changed\":0"),
            "line={}",
            lines[1]
        );
        assert!(
            lines[1].contains("\"file\":\"published\""),
            "line={}",
            lines[1]
        );
        assert!(
            lines[1].contains("\"staged_readback\":\"passed\""),
            "line={}",
            lines[1]
        );
        assert!(
            lines[1].contains("\"readback\":\"passed\""),
            "line={}",
            lines[1]
        );
        assert!(
            lines[2].contains("\"structuredContent\":{\"ok\":false"),
            "line={}",
            lines[2]
        );
        assert!(
            lines[2].contains("\"code\":\"io_failed\""),
            "line={}",
            lines[2]
        );
        assert!(
            lines[2].contains("\"first_error_step\":1"),
            "line={}",
            lines[2]
        );
        assert!(lines[2].contains("\"changed\":0"), "line={}", lines[2]);
        assert!(
            lines[2].contains("\"file\":\"failed\""),
            "line={}",
            lines[2]
        );
        assert!(
            lines[2].contains("\"staged_readback\":\"passed\""),
            "line={}",
            lines[2]
        );
        assert!(
            lines[2].contains("\"readback\":\"not_requested\""),
            "line={}",
            lines[2]
        );
        assert!(!lines[2].contains("\"file\":false"), "line={}", lines[2]);
        assert_eq!(fs::read(&output).unwrap(), expected_bytes);
        assert_eq!(
            fs::read_dir(output.parent().unwrap())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(".energon-"))
                .count(),
            0
        );
        let _ = fs::remove_file(expected_input);
        let _ = fs::remove_file(expected_output);
        let _ = fs::remove_file(input);
        let _ = fs::remove_file(output);
    }
}

#[test]
fn mcp_four_eval_forms_expose_version_bound_deviation_evidence() {
    let input = fixture_path("pv6-deviation");
    let request = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"session\":\"pv6\",\"name\":\"eval\",\"arguments\":{{\"key\":\"load\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"assert\",\"args\":[\"deviation_max\",\"<=\",\"0.2m\"]}}]}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"session\":\"pv6\",\"name\":\"inspect\",\"arguments\":{{\"topic\":\"mesh.health\",\"id\":\"m1\"}}}}}}\n",
        input.display()
    );
    let json = mcp_run(&request);
    assert!(json[0].contains(r#"structuredContent":{"ok":true"#));
    assert!(json[1].contains("\"method\":\"vertex_bidirectional_v1\""));
    assert!(json[1].contains("\"quality\":\"bounded\""));
    let _ = fs::remove_file(input);
}

fn large_mesh_ply_for_cancel() -> Vec<u8> {
    let count = 500_000usize;
    let mut bytes = format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {count}\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n"
    )
    .into_bytes();
    for index in 0..count {
        let point = match index {
            1 => [1.0f32, 0.0, 0.0],
            2 => [0.0, 1.0, 0.0],
            _ => [0.0, 0.0, 0.0],
        };
        for value in point {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    bytes.push(3);
    for index in [0i32, 1, 2] {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    bytes
}

#[test]
fn mcp_cancelled_in_flight_request_rolls_back_and_session_continues() {
    let input = fixture_path("cancel-in-flight");
    fs::write(&input, large_mesh_ply_for_cancel()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let stdin = child.stdin.as_mut().unwrap();
    let load = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"session\":\"cancel\",\"name\":\"eval\",\"arguments\":{{\"key\":\"load\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}}]}}}}}}\n",
        input.display()
    );
    std::io::Write::write_all(stdin, load.as_bytes()).unwrap();
    std::io::Write::flush(stdin).unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
    assert!(line.contains("\"scene\":\"unchanged\""), "{line}");
    let mut ops = String::from("{\"op\":\"on\",\"args\":[\"m1\",1]}");
    for _ in 0..63 {
        ops.push_str(r#",{"op":"move_x","args":["1um"]}"#);
    }
    let edit = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"session\":\"cancel\",\"name\":\"eval\",\"arguments\":{{\"key\":\"cancel-key\",\"p\":[{ops}]}}}}}}\n"
    );
    std::io::Write::write_all(stdin, edit.as_bytes()).unwrap();
    std::io::Write::flush(stdin).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::io::Write::write_all(
        stdin,
        b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"session\":\"cancel\",\"requestId\":2,\"reason\":{\"code\":\"cancelled\"}}}\n",
    )
    .unwrap();
    std::io::Write::flush(stdin).unwrap();
    line.clear();
    std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
    assert!(line.contains("\"isError\":true"), "{line}");
    assert!(line.contains("\"scene\":\"rolled_back\""), "{line}");
    assert!(line.contains("\"code\":\"cancelled\""), "{line}");
    std::io::Write::write_all(
        stdin,
        b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"session\":\"cancel\",\"name\":\"inspect\",\"arguments\":{}}}\n",
    )
    .unwrap();
    std::io::Write::flush(stdin).unwrap();
    line.clear();
    std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
    assert!(line.contains("\"topic\":\"core\""), "{line}");
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let _ = fs::remove_file(input);
}
