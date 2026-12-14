use std::process::Command;

#[test]
fn documents_generic_workspace_and_artifact_options() {
    let result = Command::new(env!("CARGO_BIN_EXE_memlink"))
        .args(["run", "--help"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let help = String::from_utf8(result.stdout).unwrap();
    for option in [
        "--on",
        "--local",
        "--min-cpus",
        "--min-ram-mib",
        "--gpu",
        "--min-vram-mib",
        "--workspace",
        "--input",
        "--output",
        "--out-dir",
        "--cache",
        "--repeat",
    ] {
        assert!(help.contains(option), "missing {option}");
    }
}
