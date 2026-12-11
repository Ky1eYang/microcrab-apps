#![cfg(feature = "grpc")]

use serde_json::Value;
use std::{fs, path::Path, process::Command};

struct ProcessGuard(Option<u32>);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            #[cfg(unix)]
            {
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status();
            }
            #[cfg(windows)]
            {
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/F"])
                    .status();
            }
        }
    }
}

fn run_daemon_detach(state_dir: &Path, workspace: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_microcrab-host"))
        .arg("daemon")
        .arg("--detach")
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--root")
        .arg(workspace)
        .arg("--origin")
        .arg("http://127.0.0.1:4096")
        .output()
        .expect("spawn microcrab-host daemon --detach");
    assert!(
        output.status.success(),
        "microcrab-host daemon --detach failed ({}):\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).expect("daemon --detach stdout should be valid JSON")
}

#[test]
fn daemon_detach_starts_and_reuses_live_daemon_with_logs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&workspace).expect("create workspace");
    // Deliberately do not pre-create state_dir or state_dir/logs so daemon --detach
    // exercises fresh initialization end-to-end.

    let first = run_daemon_detach(&state_dir, &workspace);
    let pid = first["pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .expect("record.pid");
    let mut _guard = ProcessGuard(Some(pid));

    let first_exe = first["executable"].as_str().expect("record.executable");
    assert!(!first_exe.is_empty());

    let instance_id = first["bridge_instance_id"]
        .as_str()
        .expect("record.bridge_instance_id");
    assert!(!instance_id.is_empty());
    assert!(
        !first["pairing_token"]
            .as_str()
            .expect("record.pairing_token")
            .is_empty()
    );
    assert!(
        !first["workspace_root"]
            .as_str()
            .expect("record.workspace_root")
            .is_empty()
    );

    let transport = first["transport"].as_object().expect("record.transport");
    match transport.get("kind").and_then(Value::as_str) {
        Some("uds") => {
            let sock = transport.get("path").and_then(Value::as_str).expect("uds path");
            assert!(Path::new(sock).exists(), "expected UDS socket at {sock}");
        }
        Some("tcp") => {
            assert!(
                !transport
                    .get("addr")
                    .and_then(Value::as_str)
                    .expect("tcp addr")
                    .is_empty()
            );
        }
        other => panic!("unexpected transport kind: {other:?}"),
    }

    assert!(
        state_dir.join("daemon.json").is_file(),
        "expected daemon.json in {}",
        state_dir.display()
    );
    assert!(
        state_dir.join("logs").join("host-daemon.log").is_file(),
        "expected host-daemon.log in {}",
        state_dir.join("logs").display()
    );

    let second = run_daemon_detach(&state_dir, &workspace);
    assert_eq!(second["pid"], first["pid"]);
    assert_eq!(second["bridge_instance_id"], first["bridge_instance_id"]);

    // Simulate an already-running older daemon record lacking an `executable` pin.
    let record_path = state_dir.join("daemon.json");
    let mut record_json: Value =
        serde_json::from_slice(&fs::read(&record_path).expect("read daemon.json"))
            .expect("parse daemon.json");
    record_json
        .as_object_mut()
        .expect("daemon.json object")
        .remove("executable");
    fs::write(
        &record_path,
        serde_json::to_vec_pretty(&record_json).expect("serialize daemon.json"),
    )
    .expect("write simulated legacy daemon.json");

    let third = run_daemon_detach(&state_dir, &workspace);
    let third_pid = third["pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .expect("third record.pid");
    _guard.0 = Some(third_pid);
    assert_ne!(third_pid, pid, "stale-binary daemon should be replaced");
    assert_eq!(third["executable"].as_str(), Some(first_exe));

    // `daemon stop` shuts down the running daemon and removes socket/record while
    // retaining logs and stderr diagnostics for post-mortem inspection.
    let stop_out = Command::new(env!("CARGO_BIN_EXE_microcrab-host"))
        .args(["daemon", "stop", "--state-dir"])
        .arg(&state_dir)
        .output()
        .expect("spawn microcrab-host daemon stop");
    assert!(
        stop_out.status.success(),
        "microcrab-host daemon stop failed ({}):\nstdout: {}\nstderr: {}",
        stop_out.status,
        String::from_utf8_lossy(&stop_out.stdout),
        String::from_utf8_lossy(&stop_out.stderr),
    );
    let stop_json: Value =
        serde_json::from_slice(&stop_out.stdout).expect("daemon stop stdout should be JSON");
    assert_eq!(stop_json["stopped"], Value::Bool(true));
    assert_eq!(stop_json["pid"].as_u64(), Some(u64::from(third_pid)));
    _guard.0 = None;
    assert!(!state_dir.join("daemon.json").exists());
    assert!(!state_dir.join("host.sock").exists());
    assert!(state_dir.join("logs").join("host-daemon.log").is_file());
    assert!(state_dir.join("daemon.stderr.log").is_file());
}
