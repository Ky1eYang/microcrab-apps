//! Supervises the parent-owned local daemon over stdin/stdout. Never opens a TCP listener.
use crate::transport::{HttpRequestPayload, HttpResponsePayload, WsEvent, WsOutboundFrame};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc, oneshot};

pub type EventSink = Arc<dyn Fn(WsEvent) + Send + Sync>;
pub type NotificationSink = Arc<dyn Fn(&DaemonNotification) + Send + Sync>;
const MAX: usize = crate::stdio_frame::MAX_STDIO_FRAME_BYTES;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonSettings {
    pub executable: Option<String>,
    pub work_dir: Option<String>,
    pub config: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DaemonNotification {
    pub id: u64,
    pub session_id: String,
    pub kind: String,
    pub background: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    pub status: String,
    pub pid: Option<u32>,
    pub executable: Option<String>,
    pub work_dir: Option<String>,
    pub config: Option<String>,
    pub error: Option<String>,
    pub exit_code: Option<i32>,
    pub running_tasks: usize,
    pub settings: DaemonSettings,
    pub notifications: Vec<DaemonNotification>,
}

#[derive(Clone, Copy)]
pub struct Timings {
    pub ready: Duration,
    pub heartbeat: Duration,
    pub shutdown: Duration,
    pub terminate: Duration,
}
impl Default for Timings {
    fn default() -> Self {
        Self {
            ready: Duration::from_secs(10),
            heartbeat: Duration::from_secs(15),
            shutdown: Duration::from_secs(3),
            terminate: Duration::from_secs(2),
        }
    }
}

#[derive(Default)]
struct Logs {
    lines: VecDeque<String>,
    bytes: usize,
}
impl Logs {
    fn push(&mut self, mut line: String) {
        if line.len() > 64 * 1024 {
            let mut end = 64 * 1024;
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
        }
        self.bytes += line.len();
        self.lines.push_back(line);
        while self.lines.len() > 2000 || self.bytes > 1024 * 1024 {
            if let Some(old) = self.lines.pop_front() {
                self.bytes -= old.len();
            } else {
                break;
            }
        }
    }
}

struct Process {
    generation: u64,
    child: tokio::sync::Mutex<Child>,
    writer: mpsc::Sender<Value>,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    streams: Mutex<HashMap<u64, EventSink>>,
    closed: AtomicBool,
    stopping: AtomicBool,
    last_pong: AtomicU64,
    finished: tokio::sync::watch::Sender<bool>,
}

impl Process {
    async fn send(&self, value: Value) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("local daemon is not running".into());
        }
        self.writer
            .send(value)
            .await
            .map_err(|_| "local daemon input closed".into())
    }
    fn fail_pending(&self, reason: &str) {
        self.closed.store(true, Ordering::SeqCst);
        self.pending.lock().unwrap().clear();
        let streams: Vec<_> = self
            .streams
            .lock()
            .unwrap()
            .drain()
            .map(|(_, s)| s)
            .collect();
        for sink in streams {
            sink(WsEvent::Close {
                code: 1006,
                reason: reason.into(),
                was_clean: false,
            });
        }
    }
}

struct Inner {
    info: DaemonInfo,
    root: Option<PathBuf>,
    settings_file: Option<PathBuf>,
    process: Option<Arc<Process>>,
}

pub struct DaemonSupervisor {
    inner: Mutex<Inner>,
    lifecycle: tokio::sync::Mutex<()>,
    pub mode_lock: tokio::sync::Mutex<()>,
    logs: Arc<Mutex<Logs>>,
    next: AtomicU64,
    cancel_start: Notify,
    timings: Timings,
    notifier: Mutex<Option<NotificationSink>>,
}

impl Default for DaemonSupervisor {
    fn default() -> Self {
        Self::new(Timings::default())
    }
}

fn executable_name() -> &'static str {
    if cfg!(windows) {
        "microcrab-server.exe"
    } else {
        "microcrab-server"
    }
}

