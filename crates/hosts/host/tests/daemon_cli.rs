#![cfg(feature = "grpc")]

use serde_json::Value;
use std::{fs, path::Path, process::Command, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::time::timeout;

struct ProcessGuard<'a>(&'a Path);

impl Drop for ProcessGuard<'_> {
    fn drop(&mut self) {
        if self.0.join("daemon.json").is_file() {
            let _ = Command::new(env!("CARGO_BIN_EXE_microcrab-host"))
                .args(["daemon", "stop", "--state-dir"])
                .arg(self.0)
                .output();
        }
    }
}

#[cfg(windows)]
async fn assert_listener_closed(record: &Value) {
    let address = record["transport"]["addr"].as_str().expect("TCP listener");
    timeout(Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("detached daemon still accepting connections");
}

async fn run_daemon_detach(state_dir: &Path, workspace: &Path) -> (Value, bool) {
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_microcrab-host"))
        .arg("daemon")
        .arg("--detach")
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--root")
        .arg(workspace)
        .arg("--origin")
        .arg("http://127.0.0.1:4096")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn microcrab-host daemon --detach");
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut stderr = child.stderr.take().unwrap();
    let mut record = String::new();
    let (status, _) = timeout(Duration::from_secs(15), async {
        tokio::try_join!(child.wait(), stdout.read_line(&mut record))
    })
    .await
    .expect("daemon --detach launcher did not return its record")
    .unwrap();
    assert!(status.success(), "daemon --detach failed ({status})");
    let record = serde_json::from_str(&record).expect("daemon --detach must print a JSON record");
    // A detached daemon must not retain the launcher's output pipes. Check EOF
    // before stopping it, but preserve the record to exercise reuse and cleanup.
    let mut extra = Vec::new();
    let mut sink = tokio::io::sink();
    let eof = timeout(Duration::from_secs(2), async {
        tokio::try_join!(
            stdout.read_to_end(&mut extra),
            tokio::io::copy(&mut stderr, &mut sink)
        )
        .unwrap();
    })
    .await
    .is_ok();
    assert!(extra.is_empty(), "unexpected output after daemon record");
    (record, eof)
}

#[tokio::test]
async fn daemon_detach_starts_and_reuses_live_daemon_with_logs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace 目录");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&workspace).expect("create workspace");
    // Deliberately do not pre-create state_dir or state_dir/logs so daemon --detach
    // exercises fresh initialization end-to-end.

    let _guard = ProcessGuard(&state_dir);
    let (first, first_eof) = run_daemon_detach(&state_dir, &workspace).await;
    let pid = first["pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .expect("record.pid");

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
            let sock = transport
                .get("path")
                .and_then(Value::as_str)
                .expect("uds path");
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

    let (second, reuse_eof) = run_daemon_detach(&state_dir, &workspace).await;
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

    let (third, replace_eof) = run_daemon_detach(&state_dir, &workspace).await;
    let third_pid = third["pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .expect("third record.pid");
    assert_ne!(third_pid, pid, "stale-binary daemon should be replaced");
    #[cfg(windows)]
    assert_listener_closed(&first).await;
    assert_eq!(third["executable"].as_str(), Some(first_exe));
    let (reused, after_replace_eof) = run_daemon_detach(&state_dir, &workspace).await;
    assert_eq!(reused["pid"], third["pid"]);
    assert_eq!(reused["bridge_instance_id"], third["bridge_instance_id"]);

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
    #[cfg(windows)]
    assert_listener_closed(&third).await;
    assert!(!state_dir.join("daemon.json").exists());
    assert!(!state_dir.join("host.sock").exists());
    assert!(state_dir.join("logs").join("host-daemon.log").is_file());
    assert!(state_dir.join("daemon.stderr.log").is_file());
    assert!(
        first_eof && reuse_eof && replace_eof && after_replace_eof,
        "daemon --detach pipe EOF before stop: initial={first_eof}, reuse={reuse_eof}, replacement={replace_eof}, reuse after replacement={after_replace_eof}"
    );
}

#[tokio::test]
async fn rejected_detached_startup_appends_stderr_without_publishing_a_record() {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    fs::create_dir(&state_dir).unwrap();
    let _guard = ProcessGuard(&state_dir);
    let log = state_dir.join("daemon.stderr.log");
    let previous = "previous startup diagnostics\n";
    fs::write(&log, previous).unwrap();
    // Validation of an additional root happens in the detached child, after spawn.
    let result = timeout(
        Duration::from_secs(15),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_microcrab-host"))
            .args(["daemon", "--detach", "--state-dir"])
            .arg(&state_dir)
            .arg("--root")
            .arg(tmp.path())
            .args(["--origin", "http://127.0.0.1:4096", "--allow-root"])
            .arg(tmp.path().join("missing-root"))
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("failed detached startup must release both pipes")
    .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(!result.stderr.is_empty());
    assert!(!state_dir.join("daemon.json").exists());
    let log = fs::read_to_string(&log).unwrap();
    let appended = log
        .strip_prefix(previous)
        .expect("lost previous diagnostics");
    assert!(appended.contains("Local host bridge startup or listener failed"));
}
