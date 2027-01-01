use energon_adapter::plan;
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
fn mcp_initialize_reports_aligned_server_version() {
    let lines = mcp_run("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n");
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains(r#""protocolVersion":"2025-11-25""#),
        "{}",
        lines[0]
    );
    assert!(
        lines[0].contains(r#""serverInfo":{"name":"energon-mcp","version":"1.0.1"}"#),
        "{}",
        lines[0]
    );
    assert!(!lines[0].contains("0.1.0"), "{}", lines[0]);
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
    assert!(text.contains(r#""content":[{"type":"text","text":"ok"}]"#));
    assert!(!text.contains("\"isError\":false"));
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
        let expected_success = format!(
            r#"{{"ok":true,"scene":"unchanged","changed":0,"at":{{"m1": 1}},"file":"published","staged_readback":"passed","readback":"passed","path":{:?},"verify":"mesh-v1"}}"#,
            output.display()
        );
        let expected_failure = r#"{"ok":false,"scene":"unchanged","code":"already_exists","first_error_step":1,"step":1,"changed":0,"file":"failed","staged_readback":"passed","readback":"not_requested","recovery":"choose a new output path or pass q.overwrite=true with a new key"}"#;
        assert!(
            lines[1].contains(&format!("\"structuredContent\":{expected_success}")),
            "line={}",
            lines[1]
        );
        assert!(
            lines[1].contains("\"file\":\"published\""),
            "line={}",
            lines[1]
        );
        assert!(lines[1].contains("\"path\":"), "line={}", lines[1]);
        assert!(
            lines[1].contains(r#""content":[{"type":"text","text":"ok:unchanged"}]"#),
            "line={}",
            lines[1]
        );
        assert!(!lines[1].contains("\"isError\":false"), "line={}", lines[1]);
        assert!(
            lines[2].contains(&format!("\"structuredContent\":{expected_failure}")),
            "line={}",
            lines[2]
        );
        assert!(
            lines[2].contains("\"structuredContent\":{\"ok\":false"),
            "line={}",
            lines[2]
        );
        assert!(
            lines[2].contains("\"code\":\"already_exists\""),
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

#[path = "../../adapter/tests/process/cancel.rs"]
mod cancel;

#[test]
fn mcp_cancelled_before_first_write_aborts_and_session_continues() {
    cancel::check(
        env!("CARGO_BIN_EXE_energon-mcp"),
        cancel::Phase::BeforeWrite,
    );
}

#[test]
fn mcp_cancelled_in_flight_request_rolls_back_and_session_continues() {
    cancel::check(env!("CARGO_BIN_EXE_energon-mcp"), cancel::Phase::Staged);
}

#[test]
fn mcp_cancelled_after_commit_preserves_receipt() {
    cancel::check(env!("CARGO_BIN_EXE_energon-mcp"), cancel::Phase::Committed);
}

#[test]
fn mcp_cancelled_request_id_isolates_unknown_completed_and_reused_ids() {
    cancel::check_mcp_request_id_isolation(env!("CARGO_BIN_EXE_energon-mcp"));
}

#[test]
fn mcp_cancelled_rejects_malformed_controls_and_reclaims_timeout_threads() {
    cancel::check_mcp_control_envelope_and_timeout_cleanup(env!("CARGO_BIN_EXE_energon-mcp"));
}

#[test]
fn mcp_trial_bugs_regression_multi_load_reload_overwrite_split_and_normal_mismatch() {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("energon-mcp-trial-{}-{ts}", std::process::id()));
    fs::create_dir(&dir).unwrap();

    let a_path = dir.join("mesh_a.ply");
    fs::write(
        &a_path,
        "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n",
    )
    .unwrap();
    let b_path = dir.join("mesh_b.ply");
    fs::write(
        &b_path,
        "ply\nformat ascii 1.0\nelement vertex 5\nproperty float x\nproperty float y\nproperty float z\nelement face 3\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n0 -1 0\n0 0 1\n3 0 1 2\n3 0 1 3\n3 0 1 4\n",
    )
    .unwrap();
    let bad_n_path = dir.join("bad_normals.ply");
    fs::write(
        &bad_n_path,
        "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nproperty float nx\nproperty float ny\nproperty float nz\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0 0 0 -1\n1 0 0 0 0 -1\n0 1 0 0 0 -1\n3 0 1 2\n",
    )
    .unwrap();
    let zero_n_path = dir.join("zero_normals.ply");
    fs::write(
        &zero_n_path,
        "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nproperty float nx\nproperty float ny\nproperty float nz\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0 0 0 0\n1 0 0 0 0 0\n0 1 0 0 0 0\n3 0 1 2\n",
    )
    .unwrap();
    let export_path = dir.join("exported.ply");
    fs::write(&export_path, b"preexisting").unwrap();

    let requests = [
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"session":"trial","name":"eval","arguments":{{"key":"l1","p":[{{"op":"load","args":[{:?},"mesh"]}}]}}}}}}"#,
            a_path.display()
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"session":"trial","name":"eval","arguments":{{"key":"l2","p":{:?}}}}}}}"#,
            format!(r#"load({:?},"mesh")"#, b_path.display())
        ),
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"session":"trial","name":"inspect","arguments":{"topic":"core"}}}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"session":"trial","name":"inspect","arguments":{"topic":"ops"}}}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"session":"trial","name":"inspect","arguments":{"topic":"no_such_topic"}}}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"session":"trial","name":"eval","arguments":{"key":"split","p":"on(\"m2\",1)|mesh.split_nonmanifold()"}}}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"session":"trial","name":"inspect","arguments":{"topic":"mesh.health","id":"m2"}}}"#.to_owned(),
        format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"session":"trial","name":"output","arguments":{{"key":"ex1","kind":"export","at":{{"m2":2}},"q":{{"path":{:?},"verify":"mesh-v1"}}}}}}}}"#,
            export_path.display()
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"session":"trial","name":"output","arguments":{{"key":"ex2","kind":"export","at":{{"m2":2}},"q":{{"path":{:?},"verify":"mesh-v1","overwrite":true}}}}}}}}"#,
            export_path.display()
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"session":"trial","name":"eval","arguments":{{"key":"badn","p":[{{"op":"load","args":[{:?},"mesh"]}}]}}}}}}"#,
            bad_n_path.display()
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"session":"trial","name":"eval","arguments":{{"key":"zeron","p":[{{"op":"load","args":[{:?},"mesh"]}}]}}}}}}"#,
            zero_n_path.display()
        ),
    ];
    let lines = mcp_run(&(requests.join("\n") + "\n"));
    assert_eq!(lines.len(), 11);
    assert!(lines[0].contains(r#""ok":true"#), "{}", lines[0]);
    assert!(lines[1].contains(r#""loaded":["m2"]"#), "{}", lines[1]);
    assert!(
        lines[2].contains(r#""id":"m1""#) && lines[2].contains(r#""id":"m2""#),
        "{}",
        lines[2]
    );
    assert!(
        lines[3].contains(r#""mesh.split_nonmanifold""#) && lines[3].contains(r#""mesh.simplify""#),
        "{}",
        lines[3]
    );
    assert!(
        lines[4].contains(r#""isError":true"#) && lines[4].contains(r#""code":"unsupported""#),
        "{}",
        lines[4]
    );
    assert!(
        lines[5].contains(r#""scene":"committed""#) && lines[5].contains(r#""split_edges":1"#),
        "{}",
        lines[5]
    );
    assert!(
        lines[6].contains(r#""non_manifold_edges":0"#)
            && lines[6].contains(r#""non_manifold_vertices":0"#),
        "{}",
        lines[6]
    );
    assert!(
        lines[7].contains(r#""code":"already_exists""#),
        "{}",
        lines[7]
    );
    assert!(
        lines[8].contains(r#""file":"published""#) && lines[8].contains(r#""readback":"passed""#),
        "{}",
        lines[8]
    );
    assert!(
        lines[9].contains(r#""code":"normal_mismatch""#),
        "{}",
        lines[9]
    );
    assert!(
        lines[10].contains(r#""code":"normal_mismatch""#),
        "{}",
        lines[10]
    );

    // Externally modify mesh_a.ply at same path and reload in fresh MCP process.
    fs::write(
        &a_path,
        "ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\nelement face 2\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n2 0 0\n0 2 0\n2 2 0\n3 0 1 2\n3 1 3 2\n",
    )
    .unwrap();
    let reload_reqs = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"session\":\"trial2\",\"name\":\"eval\",\"arguments\":{{\"key\":\"r1\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}}]}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"session\":\"trial2\",\"name\":\"inspect\",\"arguments\":{{\"topic\":\"mesh.health\",\"id\":\"m1\"}}}}}}\n",
        a_path.display()
    );
    let reload_lines = mcp_run(&reload_reqs);
    assert!(
        reload_lines[0].contains(r#""ok":true"#),
        "{}",
        reload_lines[0]
    );
    assert!(
        reload_lines[1].contains(r#""faces":2"#),
        "{}",
        reload_lines[1]
    );

    let _ = fs::remove_dir_all(dir);
}
