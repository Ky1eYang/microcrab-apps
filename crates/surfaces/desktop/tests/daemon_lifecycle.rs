//! Lifecycle tests using an actual child process speaking the stdio daemon protocol.
#![cfg(unix)]

use base64::{Engine, engine::general_purpose::STANDARD};
use microcrab_desktop_lib::daemon::{DaemonSettings, DaemonSupervisor, Timings};
use microcrab_desktop_lib::state::WorkMode;
use microcrab_desktop_lib::transport::{HttpRequestPayload, WsEvent, WsOutboundFrame};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

const FAKE: &str = r#"#!/usr/bin/env python3
import base64, json, os, signal, sys, time

root = os.path.dirname(os.path.abspath(__file__))
mode = open(os.path.join(root, "mode")).read().strip()

def record(s):
    with open(os.path.join(root, "events"), "a") as f:
        f.write(s + "\n")

def send(v):
    print(json.dumps(v), flush=True)

def on_term(*_):
    record("term")
    if mode != "force":
        sys.exit(0)

signal.signal(signal.SIGTERM, on_term)
record("start " + str(os.getpid()))
sys.stderr.write("fake daemon started\n")
sys.stderr.flush()

if mode == "silent":
    time.sleep(60)
if mode == "incompatible":
    send({"type": "daemon.ready", "protocol_version": 99})
    time.sleep(60)
if mode == "startup_fail":
    sys.stderr.write("startup configuration invalid\n")
    sys.exit(7)

send({"type": "daemon.ready", "protocol_version": 1})
send({"type": "daemon.status", "running_tasks": 0})

for line in sys.stdin:
    f = json.loads(line)
    t = f["type"]
    if t == "daemon.ping":
        if mode != "no_heartbeat":
            send({"type": "daemon.pong", "seq": f["seq"]})
    elif t == "daemon.shutdown":
        record("shutdown")
        if mode not in ("term", "force"):
            sys.exit(0)
    elif t == "http.request":
        p = f["path"]
        if p == "/api/crash":
            sys.stderr.write("fatal test failure\n")
            sys.stderr.flush()
            os._exit(9)
        elif p == "/api/invalid":
            print("not a protocol frame", flush=True)
        elif p == "/api/hang":
            pass
        elif p == "/api/notify":
            send({"type": "daemon.status", "running_tasks": 2})
            send({"type": "daemon.notification", "session_id": "s1", "kind": "approval"})
        if p not in ("/api/crash", "/api/invalid", "/api/hang"):
            data = json.dumps({
                "headers": f.get("headers", []),
                "body": f.get("body_b64"),
                "path": p,
            }).encode()
            send({"type": "http.response", "req_id": f["req_id"], "status": 200,
                  "headers": [], "body_b64": base64.b64encode(data).decode()})
    elif t == "ws.open":
        send({"type": "ws.opened", "stream_id": f["stream_id"]})
    elif t == "ws.frame":
        send(f)
    elif t == "ws.close":
        send(f)
"#;

