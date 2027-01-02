#[cfg(target_os = "linux")]
#[test]
fn fails_without_display_before_starting_service() {
    let data = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_custos-desktop"))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("GDK_BACKEND", "x11")
        .env("CUSTOS_DATA_DIR", data.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(std::fs::read_dir(data.path()).unwrap().count(), 0);
}
