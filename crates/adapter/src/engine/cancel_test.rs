//! Deterministic unit tests for cancellation control registry lifecycle and
//! internal eval step-checkpoint state machine. Compiled only under cfg(test)
//! in energon-adapter and never linked into production binaries.
use super::*;
use std::io::BufReader;

thread_local! {
    static PAUSE_BEFORE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn checkpoint(key: &str, step: usize, changed: u64, token: &AtomicBool) {
    if key != "cancel-key" || PAUSE_BEFORE.get() != step {
        return;
    }
    assert!(!token.load(Ordering::Acquire));
    println!("ready {step} {changed}");
    let start = Instant::now();
    while !token.load(Ordering::Acquire) {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "missing wire cancellation"
        );
        thread::yield_now();
    }
}

#[test]
fn cli_pending_cancel_before_registration() {
    let controls = Arc::new(ControlRegistry::default());
    assert!(handle_control_line(
        &controls,
        r#"{"session":"cancel","control":{"key":"edit","action":"cancel"}}"#,
        false
    ));
    assert!(controls.register("cancel", "edit").load(Ordering::Acquire));
}

#[test]
fn mcp_queued_cancel_and_request_id_isolation() {
    let controls = Arc::new(ControlRegistry::default());

    // Unknown requestId before any matching request is ignored and does not poison future reuse.
    assert!(handle_control_line(
        &controls,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99,"reason":{"code":"cancelled"}}}"#,
        true
    ));
    assert!(lock_or_recover(&controls.requests).is_empty());
    let later = controls.enqueue_request("99");
    assert!(!later.token.load(Ordering::Acquire));
    {
        let _active = controls.enter_request(Arc::clone(&later.token));
        assert!(!controls.register("mcp", "k99").load(Ordering::Acquire));
    }
    drop(later);
    assert!(lock_or_recover(&controls.requests).is_empty());

    // Queued request cancelled before execution sees true token when entered and registered.
    let queued = controls.enqueue_request("2");
    assert!(handle_control_line(
        &controls,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"session":"cancel","requestId":2,"reason":{"code":"cancelled"}}}"#,
        true
    ));
    assert!(queued.token.load(Ordering::Acquire));
    {
        let _active = controls.enter_request(Arc::clone(&queued.token));
        assert!(
            controls
                .register("cancel", "cancel-key")
                .load(Ordering::Acquire)
        );
    }
    drop(queued);
    assert!(lock_or_recover(&controls.requests).is_empty());

    // Late cancel after completion does not affect subsequent reuse of the same requestId.
    assert!(handle_control_line(
        &controls,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2,"reason":{"code":"cancelled"}}}"#,
        true
    ));
    let reused = controls.enqueue_request("2");
    assert!(!reused.token.load(Ordering::Acquire));
    drop(reused);
    assert!(lock_or_recover(&controls.requests).is_empty());

    // Pipelined reuse of the same requestId isolates cancelled first instance from second instance.
    let first = controls.enqueue_request("\"req-2\"");
    assert!(handle_control_line(
        &controls,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"req-2","reason":{"code":"cancelled"}}}"#,
        true
    ));
    let second = controls.enqueue_request("\"req-2\"");
    assert!(first.token.load(Ordering::Acquire));
    assert!(!second.token.load(Ordering::Acquire));
    drop(first);
    // Second instance remains active and cancellable after first finishes.
    assert!(handle_control_line(
        &controls,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"req-2","reason":{"code":"timeout","ms":0}}}"#,
        true
    ));
    assert!(second.token.load(Ordering::Acquire));
    drop(second);
    assert!(lock_or_recover(&controls.requests).is_empty());
}

#[test]
fn queued_mcp_request_id_validates_envelope() {
    assert_eq!(
        queued_mcp_request_id(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"session":"cancel","name":"eval","arguments":{"key":"k","p":[]}}}"#
        ),
        Some("2".into())
    );
    assert_eq!(
        queued_mcp_request_id(
            r#"{"jsonrpc":"2.0","id":"req-7","method":"tools/call","params":{"sessionId":"cancel","name":"tx","arguments":{"key":"k"}}}"#
        ),
        Some("\"req-7\"".into())
    );
    assert_eq!(
        queued_mcp_request_id(
            r#"{"jsonrpc":"2.0","id":null,"method":"tools/call","params":{"name":"eval","arguments":{}}}"#
        ),
        None
    );
    assert_eq!(
        queued_mcp_request_id(
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"eval","arguments":{}}}"#
        ),
        None
    );
    assert_eq!(
        queued_mcp_request_id(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#),
        None
    );
    assert_eq!(
        queued_mcp_request_id(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"unknown","arguments":{}}}"#
        ),
        None
    );
    assert_eq!(
        queued_mcp_request_id(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"session":"a","sessionId":"b","name":"eval","arguments":{}}}"#
        ),
        None
    );
}

