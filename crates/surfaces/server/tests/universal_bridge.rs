//! End-to-end Gate 1 acceptance test: real `universal.wasm` driving `HostProxy`
//! over a live `microcrab-host` WebSocket connection.

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use microcrab_auditor::{Auditor, VariableView};
use microcrab_host_protocol::{BindingScope, HostFrame, decode_frame, encode_frame};
use microcrab_host_proxy::HostProxy;
use microcrab_protocol::{Response, ToolCall};
use microcrab_session::{
    Client, Limits, Session,
    context::{Content, ContentItem},
    policy::{Action, Matcher, Permission, PermissionConfig},
    runtime::{
        BuiltinTool, Runtime, ToolRegistration,
        execution::{ExecutionId, ExecutionStatus, OutputPage},
        tool::AllowTools,
        wasm::{WasmAgent, WasmLimits},
    },
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::{sync::mpsc, task::JoinHandle};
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

struct LiveBridge {
    _dir: TempDir,
    _child: ChildGuard,
    tasks: Vec<JoinHandle<()>>,
    remote: Arc<HostProxy>,
}

impl Drop for LiveBridge {
    fn drop(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

impl LiveBridge {
    fn root(&self) -> &Path {
        self._dir.path()
    }
}

fn bridge_bin() -> PathBuf {
    std::env::var_os("MICROCRAB_LOCAL_BRIDGE_BIN")
        .map(PathBuf::from)
        .expect("set MICROCRAB_LOCAL_BRIDGE_BIN to built microcrab-host binary")
}

fn universal_wasm_bytes() -> Vec<u8> {
    let path = std::env::var_os("MICROCRAB_UNIVERSAL_WASM")
        .expect("set MICROCRAB_UNIVERSAL_WASM to built universal.wasm component");
    std::fs::read(path).expect("read universal.wasm bytes")
}

async fn spawn_live_bridge(extra_args: &[&str]) -> LiveBridge {
    let dir = tempfile::tempdir().unwrap();
    let origin = "http://127.0.0.1:8788";
    let mut cmd = Command::new(bridge_bin());
    cmd.arg("--root")
        .arg(dir.path())
        .arg("--allowed-origin")
        .arg(origin)
        .arg("--listen")
        .arg("127.0.0.1:0")
        .arg("--grpc-listen")
        .arg("127.0.0.1:0")
        .arg("--no-token")
        .arg("--ready-file")
        .arg(".microcrab/ready.json")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for arg in extra_args {
        cmd.arg(arg);
    }
    let child = ChildGuard(Some(cmd.spawn().expect("spawn microcrab-host")));
    let ready_path = dir.path().join(".microcrab/ready.json");
    let ready: Value = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(bytes) = std::fs::read(&ready_path)
                && let Ok(parsed) = serde_json::from_slice::<Value>(&bytes)
                && parsed.get("url").and_then(Value::as_str).is_some()
            {
                return parsed;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("timed out waiting for bridge ready.json");
    let url = ready["url"].as_str().unwrap().to_owned();

    let mut req = url.into_client_request().unwrap();
    req.headers_mut().insert("Origin", origin.parse().unwrap());
    let (mut ws, _) = connect_async(req)
        .await
        .expect("connect WebSocket to local-bridge");

    let scope = BindingScope::project(
        "bridge-backend".into(),
        "universal-bridge-test".into(),
        "universal-bridge-project".into(),
    );
    let pair_bytes = encode_frame(&HostFrame::Pair {
        token: String::new(),
        scope: scope.clone(),
        directory: None,
        expected_host_id: None,
        expected_workspace_id: None,
        expected_descriptor_digest: None,
        expected_workspace_root: None,
    })
    .unwrap();
    ws.send(Message::Binary(pair_bytes.into())).await.unwrap();

    let hello_msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .expect("timed out waiting for Hello")
        .expect("ws closed before Hello")
        .expect("ws error reading Hello");
    let hello_bytes = match hello_msg {
        Message::Binary(bytes) => bytes,
        other => panic!("unexpected non-binary Hello frame: {other:?}"),
    };
    let (descriptor, lease_generation) = match decode_frame(&hello_bytes).unwrap() {
        HostFrame::Hello {
            descriptor,
            lease_generation,
            ..
        } => (descriptor, lease_generation),
        other => panic!("expected Hello frame, got {other:?}"),
    };

    let remote = HostProxy::new(descriptor).unwrap();
    remote.set_scope(scope).unwrap();
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<HostFrame>(64);
    remote
        .attach_with_lease(outbound_tx, 1, lease_generation)
        .unwrap();

    let (mut ws_sink, mut ws_stream) = ws.split();
    let out_task = tokio::spawn(async move {
        while let Some(frame) = outbound_rx.recv().await {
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
        while let Some(Ok(msg)) = ws_stream.next().await {
            if let Message::Binary(bytes) = msg
                && let Ok(frame) = decode_frame(&bytes)
                && in_remote.receive(1, frame).is_err()
            {
                break;
            }
        }
    });

    remote.reconcile_for_generation(1).await.unwrap();

    LiveBridge {
        _dir: dir,
        _child: child,
        tasks: vec![out_task, in_task],
        remote,
    }
}

struct QueueModel(Mutex<VecDeque<ToolCall>>);

#[async_trait]
impl Client for QueueModel {
    async fn complete(
        &self,
        _: &Content,
        _: &dyn Auditor,
        _: &dyn VariableView,
        _: CancellationToken,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        Ok(Response {
            provider_metadata: None,
            content: "done".into(),
            tool_calls: self.0.lock().unwrap().pop_front().into_iter().collect(),
            usage: Default::default(),
        })
    }
}

fn channel(page: &OutputPage, name: &str) -> String {
    page.chunks
        .iter()
        .filter(|chunk| chunk.channel.as_deref() == Some(name))
        .map(|chunk| chunk.content.as_str())
        .collect()
}

fn large_output_command() -> &'static str {
    if cfg!(windows) {
        "$text = ([string][char]1 + [string][char]0x4e2d + \"`n\") * 6000; [Console]::Out.Write($text); [Console]::Error.Write('tail'); exit 7"
    } else {
        "i=0; while [ \"$i\" -lt 6000 ]; do printf '\\001\\344\\270\\255\\n'; i=$((i+1)); done; printf 'tail' >&2; exit 7"
    }
}

#[tokio::test]
#[ignore = "set MICROCRAB_UNIVERSAL_WASM and MICROCRAB_LOCAL_BRIDGE_BIN"]
async fn universal_wasm_executes_real_pwsh_through_live_local_bridge() {
    let bridge = spawn_live_bridge(&[]).await;
    let bytes = universal_wasm_bytes();
    let agent = WasmAgent::load(&bytes, WasmLimits::default(), bridge.remote.clone()).unwrap();
    let shell = if cfg!(windows) { "pwsh" } else { "bash" };
    assert_eq!(agent.agents()[0].tools.len(), 1);
    assert_eq!(agent.agents()[0].tools[0].name, shell);
    assert!(agent.agents()[0].tools[0].parameters["properties"]["capture"].is_object());

    let mut registrations: Vec<_> = agent
        .tools()
        .into_iter()
        .map(ToolRegistration::Wasm)
        .collect();
    registrations.push(ToolRegistration::Builtin(BuiltinTool::Job));
    let runtime = Runtime::new(registrations, Arc::new(AllowTools::new([shell, "job"])))
        .unwrap()
        .with_agent_binding(agent.lifecycle())
        .unwrap();
    let queue = Arc::new(QueueModel(Mutex::new(VecDeque::new())));
    let maximum = 1024;
    let session = Session::builder_arc(queue.clone(), runtime)
        .session_id("universal-live-bridge")
        .host(bridge.remote.clone())
        .agent(agent.agents()[0].clone())
        .permissions(PermissionConfig {
            overrides: vec![
                Permission {
                    agent: None,
                    mode: None,
                    tool: Some(Matcher::Exact(shell.into())),
                    args: vec![],
                    action: Action::Allow,
                },
                Permission {
                    agent: None,
                    mode: None,
                    tool: Some(Matcher::Exact("job".into())),
                    args: vec![],
                    action: Action::Allow,
                },
            ],
            ..PermissionConfig::default()
        })
        .limits(Limits {
            max_tool_output_bytes: maximum,
            output_buffer_bytes: 65536,
            ..Limits::default()
        })
        .build()
        .unwrap();
    session.select_mode("execute").await.unwrap();

    let run_call = |call: ToolCall, prompt: &'static str| {
        let queue = queue.clone();
        let session = &session;
        let cid = call.id.clone();
        async move {
            queue.0.lock().unwrap().push_back(call);
            tokio::time::timeout(Duration::from_secs(20), session.submit(prompt))
                .await
                .expect("bridge tool call must settle")
                .unwrap();
            session
                .messages()
                .into_iter()
                .rev()
                .find_map(|item| match item {
                    ContentItem::Tool {
                        call_id, content, ..
                    } if call_id == cid => Some(content),
                    _ => None,
                })
                .expect("missing tool result")
        }
    };

    // a) Short inline JSON command (<= 64 bytes)
    let short_cmd = if cfg!(windows) {
        "[Console]::Out.Write('bridge_short'); [Console]::Error.Write('e')"
    } else {
        "printf 'bridge_short'; printf 'e' >&2"
    };
    let short_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-short".into(),
            name: shell.into(),
            arguments: json!({"command": short_cmd, "yield_ms": 5000}),
        },
        "short bridge",
    )
    .await;
    let short_json: Value = serde_json::from_str(&short_out).unwrap();
    assert_eq!(
        short_json["stdout"], "bridge_short",
        "short_json={short_json}"
    );
    assert_eq!(short_json["stderr"], "e", "short_json={short_json}");
    assert_eq!(short_json["exit_code"], 0, "short_json={short_json}");
    assert!(short_json.get("execution_id").is_none());

    // Checkpoint for conversation Undo/Redo verification.
    let snap_after_short = session.checkpoint_navigation().await.unwrap();

    // b) Large multibyte UTF-8 terminal output + non-zero exit
    let large_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-large".into(),
            name: shell.into(),
            arguments: json!({"command": large_output_command(), "yield_ms": 60000}),
        },
        "large bridge",
    )
    .await;
    assert!(large_out.len() <= maximum);
    let large_receipt: Value = serde_json::from_str(&large_out).unwrap();
    assert_eq!(large_receipt["status"], "failed");
    let large_id = ExecutionId(large_receipt["execution_id"].as_u64().unwrap());
    let full_page = session
        .read_execution_output(large_id, 0, 256 * 1024)
        .unwrap();
    assert_eq!(channel(&full_page, "stdout"), "\u{1}中\n".repeat(6000));
    assert_eq!(channel(&full_page, "stderr"), "tail");
    session
        .executions()
        .release(large_id, CancellationToken::new())
        .await
        .unwrap();

    // c) Private binary capture
    let private_cmd = if cfg!(windows) {
        "[Console]::OpenStandardOutput().Write([byte[]](255,0,254,128),0,4); [Console]::Error.Write('PRIVATE_BRIDGE_STDERR')"
    } else {
        "printf '\\377\\000\\376\\200'; printf 'PRIVATE_BRIDGE_STDERR' >&2"
    };
    let priv_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-private".into(),
            name: shell.into(),
            arguments: json!({
                "command": private_cmd,
                "capture": "private",
                "media_type": "application/octet-stream"
            }),
        },
        "private bridge",
    )
    .await;
    assert!(!priv_out.contains("PRIVATE_BRIDGE_STDERR"));
    let priv_receipt: Value = serde_json::from_str(&priv_out).unwrap();
    let priv_id = ExecutionId(priv_receipt["execution_id"].as_u64().unwrap());
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let row = session.executions().get(priv_id).unwrap();
            if !row.status.is_pending() {
                assert_eq!(row.status, ExecutionStatus::Succeeded);
                let meta = row.output.unwrap().private_stdout.unwrap();
                assert_eq!(meta.media_type, "application/octet-stream");
                assert_eq!(meta.end_cursor, 4);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    session
        .executions()
        .release(priv_id, CancellationToken::new())
        .await
        .unwrap();

    // d) Interactive ProcessJob + job status/write/wait/read/release
    let interactive_cmd = if cfg!(windows) {
        "$line = [Console]::ReadLine(); [Console]::Out.Write(\"BRIDGE:$line\")"
    } else {
        "IFS= read -r line; printf 'BRIDGE:%s' \"$line\""
    };
    let int_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-interactive".into(),
            name: shell.into(),
            arguments: json!({"command": interactive_cmd, "yield_ms": 25}),
        },
        "interactive bridge",
    )
    .await;
    let int_receipt: Value = serde_json::from_str(&int_out).unwrap();
    assert_eq!(int_receipt["status"], "running");
    let job_handle = int_receipt["id"].as_str().unwrap().to_owned();

    let status_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-job-status".into(),
            name: "job".into(),
            arguments: json!({"id": job_handle, "action": "status"}),
        },
        "job status",
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&status_out).unwrap()["status"],
        "running"
    );

    let _ = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-job-write".into(),
            name: "job".into(),
            arguments: json!({
                "id": job_handle,
                "action": "write",
                "args": {"data": "stdin_ok\n", "eof": true}
            }),
        },
        "job write",
    )
    .await;
    let wait_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-job-wait".into(),
            name: "job".into(),
            arguments: json!({"id": job_handle, "action": "wait"}),
        },
        "job wait",
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&wait_out).unwrap()["execution"]["status"],
        "succeeded"
    );
    let read_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-job-read".into(),
            name: "job".into(),
            arguments: json!({"id": job_handle, "action": "read"}),
        },
        "job read",
    )
    .await;
    let read_page: OutputPage = serde_json::from_str(&read_out).unwrap();
    assert_eq!(channel(&read_page, "stdout"), "BRIDGE:stdin_ok");
    let rel_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-job-release".into(),
            name: "job".into(),
            arguments: json!({"id": job_handle, "action": "release"}),
        },
        "job release",
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&rel_out).unwrap()["output_availability"],
        "released"
    );

    // e) Mid-job cancellation followed by another same-epoch short command
    let sleep_cmd = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let sleep_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-cancel-start".into(),
            name: shell.into(),
            arguments: json!({"command": sleep_cmd, "yield_ms": 25}),
        },
        "cancel start",
    )
    .await;
    let sleep_receipt: Value = serde_json::from_str(&sleep_out).unwrap();
    let sleep_handle = sleep_receipt["id"].as_str().unwrap().to_owned();
    let sleep_id = ExecutionId(sleep_receipt["execution_id"].as_u64().unwrap());
    let _ = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-cancel-job".into(),
            name: "job".into(),
            arguments: json!({"id": sleep_handle, "action": "cancel"}),
        },
        "cancel job",
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if !session
                .executions()
                .get(sleep_id)
                .unwrap()
                .status
                .is_pending()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let _ = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-cancel-release".into(),
            name: "job".into(),
            arguments: json!({"id": sleep_handle, "action": "release"}),
        },
        "cancel release",
    )
    .await;

    let reuse_cmd = if cfg!(windows) {
        "[Console]::Out.Write('bridge_reused')"
    } else {
        "printf 'bridge_reused'"
    };
    let reuse_out = run_call(
        ToolCall {
            provider_metadata: None,
            id: "bridge-reused".into(),
            name: shell.into(),
            arguments: json!({"command": reuse_cmd, "yield_ms": 5000}),
        },
        "reused instance",
    )
    .await;
    let reuse_json: Value = serde_json::from_str(&reuse_out).unwrap();
    assert_eq!(reuse_json["stdout"], "bridge_reused");

    // Conversation Undo/Redo still works seamlessly over HostProxy
    let snap_after_reuse = session.checkpoint_navigation().await.unwrap();
    let full_count = session.messages().len();
    session.recover(snap_after_short).await.unwrap();
    assert!(session.messages().len() < full_count);
    session.recover(snap_after_reuse).await.unwrap();
    assert_eq!(session.messages().len(), full_count);

    let _ = bridge.root();
    session.close().await.unwrap();
    assert!(!session.executions().has_pending());
}

#[tokio::test]
#[ignore = "set MICROCRAB_UNIVERSAL_WASM and MICROCRAB_LOCAL_BRIDGE_BIN"]
async fn universal_wasm_degrades_cleanly_when_bridge_sets_no_process() {
    let bridge = spawn_live_bridge(&["--no-process"]).await;
    let bytes = universal_wasm_bytes();
    let agent = WasmAgent::load(&bytes, WasmLimits::default(), bridge.remote.clone()).unwrap();
    assert!(agent.agents()[0].tools.is_empty());
    assert!(agent.tools().is_empty());
}
