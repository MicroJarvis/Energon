use std::{
    fs,
    path::Path,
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
    let path = std::env::temp_dir().join(format!("energon-d4-{name}-{nonce}.ply"));
    fs::write(&path, mesh_ply()).unwrap();
    path
}

fn gaussian_ply() -> Vec<u8> {
    let comments = "comment energon.frame.v1\ncomment energon.unit m\ncomment energon.up +Y\ncomment energon.source_to_canonical 1 0 0 0 0 1 0 0 0 0 1 0 0 0 0 1\ncomment energon.canonical_to_source 1 0 0 0 0 1 0 0 0 0 1 0 0 0 0 1\ncomment energon.origin_shift 0 0 0\n";
    let mut bytes = format!(
        "ply\nformat binary_little_endian 1.0\n{comments}element vertex 2\nproperty float x\nproperty float y\nproperty float z\nproperty float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\nproperty float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\nproperty float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\nend_header\n"
    )
    .into_bytes();
    for row in [
        [
            0.0_f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
        ],
        [
            1.0_f32, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
        ],
    ] {
        for value in row {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    bytes
}

#[test]
fn json_and_pipe_share_receipts_and_fail_atomically() {
    let path = fixture_path("json");
    let pipe = format!("load({:?},\"mesh\") | move_x(\"1mm\")", path.display());
    let input = format!(
        "{{\"session\":\"a\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n{{\"session\":\"a\",\"tool\":\"eval\",\"args\":{{\"key\":\"load-1\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"move_x\",\"args\":[\"1mm\"]}}]}}}}\n{{\"session\":\"a\",\"tool\":\"eval\",\"args\":{{\"key\":\"load-1\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"move_x\",\"args\":[\"1mm\"]}}]}}}}\n{{\"session\":\"a\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n{{\"session\":\"b\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n{{\"session\":\"pipe\",\"tool\":\"eval\",\"args\":{{\"key\":\"pipe-1\",\"p\":{:?}}}}}\n",
        path.display(),
        path.display(),
        pipe,
    );
    let lines = run(&input);
    let _ = fs::remove_file(&path);
    assert!(lines[0].contains("\"tools\":["));
    assert!(lines[0].contains("\"objects\":[]"));
    assert!(lines[1].contains("\"scene\":\"committed\""));
    assert_eq!(lines[1], lines[2]);
    assert!(lines[3].contains("\"rev\":1"));
    assert!(lines[3].contains("\"count\":3"));
    assert!(lines[4].contains("\"rev\":0"));
    assert_eq!(lines[1], lines[5]);
}

#[test]
fn cli_real_export_has_file_and_readback_receipt() {
    let input = fixture_path("export");
    let output = input.with_file_name("published.ply");
    let _ = fs::remove_file(&output);
    let request = format!(
        "{{\"session\":\"export\",\"tool\":\"eval\",\"args\":{{\"key\":\"load\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}}]}}}}\n{{\"session\":\"export\",\"tool\":\"eval\",\"args\":{{\"key\":\"edit\",\"p\":[{{\"op\":\"on\",\"args\":[\"m1\",1]}},{{\"op\":\"move_x\",\"args\":[\"1mm\"]}}]}}}}\n{{\"session\":\"export\",\"tool\":\"output\",\"args\":{{\"key\":\"out\",\"kind\":\"export\",\"at\":{{\"m1\":2}},\"q\":{{\"path\":{:?},\"verify\":\"mesh-v1\"}}}}}}\n{{\"session\":\"export\",\"tool\":\"output\",\"args\":{{\"key\":\"out-duplicate\",\"kind\":\"export\",\"at\":{{\"m1\":2}},\"q\":{{\"path\":{:?},\"verify\":\"mesh-v1\"}}}}}}\n{{\"session\":\"export\",\"tool\":\"output\",\"args\":{{\"key\":\"render\",\"kind\":\"render\",\"at\":{{\"m1\":2}},\"q\":{{\"mode\":\"flat\",\"tile\":384,\"views\":[\"front\"]}}}}}}\n",
        input.display(),
        output.display(),
        output.display(),
    );
    let lines = run(&request);
    assert!(lines[0].contains("\"ok\":true"));
    assert!(lines[2].contains("\"staged_readback\":\"passed\""));
    assert!(lines[2].contains("\"readback\":\"passed\""));
    assert!(lines[3].contains("\"code\":\"io_failed\""));
    assert!(
        lines[4].contains("\"code\":\"render_failed\"")
            || lines[4].contains("\"render\":\"ready\"")
    );
    assert!(!lines[4].contains("\"images\""));
    assert!(Path::new(&output).is_file());
    assert_ne!(fs::read(&input).unwrap(), fs::read(&output).unwrap());
    let _ = fs::remove_file(input);
    let _ = fs::remove_file(output);
}

#[test]
fn cli_json_and_pipe_export_failure_preserves_independent_states() {
    for (name, pipe) in [("json", false), ("pipe", true)] {
        let expected_input = fixture_path(&format!("output-{name}-expected"));
        let expected_output = expected_input.with_file_name(format!(
            "{}-expected.ply",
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
            "{{\"session\":\"r\",\"tool\":\"eval\",\"args\":{{\"key\":\"load\",\"p\":{expected_plan}}}}}\n{{\"session\":\"r\",\"tool\":\"output\",\"args\":{{\"key\":\"publish-1\",\"kind\":\"export\",\"at\":{{\"m1\":1}},\"q\":{{\"path\":{:?},\"verify\":\"mesh-v1\"}}}}}}\n",
            expected_output.display(),
        );
        let expected_lines = run(&expected);
        assert_eq!(expected_lines.len(), 2);
        let expected_bytes = fs::read(&expected_output).unwrap_or_else(|error| {
            panic!(
                "{name} expected export failed: path={} error={error} responses={expected_lines:?}",
                expected_output.display()
            )
        });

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
            "{{\"session\":\"r\",\"tool\":\"eval\",\"args\":{{\"key\":\"load\",\"p\":{plan}}}}}\n{{\"session\":\"r\",\"tool\":\"output\",\"args\":{{\"key\":\"publish-1\",\"kind\":\"export\",\"at\":{{\"m1\":1}},\"q\":{{\"path\":{:?},\"verify\":\"mesh-v1\"}}}}}}\n{{\"session\":\"r\",\"tool\":\"output\",\"args\":{{\"key\":\"publish-2\",\"kind\":\"export\",\"at\":{{\"m1\":1}},\"q\":{{\"path\":{:?},\"verify\":\"mesh-v1\"}}}}}}\n",
            output.display(),
            output.display(),
        );
        let lines = run(&request);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], r#"{"ok":true,"scene":"unchanged","changed":0}"#);
        assert!(
            lines[1].contains("\"file\":\"published\""),
            "{name} first export response: {}",
            lines[1]
        );
        assert!(lines[1].contains("\"staged_readback\":\"passed\""));
        assert!(lines[1].contains("\"readback\":\"passed\""));
        assert_eq!(
            lines[2],
            r#"{"ok":false,"scene":"unchanged","code":"io_failed","first_error_step":1,"step":1,"changed":0,"file":"failed","staged_readback":"passed","readback":"not_requested","recovery":"inspect the output path and retry with a new key"}"#
        );
        assert!(!lines[2].contains("\"file\":false"));
        assert!(!lines[2].contains("\"staged_readback\":false"));
        assert!(!lines[2].contains("\"readback\":false"));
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
fn failed_real_batch_discards_loaded_scene_and_key_replays_rejection() -> std::io::Result<()> {
    // Both triangles touch the locked boundary. A one-face input would
    // already meet the target and intentionally succeed without history.
    let path = std::env::temp_dir().join(format!("energon-atomic-{}.obj", std::process::id()));
    fs::write(
        &path,
        b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3\nf 1 3 4\n",
    )?;
    let input = format!(
        "{{\"session\":\"atomic\",\"tool\":\"eval\",\"args\":{{\"key\":\"bad\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"mesh.simplify\",\"args\":[1]}}]}}}}\n{{\"session\":\"atomic\",\"tool\":\"eval\",\"args\":{{\"key\":\"bad\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"mesh.simplify\",\"args\":[1]}}]}}}}\n{{\"session\":\"atomic\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n",
        path.display(),
        path.display(),
    );
    let lines = run(&input);
    let _ = fs::remove_file(path);
    assert!(lines[0].contains("\"code\":\"target_conflict\""));
    assert!(lines[0].contains(r#""reachable_faces":2"#));
    assert_eq!(lines[0], lines[1]);
    assert!(lines[2].contains("\"objects\":[]"));
    Ok(())
}

#[test]
fn failed_assert_reports_rolled_back_after_real_staged_write() {
    let path = fixture_path("rollback");
    let input = format!(
        "{{\"session\":\"rollback\",\"tool\":\"eval\",\"args\":{{\"key\":\"bad-assert\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"move_x\",\"args\":[\"1mm\"]}},{{\"op\":\"assert\",\"args\":[\"vertices\",\"==\",4]}}]}}}}\n{{\"session\":\"rollback\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n",
        path.display(),
    );
    let lines = run(&input);
    let _ = fs::remove_file(path);
    assert!(lines[0].contains("\"scene\":\"rolled_back\""));
    assert!(lines[0].contains("\"first_error_step\":3"));
    assert!(lines[1].contains("\"objects\":[]"));
}

#[test]
fn real_gaussian_selection_freeze_and_opacity_edit_use_live_rows() {
    let path = fixture_path("gaussian");
    fs::write(&path, gaussian_ply()).unwrap();
    let input = format!(
        "{{\"session\":\"gs\",\"tool\":\"eval\",\"args\":{{\"key\":\"select-edit\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"gs\"]}},{{\"op\":\"select\",\"args\":[\"splat\",\"opacity>0.5\"]}},{{\"op\":\"assert\",\"args\":[\"fraction\",\"<=\",0.5]}},{{\"op\":\"gs.opacity\",\"args\":[\"selection\",0.1]}}]}}}}\n{{\"session\":\"gs\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n",
        path.display(),
    );
    let lines = run(&input);
    let _ = fs::remove_file(path);
    assert!(lines[0].contains("\"scene\":\"committed\""));
    assert!(lines[0].contains("\"changed\":1"));
    assert!(lines[1].contains("\"kind\":\"gs\""));
    assert!(lines[1].contains("\"count\":2"));
    assert!(lines[1].contains("\"rev\":2"));
}

#[test]
fn real_soft_clip_is_scene_transactional_and_reversible() {
    let path = fixture_path("soft-clip");
    fs::write(&path, gaussian_ply()).unwrap();
    let input = format!(
        "{{\"session\":\"soft\",\"tool\":\"eval\",\"args\":{{\"key\":\"clip\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"gs\",\"world\"]}},{{\"op\":\"gs.soft_clip\",\"args\":[[-1,-1,-1],[1,1,1],3,0.000001]}}]}}}}\n{{\"session\":\"soft\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n{{\"session\":\"soft\",\"tool\":\"tx\",\"args\":{{\"key\":\"undo\",\"action\":\"undo\",\"head\":\"t1\"}}}}\n{{\"session\":\"soft\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n{{\"session\":\"soft\",\"tool\":\"tx\",\"args\":{{\"key\":\"redo\",\"action\":\"redo\",\"head\":\"t2\"}}}}\n{{\"session\":\"soft\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n",
        path.display(),
    );
    let lines = run(&input);
    let _ = fs::remove_file(&path);
    assert!(lines[0].contains("\"scene\":\"committed\""));
    assert!(lines[0].contains("\"changed\":2"));
    assert!(lines[1].contains("\"rev\":1"));
    assert!(lines[1].contains("\"count\":2"));
    assert!(lines[2].contains("\"tx\":\"t2\""));
    assert!(lines[3].contains("\"rev\":2"));
    assert!(lines[4].contains("\"tx\":\"t3\""));
    assert!(lines[5].contains("\"rev\":3"));
}

#[test]
fn real_history_undo_and_redo_advance_heads_without_fake_state() {
    let path = fixture_path("history");
    let input = format!(
        "{{\"session\":\"history\",\"tool\":\"eval\",\"args\":{{\"key\":\"edit\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"move_x\",\"args\":[\"1mm\"]}}]}}}}\n{{\"session\":\"history\",\"tool\":\"tx\",\"args\":{{\"key\":\"undo\",\"action\":\"undo\",\"head\":\"t1\"}}}}\n{{\"session\":\"history\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n{{\"session\":\"history\",\"tool\":\"tx\",\"args\":{{\"key\":\"redo\",\"action\":\"redo\",\"head\":\"t2\"}}}}\n{{\"session\":\"history\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"core\"}}}}\n",
        path.display(),
    );
    let lines = run(&input);
    let _ = fs::remove_file(path);
    assert!(lines[0].contains("\"tx\":\"t1\""));
    assert!(lines[1].contains("\"tx\":\"t2\""));
    assert!(lines[2].contains("\"tx\":\"t2\""));
    assert!(lines[3].contains("\"tx\":\"t3\""));
    assert!(lines[4].contains("\"tx\":\"t3\""));
}

#[test]
fn cli_four_eval_forms_expose_version_bound_deviation_evidence() {
    let input = fixture_path("pv6-deviation");
    let request = format!(
        "{{\"session\":\"pv6\",\"tool\":\"eval\",\"args\":{{\"key\":\"load\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}},{{\"op\":\"assert\",\"args\":[\"deviation_max\",\"<=\",\"0.2m\"]}}]}}}}\n{{\"session\":\"pv6\",\"tool\":\"inspect\",\"args\":{{\"topic\":\"mesh.health\",\"id\":\"m1\"}}}}\n",
        input.display()
    );
    let json = run(&request);
    assert!(json[0].contains("\"scene\":\"unchanged\""));
    assert!(json[1].contains("\"method\":\"vertex_bidirectional_v1\""));
    assert!(json[1].contains("\"quality\":\"bounded\""));
    let pipe = format!(
        "{{\"session\":\"pv6\",\"tool\":\"eval\",\"args\":{{\"key\":\"load\",\"p\":{:?}}}}}\n",
        format!(
            "load({:?},\"mesh\") | assert(\"deviation_max\",\"<=\",\"0.2m\")",
            input.display()
        )
    );
    let lines = run(&pipe);
    assert!(lines[0].contains("\"scene\":\"unchanged\""));
    let _ = fs::remove_file(input);
}

fn large_mesh_ply() -> Vec<u8> {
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
fn cli_cancelled_in_flight_request_rolls_back_and_session_continues() {
    for pipe in [false, true] {
        let input = fixture_path("cancel-in-flight");
        fs::write(&input, large_mesh_ply()).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_energon"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        let stdin = child.stdin.as_mut().unwrap();
        let load_plan = if pipe {
            format!("load({:?},\"mesh\")", input.display())
        } else {
            format!(r#"[{{"op":"load","args":[{:?},"mesh"]}}]"#, input.display())
        };
        let load_wire = if pipe {
            format!("{:?}", load_plan)
        } else {
            load_plan
        };
        let load_request =
            "{\"session\":\"cancel\",\"tool\":\"eval\",\"args\":{\"key\":\"load\",\"p\":"
                .to_owned()
                + &load_wire
                + "}}\n";
        std::io::Write::write_all(stdin, load_request.as_bytes()).unwrap();
        std::io::Write::flush(stdin).unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
        assert!(line.contains("\"scene\":\"unchanged\""), "{line}");
        let plan = if pipe {
            format!("on(\"m1\",1) | {}", ["move_x(\"1um\")"; 63].join(" | "))
        } else {
            let mut ops = r#"{"op":"on","args":["m1",1]}"#.to_owned();
            for _ in 0..63 {
                ops.push_str(r#",{"op":"move_x","args":["1um"]}"#);
            }
            format!("[{ops}]")
        };
        let wire_plan = if pipe { format!("{:?}", plan) } else { plan };
        let request =
            "{\"session\":\"cancel\",\"tool\":\"eval\",\"args\":{\"key\":\"cancel-key\",\"p\":"
                .to_owned()
                + &wire_plan
                + "}}\n";
        std::io::Write::write_all(stdin, request.as_bytes()).unwrap();
        std::io::Write::flush(stdin).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::io::Write::write_all(
            stdin,
            b"{\"session\":\"cancel\",\"control\":{\"key\":\"cancel-key\",\"action\":\"cancel\"}}\n",
        )
        .unwrap();
        std::io::Write::flush(stdin).unwrap();
        line.clear();
        std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
        assert!(line.contains("\"scene\":\"rolled_back\""), "{line}");
        assert!(line.contains("\"code\":\"cancelled\""), "{line}");
        std::io::Write::write_all(
            stdin,
            b"{\"session\":\"cancel\",\"tool\":\"inspect\",\"args\":{}}\n",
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
}

#[cfg(unix)]
#[test]
fn render_keeps_only_delivered_png_and_discards_failed_requests() {
    use std::os::unix::fs::PermissionsExt;

    let mesh = fixture_path("render-cleanup");
    let root = mesh.with_extension("sandbox");
    fs::create_dir(&root).unwrap();
    let tmp = root.join("tmp");
    fs::create_dir(&tmp).unwrap();
    let prior = tmp.join("energon-render-prior");
    fs::create_dir(&prior).unwrap();
    fs::write(prior.join("scene.ply"), b"unrelated").unwrap();
    let cli = root.join("energon");
    fs::copy(env!("CARGO_BIN_EXE_energon"), &cli).unwrap();
    let gpu = root.join("energon-gpu");
    // The isolated sibling writes a 1x1 PNG before returning its receipt.
    fs::write(
        &gpu,
        r#"#!/bin/sh
set -eu
test -s "$2"
printf '\211\120\116\107\015\012\032\012\000\000\000\015\111\110\104\122\000\000\000\001\000\000\000\001\010\006\000\000\000\037\025\304\211\000\000\000\013\111\104\101\124\170\234\143\140\000\002\000\000\005\000\001\172\136\253\077\000\000\000\000\111\105\116\104\256\102\140\202' > "$3"
echo "$3" >> paths
mode=$5
case "$3" in
  *-mismatch/*) mode=shaded ;;
  *-invalid/*) echo invalid; exit 0 ;;
  *-leftover/*) touch "$3.stage" ;;
  *-missing/*) rm "$3" ;;
esac
printf '{"ok":true,"render":"ready","backend":"Metal","mode":"%s","views":["front"],"cameras":[{"id":"front"}],"path":"%s","png_bytes":68,"staged_readback":"passed","readback":"passed"}\n' "$mode" "$3"
case "$3" in *-abnormal/*) exit 17 ;; esac
"#,
    ).unwrap();
    fs::set_permissions(&gpu, fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(cli)
        .current_dir(&root)
        .env("TMPDIR", &tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = format!(
        "{{\"session\":\"s\",\"tool\":\"eval\",\"args\":{{\"key\":\"load\",\"p\":[{{\"op\":\"load\",\"args\":[{:?},\"mesh\"]}}]}}}}\n",
        mesh.display()
    );
    let cases = [
        "success", "mismatch", "abnormal", "invalid", "leftover", "missing",
    ];
    for key in cases {
        input.push_str(&format!(
            "{{\"session\":\"s\",\"tool\":\"output\",\"args\":{{\"key\":\"{key}\",\"kind\":\"render\",\"at\":{{\"m1\":1}},\"q\":{{\"mode\":\"flat\",\"tile\":384,\"views\":[\"front\"]}}}}}}\n"
        ));
    }
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), input.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let replies: Vec<_> = stdout.lines().skip(1).collect();
    let paths = fs::read_to_string(root.join("paths")).unwrap();
    assert_eq!(replies.len(), cases.len());
    assert_eq!(paths.lines().count(), cases.len());
    for ((key, reply), path) in cases.iter().zip(replies).zip(paths.lines()) {
        let png = Path::new(path);
        let dir = png.parent().unwrap();
        assert_eq!(dir.parent(), Some(tmp.as_path()));
        assert!(
            reply.contains("\"scene\":\"unchanged\"") && reply.contains("\"changed\":0"),
            "{reply}"
        );
        if *key == "success" {
            assert!(reply.contains("\"render\":\"ready\"") && reply.contains(path));
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
            assert!(fs::read(png).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        } else {
            assert!(
                reply.contains("\"code\":\"render_failed\""),
                "{key}: {reply}"
            );
            assert!(!dir.try_exists().unwrap(), "{path}");
        }
    }
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 2);
    assert_eq!(fs::read(prior.join("scene.ply")).unwrap(), b"unrelated");
    fs::remove_dir_all(root).unwrap();
    fs::remove_file(mesh).unwrap();
}
