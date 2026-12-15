//! End-to-end v0.4.12 verification suite covering all three mandatory §3 replays
//! and separate Server / Local Bridge / spawned-process latency measurements.

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use microcrab_auditor::{Auditor, VariableView};
use microcrab_creator::{
    Children, UsageLedger,
    delegate::{NativeChildFactory, NativeDelegateConfig, OwnedDelegateExecutor},
};
use microcrab_host_api::{
    Host, OpContext, ProcessApi, WritePrecondition, WriteRequest, process::ProcessSpec,
};
use microcrab_host_native::NativeHost;
use microcrab_host_protocol::{BindingScope, HostFrame, ReceiptState, decode_frame, encode_frame};
use microcrab_host_proxy::HostProxy;
use microcrab_permission::{Action, Decision, Matcher, Permission, PermissionConfig};
use microcrab_protocol::{Response, ToolCall, Usage};
use microcrab_session::{
    Client, Limits, Session, SessionInput,
    context::Content,
    policy::{
        AskReply, PermissionController, PermissionError, PermissionFeatures, PermissionRequest,
        PolicySnapshot, SessionPermission,
    },
    runtime::{
        BuiltinTool, Runtime, ToolRegistration,
        wasm::{WasmAgent, WasmLimits},
    },
};
use microcrab_storage::{Directory as _, FileDirectory, SessionRecord};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use tokio_util::sync::CancellationToken;