struct Fixture {
    dir: tempfile::TempDir,
    d: Arc<DaemonSupervisor>,
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("fake-server");
        std::fs::write(dir.path().join("mode"), mode).unwrap();
        std::fs::write(&exe, FAKE).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let d = Arc::new(DaemonSupervisor::new(Timings {
            ready: Duration::from_secs(2),
            heartbeat: Duration::from_millis(150),
            shutdown: Duration::from_millis(300),
            terminate: Duration::from_millis(300),
        }));
        d.configure_paths(
            dir.path().join("data"),
            dir.path().join("desktop-settings.json"),
        )
        .unwrap();
        d.update_settings(DaemonSettings {
            executable: Some(exe.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap();
        Self { dir, d }
    }

    async fn start(&self) -> Result<(), String> {
        // A parallel fork can briefly inherit the descriptor used to write the script.
        for attempt in 0..10 {
            match self.d.start().await {
                Err(e) if e.contains("Text file busy") && attempt < 9 => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                result => return result,
            }
        }
        unreachable!()
    }

    fn events(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("events"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(pid) = self.d.info().pid {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }
}

fn request(path: &str) -> HttpRequestPayload {
    HttpRequestPayload {
        url: path.into(),
        method: "POST".into(),
        headers: vec![
            ("Authorization".into(), "Bearer untrusted".into()),
            ("X-Microcrab-Vault-Key".into(), "untrusted".into()),
            ("Content-Type".into(), "application/octet-stream".into()),
        ],
        body_base64: Some(STANDARD.encode([0u8, 1, 2, 255])),
        server_id: None,
    }
}

async fn eventually(mut check: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("condition did not become true");
}

fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_multiplexes_restarts_and_stops_gracefully() {
    let f = Fixture::new("normal");
    assert_eq!(f.d.saved_mode(), WorkMode::LocalDaemon);
    f.start().await.unwrap();
    let pid = f.d.info().pid.unwrap();
    assert_eq!(f.d.info().status, "running");
    f.d.start().await.unwrap();
    assert_eq!(f.d.info().pid, Some(pid));

    let response =
        f.d.execute_http(request("/api/echo"), Some("native-vault".into()))
            .await
            .unwrap();
    assert_eq!(response.status, 200);
    let body: Value =
        serde_json::from_slice(&STANDARD.decode(response.body_base64).unwrap()).unwrap();
    assert_eq!(
        STANDARD.decode(body["body"].as_str().unwrap()).unwrap(),
        vec![0, 1, 2, 255]
    );
    let headers = body["headers"].to_string();
    assert!(headers.contains("native-vault"));
    assert!(!headers.contains("untrusted"));

    let (tx, mut rx) = mpsc::unbounded_channel();
    let id =
        f.d.open_ws(
            "/api/v1/ws",
            Arc::new(move |e| {
                let _ = tx.send(e);
            }),
        )
        .await
        .unwrap();

    // Serialize through the same numeric representation used by the WebView.
    let webview_id = id as f64;
    assert!(id <= 9_007_199_254_740_991, "WebSocket id must be a JavaScript safe integer");
    assert_eq!(webview_id as u64, id);
    assert!(microcrab_desktop_lib::daemon::is_local_ws(webview_id as u64));
    assert!(!microcrab_desktop_lib::daemon::is_local_ws(1));
    let mut next = async || {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap()
    };
    assert!(matches!(next().await, WsEvent::Open { .. }));
    f.d.send_ws(
        webview_id as u64,
        WsOutboundFrame::Text {
            data: "hello".into(),
        },
    )
    .unwrap();
    assert!(matches!(next().await, WsEvent::Text { data } if data == "hello"));
    f.d.send_ws(
        id,
        WsOutboundFrame::Binary {
            data_base64: STANDARD.encode([1, 2, 3]),
        },
    )
    .unwrap();
    assert!(matches!(next().await, WsEvent::Binary { .. }));
    f.d.close_ws(id, 1000, "done".into()).unwrap();

    f.d.execute_http(request("/api/notify"), None)
        .await
        .unwrap();
    eventually(|| f.d.info().running_tasks == 2 && f.d.info().notifications.len() == 1).await;
    let n = f.d.info().notifications[0].clone();
    assert_eq!(n.session_id, "s1");
    assert_eq!(n.kind, "approval");
    f.d.dismiss_notification(n.id);
    assert!(f.d.info().notifications.is_empty());

    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        f.d.info().status,
        "running",
        "healthy heartbeats must keep daemon alive"
    );

    f.d.restart().await.unwrap();
    let next_pid = f.d.info().pid.unwrap();
    assert_ne!(pid, next_pid);
    assert!(!alive(pid));
    f.d.stop().await;
    assert_eq!(f.d.info().status, "stopped");
    assert!(!alive(next_pid));
    assert!(f.d.logs().iter().any(|l| l.contains("fake daemon started")));
    assert!(!f.events().iter().any(|e| e == "term"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_fails_pending_requests_without_automatic_restart() {
    let f = Fixture::new("normal");
    f.start().await.unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    f.d.open_ws(
        "/api/v1/ws",
        Arc::new(move |e| {
            let _ = tx.send(e);
        }),
    )
    .await
    .unwrap();
    assert!(matches!(rx.recv().await.unwrap(), WsEvent::Open { .. }));
    let d = f.d.clone();
    let pending = tokio::spawn(async move { d.execute_http(request("/api/hang"), None).await });
    assert!(f.d.execute_http(request("/api/crash"), None).await.is_err());
    assert!(
        tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    eventually(|| f.d.info().status == "failed").await;
    let info = f.d.info();
    assert_eq!(info.exit_code, Some(9));
    assert!(info.error.unwrap().contains("fatal test failure"));
    assert!(matches!(
        rx.recv().await.unwrap(),
        WsEvent::Close { code: 1006, .. }
    ));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        f.events()
            .iter()
            .filter(|e| e.starts_with("start "))
            .count(),
        1
    );
    f.d.restart().await.unwrap();
    assert_eq!(f.d.info().status, "running");
    f.d.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_escalates_to_terminate_and_force_kill() {
    for mode in ["term", "force"] {
        let f = Fixture::new(mode);
        f.start().await.unwrap();
        let pid = f.d.info().pid.unwrap();
        let begin = std::time::Instant::now();
        f.d.stop().await;
        assert!(!alive(pid));
        assert_eq!(f.d.info().status, "stopped");
        assert!(f.events().contains(&"shutdown".to_owned()));
        assert!(f.events().contains(&"term".to_owned()));
        if mode == "force" {
            assert!(begin.elapsed() >= Duration::from_millis(600));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_failures_and_cancellation_leave_no_process() {
    for (mode, expected) in [
        ("silent", "timed out"),
        ("incompatible", "unsupported daemon protocol"),
        ("startup_fail", "startup configuration invalid"),
    ] {
        let f = Fixture::new(mode);
        let e = f.start().await.unwrap_err();
        assert!(e.contains(expected), "{mode}: {e}");
        assert_eq!(f.d.info().status, "failed");
        assert!(f.d.info().pid.is_none());
    }
    let f = Fixture::new("silent");
    let d = f.d.clone();
    let starting = tokio::spawn(async move { d.start().await });
    eventually(|| !f.events().is_empty()).await;
    f.d.cancel_starting();
    assert!(starting.await.unwrap().is_err());
    f.d.stop().await;
    assert_eq!(f.d.info().status, "stopped");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_loss_and_protocol_errors_mark_daemon_failed() {
    let f = Fixture::new("no_heartbeat");
    f.start().await.unwrap();
    eventually(|| f.d.info().status == "failed").await;
    assert!(f.d.info().error.unwrap().contains("heartbeat timed out"));

    let f = Fixture::new("normal");
    f.start().await.unwrap();
    assert!(
        f.d.execute_http(request("/api/invalid"), None)
            .await
            .is_err()
    );
    eventually(|| f.d.info().status == "failed").await;
    assert!(f.d.info().error.unwrap().contains("invalid protocol frame"));
}

#[test]
fn persists_mode_and_daemon_settings() {
    let f = Fixture::new("normal");
    f.d.persist(&WorkMode::RemoteServer).unwrap();
    let d = DaemonSupervisor::default();
    d.configure_paths(
        f.dir.path().join("data"),
        f.dir.path().join("desktop-settings.json"),
    )
    .unwrap();
    assert_eq!(d.saved_mode(), WorkMode::RemoteServer);
    assert_eq!(d.info().settings.executable, f.d.info().settings.executable);
    assert!(
        d.update_settings(DaemonSettings {
            executable: Some("relative/path".into()),
            ..Default::default()
        })
        .is_err()
    );
}
