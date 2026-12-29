use std::time::Duration;
use tokio::{process::Command, time::timeout};

#[tokio::test]
async fn version_matches_package() -> std::io::Result<()> {
    let output = timeout(
        Duration::from_secs(30),
        Command::new(env!("CARGO_BIN_EXE_custosd"))
            .arg("--version")
            .kill_on_drop(true)
            .output(),
    )
    .await??;

    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        concat!("custosd ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    Ok(())
}