pub fn discover_executable(settings: &DaemonSettings) -> Option<PathBuf> {
    if let Some(custom) = settings
        .executable
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let p = PathBuf::from(custom);
        return p.is_file().then_some(p);
    }
    if let Some(p) = std::env::var_os("MICROCRAB_SERVER_PATH") {
        let p = PathBuf::from(p);
        return Path::new(&p).is_file().then_some(p);
    }
    let name = executable_name();
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
            // Versioned standalone artifacts downloaded into the same directory.
            #[cfg(target_os = "linux")]
            candidates.push(dir.join(format!(
                "microcrab-server-{}-linux-x86_64",
                env!("CARGO_PKG_VERSION")
            )));
            candidates.push(dir.join("../lib/microcrab-desktop").join(name));
            candidates.push(dir.join("../Resources").join(name));
        }
    }
    #[cfg(debug_assertions)]
    {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        candidates.push(root.join("target/debug").join(name));
        candidates.push(root.join("target/release").join(name));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|p| p.join(name)));
    }
    candidates.into_iter().find(|p| p.is_file())
}

async fn read_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    let mut limited = reader.take((MAX + 1) as u64);
    let n = limited
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.len() > MAX {
            return Err("stdio frame exceeds 16 MiB".into());
        }
        Ok(Some(line))
    } else if line.len() > MAX {
        Err("stdio frame exceeds 16 MiB".into())
    } else {
        Err("unterminated stdio frame".into())
    }
}

pub fn local_path(raw: &str) -> Result<String, String> {
    let path = if raw.starts_with('/') && !raw.starts_with("//") {
        raw.to_owned()
    } else {
        let url =
            url::Url::parse(raw).map_err(|_| "invalid local daemon request URL".to_owned())?;
        let mut p = url.path().to_owned();
        if let Some(q) = url.query() {
            p.push('?');
            p.push_str(q);
        }
        p
    };
    let base = path.split('?').next().unwrap_or("");
    if !base.starts_with("/api/") || base.split('/').any(|s| s == ".." || s == ".") {
        return Err("only API requests can be sent to the local daemon".into());
    }
    Ok(path)
}

fn terminate(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = child.start_kill();
    }
}

impl DaemonSupervisor {
    pub fn new(timings: Timings) -> Self {
        Self {
            inner: Mutex::new(Inner {
                info: DaemonInfo {
                    status: "stopped".into(),
                    pid: None,
                    executable: None,
                    work_dir: None,
                    config: None,
                    error: None,
                    exit_code: None,
                    running_tasks: 0,
                    settings: DaemonSettings::default(),
                    notifications: Vec::new(),
                },
                root: None,
                settings_file: None,
                process: None,
            }),
            lifecycle: tokio::sync::Mutex::new(()),
            mode_lock: tokio::sync::Mutex::new(()),
            logs: Arc::new(Mutex::new(Logs::default())),
            next: AtomicU64::new(1),
            cancel_start: Notify::new(),
            timings,
            notifier: Mutex::new(None),
        }
    }

