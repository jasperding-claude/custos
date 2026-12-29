use std::process::Command;

#[test]
fn version_matches_package() {
    let output = Command::new(env!("CARGO_BIN_EXE_custosd"))
        .arg("--version")
        .output()
        .expect("failed to run custosd");

    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        concat!("custosd ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
}
