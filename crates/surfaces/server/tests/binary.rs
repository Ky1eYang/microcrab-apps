//! Build and exercise the actual executable used by the external OIDC/WS harness.
#[cfg(feature = "storage-sqlite")]
#[path = "binary/managed.rs"]
mod managed;

#[test]
fn binary_exposes_explicit_configuration_and_safe_failure() {
    let binary = env!("CARGO_BIN_EXE_microcrab-server");
    let help = std::process::Command::new(binary)
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--config"));
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("Default: .microcrab/config.jsonc"));
    assert!(text.contains("Projects are managed through the project API"));
    let startup = tempfile::tempdir().unwrap();
    let missing = std::process::Command::new(binary)
        .current_dir(startup.path())
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(!String::from_utf8_lossy(&missing.stdout).contains("jwt_secret"));
}

#[test]
fn managed_selector_rejects_conflicting_and_missing_arguments_before_io() {
    let startup = tempfile::tempdir().unwrap();
    for args in [
        &["--config", "private.jsonc", "--prepare-instance"][..],
        &["--prepare-instance", "--config", "private.jsonc"],
        &["--prepare-instance", "--prepare-instance"],
        &["--work-dir", "--prepare-instance"],
        &["--config", "--prepare-instance"],
    ] {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_microcrab-server"))
            .current_dir(startup.path())
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(startup.path().read_dir().unwrap().count(), 0);
    }
}

#[cfg(not(feature = "storage-sqlite"))]
#[test]
fn managed_requires_sqlite_before_creating_a_work_dir() {
    let startup = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_microcrab-server"))
        .current_dir(startup.path())
        .args(["--prepare-instance", "--work-dir", "new"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("storage_sqlite_required"));
    assert_eq!(startup.path().read_dir().unwrap().count(), 0);
}