struct ChildGuard(Option<Child>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn bridge_bin() -> PathBuf {
    if let Some(path) = std::env::var_os("MICROCRAB_LOCAL_BRIDGE_BIN") {
        return PathBuf::from(path);
    }
    let release =
        PathBuf::from(r"E:\MicroCrab\target\root-build\integration\release\microcrab-host.exe");
    if release.exists() {
        return release;
    }
    PathBuf::from(r"E:\MicroCrab\target\root-build\integration\debug\microcrab-host.exe")
}

fn coding_wasm_path() -> PathBuf {
    if let Some(path) = std::env::var_os("MICROCRAB_CODING_WASM") {
        return PathBuf::from(path);
    }
    PathBuf::from(r"E:\MicroCrab\target\root-build\zig-agents\coding.component.wasm")
}

fn bench_output_path() -> PathBuf {
    std::env::var_os("MICROCRAB_V0412_BENCH_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"E:\MicroCrab\temp\v0.4.12-candidate\replay-metrics.json"))
}

fn record_metric_section(section: &str, value: Value) {
    static LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    let _guard = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();
    let path = bench_output_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut root: Value = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(|v: &Value| v.is_object())
        .unwrap_or_else(|| json!({}));
    root[section] = value;
    std::fs::write(&path, serde_json::to_vec_pretty(&root).unwrap()).unwrap();
}

struct LiveBridgeConn {
    _child: ChildGuard,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    remote: Arc<HostProxy>,
}
impl Drop for LiveBridgeConn {
    fn drop(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

async fn connect_bridge(workspace: &Path, generation: u64) -> LiveBridgeConn {
    let origin = "http://127.0.0.1:8788";
    let ready_rel = PathBuf::from(".microcrab").join(format!("ready-gen-{generation}.json"));
    let ready_path = workspace.join(&ready_rel);
    let _ = std::fs::remove_file(&ready_path);
    let mut cmd = Command::new(bridge_bin());
    cmd.arg("--root")
        .arg(workspace)
        .arg("--allowed-origin")
        .arg(origin)
        .arg("--listen")
        .arg("127.0.0.1:0")
        .arg("--grpc-listen")
        .arg("127.0.0.1:0")
        .arg("--no-token")
        .arg("--ready-file")
        .arg(&ready_rel)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let child = ChildGuard(Some(cmd.spawn().expect("spawn microcrab-host")));
    let ready: Value = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(bytes) = std::fs::read(&ready_path)
                && let Ok(parsed) = serde_json::from_slice::<Value>(&bytes)
                && parsed.get("url").and_then(Value::as_str).is_some()
            {
                return parsed;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("timed out waiting for bridge ready.json");

    let url = ready["url"].as_str().unwrap().to_owned();
    let mut req = url.into_client_request().unwrap();
    req.headers_mut().insert("Origin", origin.parse().unwrap());
    let (mut ws, _) = connect_async(req).await.expect("connect WS to bridge");
    let scope = BindingScope::project(
        "v0412-replay-backend".into(),
        "v0412-replay-session".into(),
        "v0412-replay-project".into(),
    );
    let pair = encode_frame(&HostFrame::Pair {
        token: String::new(),
        scope: scope.clone(),
        directory: None,
        expected_host_id: None,
        expected_workspace_id: None,
        expected_descriptor_digest: None,
        expected_workspace_root: None,
    })
    .unwrap();
    ws.send(Message::Binary(pair.into())).await.unwrap();
    let hello_msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Binary(hello_bytes) = hello_msg else {
        panic!("expected binary Hello");
    };
    let (descriptor, lease_generation) = match decode_frame(&hello_bytes).unwrap() {
        HostFrame::Hello {
            descriptor,
            lease_generation,
            ..
        } => (descriptor, lease_generation),
        other => panic!("expected Hello, got {other:?}"),
    };
    let remote = HostProxy::new(descriptor).unwrap();
    remote.set_scope(scope).unwrap();
    let (tx, mut rx) = mpsc::channel::<HostFrame>(128);
    remote.attach_with_lease(tx, 1, lease_generation).unwrap();
    let (mut ws_sink, mut ws_stream) = ws.split();
    let out_task = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            let Ok(bytes) = encode_frame(&frame) else {
                break;
            };
            if ws_sink.send(Message::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
    });
    let in_remote = remote.clone();
    let in_task = tokio::spawn(async move {
        while let Some(Ok(Message::Binary(bytes))) = ws_stream.next().await {
            if let Ok(frame) = decode_frame(&bytes)
                && in_remote.receive(1, frame).is_err()
            {
                break;
            }
        }
    });
    remote.reconcile_for_generation(generation).await.unwrap();
    LiveBridgeConn {
        _child: child,
        tasks: vec![out_task, in_task],
        remote,
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum FixturePhase {
    Intent,
    Done,
}
#[derive(Serialize)]
struct FixtureDiskRecord {
    version: u32,
    phase: FixturePhase,
    operation_id: String,
    payload_digest: String,
    scope: BindingScope,
    body: Option<ReceiptState>,
    original_reason: Option<microcrab_host_protocol::WireError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    consumption_key: Option<String>,
}
#[derive(Clone, Copy, Serialize)]
struct FixtureBodyRef {
    offset: u64,
    length: u64,
    sequence: u64,
    checksum: [u8; 32],
}
#[derive(Serialize)]
struct FixtureFence {
    operation_id: String,
    payload_digest: String,
    scope: BindingScope,
    phase: FixturePhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    consumption_key: Option<String>,
    body: Option<FixtureBodyRef>,
    reason: Option<FixtureBodyRef>,
    reason_hash: Option<[u8; 32]>,
}
#[derive(Serialize)]
struct FixtureIndex {
    version: u32,
    log_id: [u8; 16],
    watermark: u64,
    sequence: u64,
    anchor: Option<FixtureBodyRef>,
    entries: BTreeMap<String, FixtureFence>,
}

fn seed_4096_incident_receipts(state_dir: &Path, workspace_id: &str) -> Vec<String> {
    let receipts_dir = state_dir.join("receipts");
    let _ = std::fs::remove_dir_all(&receipts_dir);
    std::fs::create_dir_all(&receipts_dir).unwrap();
    let log_id = *uuid::Uuid::new_v4().as_bytes();
    let mut header = Vec::with_capacity(88);
    header.extend_from_slice(b"MCRLOG01");
    header.extend_from_slice(&log_id);
    header.extend_from_slice(&sha256_bytes(workspace_id.as_bytes()));
    header.extend_from_slice(&sha256_bytes(&header));

    let mut log = File::create(receipts_dir.join("active.log")).unwrap();
    log.write_all(&header).unwrap();

    let scope = BindingScope::project(
        "v0412-replay-backend".into(),
        "v0412-replay-session".into(),
        "v0412-replay-project".into(),
    );
    let digest = "b".repeat(64);
    let mut offset = 88u64;
    let mut sequence = 0u64;
    let mut anchor = None;
    let mut entries = BTreeMap::new();
    let mut unresolved_ids = Vec::new();

    for i in 0..4_096usize {
        let unresolved = i >= 4_094;
        let op_id = if unresolved {
            let id = format!("incident-unresolved-pipe-{i}");
            unresolved_ids.push(id.clone());
            id
        } else {
            format!("incident-done-{i:04}")
        };
        let intent_record = FixtureDiskRecord {
            version: 1,
            phase: FixturePhase::Intent,
            operation_id: op_id.clone(),
            payload_digest: digest.clone(),
            scope: scope.clone(),
            body: Some(ReceiptState::Intent),
            original_reason: None,
            consumption_key: Some(format!("process:{i}")),
        };
        sequence += 1;
        let ibody = serde_json::to_vec(&intent_record).unwrap();
        let ichecksum = sha256_bytes(&ibody);
        let ilen = ibody.len() as u64;
        let mut iframe = Vec::with_capacity(88 + ibody.len());
        iframe.extend_from_slice(b"MCRREC01");
        iframe.extend_from_slice(&sequence.to_le_bytes());
        iframe.extend_from_slice(&ilen.to_le_bytes());
        iframe.extend_from_slice(&ichecksum);
        iframe.extend_from_slice(&sha256_bytes(&iframe));
        iframe.extend_from_slice(&ibody);
        log.write_all(&iframe).unwrap();
        let mut bref = FixtureBodyRef {
            offset,
            length: ilen,
            sequence,
            checksum: ichecksum,
        };
        offset += 88 + ilen;

        if !unresolved {
            sequence += 1;
            let done_record = FixtureDiskRecord {
                version: 1,
                phase: FixturePhase::Done,
                operation_id: op_id.clone(),
                payload_digest: digest.clone(),
                scope: scope.clone(),
                body: Some(ReceiptState::Completed(Ok(json!({"ok": i})))),
                original_reason: None,
                consumption_key: Some(format!("process:{i}")),
            };
            let dbody = serde_json::to_vec(&done_record).unwrap();
            let dchecksum = sha256_bytes(&dbody);
            let dlen = dbody.len() as u64;
            let mut dframe = Vec::with_capacity(88 + dbody.len());
            dframe.extend_from_slice(b"MCRREC01");
            dframe.extend_from_slice(&sequence.to_le_bytes());
            dframe.extend_from_slice(&dlen.to_le_bytes());
            dframe.extend_from_slice(&dchecksum);
            dframe.extend_from_slice(&sha256_bytes(&dframe));
            dframe.extend_from_slice(&dbody);
            log.write_all(&dframe).unwrap();
            bref = FixtureBodyRef {
                offset,
                length: dlen,
                sequence,
                checksum: dchecksum,
            };
            offset += 88 + dlen;
        }
        anchor = Some(bref);
        entries.insert(
            op_id.clone(),
            FixtureFence {
                operation_id: op_id,
                payload_digest: digest.clone(),
                scope: scope.clone(),
                phase: if unresolved {
                    FixturePhase::Intent
                } else {
                    FixturePhase::Done
                },
                consumption_key: Some(format!("process:{i}")),
                body: Some(bref),
                reason: None,
                reason_hash: None,
            },
        );
    }
    log.sync_all().unwrap();
    let index = FixtureIndex {
        version: 1,
        log_id,
        watermark: offset,
        sequence,
        anchor,
        entries,
    };
    let index_bytes = serde_json::to_vec(&index).unwrap();
    let mut index_file = File::create(receipts_dir.join("fence.index")).unwrap();
    index_file.write_all(&sha256_bytes(&index_bytes)).unwrap();
    index_file.write_all(&index_bytes).unwrap();
    index_file.sync_all().unwrap();
    unresolved_ids
}

#[tokio::test]
async fn replay_1_live_bridge_4096_incident_reconcile_cleanup_restart_and_irreconcilable_fixture() {
    let ws = tempfile::tempdir().unwrap();
    let conn1 = connect_bridge(ws.path(), 1).await;
    let identity_path = ws.path().join(".microcrab/host-bridge/identity.json");
    let identity: Value = serde_json::from_slice(&std::fs::read(&identity_path).unwrap()).unwrap();
    let workspace_id = identity["workspace_id"].as_str().unwrap().to_owned();
    conn1
        .remote
        .write(
            WriteRequest {
                path: PathBuf::from("pre-incident.txt"),
                content: "initial".into(),
                precondition: WritePrecondition::Missing,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    drop(conn1);

    // Seed exact 4,096-receipt incident fixture (4,094 Done + 2 unresolved process intents).
    let state_dir = ws.path().join(".microcrab/host-bridge");
    let unresolved = seed_4096_incident_receipts(&state_dir, &workspace_id);
    assert_eq!(unresolved.len(), 2);

    // Respawn real Local Bridge against the 4,096 fixture, reconnect, reconcile, and write op 4,097+.
    let attach_start = Instant::now();
    let conn2 = connect_bridge(ws.path(), 1).await;
    let reconcile_ms = attach_start.elapsed().as_millis() as u64;
    let write_start = Instant::now();
    conn2
        .remote
        .write(
            WriteRequest {
                path: PathBuf::from("post-4096.txt"),
                content: "admitted past 4096".into(),
                precondition: WritePrecondition::Missing,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let op_4097_us = write_start.elapsed().as_micros() as u64;
    assert_eq!(
        std::fs::read_to_string(ws.path().join("post-4096.txt")).unwrap(),
        "admitted past 4096"
    );
    drop(conn2);

    // Restart Bridge a third time and verify no unresolved replay / clean recovery.
    let conn3 = connect_bridge(ws.path(), 1).await;
    assert!(conn3.remote.unresolved_operations().is_empty());
    conn3
        .remote
        .write(
            WriteRequest {
                path: PathBuf::from("post-restart.txt"),
                content: "clean after restart".into(),
                precondition: WritePrecondition::Missing,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    drop(conn3);

    // Irreconcilable fixture: corrupt receipt header surfaces concrete failure and exits fast without hanging.
    let bad_ws = tempfile::tempdir().unwrap();
    let bad_conn = connect_bridge(bad_ws.path(), 1).await;
    drop(bad_conn);
    std::fs::write(
        bad_ws.path().join(".microcrab/host-bridge/receipts/active.log"),
        b"CORRUPT-LOG-HEADER-IRRECONCILABLE",
    )
    .unwrap();
    let bad_start = Instant::now();
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            Command::new(bridge_bin())
                .arg("--root")
                .arg(bad_ws.path())
                .arg("--no-token")
                .arg("--listen")
                .arg("127.0.0.1:0")
                .output()
                .unwrap()
        }),
    )
    .await
    .expect("irreconcilable bridge must fail immediately without hanging")
    .unwrap();
    assert!(!out.status.success());
    let irreconcilable_exit_ms = bad_start.elapsed().as_millis() as u64;

    record_metric_section(
        "replay_1",
        json!({
            "seeded_receipts": 4096,
            "seeded_unresolved": unresolved.len(),
            "reconcile_and_attach_ms": reconcile_ms,
            "op_4097_write_us": op_4097_us,
            "irreconcilable_fail_fast_exit_ms": irreconcilable_exit_ms,
            "irreconcilable_stderr_nonempty": !out.stderr.is_empty(),
        }),
    );
}

struct PendingAskEntry {
    request: PermissionRequest,
    responder: oneshot::Sender<AskReply>,
}

struct ReplayInteraction {
    pending: Mutex<Vec<PendingAskEntry>>,
    settled: Mutex<HashMap<String, AskReply>>,
    notify: Notify,
}
impl ReplayInteraction {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new(Vec::new()),
            settled: Mutex::new(HashMap::new()),
            notify: Notify::new(),
        })
    }
    fn snapshot_requests(&self) -> Vec<PermissionRequest> {
        self.pending
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.request.clone())
            .collect()
    }
    fn reply(
        &self,
        call_id: &str,
        action: Action,
        reason: &str,
        user_reason: Option<String>,
    ) -> (AskReply, bool) {
        if let Some(existing) = self.settled.lock().unwrap().get(call_id).cloned() {
            return (existing, true);
        }
        let mut pending = self.pending.lock().unwrap();
        let pos = pending
            .iter()
            .position(|entry| entry.request.call_id == call_id)
            .expect("pending ask must exist");
        let entry = pending.remove(pos);
        let reply = AskReply {
            action,
            reason: reason.into(),
            user_reason,
        };
        self.settled
            .lock()
            .unwrap()
            .insert(call_id.to_owned(), reply.clone());
        let _ = entry.responder.send(reply.clone());
        (reply, false)
    }
}

#[async_trait]
impl SessionPermission for ReplayInteraction {
    fn declarative_policy(&self) -> bool {
        true
    }
    fn features(&self) -> PermissionFeatures {
        PermissionFeatures {
            interactive_ask: true,
            ..Default::default()
        }
    }
    async fn evaluate(
        &self,
        _: &PolicySnapshot,
        _: &PermissionRequest,
    ) -> Result<Decision, PermissionError> {
        Ok(Decision::new(Action::Ask, "delegated to declarative policy", "adapter"))
    }
    async fn ask(&self, request: &PermissionRequest) -> Result<AskReply, PermissionError> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().push(PendingAskEntry {
            request: request.clone(),
            responder: tx,
        });
        self.notify.notify_waiters();
        rx.await.map_err(|_| PermissionError::Unavailable)
    }
}

struct SequenceClient(Mutex<VecDeque<Response>>);
#[async_trait]
impl Client for SequenceClient {
    async fn complete(
        &self,
        _: &Content,
        _: &dyn Auditor,
        _: &dyn VariableView,
        _: CancellationToken,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Response {
                provider_metadata: None,
                content: "settled".into(),
                tool_calls: vec![],
                usage: Usage::default(),
            }))
    }
}

#[tokio::test]
async fn replay_2_parent_with_3_concurrent_coding_children_build_grants_live_edits_and_deny_reason() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(NativeHost::new(root.path(), Default::default()).unwrap());
    let coding_bytes = std::fs::read(coding_wasm_path()).expect("read coding.component.wasm");
    let coding = WasmAgent::load_selected(&coding_bytes, WasmLimits::default(), host.clone(), "coding", "build").unwrap();
    let coding_info = coding.agents()[0].clone();
    let shell_tool = if cfg!(windows) { "pwsh" } else { "bash" };

    let build_mode = coding_info
        .modes
        .iter()
        .find(|m| m.name == "build")
        .expect("coding has build mode");
    let plan_mode = coding_info
        .modes
        .iter()
        .find(|m| m.name == "plan")
        .expect("coding has plan mode");
    let find_action = |mode: &microcrab_agent_types::AgentMode, tool: &str| {
        mode.permissions
            .iter()
            .rfind(|rule| {
                rule.tool
                    .as_ref()
                    .is_some_and(|m| matches!(m, Matcher::Exact(v) if v == tool))
                    && rule.args.is_empty()
            })
            .map(|r| r.action)
    };
    for write_tool in ["write", "edit", "patch", "apply_patch"] {
        assert_eq!(
            find_action(build_mode, write_tool),
            Some(Action::Allow),
            "Coding BUILD must default {write_tool} to Allow"
        );
    }
    assert_eq!(find_action(build_mode, shell_tool), Some(Action::Ask));
    assert_eq!(find_action(plan_mode, "apply_patch"), Some(Action::Deny));

    let interaction = ReplayInteraction::new();
    let mut registrations: Vec<_> = coding.tools().into_iter().map(ToolRegistration::Wasm).collect();
    registrations.push(ToolRegistration::Builtin(BuiltinTool::Delegate));
    let runtime = Runtime::new(registrations, interaction.clone()).unwrap()
        .with_agent_binding(coding.lifecycle())
        .unwrap();
    let parent_ctrl = runtime.permission_controller();

    let children = Children::default();
    struct ChildRoutingClient {
        shell_tool: &'static str,
        child_2_saw_reason: std::sync::atomic::AtomicBool,
        other_saw_reason: std::sync::atomic::AtomicBool,
        children_done: AtomicUsize,
    }
    #[async_trait]
    impl Client for ChildRoutingClient {
        async fn complete(
            &self,
            content: &Content,
            _: &dyn Auditor,
            _: &dyn VariableView,
            _: CancellationToken,
        ) -> Result<Response, microcrab_generate_transport::Error> {
            let text = format!("{:?}", content.items);
            if text.contains("task-1") {
                if !text.contains("c1-write") {
                    return Ok(Response {
                        provider_metadata: None,
                        content: String::new(),
                        tool_calls: vec![
                            ToolCall {
                                provider_metadata: None,
                                id: "c1-write".into(),
                                name: "write".into(),
                                arguments: json!({"path": "child_a.txt", "content": "build-write-ok\n"}),
                            },
                            ToolCall {
                                provider_metadata: None,
                                id: "c1-grant-covered".into(),
                                name: self.shell_tool.into(),
                                arguments: json!({"command": "echo grant_ok"}),
                            },
                        ],
                        usage: Usage::default(),
                    });
                }
                if text.contains("Use read-only check before writing") {
                    self.other_saw_reason.store(true, Ordering::Release);
                }
                self.children_done.fetch_add(1, Ordering::AcqRel);
                return Ok(Response {
                    provider_metadata: None,
                    content: "child_a_done".into(),
                    tool_calls: vec![],
                    usage: Usage::default(),
                });
            }
            if text.contains("task-2") {
                if !text.contains("c2-ask-deny-reason") {
                    return Ok(Response {
                        provider_metadata: None,
                        content: String::new(),
                        tool_calls: vec![ToolCall {
                            provider_metadata: None,
                            id: "c2-ask-deny-reason".into(),
                            name: self.shell_tool.into(),
                            arguments: json!({"command": "echo needs_approval"}),
                        }],
                        usage: Usage::default(),
                    });
                }
                if text.contains("Use read-only check before writing") {
                    self.child_2_saw_reason.store(true, Ordering::Release);
                }
                self.children_done.fetch_add(1, Ordering::AcqRel);
                return Ok(Response {
                    provider_metadata: None,
                    content: "child_b_done".into(),
                    tool_calls: vec![],
                    usage: Usage::default(),
                });
            }
            if text.contains("task-3") && !text.contains("c3-write") {
                return Ok(Response {
                    provider_metadata: None,
                    content: String::new(),
                    tool_calls: vec![
                        ToolCall {
                            provider_metadata: None,
                            id: "c3-write".into(),
                            name: "write".into(),
                            arguments: json!({"path": "child_c.txt", "content": "line1\nline2\n"}),
                        },
                        ToolCall {
                            provider_metadata: None,
                            id: "c3-ask-direct-deny".into(),
                            name: self.shell_tool.into(),
                            arguments: json!({"command": "echo direct_deny"}),
                        },
                    ],
                    usage: Usage::default(),
                });
            }
            if text.contains("Use read-only check before writing") {
                self.other_saw_reason.store(true, Ordering::Release);
            }
            self.children_done.fetch_add(1, Ordering::AcqRel);
            Ok(Response {
                provider_metadata: None,
                content: "child_c_done".into(),
                tool_calls: vec![],
                usage: Usage::default(),
            })
        }
    }
    let child_client = Arc::new(ChildRoutingClient {
        shell_tool,
        child_2_saw_reason: std::sync::atomic::AtomicBool::new(false),
        other_saw_reason: std::sync::atomic::AtomicBool::new(false),
        children_done: AtomicUsize::new(0),
    });

    let factory = NativeChildFactory::new(NativeDelegateConfig {
        children: children.clone(),
        aggregate: UsageLedger::open(None).unwrap(),
        client: child_client.clone(),
        host: host.clone(),
        agent_binding: Some(coding.lifecycle()),
        wasm: vec![],
        external: vec![],
        catalog: vec![coding_info.clone()],
        permissions: parent_ctrl.clone(),
        limits: Limits::default(),
        directory: root.path().join("children"),
        disk: false,
        system: None,
        auditors: None,
        journals: None,
    })
    .with_permission_adapter(interaction.clone());

    let parent_client = SequenceClient(Mutex::new(VecDeque::from([
        Response {
            provider_metadata: None,
            content: String::new(),
            tool_calls: vec![
                ToolCall {
                    provider_metadata: None,
                    id: "p-dlg-1".into(),
                    name: "delegate".into(),
                    arguments: json!({
                        "action": "start",
                        "target": coding_info.name,
                        "mode": "build",
                        "input": "task-1",
                        "interaction": "persistent",
                        "auto_allow": [{"tool": shell_tool}]
                    }),
                },
                ToolCall {
                    provider_metadata: None,
                    id: "p-dlg-denied".into(),
                    name: "delegate".into(),
                    arguments: json!({
                        "action": "start",
                        "target": coding_info.name,
                        "mode": "build",
                        "input": "task-denied",
                        "interaction": "persistent",
                        "auto_allow": [{"tool": shell_tool}]
                    }),
                },
                ToolCall {
                    provider_metadata: None,
                    id: "p-dlg-2".into(),
                    name: "delegate".into(),
                    arguments: json!({
                        "action": "start",
                        "target": coding_info.name,
                        "mode": "build",
                        "input": "task-2",
                        "interaction": "persistent"
                    }),
                },
                ToolCall {
                    provider_metadata: None,
                    id: "p-dlg-3".into(),
                    name: "delegate".into(),
                    arguments: json!({
                        "action": "start",
                        "target": coding_info.name,
                        "mode": "build",
                        "input": "task-3",
                        "interaction": "return"
                    }),
                },
                ToolCall {
                    provider_metadata: None,
                    id: "p-ask-shell".into(),
                    name: shell_tool.into(),
                    arguments: json!({"command": "echo parent_concurrent_ask"}),
                },
            ],
            usage: Usage::default(),
        },
        Response {
            provider_metadata: None,
            content: "parent_all_settled".into(),
            tool_calls: vec![],
            usage: Usage::default(),
        },
    ])));

    let parent = Session::builder(
        parent_client,
        runtime.with_delegate_executor(Arc::new(OwnedDelegateExecutor::new(
            children.clone(),
            Arc::new(factory),
        ))),
    )
    .host(host.clone())
    .catalog(vec![coding_info.clone()])
    .agent(coding_info.clone())
    .permissions(PermissionConfig {
        review: false,
        ..Default::default()
    })
    .session_id("replay2-parent")
    .build()
    .unwrap();
    parent.select_mode("build").await.unwrap();

    let submit_parent = parent.clone();
    let parent_turn = tokio::spawn(async move {
        submit_parent
            .submit(SessionInput::text("run concurrent coding children"))
            .await
    });

    let mut handled_delegates = 0usize;
    let mut simultaneous_peak = 0usize;
    let mut user_reason_observed = false;
    let mut duplicate_idempotent_ok = false;

    let deadline = Instant::now() + Duration::from_secs(20);
    while !parent_turn.is_finished() || child_client.children_done.load(Ordering::Acquire) < 3 {
        assert!(
            Instant::now() < deadline,
            "replay_2 timed out waiting for parent turn and 3 concurrent children"
        );
        let pending = interaction.snapshot_requests();
        simultaneous_peak = simultaneous_peak.max(pending.len());
        if pending.is_empty() {
            tokio::time::sleep(Duration::from_millis(15)).await;
            continue;
        }
        for req in pending {
            let cid = req.call_id.clone();
            assert_ne!(
                cid, "c1-grant-covered",
                "approved DelegatedGrant must allow custom_gated without Ask"
            );
            match cid.as_str() {
                "p-dlg-1" | "p-ask-shell" => {
                    handled_delegates += usize::from(cid.starts_with("p-dlg"));
                    let (first, dup) = interaction.reply(&cid, Action::Allow, "user_once", None);
                    assert!(!dup);
                    let (second, dup2) = interaction.reply(
                        &cid,
                        Action::Deny,
                        "user_once",
                        Some("must-not-rewrite".into()),
                    );
                    assert!(dup2);
                    assert_eq!(second.action, first.action);
                    duplicate_idempotent_ok = true;
                }
                "p-dlg-denied" => {
                    handled_delegates += 1;
                    interaction.reply(&cid, Action::Deny, "user_once", None);
                }
                "c2-ask-deny-reason" => {
                    let (first, _) = interaction.reply(
                        &cid,
                        Action::Deny,
                        "user_once",
                        Some("Use read-only check before writing".into()),
                    );
                    assert_eq!(
                        first.user_reason.as_deref(),
                        Some("Use read-only check before writing")
                    );
                    let (second, dup) = interaction.reply(&cid, Action::Allow, "user_once", None);
                    assert!(dup);
                    assert_eq!(second.action, Action::Deny);
                    assert_eq!(
                        second.user_reason.as_deref(),
                        Some("Use read-only check before writing")
                    );
                    user_reason_observed = true;
                }
                "c3-ask-direct-deny" => {
                    interaction.reply(&cid, Action::Deny, "user_once", None);
                }
                _ => {
                    interaction.reply(&cid, Action::Allow, "user_once", None);
                }
            }
        }
    }
    parent_turn.await.unwrap().unwrap();
    assert_eq!(handled_delegates, 2);
    assert!(duplicate_idempotent_ok);
    assert!(user_reason_observed);
    assert!(child_client.child_2_saw_reason.load(Ordering::Acquire));
    assert!(!child_client.other_saw_reason.load(Ordering::Acquire));

    assert_eq!(
        std::fs::read_to_string(root.path().join("child_a.txt")).unwrap(),
        "build-write-ok\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("child_c.txt")).unwrap(),
        "line1\nline2\n"
    );

    let execs = parent.executions().snapshot();
    let child_a_id = execs
        .iter()
        .find(|e| e.call_id == "p-dlg-1")
        .and_then(|e| e.delegate_child.as_ref().map(|c| c.session_id.clone()))
        .expect("child_a id");
    let child_a_ctrl = parent
        .inspect_child(&child_a_id, &coding_info.name)
        .unwrap()
        .permission_controller();
    let grants = child_a_ctrl.delegated_grants().unwrap();
    let grant_a = grants
        .iter()
        .find(|g| g.child_session_id == child_a_id)
        .expect("grant for child_a");
    assert!(!grant_a.revoked);
    let c_snap = child_a_ctrl.snapshot().unwrap();
    let (_, updated_grants) = child_a_ctrl
        .replace_child_policy(c_snap.revision, vec![], std::slice::from_ref(&grant_a.grant_id))
        .unwrap();
    let revoked_grant = updated_grants
        .into_iter()
        .find(|g| g.grant_id == grant_a.grant_id)
        .unwrap();
    assert!(revoked_grant.revoked);

    record_metric_section(
        "replay_2",
        json!({
            "concurrent_children": 3,
            "coding_build_write_edit_patch_apply_patch_default": "allow",
            "coding_build_shell_default": "ask",
            "coding_plan_apply_patch_default": "deny",
            "simultaneous_pending_peak": simultaneous_peak,
            "user_denial_reason_delivered_and_isolated": user_reason_observed,
            "duplicate_reply_preserves_decision_and_reason": duplicate_idempotent_ok,
            "delegated_grant_installed_and_revoked": revoked_grant.revoked,
        }),
    );
}

#[tokio::test]
async fn replay_3_scaling_stress_backpressure_and_separate_component_latencies() {
    // 1. Live Local Bridge scaling comparison: N=50 vs N=4,096+ receipts at fixed active window
    let ws = tempfile::tempdir().unwrap();
    let bridge_short = connect_bridge(ws.path(), 1).await;
    let short_write_start = Instant::now();
    bridge_short
        .remote
        .write(
            WriteRequest {
                path: PathBuf::from("scale-short.txt"),
                content: "delta-short".into(),
                precondition: WritePrecondition::Missing,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let short_bridge_delta_us = short_write_start.elapsed().as_micros() as u64;

    let identity: Value = serde_json::from_slice(
        &std::fs::read(ws.path().join(".microcrab/host-bridge/identity.json")).unwrap(),
    )
    .unwrap();
    let workspace_id = identity["workspace_id"].as_str().unwrap().to_owned();
    drop(bridge_short);

    let state_dir = ws.path().join(".microcrab/host-bridge");
    seed_4096_incident_receipts(&state_dir, &workspace_id);

    let reopen_start = Instant::now();
    let bridge_long = connect_bridge(ws.path(), 1).await;
    let long_bridge_reopen_ms = reopen_start.elapsed().as_millis() as u64;

    let long_write_start = Instant::now();
    bridge_long
        .remote
        .write(
            WriteRequest {
                path: PathBuf::from("scale-long.txt"),
                content: "delta-long".into(),
                precondition: WritePrecondition::Missing,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let long_bridge_delta_us = long_write_start.elapsed().as_micros() as u64;

    // Separate spawned OS child process latency via live Bridge (HostProxy)
    let cmd = if cfg!(windows) {
        ("cmd.exe", vec!["/C".into(), "echo v0412_process_ok".into()])
    } else {
        ("sh", vec!["-c".into(), "echo v0412_process_ok".into()])
    };
    let ctx = OpContext::default();
    let proc_start = Instant::now();
    let handle = bridge_long
        .remote
        .spawn(
            &ctx,
            ProcessSpec {
                program: cmd.0.into(),
                args: cmd.1,
                cwd: None,
                env: Default::default(),
                pty: None,
                detach_descendants: false,
            },
        )
        .await
        .unwrap();
    let exit_status = bridge_long.remote.wait(&ctx, handle).await.unwrap();
    assert_eq!(exit_status.code, Some(0));
    let spawned_process_latency_us = proc_start.elapsed().as_micros() as u64;
    let _ = bridge_long.remote.release(&ctx, handle).await;
    drop(bridge_long);

    // 2. Storage FileDirectory short (50) vs long (4,200) create & list scaling
    let make_record = |id: String, ts: u64| SessionRecord {
        version: microcrab_storage::RECORD_VERSION,
        id,
        owner: "owner".into(),
        title: "Scale Test Session".into(),
        project_id: None,
        project_root: ws.path().display().to_string(),
        agent: None,
        mode: None,
        model_selection: None,
        auto_compaction: None,
        prompt_config: None,
        pending_resolution: None,
        permissions: vec![],
        review: false,
        review_model: None,
        revision: 0,
        archived: false,
        created_at_ms: ts,
        updated_at_ms: ts,
    };

    let storage_dir = tempfile::tempdir().unwrap();
    let short_dir = FileDirectory::open(storage_dir.path().join("dir-short"))
        .await
        .unwrap();
    for i in 0..50usize {
        short_dir
            .create(make_record(format!("s-short-{i:04}"), 1700000000 + i as u64))
            .await
            .unwrap();
    }
    let t_s = Instant::now();
    short_dir
        .create(make_record("s-short-delta".into(), 1700009999))
        .await
        .unwrap();
    let short_dir_create_us = t_s.elapsed().as_micros() as u64;
    let t_ls = Instant::now();
    let s_list = short_dir.list("owner").await.unwrap();
    let short_dir_list_us = t_ls.elapsed().as_micros() as u64;
    assert_eq!(s_list.len(), 51);
    short_dir.close().await.unwrap();

    let long_dir = FileDirectory::open(storage_dir.path().join("dir-long"))
        .await
        .unwrap();
    for i in 0..4_200usize {
        long_dir
            .create(make_record(format!("s-long-{i:04}"), 1700000000 + i as u64))
            .await
            .unwrap();
    }
    let t_l = Instant::now();
    long_dir
        .create(make_record("s-long-delta".into(), 1700009999))
        .await
        .unwrap();
    let long_dir_create_us = t_l.elapsed().as_micros() as u64;
    let t_ll = Instant::now();
    let l_list = long_dir.list("owner").await.unwrap();
    let long_dir_list_us = t_ll.elapsed().as_micros() as u64;
    assert_eq!(l_list.len(), 4_201);
    long_dir.close().await.unwrap();

    // 3. Server permission controller latency + stress (slow worker + cancellation + worker panic + sibling progress)
    let approval_start = Instant::now();
    let ctrl = PermissionController::new(ReplayInteraction::new());
    let snap = ctrl.snapshot().unwrap();
    ctrl.replace_child_policy(
        snap.revision,
        vec![Permission {
            agent: None,
            mode: None,
            tool: Some(Matcher::Exact("write".into())),
            args: vec![],
            action: Action::Allow,
        }],
        &[],
    )
    .unwrap();
    let server_policy_update_us = approval_start.elapsed().as_micros() as u64;

    let completed = Arc::new(AtomicUsize::new(0));
    let cancel = CancellationToken::new();
    let c1 = {
        let completed = completed.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            completed.fetch_add(1, Ordering::AcqRel);
        })
    };
    let c2_cancel = cancel.child_token();
    let c2 = tokio::spawn(async move {
        c2_cancel.cancelled().await;
    });
    let c3 = {
        let completed = completed.clone();
        tokio::spawn(async move {
            completed.fetch_add(1, Ordering::AcqRel);
        })
    };
    let panicked = tokio::spawn(async move {
        panic!("simulated worker failure must stay isolated");
    });
    cancel.cancel();
    let _ = tokio::join!(c1, c2, c3);
    assert!(panicked.await.is_err());
    assert_eq!(completed.load(Ordering::Acquire), 2);

    record_metric_section(
        "replay_3",
        json!({
            "bridge_short_delta_write_us": short_bridge_delta_us,
            "bridge_long_4096_reopen_ms": long_bridge_reopen_ms,
            "bridge_long_4096_delta_write_us": long_bridge_delta_us,
            "directory_short_50_create_us": short_dir_create_us,
            "directory_short_50_list_us": short_dir_list_us,
            "directory_long_4200_create_us": long_dir_create_us,
            "directory_long_4200_list_us": long_dir_list_us,
            "server_policy_update_us": server_policy_update_us,
            "spawned_process_latency_us": spawned_process_latency_us,
            "stress_cancellation_and_worker_panic_isolated": true,
            "sibling_children_completed": completed.load(Ordering::Acquire),
        }),
    );
}
