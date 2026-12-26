use std::process::Command;

#[test]
fn self_check_reads_empty_scene() {
    let output = Command::new(env!("CARGO_BIN_EXE_energon"))
        .arg("--self-check")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"rev=0 mesh_vertices=0 gaussians=0\n");
}
