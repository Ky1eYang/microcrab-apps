//! Exercise the real server executable in parent-owned stdio daemon mode.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Daemon {
    child: Child,
    input: Option<ChildStdin>,
    output: mpsc::Receiver<Value>,
    dir: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let work = dir.path().join("work");
        let mut child = Command::new(env!("CARGO_BIN_EXE_microcrab-server"))
            .args(["--stdio-daemon", "--data-dir"])
            .arg(&data)
            .arg("--work-dir")
            .arg(&work)
            .env_remove("MICROCRAB_LLM_BASE_URL")
            .env_remove("MICROCRAB_LLM_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(
                std::fs::File::create(dir.path().join("stderr")).unwrap(),
            ))
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let line = line.unwrap();
                let value = serde_json::from_str(&line)
                    .unwrap_or_else(|_| json!({"type":"invalid_stdout","line":line}));
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        let d = Self {
            child,
            input,
            output,
            dir,
        };
        let ready = d.wait(|v| v["type"] == "daemon.ready");
        assert_eq!(ready["protocol_version"], 1);
        d
    }

    fn wait(&self, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let v = self.output.recv_timeout(remaining).unwrap_or_else(|e| {
                panic!(
                    "{e}; daemon stderr: {}",
                    std::fs::read_to_string(self.dir.path().join("stderr")).unwrap_or_default()
                )
            });
            assert_ne!(
                v["type"], "invalid_stdout",
                "stdout must contain only protocol frames"
            );
            if predicate(&v) {
                return v;
            }
        }
    }

    fn send(&mut self, value: Value) {
        writeln!(self.input.as_mut().unwrap(), "{value}").unwrap();
        self.input.as_mut().unwrap().flush().unwrap();
    }

    fn get(&mut self, id: &str, path: &str) -> Value {
        self.send(
            json!({"type":"http.request","req_id":id,"method":"GET","path":path,"headers":[]}),
        );
        self.wait(|v| v["type"] == "http.response" && v["req_id"] == id)
    }

    fn expect_exit(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(
                    status.success(),
                    "{status}; {}",
                    std::fs::read_to_string(self.dir.path().join("stderr")).unwrap_or_default()
                );
                return;
            }
            assert!(Instant::now() < deadline, "daemon did not exit");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn body(response: &Value) -> Value {
    serde_json::from_slice(
        &STANDARD
            .decode(response["body_b64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap()
}

#[cfg(feature = "storage-sqlite")]
#[test]
fn real_daemon_serves_http_and_websocket_without_tcp_listener() {
    let mut d = Daemon::start();
    d.send(json!({"type":"daemon.ping","seq":42}));
    assert_eq!(d.wait(|v| v["type"] == "daemon.pong")["seq"], 42);

    let session = d.get("session", "/api/auth/session");
    assert_eq!(session["status"], 200, "{session}");
    assert_eq!(body(&session)["authenticated"], true);

    let sessions = d.get("sessions", "/api/v1/sessions");
    assert_eq!(sessions["status"], 200, "{sessions}");
    let rejected = d.get("rejected", "/private");
    assert_eq!(rejected["status"], 502);

    d.send(json!({"type":"ws.open","stream_id":1,"path":"/api/v1/ws","headers":[]}));
    let opened =
        d.wait(|v| (v["type"] == "ws.opened" || v["type"] == "ws.close") && v["stream_id"] == 1);
    assert_eq!(opened["type"], "ws.opened", "{opened}");
    d.send(json!({"type":"ws.frame","stream_id":1,"kind":"text","data":
        json!({"v":1,"type":"command","request_id":"watch","method":"sessions.watch","params":{}}).to_string()
    }));
    let reply = d.wait(|v| {
        v["type"] == "ws.close" && v["stream_id"] == 1
            || v["type"] == "ws.frame"
                && v["kind"] == "text"
                && serde_json::from_str::<Value>(v["data"].as_str().unwrap_or(""))
                    .ok()
                    .is_some_and(|f| f["request_id"] == "watch")
    });
    assert_eq!(reply["type"], "ws.frame", "{reply}");
    d.send(json!({"type":"ws.close","stream_id":1,"code":1000,"reason":"done"}));
    d.wait(|v| v["type"] == "ws.close" && v["stream_id"] == 1);

    #[cfg(target_os = "linux")]
    {
        let mut inodes = std::collections::HashSet::new();
        for entry in std::fs::read_dir(format!("/proc/{}/fd", d.child.id())).unwrap() {
            if let Ok(link) = std::fs::read_link(entry.unwrap().path()) {
                let s = link.to_string_lossy();
                if let Some(inode) = s.strip_prefix("socket:[").and_then(|s| s.strip_suffix(']')) {
                    inodes.insert(inode.to_owned());
                }
            }
        }
        for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
            for line in std::fs::read_to_string(table).unwrap().lines().skip(1) {
                let fields: Vec<_> = line.split_whitespace().collect();
                if fields.len() > 9 && fields[3] == "0A" {
                    assert!(
                        !inodes.contains(fields[9]),
                        "daemon opened a TCP listener: {line}"
                    );
                }
            }
        }
    }

    d.send(json!({"type":"daemon.shutdown","reason":"test"}));
    d.expect_exit();
}

#[cfg(feature = "storage-sqlite")]
#[test]
fn real_daemon_exits_when_parent_closes_stdin() {
    let mut d = Daemon::start();
    d.input.take();
    d.expect_exit();
}