fn minimal_mesh_ply() -> Vec<u8> {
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

fn read_line(reader: &mut BufReader<std::process::ChildStdout>) -> String {
    let mut line = String::new();
    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
    line.trim_end().to_owned()
}

fn run_stage_sync(mcp: bool, step: usize) {
    let exe = std::env::current_exe().unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mesh = std::env::temp_dir().join(format!(
        "energon-cancel-unit-{}-{nonce}.ply",
        std::process::id()
    ));
    fs::write(&mesh, minimal_mesh_ply()).unwrap();

    let mut child = Command::new(exe)
        .args([
            "--exact",
            "engine::cancel_test::transport",
            "--nocapture",
            "--quiet",
        ])
        .env("ENERGON_TEST_TRANSPORT", if mcp { "mcp" } else { "cli" })
        .env("ENERGON_TEST_STEP", step.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    while read_line(&mut out) != "transport ready" {}

    let stdin = child.stdin.as_mut().unwrap();
    let load_args = format!(
        r#"{{"key":"load","p":[{{"op":"load","args":[{:?},"mesh"]}}]}}"#,
        mesh.display()
    );
    let edit_args = r#"{"key":"cancel-key","p":[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]},{"op":"move_x","args":["1mm"]}]}"#;
    if mcp {
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"session":"cancel","name":"eval","arguments":{load_args}}}}}"#
        )
        .unwrap();
    } else {
        writeln!(
            stdin,
            r#"{{"session":"cancel","tool":"eval","args":{load_args}}}"#
        )
        .unwrap();
    }
    stdin.flush().unwrap();
    let load_reply = read_line(&mut out);
    assert!(
        load_reply.contains(r#""scene":"unchanged""#),
        "{load_reply}"
    );

    if mcp {
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"session":"cancel","name":"eval","arguments":{edit_args}}}}}"#
        )
        .unwrap();
    } else {
        writeln!(
            stdin,
            r#"{{"session":"cancel","tool":"eval","args":{edit_args}}}"#
        )
        .unwrap();
    }
    stdin.flush().unwrap();

    let (ready, expected_scene) = if step == 3 {
        ("ready 3 3", "rolled_back")
    } else {
        ("ready 1 0", "aborted")
    };
    assert_eq!(read_line(&mut out), ready);

    if mcp {
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"session":"cancel","requestId":2,"reason":{{"code":"cancelled"}}}}}}"#
        )
        .unwrap();
    } else {
        writeln!(
            stdin,
            r#"{{"session":"cancel","control":{{"key":"cancel-key","action":"cancel"}}}}"#
        )
        .unwrap();
    }
    stdin.flush().unwrap();

    let reply = read_line(&mut out);
    assert!(
        reply.contains(&format!(r#""scene":"{expected_scene}""#)),
        "{reply}"
    );
    assert!(reply.contains(r#""code":"cancelled""#), "{reply}");
    assert!(reply.contains(r#""changed":0"#), "{reply}");
    assert!(
        reply.contains(&format!(r#""first_error_step":{step}"#)),
        "{reply}"
    );

    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let _ = fs::remove_file(&mesh);
}

#[test]
fn transport() -> Result<(), Box<dyn std::error::Error>> {
    if let Ok(route) = std::env::var("ENERGON_TEST_TRANSPORT") {
        PAUSE_BEFORE.set(std::env::var("ENERGON_TEST_STEP")?.parse()?);
        println!("transport ready");
        let status = match route.as_str() {
            "mcp" => run_mcp(None),
            "cli" => cli_jsonl(),
            _ => return Err("unknown test transport".into()),
        };
        assert_eq!(status, ExitCode::SUCCESS);
        return Ok(());
    }
    for mcp in [false, true] {
        run_stage_sync(mcp, 1);
        run_stage_sync(mcp, 3);
    }
    Ok(())
}
