use std::process::Command;

#[test]
fn explicit_self_check_uses_the_cpu_adapter() {
    let output = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .arg("--self-check")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"rev=0 mesh_vertices=0 gaussians=0\n");
}

#[test]
fn version_flag_reports_aligned_release_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"energon-mcp 1.0.1\n");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("energon-mcp {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unsupported_invocation_keeps_protocol_stdout_clean() {
    let output = Command::new(env!("CARGO_BIN_EXE_energon-mcp"))
        .args(["--version", "unexpected"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}
