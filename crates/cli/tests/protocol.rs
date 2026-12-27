use std::process::{Command, Stdio};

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
fn json_and_pipe_share_receipts_and_fail_atomically() {
    let lines = run(r#"{"session":"a","tool":"inspect","args":{"topic":"core"}}
{"session":"a","tool":"eval","args":{"key":"load-1","p":[{"op":"load","args":["chair.ply","mesh"]}]}}
{"session":"a","tool":"eval","args":{"key":"load-1","p":"load(\"chair.ply\",\"mesh\")"}}
{"session":"a","tool":"eval","args":{"key":"load-1","p":[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]},{"op":"assert","args":["vertices","==",0]}]}}
{"session":"a","tool":"inspect","args":{"topic":"core"}}
{"session":"b","tool":"inspect","args":{"topic":"core"}}
"#);
    assert!(lines[0].contains("\"tools\":["));
    assert!(lines[0].contains("\"rev\":0"));
    assert!(lines[1].contains("\"scene\":\"committed\""));
    assert_eq!(lines[1], lines[2]);
    assert!(lines[3].contains("\"ok\":false"));
    assert!(lines[3].contains("\"changed\":0"));
    assert!(lines[4].contains("\"rev\":1"));
    assert!(lines[5].contains("\"rev\":0"));
}