    pub fn configure_paths(&self, root: PathBuf, settings_file: PathBuf) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        if settings_file.exists() {
            let data = std::fs::read(&settings_file).map_err(|e| e.to_string())?;
            let v: Value = serde_json::from_slice(&data)
                .map_err(|e| format!("invalid desktop daemon settings: {e}"))?;
            g.info.settings = serde_json::from_value(v.get("daemon").cloned().unwrap_or(json!({})))
                .map_err(|e| e.to_string())?;
        }
        g.root = Some(root);
        g.settings_file = Some(settings_file);
        Self::refresh_paths(&mut g);
        Ok(())
    }

    fn refresh_paths(g: &mut Inner) {
        g.info.executable = discover_executable(&g.info.settings)
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| g.info.settings.executable.clone());
        if let Some(root) = &g.root {
            g.info.work_dir = Some(
                g.info
                    .settings
                    .work_dir
                    .clone()
                    .unwrap_or_else(|| root.join("workspace").to_string_lossy().into_owned()),
            );
            g.info.config = Some(g.info.settings.config.clone().unwrap_or_else(|| {
                root.join("daemon/config.jsonc")
                    .to_string_lossy()
                    .into_owned()
            }));
        }
    }

    pub fn saved_mode(&self) -> crate::state::WorkMode {
        let g = self.inner.lock().unwrap();
        g.settings_file
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| serde_json::from_value(v["mode"].clone()).ok())
            .unwrap_or_default()
    }

    pub fn persist(&self, mode: &crate::state::WorkMode) -> Result<(), String> {
        let g = self.inner.lock().unwrap();
        let Some(path) = &g.settings_file else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let data = serde_json::to_vec_pretty(&json!({"mode":mode,"daemon":g.info.settings}))
            .map_err(|e| e.to_string())?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    pub fn update_settings(&self, mut settings: DaemonSettings) -> Result<(), String> {
        for field in [
            &mut settings.executable,
            &mut settings.work_dir,
            &mut settings.config,
        ] {
            *field = field
                .take()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            if let Some(p) = field {
                if !Path::new(p).is_absolute() {
                    return Err("daemon paths must be absolute".into());
                }
            }
        }
        if let Some(exe) = &settings.executable {
            if !Path::new(exe).is_file() {
                return Err("daemon executable does not exist".into());
            }
        }
        if let Some(work) = &settings.work_dir {
            if !Path::new(work).is_dir() {
                return Err("daemon working directory does not exist".into());
            }
        }
        if let Some(config) = &settings.config {
            if !Path::new(config).is_file() {
                return Err("daemon configuration does not exist".into());
            }
        }
        let mut g = self.inner.lock().unwrap();
        g.info.settings = settings;
        Self::refresh_paths(&mut g);
        Ok(())
    }

    pub fn check_executable(&self) -> Result<String, String> {
        let mut g = self.inner.lock().unwrap();
        Self::refresh_paths(&mut g);
        let p = discover_executable(&g.info.settings)
            .ok_or_else(|| "microcrab-server executable not found".to_owned())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(&p).map_err(|e| e.to_string())?;
            if meta.permissions().mode() & 0o111 == 0 {
                return Err(format!("{} is not executable", p.display()));
            }
        }
        Ok(p.to_string_lossy().into_owned())
    }

    pub fn info(&self) -> DaemonInfo {
        self.inner.lock().unwrap().info.clone()
    }
    pub fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().lines.iter().cloned().collect()
    }
    pub fn set_notifier(&self, sink: NotificationSink) {
        *self.notifier.lock().unwrap() = Some(sink);
    }
    pub fn dismiss_notification(&self, id: u64) {
        self.inner
            .lock()
            .unwrap()
            .info
            .notifications
            .retain(|n| n.id != id);
    }

    fn process(&self) -> Result<Arc<Process>, String> {
        let g = self.inner.lock().unwrap();
        if g.info.status != "running" {
            return Err("local daemon is not running".into());
        }
        g.process
            .clone()
            .ok_or_else(|| "local daemon is not running".into())
    }

    fn is_current(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .unwrap()
            .process
            .as_ref()
            .is_some_and(|p| p.generation == generation)
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        let _guard = self.lifecycle.lock().await;
        self.start_locked().await
    }

    async fn start_locked(self: &Arc<Self>) -> Result<(), String> {
        {
            let g = self.inner.lock().unwrap();
            if g.info.status == "running" {
                return Ok(());
            }
        }
        self.stop_locked().await;
        let result = self.spawn_locked().await;
        if let Err(error) = &result {
            let mut g = self.inner.lock().unwrap();
            if g.info.status != "stopped" {
                g.info.status = "failed".into();
                g.info.error = Some(error.clone());
                g.info.pid = None;
                g.info.running_tasks = 0;
            }
        }
        result
    }

    async fn spawn_locked(self: &Arc<Self>) -> Result<(), String> {
        let (exe, root, settings) = {
            let mut g = self.inner.lock().unwrap();
            g.info.status = "starting".into();
            g.info.error = None;
            g.info.exit_code = None;
            g.info.running_tasks = 0;
            Self::refresh_paths(&mut g);
            (
                discover_executable(&g.info.settings),
                g.root.clone(),
                g.info.settings.clone(),
            )
        };
        let exe = exe.ok_or("microcrab-server executable not found")?;
        let root = root.ok_or("local daemon data directory is not configured")?;
        let data = root.join("daemon");
        let work = settings
            .work_dir
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("workspace"));
        std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        let mut cmd = Command::new(&exe);
        cmd.arg("--stdio-daemon")
            .arg("--data-dir")
            .arg(&data)
            .arg("--work-dir")
            .arg(&work);
        if let Some(config) = settings.config {
            cmd.arg("--config").arg(config);
        }
        cmd.current_dir(&work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", exe.display()))?;
        let pid = child.id();
        let mut stdin = child.stdin.take().ok_or("daemon stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("daemon stdout unavailable")?;
        let stderr = child.stderr.take().ok_or("daemon stderr unavailable")?;
        let (writer, mut writes) = mpsc::channel::<Value>(128);
        let (finished, _) = tokio::sync::watch::channel(false);
        let generation = self.next.fetch_add(1, Ordering::SeqCst);
        let p = Arc::new(Process {
            generation,
            child: tokio::sync::Mutex::new(child),
            writer,
            pending: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            last_pong: AtomicU64::new(0),
            finished,
        });
        {
            let mut g = self.inner.lock().unwrap();
            g.info.pid = pid;
            g.process = Some(p.clone());
        }

        tokio::spawn(async move {
            while let Some(v) = writes.recv().await {
                let Ok(mut line) = serde_json::to_vec(&v) else {
                    break;
                };
                if line.len() > MAX {
                    break;
                }
                line.push(b'\n');
                if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        let logs = self.logs.clone();
        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            loop {
                let mut bytes = Vec::new();
                let mut limited = (&mut reader).take(64 * 1024);
                match limited.read_until(b'\n', &mut bytes).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&bytes)
                            .trim_end_matches(['\r', '\n'])
                            .to_owned();
                        logs.lock().unwrap().push(line);
                    }
                }
            }
        });

        let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();
        let (fault_tx, mut fault_rx) = mpsc::channel::<String>(1);
        let owner = Arc::downgrade(self);
        let reader_p = p.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut ready_tx = Some(ready_tx);
            let error = loop {
                let line = match read_line(&mut reader).await {
                    Ok(Some(line)) => line,
                    Ok(None) => break "local daemon exited unexpectedly".to_owned(),
                    Err(e) => break e,
                };
                let v: Value = match serde_json::from_slice(&line) {
                    Ok(v @ Value::Object(_)) => v,
                    _ => break "local daemon wrote an invalid protocol frame".to_owned(),
                };
                match v["type"].as_str().unwrap_or("") {
                    "daemon.ready" => {
                        if v["protocol_version"] != 1 {
                            break format!(
                                "unsupported daemon protocol version: {}",
                                v["protocol_version"]
                            );
                        }
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(Ok(()));
                        }
                    }
                    "daemon.pong" => {
                        if let Some(seq) = v["seq"].as_u64() {
                            reader_p.last_pong.fetch_max(seq, Ordering::SeqCst);
                        }
                    }
                    "http.response" => {
                        if let Some(id) = v["req_id"].as_str() {
                            if let Some(tx) = reader_p.pending.lock().unwrap().remove(id) {
                                let _ = tx.send(v);
                            }
                        }
                    }
                    "ws.opened" | "ws.frame" | "ws.close" => {
                        let Some(id) = v["stream_id"].as_u64() else {
                            break "daemon WebSocket frame missing stream_id".into();
                        };
                        let sink = if v["type"] == "ws.close" {
                            reader_p.streams.lock().unwrap().remove(&id)
                        } else {
                            reader_p.streams.lock().unwrap().get(&id).cloned()
                        };
                        if let Some(sink) = sink {
                            let event = match v["type"].as_str().unwrap() {
                                "ws.opened" => WsEvent::Open { protocol: None },
                                "ws.frame" if v["kind"] == "binary" => WsEvent::Binary {
                                    data_base64: v["data"].as_str().unwrap_or("").into(),
                                },
                                "ws.frame" => WsEvent::Text {
                                    data: v["data"].as_str().unwrap_or("").into(),
                                },
                                _ => {
                                    let code = v["code"].as_u64().unwrap_or(1006) as u16;
                                    WsEvent::Close {
                                        code,
                                        reason: v["reason"].as_str().unwrap_or("").into(),
                                        was_clean: code == 1000,
                                    }
                                }
                            };
                            sink(event);
                        }
                    }
                    "daemon.status" => {
                        if let Some(owner) = owner.upgrade() {
                            let mut g = owner.inner.lock().unwrap();
                            if g.process
                                .as_ref()
                                .is_some_and(|p| p.generation == generation)
                            {
                                g.info.running_tasks =
                                    v["running_tasks"].as_u64().unwrap_or(0) as usize;
                            }
                        }
                    }
                    "daemon.notification" => {
                        if let Some(owner) = owner.upgrade() {
                            let callback = owner.notifier.lock().unwrap().clone();
                            let notification = DaemonNotification {
                                id: owner.next.fetch_add(1, Ordering::SeqCst),
                                session_id: v["session_id"].as_str().unwrap_or("").into(),
                                kind: v["kind"].as_str().unwrap_or("").into(),
                                background: false,
                                request_id: v["request_id"].as_str().map(str::to_owned),
                            };
                            if owner.is_current(generation) {
                                if let Some(cb) = callback {
                                    cb(&notification);
                                } else {
                                    owner.record_notification(notification);
                                }
                            }
                        }
                    }
                    "daemon.notification_resolved" => {
                        if let Some(owner) = owner.upgrade() {
                            if owner.is_current(generation) {
                                let mut g = owner.inner.lock().unwrap();
                                resolve_notifications(&mut g.info.notifications, &v);
                            }
                        }
                    }
                    _ => break "local daemon wrote an unknown protocol frame".to_owned(),
                }
            };
            if let Some(tx) = ready_tx {
                let _ = tx.send(Err(error.clone()));
            }
            reader_p.fail_pending(&error);
            let _ = fault_tx.send(error).await;
        });

        let owner = Arc::downgrade(self);
        let monitor_p = p.clone();
        tokio::spawn(async move {
            let reason = fault_rx
                .recv()
                .await
                .unwrap_or_else(|| "local daemon exited unexpectedly".into());
            let p = monitor_p;
            let mut exit_code = None;
            {
                let mut child = p.child.lock().await;
                match tokio::time::timeout(Duration::from_millis(500), child.wait()).await {
                    Ok(Ok(status)) => exit_code = status.code(),
                    _ => {
                        let _ = child.start_kill();
                        if let Ok(status) = child.wait().await {
                            exit_code = status.code();
                        }
                    }
                }
            }
            let mut stderr_task = stderr_task;
            if tokio::time::timeout(Duration::from_millis(300), &mut stderr_task)
                .await
                .is_err()
            {
                stderr_task.abort();
            }
            if let Some(owner) = owner.upgrade() {
                let mut g = owner.inner.lock().unwrap();
                if g.process
                    .as_ref()
                    .is_some_and(|x| x.generation == p.generation)
                {
                    let code = exit_code;
                    let mut detail = reason;
                    if let Some(code) = code {
                        detail.push_str(&format!(" (exit code {code})"));
                    }
                    let logs = owner.logs.lock().unwrap();
                    let tail: Vec<_> = logs.lines.iter().rev().take(5).cloned().collect();
                    if !tail.is_empty() {
                        detail.push_str("\n");
                        detail.push_str(&tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
                    }
                    if p.stopping.load(Ordering::SeqCst) {
                        g.info.status = "stopped".into();
                    } else {
                        if let Some(existing) = &g.info.error {
                            detail = format!("{existing}; {detail}");
                        }
                        g.info.status = "failed".into();
                        g.info.error = Some(detail);
                    }
                    g.info.exit_code = exit_code;
                    g.info.pid = None;
                    g.info.running_tasks = 0;
                }
            }
            let _ = p.finished.send(true);
        });

        let ready = tokio::select! {
            r = tokio::time::timeout(self.timings.ready, ready_rx) => match r {
                Ok(Ok(r)) => r,
                Ok(Err(_)) => Err("daemon readiness channel closed".into()),
                Err(_) => Err("timed out waiting for local daemon readiness".into()),
            },
            _ = self.cancel_start.notified() => {
                p.stopping.store(true, Ordering::SeqCst);
                Err("daemon startup cancelled".into())
            }
        };
        if let Err(e) = ready {
            let cancelled = p.stopping.load(Ordering::SeqCst);
            if !cancelled {
                let mut g = self.inner.lock().unwrap();
                if g.info.status == "starting" && g.info.error.is_none() {
                    g.info.error = Some(e.clone());
                }
            }
            {
                let mut child = p.child.lock().await;
                let _ = child.start_kill();
            }
            self.wait_finished(&p).await;
            let info = self.info();
            if cancelled {
                let mut g = self.inner.lock().unwrap();
                g.info.status = "stopped".into();
                g.info.error = None;
            }
            return Err(if cancelled {
                e
            } else {
                info.error.unwrap_or(e)
            });
        }

        {
            let mut g = self.inner.lock().unwrap();
            if p.closed.load(Ordering::SeqCst) {
                return Err(g
                    .info
                    .error
                    .clone()
                    .unwrap_or_else(|| "local daemon exited during startup".into()));
            }
            g.info.status = "running".into();
        }

        let weak = Arc::downgrade(self);
        let heart_p = p.clone();
        let interval = self.timings.heartbeat;
        tokio::spawn(async move {
            let mut seq = 0u64;
            loop {
                tokio::time::sleep(interval).await;
                if heart_p.closed.load(Ordering::SeqCst) {
                    break;
                }
                let Some(owner) = weak.upgrade() else { break };
                if !owner.is_current(heart_p.generation) {
                    break;
                }
                if seq.saturating_sub(heart_p.last_pong.load(Ordering::SeqCst)) >= 3 {
                    owner.inner.lock().unwrap().info.error =
                        Some("local daemon heartbeat timed out".into());
                    let _ = heart_p.child.lock().await.start_kill();
                    break;
                }
                seq += 1;
                match heart_p
                    .writer
                    .try_send(json!({"type":"daemon.ping","seq":seq}))
                {
                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
        });
        Ok(())
    }

    pub fn record_notification(&self, notification: DaemonNotification) {
        let mut g = self.inner.lock().unwrap();
        if notification.request_id.is_some()
            && g.info.notifications.iter().any(|existing| {
                existing.session_id == notification.session_id
                    && existing.kind == notification.kind
                    && existing.request_id == notification.request_id
            })
        {
            return;
        }
        g.info.notifications.push(notification);
        if g.info.notifications.len() > 20 {
            g.info.notifications.remove(0);
        }
    }

    async fn wait_finished(&self, p: &Process) -> bool {
        Self::wait_exit(p, Duration::from_secs(3)).await
    }

    pub async fn stop(&self) {
        let _guard = self.lifecycle.lock().await;
        self.stop_locked().await;
    }

    pub fn cancel_starting(&self) {
        if self.info().status == "starting" {
            self.cancel_start.notify_one();
        }
    }

    async fn wait_exit(p: &Process, duration: Duration) -> bool {
        let mut rx = p.finished.subscribe();
        tokio::time::timeout(duration, async {
            loop {
                if *rx.borrow() {
                    return;
                }
                if rx.changed().await.is_err() {
                    return;
                }
            }
        })
        .await
        .is_ok()
    }

    async fn stop_locked(&self) {
        let p = self.inner.lock().unwrap().process.clone();
        if let Some(p) = p {
            p.stopping.store(true, Ordering::SeqCst);
            if !*p.finished.borrow() {
                let _ = tokio::time::timeout(
                    Duration::from_millis(500),
                    p.writer
                        .send(json!({"type":"daemon.shutdown","reason":"desktop"})),
                )
                .await;
                if !Self::wait_exit(&p, self.timings.shutdown).await {
                    terminate(&mut *p.child.lock().await);
                    if !Self::wait_exit(&p, self.timings.terminate).await {
                        let _ = p.child.lock().await.start_kill();
                        let _ = Self::wait_exit(&p, Duration::from_secs(2)).await;
                    }
                }
            }
            p.fail_pending("local daemon stopped");
        }
        let mut g = self.inner.lock().unwrap();
        g.process = None;
        g.info.status = "stopped".into();
        g.info.pid = None;
        g.info.running_tasks = 0;
        g.info.error = None;
    }

    pub async fn restart(self: &Arc<Self>) -> Result<(), String> {
        let _guard = self.lifecycle.lock().await;
        self.stop_locked().await;
        self.start_locked().await
    }

    pub async fn execute_http(
        &self,
        req: HttpRequestPayload,
        vault: Option<String>,
    ) -> Result<HttpResponsePayload, String> {
        let p = self.process()?;
        let path = local_path(&req.url)?;
        let id = format!("d{}", self.next.fetch_add(1, Ordering::SeqCst));
        let mut headers: Vec<_> = req
            .headers
            .into_iter()
            .filter(|(k, _)| {
                !matches!(
                    k.to_ascii_lowercase().as_str(),
                    "authorization" | "cookie" | "origin" | "x-microcrab-vault-key"
                )
            })
            .collect();
        if let Some(v) = vault {
            headers.push(("x-microcrab-vault-key".into(), v));
        }
        let mut frame = json!({"type":"http.request","req_id":id,"method":req.method,"path":path,"headers":headers});
        if let Some(body) = req.body_base64 {
            frame["body_b64"] = Value::String(body);
        }
        let (tx, rx) = oneshot::channel();
        p.pending.lock().unwrap().insert(id.clone(), tx);
        if p.closed.load(Ordering::SeqCst) {
            p.pending.lock().unwrap().remove(&id);
            return Err("local daemon is not running".into());
        }
        if let Err(e) = p.send(frame).await {
            p.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        let response = match tokio::time::timeout(Duration::from_secs(150), rx).await {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => return Err("local daemon stopped before responding".into()),
            Err(_) => {
                p.pending.lock().unwrap().remove(&id);
                return Err("local daemon request timed out".into());
            }
        };
        Ok(HttpResponsePayload {
            status: response["status"]
                .as_u64()
                .ok_or("invalid daemon HTTP response")? as u16,
            headers: serde_json::from_value(response["headers"].clone())
                .map_err(|e| e.to_string())?,
            body_base64: response["body_b64"]
                .as_str()
                .ok_or("invalid daemon HTTP body")?
                .into(),
        })
    }

    pub async fn open_ws(&self, path: &str, sink: EventSink) -> Result<u64, String> {
        let p = self.process()?;
        let path = local_path(path)?;
        // WebView IPC represents this identifier as a JavaScript number.
        let id = (1u64 << 52) | self.next.fetch_add(1, Ordering::SeqCst);
        p.streams.lock().unwrap().insert(id, sink);
        if let Err(e) = p
            .send(json!({"type":"ws.open","stream_id":id,"path":path,"headers":[]}))
            .await
        {
            p.streams.lock().unwrap().remove(&id);
            return Err(e);
        }
        Ok(id)
    }

    fn queue_ws(&self, id: u64, frame: Value, close: bool) -> Result<(), String> {
        let p = self.process()?;
        {
            let mut streams = p.streams.lock().unwrap();
            if !streams.contains_key(&id) {
                return Err("local WebSocket is closed".into());
            }
            if close {
                streams.remove(&id);
            }
        }
        p.writer
            .try_send(frame)
            .map_err(|_| "local daemon input queue unavailable".into())
    }

    pub fn send_ws(&self, id: u64, frame: WsOutboundFrame) -> Result<(), String> {
        let (kind, data) = match frame {
            WsOutboundFrame::Text { data } => ("text", data),
            WsOutboundFrame::Binary { data_base64 } => {
                STANDARD.decode(&data_base64).map_err(|e| e.to_string())?;
                ("binary", data_base64)
            }
        };
        self.queue_ws(
            id,
            json!({"type":"ws.frame","stream_id":id,"kind":kind,"data":data}),
            false,
        )
    }

    pub fn close_ws(&self, id: u64, code: u16, reason: String) -> Result<(), String> {
        self.queue_ws(
            id,
            json!({"type":"ws.close","stream_id":id,"code":code,"reason":reason}),
            true,
        )
    }
}

pub fn is_local_ws(id: u64) -> bool {
    id & (1u64 << 52) != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationRoute {
    InApp,
    System,
    Suppress,
}

pub fn notification_route(focused: bool) -> NotificationRoute {
    if focused {
        NotificationRoute::InApp
    } else {
        NotificationRoute::System
    }
}

/// Apply the desktop notification rule:
/// - foreground: in-app banner, EXCEPT task completion which is background-only
/// - background: OS system notification
pub fn notification_route_for(focused: bool, kind: &str) -> NotificationRoute {
    if focused {
        if kind == "completed" {
            NotificationRoute::Suppress
        } else {
            NotificationRoute::InApp
        }
    } else {
        NotificationRoute::System
    }
}

fn resolve_notifications(notifications: &mut Vec<DaemonNotification>, event: &Value) {
    let Some(session) = event["session_id"].as_str() else {
        return;
    };
    notifications.retain(|n| {
        if n.session_id != session || !matches!(n.kind.as_str(), "approval" | "question") {
            return true;
        }
        if let Some(kind) = event["kind"].as_str() {
            if n.kind != kind {
                return true;
            }
            match (n.request_id.as_deref(), event["request_id"].as_str()) {
                (Some(existing), Some(resolved)) => existing != resolved,
                _ => true,
            }
        } else {
            false
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn logs_are_bounded_by_lines_and_bytes() {
        let mut logs = Logs::default();
        for _ in 0..2100 {
            logs.push("x".into());
        }
        assert_eq!(logs.lines.len(), 2000);
        for _ in 0..40 {
            logs.push("a".repeat(64 * 1024));
        }
        assert!(logs.bytes <= 1024 * 1024);
    }
    #[test]
    fn notification_routing_depends_on_window_focus() {
        assert_eq!(notification_route(true), NotificationRoute::InApp);
        assert_eq!(notification_route(false), NotificationRoute::System);
        assert_eq!(notification_route_for(true, "approval"), NotificationRoute::InApp);
        assert_eq!(notification_route_for(true, "completed"), NotificationRoute::Suppress);
        assert_eq!(notification_route_for(false, "completed"), NotificationRoute::System);
    }
    #[test]
    fn local_paths_only_allow_api() {
        assert_eq!(
            local_path("tauri://localhost/api/v1/ws").unwrap(),
            "/api/v1/ws"
        );
        assert_eq!(
            local_path("/api/v1/sessions?a=1").unwrap(),
            "/api/v1/sessions?a=1"
        );
        assert!(local_path("/private").is_err());
    }
    #[test]
    fn resolving_an_interaction_keeps_other_notifications() {
        let make = |id: u64, session: &str, kind: &str, request: Option<&str>| DaemonNotification {
            id,
            session_id: session.into(),
            kind: kind.into(),
            background: false,
            request_id: request.map(str::to_owned),
        };
        let mut list = vec![
            make(1, "s1", "approval", Some("permission:a")),
            make(2, "s1", "approval", Some("permission:b")),
            make(3, "s2", "approval", Some("permission:a")),
            make(4, "s1", "failed", None),
            make(5, "s1", "question", Some("client_tool:c")),
        ];
        resolve_notifications(
            &mut list,
            &json!({
                "session_id":"s1", "kind":"approval", "request_id":"permission:a"
            }),
        );
        assert_eq!(
            list.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![2, 3, 4, 5]
        );
        resolve_notifications(&mut list, &json!({"session_id":"s1"}));
        assert_eq!(list.iter().map(|n| n.id).collect::<Vec<_>>(), vec![3, 4]);
    }
}
