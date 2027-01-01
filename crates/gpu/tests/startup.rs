use std::process::Command;

#[test]
fn self_check_reports_uninitialized_device() {
    let output = Command::new(env!("CARGO_BIN_EXE_energon-gpu"))
        .arg("--self-check")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        b"rev=1 upload_bytes=48 device=uninitialized\n"
    );
}

#[test]
fn version_flag_reports_aligned_release_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_energon-gpu"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"energon-gpu 1.0.1\n");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("energon-gpu {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unsupported_version_invocation_keeps_stdout_clean() {
    let output = Command::new(env!("CARGO_BIN_EXE_energon-gpu"))
        .args(["--version", "unexpected"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}
