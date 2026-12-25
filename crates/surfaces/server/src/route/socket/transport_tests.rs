//! Real upgrade/sink tests: decoder-only checks cannot prove reply-before-close.
use crate::Application;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpStream, task::JoinHandle};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Fixture {
    state: Arc<Application>,
    base: String,
    token: String,
    server: JoinHandle<()>,
    _root: tempfile::TempDir,
}
impl Fixture {
    async fn new() -> Self {
        Self::with_endpoint("http://127.0.0.1:1/v1/chat/completions").await
    }
    async fn with_endpoint(endpoint: &str) -> Self {
        Self::with_mode(endpoint, true).await
    }
    async fn standalone() -> Self {
        Self::with_mode("http://127.0.0.1:1/v1/chat/completions", false).await
    }
    async fn with_mode(endpoint: &str, embedded: bool) -> Self {
        Self::with_frame_cap(endpoint, embedded, None).await
    }
    async fn with_frame_cap(endpoint: &str, embedded: bool, cap: Option<usize>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut value: Value =
            serde_json::from_str(include_str!("../../../config.example.json")).unwrap();
        value["agent"] = Value::Null;
        value["auto_rename"] = json!(false);
        value["provider"]["endpoint"] = json!(endpoint);
        value["storage"] = json!("file");
        value["auth"]["dev_oidc"] = json!(false);
        value["auth"]["discovery"] = json!(false);
        value["auth"]["issuer"] = json!("http://127.0.0.1:19091");
        value["auth"]["authorization_endpoint"] = json!("http://127.0.0.1:19091/authorize");
        value["auth"]["token_endpoint"] = json!("http://127.0.0.1:19091/token");
        value["auth"]["jwks_uri"] = json!("http://127.0.0.1:19091/jwks");
        value["auth"]["jwt_secret"] = json!("test-only-secret-at-least-thirty-two-characters");
        if let Some(cap) = cap {
            value["max_frame_bytes"] = json!(cap);
        }
        let mut config: crate::config::Config = serde_json::from_value(value).unwrap();
        config.resolve(root.path()).unwrap();
        let (router, state) = if embedded {
            let host = crate::host::startup_local_host(&config).unwrap();
            crate::application_with_host(config, host).await.unwrap()
        } else {
            crate::application(config).await.unwrap()
        };
        let token = state.auth.login_for_test("owner");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            "cookie",
            format!("microcrab_session={token}").parse().unwrap(),
        );
        let owner = state.auth.authenticate(&headers).unwrap().owner;
        state
            .manager
            .projects
            .create(
                &owner,
                serde_json::from_value(json!({
                    "id":"workspace", "name":"Workspace", "root":".", "owners":[owner.clone()]
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            state,
            base,
            token,
            server,
            _root: root,
        }
    }
    async fn create_session(&self) -> String {
        self.create_session_with_tools(json!([])).await
    }
    async fn create_session_with_tools(&self, tools: Value) -> String {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/sessions", self.base))
            .header("cookie", format!("microcrab_session={}", self.token))
            .header("origin", "http://127.0.0.1:4096")
            .json(
                &json!({"project_id":"workspace", "operation_id":uuid::Uuid::new_v4().to_string(), "client_tools": tools}),
            )
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        response.json::<Value>().await.unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    async fn socket(&self, path: &str, token: &str) -> Socket {
        let mut url =
            url::Url::parse(&format!("{}{path}", self.base.replacen("http:", "ws:", 1))).unwrap();
        if url.path().starts_with("/api/v1/sessions/") {
            url.query_pairs_mut().append_pair("protocol", "2");
        }
        let mut request = url.as_str().into_client_request().unwrap();
        request.headers_mut().insert(
            "cookie",
            format!("microcrab_session={token}").parse().unwrap(),
        );
        request
            .headers_mut()
            .insert("origin", "http://127.0.0.1:4096".parse().unwrap());
        tokio_tungstenite::connect_async(request).await.unwrap().0
    }
    async fn close(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.state.manager.close())
            .await
            .unwrap()
            .unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
async fn frame(socket: &mut Socket) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(4), socket.next())
        .await
        .expect("server frame deadline")
        .expect("socket closed before reply")
        .unwrap();
    let Message::Text(text) = message else {
        panic!("expected JSON before close, got {message:?}")
    };
    serde_json::from_str(&text).unwrap()
}
async fn result(socket: &mut Socket) -> Value {
    // Initial catch-up may be queued immediately after the subscription barrier.
    loop {
        let frame = frame(socket).await;
        if frame["type"] == "result" {
            return frame;
        }
        assert_eq!(frame["type"], "event");
    }
}
async fn closed(socket: &mut Socket) {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(Message::Text(text))) => {
                    let pending: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(
                        pending["type"], "event",
                        "unexpected extra reply before close: {pending}"
                    );
                }
                other => panic!("unexpected frame before close: {other:?}"),
            }
        }
    })
    .await
    .expect("close deadline");
}
async fn close_client(socket: &mut Socket) {
    socket.close(None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    let pending: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(pending["type"], "event");
                }
                Some(Ok(Message::Close(_))) | None => break,
                other => panic!("unexpected close response: {other:?}"),
            }
        }
    })
    .await
    .expect("client close handshake deadline");
}
fn command(request: &str, method: &str) -> Value {
    json!({"v":1,"type":"command","request_id":request,"method":method,"params":{}})
}
async fn rpc(socket: &mut Socket, method: &str, params: Value) -> Value {
    let request = uuid::Uuid::new_v4().to_string();
    let mut body = command(&request, method);
    body["params"] = params;
    socket
        .send(Message::Text(body.to_string().into()))
        .await
        .unwrap();
    let reply = result(socket).await;
    assert_eq!(reply["request_id"], request);
    assert_eq!(reply["ok"], true, "{reply}");
    reply["data"].clone()
}
async fn bind(socket: &mut Socket, digest: &Value) -> Value {
    rpc(
        socket,
        "client_tools.bind",
        json!({
            "client_id":"same-browser-client", "catalog_digest":digest
        }),
    )
    .await
}
async fn acquire_executor(socket: &mut Socket, digest: &Value) -> Value {
    // Closing is asynchronous. Each correlated bind cooperatively waits for the
    // actual teardown to release the lease, without an arbitrary sleep.
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let binding = bind(socket, digest).await;
            if binding["role"] == "executor" {
                return binding;
            }
            assert_eq!(binding["role"], "observer");
        }
    })
    .await
    .expect("closed executor must release its socket lease")
}
fn track_event(frame: &Value, barrier: &Value, sequence: &mut u64) {
    assert_eq!(frame["type"], "event");
    assert_eq!(frame["session_id"], barrier["session_id"]);
    assert_eq!(frame["subscription_id"], barrier["subscription_id"]);
    assert_eq!(frame["generation"], barrier["generation"]);
    *sequence += 1;
    assert_eq!(frame["sequence"], *sequence, "{frame}");
}

async fn framed_message(socket: &mut Socket, cap: usize) -> (Value, usize) {
    let mut decoder = super::fragment::FragmentDecoder::default();
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut frames = 0;
        loop {
            let Message::Text(text) = socket.next().await.unwrap().unwrap() else {
                panic!("expected application text frame");
            };
            assert!(text.len() <= cap);
            frames += 1;
            if let Some(value) = decoder.push(&text, cap).unwrap() {
                return (value, frames);
            }
        }
    })
    .await
    .expect("application frame deadline")
}

#[tokio::test]
async fn global_and_selected_sockets_round_trip_fragments_at_the_advertised_cap() {
    let cap = crate::config::MIN_FRAME_BYTES;
    let fixture =
        Fixture::with_frame_cap("http://127.0.0.1:1/v1/chat/completions", true, Some(cap)).await;
    let capabilities: Value = reqwest::Client::new()
        .get(format!("{}/api/v1/capabilities", fixture.base))
        .header("cookie", format!("microcrab_session={}", fixture.token))
        .header("origin", "http://127.0.0.1:4096")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(capabilities["limits"]["max_frame_bytes"], cap);
    let session = fixture.create_session().await;
    for (path, method, selected) in [
        ("/api/v1/ws".to_owned(), "sessions.watch", false),
        (
            format!("/api/v1/sessions/{session}/ws"),
            "session.blocks",
            true,
        ),
    ] {
        let mut socket = fixture.socket(&path, &fixture.token).await;
        if selected {
            let (bootstrap, _) = framed_message(&mut socket, cap).await;
            assert_eq!(bootstrap["type"], "subscribed");
            assert_eq!(bootstrap["sequence"], 0);
        }

        // The logical envelope is rejected by command validation, which echoes
        // its request ID verbatim. This crosses the configured cap both ways.
        let request_id = "🦀\\\"界".repeat(1024);
        let large = command(&request_id, method).to_string();
        let mut outgoing = 0;
        for text in super::fragment::FrameEncoder::new(large, cap).unwrap() {
            assert!(text.len() <= cap);
            outgoing += 1;
            socket.send(Message::Text(text.into())).await.unwrap();
        }
        assert!(outgoing > 1);
        loop {
            let (reply, frames) = framed_message(&mut socket, cap).await;
            if reply["type"] == "result" {
                assert!(frames > 1);
                assert_eq!(reply["request_id"], request_id);
                assert_eq!(reply["error"]["code"], "invalid_command");
                break;
            }
            assert_eq!(reply["type"], "event");
        }

        socket
            .send(Message::Text(command("next", method).to_string().into()))
            .await
            .unwrap();
        loop {
            let (reply, _) = framed_message(&mut socket, cap).await;
            if reply["type"] == "result" {
                assert_eq!(reply["request_id"], "next");
                assert_eq!(reply["ok"], true, "{reply}");
                break;
            }
            assert_eq!(reply["type"], "event");
        }
        drop(socket);
    }
    fixture.close().await;
}

#[tokio::test]
async fn negotiated_bootstrap_finishes_the_authorized_window_before_command_delivery() {
    let cap = crate::config::MIN_FRAME_BYTES;
    let fixture =
        Fixture::with_frame_cap("http://127.0.0.1:1/v1/chat/completions", true, Some(cap)).await;
    let session = fixture.create_session().await;
    let path = format!("/api/v1/sessions/{session}/ws?bootstrap_batches=true");
    let mut socket = fixture.socket(&path, &fixture.token).await;
    let (start, size) = framed_message(&mut socket, cap).await;
    assert_eq!(size, 1);
    assert_eq!(start["type"], "subscription_bootstrap");
    assert_eq!(start["stage"], "start");
    assert_eq!(start["session_id"], session);
    assert_eq!(start["sequence"], 0);
    assert_eq!(start["next_batch"], 0);
    assert!(start.get("meta").is_none());
    assert!(start.get("pending").is_none());
    let mut index = 0;
    let mut witness = None;
    let mut saw_history = false;
    loop {
        let (batch, _) = framed_message(&mut socket, cap).await;
        assert_eq!(batch["type"], "subscription_bootstrap");
        assert_eq!(batch["barrier"], start["barrier"]);
        assert_eq!(batch["subscription_id"], start["subscription_id"]);
        assert_eq!(batch["generation"], start["generation"]);
        assert_eq!(batch["sequence"], index + 1);
        if batch["stage"] == "ready" {
            assert_eq!(batch["next_batch"], index);
            break;
        }
        assert_eq!(batch["stage"], "batch");
        assert_eq!(batch["index"], index);
        saw_history |= batch["piece"]["path"] == json!(["messages"]);
        witness.get_or_insert_with(|| batch["cursor"].as_str().unwrap().to_owned());
        index += 1;
    }
    assert!(saw_history);
    let request_id = "read-after-bootstrap";
    socket
        .send(Message::Text(
            command(request_id, "session.blocks").to_string().into(),
        ))
        .await
        .unwrap();
    loop {
        let (frame, _) = framed_message(&mut socket, cap).await;
        if frame["type"] == "result" {
            assert_eq!(frame["request_id"], request_id);
            assert_eq!(frame["ok"], true);
            assert!(frame["sequence"].as_u64().unwrap() > index + 1);
            break;
        }
        assert_eq!(frame["type"], "event");
    }
    let intruder = fixture.state.auth.login_for_test("unrelated-owner");
    let mut foreign = fixture
        .socket(
            &format!("{path}&bootstrap_cursor={}", witness.unwrap()),
            &intruder,
        )
        .await;
    let (refusal, _) = framed_message(&mut foreign, cap).await;
    assert_eq!(refusal["type"], "error");
    assert!(refusal.get("barrier").is_none());
    drop(socket);
    fixture.close().await;
}

#[tokio::test]
async fn preview_pressure_during_bootstrap_preserves_ready_and_reliable_delivery() {
    use super::{
        ServerFrame, SessionQuery,
        bootstrap::{self, Stage},
        display::{self, Forward, PreviewCredit},
        writer::Delivery,
    };
    use crate::manager::{Hub, SessionRuntimeEvent};
    use microcrab_generate_transport::{ModelObservation, ObservationState};
    use microcrab_storage::display::ArchiveRecord;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    let fixture = Fixture::new().await;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "cookie",
        format!("microcrab_session={}", fixture.token)
            .parse()
            .unwrap(),
    );
    let principal = fixture.state.auth.authenticate(&headers).unwrap();
    tokio::time::pause();
    let hub = Hub::new();
    hub.replace(json!({"session": {"id": "sess-1"}, "messages": []}));
    let subscription = hub.subscribe();
    let (sender, mut outgoing) = mpsc::channel(16);
    let cancellation = CancellationToken::new();
    let task_cancellation = cancellation.clone();
    let task = tokio::spawn(async move {
        bootstrap::deliver(
            &sender,
            &task_cancellation,
            &principal,
            "sess-1",
            &subscription,
            json!({"permissions": {"server_now_ms": 19}}),
            &SessionQuery::default(),
        )
        .await
        .unwrap();
        display::forward(Forward {
            subscription,
            session_id: "sess-1".into(),
            sender,
            cancellation: task_cancellation,
            evidence: Default::default(),
            credit: Arc::new(PreviewCredit::default()),
        })
        .await;
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        let Some(Delivery::Confirmed(
            ServerFrame::SubscriptionBootstrap { stage: Stage::Start { barrier, .. }, .. },
            start_written,
        )) = outgoing.recv().await else {
            panic!("expected the writer to wait at the bootstrap start frame");
        };
        let record = |sequence, state| {
            hub.recorded(ArchiveRecord {
                sequence,
                attempt_id: "attempt".into(),
                event: serde_json::to_value(ModelObservation {
                    call_id: "call".into(),
                    epoch: 1,
                    turn: Some(1),
                    round: Some(1),
                    subagent: None,
                    state,
                }).unwrap(),
            });
        };
        hub.publish(SessionRuntimeEvent::PermissionSettled(json!({"decision": "allow"})));
        for sequence in 1..=330 {
            let state = match sequence % 3 {
                0 => ObservationState::TextDelta { text: "preview".into() },
                1 => ObservationState::ReasoningDelta { text: "reasoning".into() },
                _ => ObservationState::ToolCallDelta {
                    index: 0, id: None, name: None, arguments: "{}".into(),
                },
            };
            record(sequence, state);
            if sequence == 110 {
                hub.publish(SessionRuntimeEvent::ModelObservation(json!({"phase": "display_head_selected"})));
            }
            if sequence == 220 {
                hub.replace(json!({"session": {"id": "sess-1"}, "messages": [{"id": "m1", "text": "canonical"}]}));
            }
        }
        record(331, ObservationState::Validated { text: "canonical".into() });
        record(332, ObservationState::Invalidated { reason: "cancelled".into() });
        hub.publish(SessionRuntimeEvent::Turn(json!({"status": "completed"})));
        start_written.send(()).unwrap();
        loop {
            match outgoing.recv().await {
                Some(Delivery::Confirmed(ServerFrame::SubscriptionBootstrap {
                    stage: Stage::Batch { barrier: batch_barrier, .. }, ..
                }, written)) => {
                    assert_eq!(batch_barrier, barrier);
                    written.send(()).unwrap();
                }
                Some(Delivery::Frame(ServerFrame::SubscriptionBootstrap {
                    stage: Stage::Ready { barrier: ready_barrier, permission_server_now_ms, .. }, ..
                })) => {
                    assert_eq!(ready_barrier, barrier);
                    assert_eq!(permission_server_now_ms, Some(19));
                    break;
                }
                _ => panic!("expected all bootstrap batches and ready before live events"),
            }
        }
        let mut reliable = Vec::new();
        let mut dirty = 0;
        while reliable.len() < 6 || dirty == 0 {
            let Some(Delivery::Frame(ServerFrame::Event { event, .. })) = outgoing.recv().await else {
                panic!("preview overflow must leave the Session socket open");
            };
            match &event {
                SessionRuntimeEvent::ModelObservation(value) => {
                    if let Some(phase) = value["phase"].as_str().filter(|phase| !phase.ends_with("_delta")) {
                        reliable.push(phase.to_owned());
                    }
                }
                SessionRuntimeEvent::DisplayDirty(value) => {
                    assert_eq!(value, &json!({"attempt_id": null}));
                    dirty += 1;
                }
                _ => reliable.push(event.name().into()),
            }
        }
        assert_eq!(reliable, ["permission.settled", "display_head_selected", "blocks.upsert", "validated", "invalidated", "turn"]);
        assert_eq!(dirty, 1);
        hub.publish(SessionRuntimeEvent::SessionMeta(json!({"status": "ready"})));
        assert!(matches!(outgoing.recv().await, Some(Delivery::Frame(ServerFrame::Event {
            event: SessionRuntimeEvent::SessionMeta(_), ..
        }))));
    }).await.expect("bootstrap and live forwarding must make progress under preview pressure");
    cancellation.cancel();
    task.await.unwrap();
    tokio::time::resume();
    fixture.close().await;
}

#[tokio::test]
async fn malformed_commands_deliver_one_error_before_close_on_both_sockets() {
    let fixture = Fixture::new().await;
    let session = fixture.create_session().await;
    for path in [
        "/api/v1/ws".to_owned(),
        format!("/api/v1/sessions/{session}/ws"),
    ] {
        for malformed in ["{", "null", r#"{"type":"event"}"#] {
            let mut socket = fixture.socket(&path, &fixture.token).await;
            if path != "/api/v1/ws" {
                assert_eq!(frame(&mut socket).await["type"], "subscribed");
            }
            socket.send(Message::Text(malformed.into())).await.unwrap();
            let reply = result(&mut socket).await;
            assert_eq!(reply["request_id"], "invalid");
            assert_eq!(reply["ok"], false);
            assert_eq!(reply["error"]["code"], "invalid_command");
            closed(&mut socket).await;
        }
    }
    fixture.close().await;
}

#[tokio::test]
async fn socket_scope_rejections_are_correlated_and_keep_the_connection_open() {
    let fixture = Fixture::new().await;
    let session = fixture.create_session().await;
    let other = fixture.create_session().await;
    for (path, wrong_method) in [
        ("/api/v1/ws".to_owned(), "turn.submit"),
        (
            format!("/api/v1/sessions/{session}/ws"),
            "conversation.attach",
        ),
    ] {
        let mut socket = fixture.socket(&path, &fixture.token).await;
        if path != "/api/v1/ws" {
            assert_eq!(frame(&mut socket).await["type"], "subscribed");
        }
        for (request, mut body, code) in [
            (
                "wrong-socket",
                command("wrong-socket", wrong_method),
                "unsupported_method",
            ),
            (
                "wrong-session",
                command("wrong-session", "session.interrupt"),
                "invalid_command",
            ),
            (
                "wrong-version",
                command("wrong-version", wrong_method),
                "unsupported_version",
            ),
            (
                "still-open",
                command("still-open", "probe.alive"),
                "unsupported_method",
            ),
        ] {
            if request == "wrong-session" {
                body["session_id"] = json!(other);
            } else if request == "wrong-version" {
                body["v"] = json!(9);
            }
            socket
                .send(Message::Text(body.to_string().into()))
                .await
                .unwrap();
            let reply = result(&mut socket).await;
            assert_eq!(reply["request_id"], request);
            assert_eq!(reply["ok"], false);
            assert_eq!(reply["error"]["code"], code);
        }
        socket.close(None).await.unwrap();
    }
    fixture.close().await;
}

#[tokio::test]
async fn reconnect_pulls_assembled_display_blocks_and_frames_stay_contiguous() {
    let provider_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        provider_listener.local_addr().unwrap()
    );
    let provider_paused = Arc::new(tokio::sync::Semaphore::new(0));
    let provider_resume = Arc::new(tokio::sync::Semaphore::new(0));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = axum::Router::new().route("/v1/chat/completions", axum::routing::post({
        let provider_paused = provider_paused.clone();
        let provider_resume = provider_resume.clone();
        move || {
            let call = calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let provider_paused = provider_paused.clone();
            let provider_resume = provider_resume.clone();
            async move {
                let headers = [("content-type", "text/event-stream")];
                if call > 0 {
                    let (sender, receiver) = tokio::sync::mpsc::channel(1);
                    tokio::spawn(async move {
                        for i in 0..20 {
                            let chunk = format!(
                                "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"reasoning_content\":\"frag-{i:02} \"}}}}]}}\n\n"
                            );
                            if sender.send(Ok::<_, std::convert::Infallible>(chunk)).await.is_err() { return; }
                        }
                        provider_paused.add_permits(1);
                        provider_resume.acquire().await.unwrap().forget();
                        let _ = sender.send(Ok(concat!(
                            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"resumed answer\"}}]}\n\n",
                            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        ).to_owned())).await;
                    });
                    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
                        receiver.recv().await.map(|value| (value, receiver))
                    });
                    return (headers, axum::body::Body::from_stream(stream));
                }
                (headers, axum::body::Body::from(concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"recorded thought\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"recorded answer\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\n",
            "data: [DONE]\n\n"
                )))
            }
        }
    }));
    let provider_task = tokio::spawn(async move {
        axum::serve(provider_listener, provider).await.unwrap();
    });
    let fixture = Fixture::with_endpoint(&endpoint).await;
    let session = fixture.create_session().await;
    let path = format!("/api/v1/sessions/{session}/ws");
    let mut original = fixture.socket(&path, &fixture.token).await;
    let barrier = frame(&mut original).await;
    assert_eq!(barrier["type"], "subscribed");
    let mut view = materialize(&mut original, &barrier).await;
    let mut sequence =
        barrier["sequence"].as_u64().unwrap() + barrier["initial_events"].as_u64().unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut submit = command("submit-recorded", "turn.submit");
    submit["params"] = json!({"operation_id":operation,
        "input":microcrab_session::SessionInput::text("Record one answer")});
    original
        .send(Message::Text(submit.to_string().into()))
        .await
        .unwrap();
    let (completed, high) = tokio::time::timeout(Duration::from_secs(10), async {
        let mut accepted = false;
        let mut completed = None;
        let mut archived = barrier["meta"]["display"]["high_water"]
            .as_u64()
            .unwrap_or(0);
        loop {
            let next = frame(&mut original).await;
            if next["type"] == "result" {
                sequence += 1;
                assert_eq!(next["sequence"], sequence);
                assert_eq!(next["request_id"], "submit-recorded");
                assert_eq!(next["ok"], true, "{next}");
                accepted = true;
            } else {
                track_event(&next, &barrier, &mut sequence);
                assert_ne!(next["event"], "snapshot");
                if next["event"] == "model_observation"
                    && let Some(recorded) = next["data"]["live_revision"].as_u64()
                {
                    assert!(
                        recorded > archived,
                        "real archive records must advance the subscription barrier"
                    );
                    archived = recorded;
                }
                crate::manager::publication::apply(
                    &mut view,
                    next["event"].as_str().unwrap(),
                    &next["data"],
                );
                if view["session"]["status"] == "idle"
                    && view["messages"].as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["text"] == "recorded answer"
                                && row["canonical_source_id"].is_string()
                                && row["response_completed_at_ms"].is_u64()
                        })
                    })
                {
                    completed = Some(view.clone());
                }
            }
            if accepted && let Some(snapshot) = completed.take() {
                return (snapshot, archived);
            }
        }
    })
    .await
    .expect("recorded turn completion deadline");
    assert!(
        high > 1,
        "the fixture must create a real nonempty archive: {completed}"
    );
    let lineage = completed["history_view"]["lineage"].as_str().unwrap();
    close_client(&mut original).await;

    let mut reconnect = url::Url::parse(&format!("{}{path}", fixture.base)).unwrap();
    reconnect
        .query_pairs_mut()
        .append_pair("history_lineage", lineage);
    let mut resumed = fixture
        .socket(
            &format!("{}?{}", reconnect.path(), reconnect.query().unwrap()),
            &fixture.token,
        )
        .await;
    let replacement = frame(&mut resumed).await;
    assert_eq!(replacement["type"], "subscribed");
    assert_ne!(replacement["subscription_id"], barrier["subscription_id"]);
    assert!(
        replacement["meta"]["display"]["high_water"]
            .as_u64()
            .unwrap()
            >= high
    );
    assert_eq!(replacement["resume"], json!({"mode":"fresh"}));
    let canonical = materialize(&mut resumed, &replacement).await;
    assert_eq!(canonical["messages"], completed["messages"]);
    let mut sequence =
        replacement["sequence"].as_u64().unwrap() + replacement["initial_events"].as_u64().unwrap();

    assert!(
        tokio::time::timeout(Duration::from_millis(120), resumed.next())
            .await
            .is_err()
    );
    let answer = canonical["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "recorded answer")
        .unwrap();
    let mut read = command("one-window", "display.blocks");
    read["params"] = json!({"history_lineage": lineage, "message_ids": [answer["id"]]});
    resumed
        .send(Message::Text(read.to_string().into()))
        .await
        .unwrap();
    let reply = result(&mut resumed).await;
    sequence += 1;
    assert_eq!(reply["sequence"], sequence);
    assert_eq!(reply["data"]["coverage"], "available", "{reply}");
    let blocks = reply["data"]["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["text"], "recorded thought");
    assert_eq!(blocks[0]["message_id"], answer["id"]);
    assert!(blocks[0].get("phase").is_none());

    let mut live = command("submit-paused", "turn.submit");
    let operation = uuid::Uuid::new_v4().to_string();
    live["params"] = json!({"operation_id":operation,
        "input":microcrab_session::SessionInput::text("Pause the second response")});
    resumed
        .send(Message::Text(live.to_string().into()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), provider_paused.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let expected = (0..20).map(|i| format!("frag-{i:02} ")).collect::<String>();
    let (attempt_id, delta_frames) = tokio::time::timeout(Duration::from_secs(4), async {
        let mut accumulated = String::new();
        let mut attempt_id = None;
        let mut delta_frames = 0usize;
        let mut accepted = false;
        loop {
            let next = frame(&mut resumed).await;
            sequence += 1;
            assert_eq!(next["sequence"], sequence, "{next}");
            if next["type"] == "result" {
                assert_eq!(next["request_id"], "submit-paused", "{next}");
                assert_eq!(next["ok"], true, "{next}");
                accepted = true;
            } else if next["type"] == "event"
                && next["event"] == "model_observation"
                && next["data"]["phase"] == "reasoning_delta"
            {
                delta_frames += 1;
                if let Some(id) = next["data"]["attempt_id"].as_str() {
                    attempt_id = Some(id.to_owned());
                }
                if let Some(text) = next["data"]["text"].as_str() {
                    accumulated.push_str(text);
                }
            }
            if accepted && accumulated == expected {
                return (
                    attempt_id.expect("reasoning_delta must carry attempt_id"),
                    delta_frames,
                );
            }
        }
    })
    .await
    .expect("250ms coalesced model_observation stream must deliver all twenty fragments");
    assert!(
        delta_frames < 20,
        "250ms coalescing must batch rapid delta fragments (got {delta_frames} frames)"
    );
    let previous = rpc(
        &mut resumed,
        "session.blocks",
        json!({"lineage":lineage,
        "before_message_id":answer["id"], "limit":1}),
    )
    .await;
    assert_eq!(previous["items"].as_array().unwrap().len(), 1, "{previous}");
    let digest = &replacement["meta"]["client_tools"]["catalog_digest"];
    assert!(digest.is_string(), "{canonical}");
    assert!(bind(&mut resumed, digest).await["role"].is_string());
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let repair = rpc(
                &mut resumed,
                "display.blocks",
                json!({"history_lineage":lineage,
                "active_preview":true,"attempt_id":attempt_id}),
            )
            .await;
            assert_eq!(repair["coverage"], "available", "{repair}");
            if repair["blocks"][0]["text"] == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the bounded repair must restore all twenty fragments while upstream waits");
    assert_eq!(provider_resume.available_permits(), 0);
    provider_resume.add_permits(1);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = frame(&mut resumed).await;
            if event["event"] == "blocks.upsert"
                && event["data"].to_string().contains("resumed answer")
            {
                break;
            }
        }
    })
    .await
    .expect("resumed provider must publish its canonical answer");
    close_client(&mut resumed).await;
    fixture.close().await;
    provider_task.abort();
    let _ = provider_task.await;
}

#[tokio::test]
async fn closing_executor_releases_lease_and_observer_or_stale_lease_cannot_revoke_it() {
    let fixture = Fixture::new().await;
    let session = fixture
        .create_session_with_tools(json!([{
            "name":"client_echo", "description":"Socket lease test", "parameters":{"type":"object"}
        }]))
        .await;
    let path = format!("/api/v1/sessions/{session}/ws");
    let mut executor = fixture.socket(&path, &fixture.token).await;
    let barrier = frame(&mut executor).await;
    assert_eq!(barrier["type"], "subscribed");
    let digest = &barrier["meta"]["client_tools"]["catalog_digest"];
    assert!(digest.is_string());
    let first = bind(&mut executor, digest).await;
    assert_eq!(first["role"], "executor");
    let first_lease = &first["lease_id"];
    assert!(first_lease.is_string());

    let mut observer = fixture.socket(&path, &fixture.token).await;
    assert_eq!(frame(&mut observer).await["type"], "subscribed");
    assert_eq!(bind(&mut observer, digest).await["role"], "participant");
    close_client(&mut observer).await;
    // Observer close and unrelated global-socket close leave the executor intact.
    let mut global = fixture.socket("/api/v1/ws", &fixture.token).await;
    close_client(&mut global).await;
    assert_eq!(bind(&mut executor, digest).await["lease_id"], *first_lease);

    let mut replacement = fixture.socket(&path, &fixture.token).await;
    assert_eq!(frame(&mut replacement).await["type"], "subscribed");
    assert_eq!(bind(&mut replacement, digest).await["role"], "participant");
    close_client(&mut executor).await;
    let second = acquire_executor(&mut replacement, digest).await;
    assert_ne!(second["lease_id"], *first_lease);
    assert!(second["lease_id"].is_string());

    // A command carrying the old socket's lease must not revoke the new owner.
    let stale = rpc(
        &mut replacement,
        "client_tools.unbind",
        json!({"lease_id":first_lease}),
    )
    .await;
    assert_eq!(stale["detached"], false);
    assert_eq!(
        bind(&mut replacement, digest).await["lease_id"],
        second["lease_id"]
    );

    let mut successor = fixture.socket(&path, &fixture.token).await;
    assert_eq!(frame(&mut successor).await["type"], "subscribed");
    assert_eq!(bind(&mut successor, digest).await["role"], "participant");
    close_client(&mut replacement).await;
    let third = acquire_executor(&mut successor, digest).await;
    assert_ne!(third["lease_id"], second["lease_id"]);
    close_client(&mut successor).await;
    fixture.close().await;
}

#[tokio::test]
async fn browser_sender_selects_plugin_executor_and_important_at_admission() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = release.clone();
    let provider = axum::Router::new().route("/v1/chat/completions", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
        let tx = tx.clone();
        let gate = gate.clone();
        async move {
            tx.send(body).await.unwrap();
            gate.acquire().await.unwrap().forget();
            ([("content-type", "text/event-stream")], concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"fixture answer\"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            ))
        }
    }));
    let provider_task = tokio::spawn(async move {
        axum::serve(listener, provider).await.unwrap();
    });
    let fixture = Fixture::with_endpoint(&endpoint).await;
    let session = fixture
        .create_session_with_tools(json!([{
            "name":"plugin", "description":"Executor fixture", "parameters":{"type":"object"}
        }]))
        .await;
    let path = format!("/api/v1/sessions/{session}/ws");
    let mut a = fixture.socket(&path, &fixture.token).await;
    let barrier = frame(&mut a).await;
    let digest = &barrier["meta"]["client_tools"]["catalog_digest"];
    let bind_client = |client: &str| json!({"client_id":client,"catalog_digest":digest});
    let a_seed = rpc(&mut a, "client_tools.bind", bind_client("browser-a")).await;
    assert_eq!(a_seed["role"], "executor");
    let mut b = fixture.socket(&path, &fixture.token).await;
    assert_eq!(frame(&mut b).await["type"], "subscribed");
    assert_eq!(
        rpc(&mut b, "client_tools.bind", bind_client("browser-b")).await["role"],
        "participant"
    );
    let input = |text: &str, plugin: &str, activate: bool| {
        json!({
            "operation_id":uuid::Uuid::new_v4().to_string(),"activate_if_idle":activate,
            "input":{"parts":[{"type":"text","text":text}],"variables":{"scoped_set":[{
                "name":"plugins","value":[{"id":plugin,"name":plugin,"version":"1.0.0","artifact":"0123456789abcdef","description":"fixture"}],
                "visibility":"visible","persistence":"persisted","editors":["client"]
            }]}}
        })
    };
    let read_request = |body: Value| {
        let messages = body["messages"].as_array().unwrap();
        let value = messages.iter().rev().find(|m| m["role"] == "user").unwrap()["content"].clone();
        if let Some(text) = value.as_str() {
            text.to_owned()
        } else {
            value
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<String>()
        }
    };
    let receive = |mut rx: tokio::sync::mpsc::Receiver<Value>| async move {
        let body = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .unwrap()
            .unwrap();
        (rx, body)
    };
    rpc(&mut a, "turn.queue", input("A-start", "plugin-a", true)).await;
    let (next, body) = receive(rx).await;
    rx = next;
    let rendered = read_request(body);
    assert!(
        rendered.contains("plugin-a") && rendered.contains("A-start"),
        "{rendered}"
    );
    assert_eq!(
        rpc(&mut a, "client_tools.bind", bind_client("browser-a")).await["lease_id"],
        a_seed["lease_id"]
    );
    rpc(&mut b, "turn.queue", input("B-queued", "plugin-b", false)).await;
    rpc(
        &mut b,
        "turn.steer",
        input("B-steer", "plugin-steer", false),
    )
    .await;
    assert_eq!(
        rpc(&mut b, "client_tools.bind", bind_client("browser-b")).await["role"],
        "participant"
    );
    release.add_permits(1);
    let (next, body) = receive(rx).await;
    rx = next;
    let rendered = read_request(body);
    assert!(
        rendered.contains("B-steer") && !rendered.contains("plugin-steer"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("<important>"),
        "unchanged active environment: {rendered}"
    );
    assert_eq!(
        rpc(&mut a, "client_tools.bind", bind_client("browser-a")).await["role"],
        "executor"
    );
    release.add_permits(1);
    let (next, body) = receive(rx).await;
    rx = next;
    let rendered = read_request(body);
    assert!(
        rendered.contains("plugin-b") && rendered.contains("B-queued"),
        "{rendered}"
    );
    let state = rendered.find("</state>").unwrap();
    let important = rendered.find("<important>").unwrap();
    let user = rendered.find("<user>").unwrap();
    assert!(state < important && important < user, "{rendered}");
    assert!(rendered[important..user].contains("describe"), "{rendered}");
    assert_eq!(
        rpc(&mut b, "client_tools.bind", bind_client("browser-b")).await["role"],
        "executor"
    );
    assert_eq!(
        rpc(&mut a, "client_tools.bind", bind_client("browser-a")).await["role"],
        "participant"
    );
    // The queued sender can leave before consumption. The next request must
    // use the still-live B inventory, never the now-disconnected A's payload.
    rpc(
        &mut a,
        "turn.queue",
        input("A-offline", "plugin-offline", false),
    )
    .await;
    close_client(&mut a).await;
    release.add_permits(1);
    let (_, body) = receive(rx).await;
    let rendered = read_request(body);
    assert!(
        rendered.contains("A-offline") && !rendered.contains("plugin-offline"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("<important>"),
        "unchanged active environment: {rendered}"
    );
    assert_eq!(
        rpc(&mut b, "client_tools.bind", bind_client("browser-b")).await["role"],
        "executor"
    );
    release.add_permits(1);
    close_client(&mut b).await;
    fixture.close().await;
    provider_task.abort();
}

#[tokio::test]
async fn foreign_and_missing_session_subscriptions_send_error_then_close() {
    let fixture = Fixture::new().await;
    let session = fixture.create_session().await;
    let intruder = fixture.state.auth.login_for_test("intruder");
    for (id, token) in [
        (session.as_str(), intruder.as_str()),
        ("missing-session", fixture.token.as_str()),
    ] {
        let mut socket = fixture
            .socket(&format!("/api/v1/sessions/{id}/ws"), token)
            .await;
        let refusal = frame(&mut socket).await;
        assert_eq!(refusal["type"], "error");
        assert!(refusal["error"]["code"].is_string());
        assert!(refusal["meta"].is_null());
        closed(&mut socket).await;
    }
    fixture.close().await;
}

async fn materialize(socket: &mut Socket, barrier: &Value) -> Value {
    assert!(
        barrier.get("snapshot").is_none(),
        "whole snapshot must never be pushed"
    );
    assert!(barrier["meta"].get("messages").is_none());
    assert!(barrier["pending"].get("permissions").is_some());
    assert!(barrier["pending"].get("round_limits").is_some());
    assert!(
        matches!(barrier["resume"]["mode"].as_str(), Some("fresh" | "reset")),
        "subscription resume must be an object with a supported mode: {}",
        barrier["resume"]
    );
    let mut view = barrier["meta"].clone();
    let mut sequence = barrier["sequence"].as_u64().unwrap();
    let count = barrier["initial_events"].as_u64().unwrap();
    assert!(count >= 1);
    let mut canonical_page = false;
    for _ in 0..count {
        let event = frame(socket).await;
        track_event(&event, barrier, &mut sequence);
        canonical_page |= event["event"] == "blocks.page";
        assert_ne!(event["event"], "snapshot");
        crate::manager::publication::apply(
            &mut view,
            event["event"].as_str().unwrap(),
            &event["data"],
        );
    }
    assert!(
        canonical_page,
        "every opening supplies the complete canonical page"
    );
    view
}

#[tokio::test]
async fn owner_watch_is_global_and_foreign_changes_never_enter_its_sequence() {
    let fixture = Fixture::new().await;
    let session = fixture.create_session().await;
    let mut global = fixture.socket("/api/v1/ws", &fixture.token).await;
    let watch = rpc(&mut global, "sessions.watch", json!({})).await;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "cookie",
        format!("microcrab_session={}", fixture.token)
            .parse()
            .unwrap(),
    );
    let owner = fixture.state.auth.authenticate(&headers).unwrap().owner;
    fixture.state.manager.session_cleanup_failed(
        "foreign-owner",
        "foreign-session",
        "bytes",
        json!({"message":"private foreign failure"}),
    );
    fixture.state.manager.session_cleanup_failed(
        &owner,
        &session,
        "bytes",
        json!({"message":"own failure"}),
    );
    let mut sequence = 0u64;
    let event = loop {
        let event = frame(&mut global).await;
        assert_eq!(event["type"], "event");
        assert_eq!(event["session_id"], "");
        assert_eq!(event["subscription_id"], watch["subscription_id"]);
        assert_eq!(event["generation"], watch["generation"]);
        sequence += 1;
        assert_eq!(event["sequence"], sequence);
        assert_ne!(event["data"]["session_id"], "foreign-session");
        if event["event"] == "session.cleanup_failed" {
            break event;
        }
        assert_eq!(event["event"], "sessions.changed");
    };
    assert_eq!(event["data"]["session_id"], session);
    assert_eq!(event["data"]["cause"]["message"], "own failure");
    let mut selected = fixture
        .socket(&format!("/api/v1/sessions/{session}/ws"), &fixture.token)
        .await;
    let barrier = frame(&mut selected).await;
    materialize(&mut selected, &barrier).await;
    selected
        .send(Message::Text(
            command("watch-on-session", "sessions.watch")
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        result(&mut selected).await["error"]["code"],
        "unsupported_method"
    );
    let page = rpc(&mut selected, "session.blocks", json!({})).await;
    assert!(page["items"].is_array());
    close_client(&mut selected).await;
    close_client(&mut global).await;
    fixture.close().await;
}

#[tokio::test]
async fn project_host_watch_is_owner_scoped_and_revocation_keeps_global_socket_open() {
    let fixture = Fixture::new().await;
    let mut socket = fixture.socket("/api/v1/ws", &fixture.token).await;
    let id = uuid::Uuid::new_v4().to_string();
    let params = json!({"project_id":"workspace","subscription_id":id});
    let baseline = rpc(&mut socket, "project.host_watch", params.clone()).await;
    assert_eq!(baseline["sequence"], 0);
    assert_eq!(baseline["subscription_id"], id);
    assert_eq!(baseline["summary"]["carrier_mode"], "embedded");
    assert_eq!(baseline["summary"]["diagnostics"], json!([]));

    let other = fixture.state.auth.login_for_test("other-owner");
    let mut foreign = fixture.socket("/api/v1/ws", &other).await;
    let mut watch = command("other-watch", "project.host_watch");
    watch["params"] = params;
    foreign
        .send(Message::Text(watch.to_string().into()))
        .await
        .unwrap();
    let denied = result(&mut foreign).await;
    assert_eq!(denied["ok"], false);
    assert!(denied.get("data").is_none());

    let deleted = reqwest::Client::new()
        .delete(format!("{}/api/v1/projects/workspace", fixture.base))
        .header("cookie", format!("microcrab_session={}", fixture.token))
        .header("origin", "http://127.0.0.1:4096")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    let status = deleted.status();
    assert!(
        status.is_success(),
        "{status}: {}",
        deleted.text().await.unwrap()
    );
    let event = frame(&mut socket).await;
    assert_eq!(event["type"], "project_host_event");
    assert_eq!(event["subscription_id"], id);
    assert_eq!(event["sequence"], 1);
    assert!(event.get("summary").is_none());
    assert_eq!(
        rpc(
            &mut socket,
            "project.host_unwatch",
            json!({"subscription_id":id})
        )
        .await["unwatched"],
        true
    );
    close_client(&mut foreign).await;
    close_client(&mut socket).await;
    fixture.close().await;
}

#[tokio::test]
async fn native_relay_uses_binary_global_frames_and_keeps_socket_intakes_isolated() {
    use microcrab_host_protocol::{HostFrame, decode_frame};
    // Native Project attachment belongs to standalone Server; explicit Host
    // embeddings intentionally reject pairing scope construction.
    let fixture = Fixture::standalone().await;
    let selected_fixture = Fixture::new().await;
    let session = selected_fixture.create_session().await;
    let mut global = fixture.socket("/api/v1/ws", &fixture.token).await;
    let mut attach = command("relay-attach", "host.relay_attach");
    attach["params"] =
        json!({"project_id":"workspace", "url":"ws://127.0.0.1:9/host", "token":"test-pair"});
    global
        .send(Message::Text(attach.to_string().into()))
        .await
        .unwrap();
    let handshake = tokio::time::timeout(Duration::from_secs(4), global.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Binary(bytes) = handshake else {
        panic!("native relay handshake must remain binary: {handshake:?}")
    };
    assert!(
        matches!(decode_frame(&bytes).unwrap(), HostFrame::Inspect { request } if matches!(&request.authentication, microcrab_host_protocol::InspectAuthentication::Pair { token } if token == "test-pair"))
    );

    // An unrelated browser's binary data must never satisfy or fail this relay's
    // handshake. Correlated probes witness both readers still making progress.
    let mut unrelated = fixture.socket("/api/v1/ws", &fixture.token).await;
    unrelated
        .send(Message::Binary(vec![255].into()))
        .await
        .unwrap();
    unrelated
        .send(Message::Text(
            command("unrelated-probe", "probe.alive").to_string().into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        result(&mut unrelated).await["request_id"],
        "unrelated-probe"
    );
    global
        .send(Message::Text(
            command("relay-probe", "probe.alive").to_string().into(),
        ))
        .await
        .unwrap();
    assert_eq!(result(&mut global).await["request_id"], "relay-probe");

    let mut selected = selected_fixture
        .socket(
            &format!("/api/v1/sessions/{session}/ws"),
            &selected_fixture.token,
        )
        .await;
    assert_eq!(frame(&mut selected).await["type"], "subscribed");
    selected
        .send(Message::Text(attach.to_string().into()))
        .await
        .unwrap();
    assert_eq!(
        result(&mut selected).await["error"]["code"],
        "unsupported_method"
    );
    selected
        .send(Message::Binary(vec![255].into()))
        .await
        .unwrap();
    closed(&mut selected).await;

    global
        .send(Message::Binary(vec![255].into()))
        .await
        .unwrap();
    let failure = result(&mut global).await;
    assert_eq!(failure["request_id"], "relay-attach");
    assert_eq!(failure["ok"], false);
    assert!(
        failure["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid handshake frame"),
        "{failure}"
    );
    global
        .send(Message::Text(
            command("after-failure", "probe.alive").to_string().into(),
        ))
        .await
        .unwrap();
    assert_eq!(result(&mut global).await["request_id"], "after-failure");
    close_client(&mut unrelated).await;
    close_client(&mut global).await;
    selected_fixture.close().await;
    fixture.close().await;
}

#[tokio::test]
async fn native_session_fastpaths_log_the_actual_completion_result() {
    let capture = crate::route::provenance::testing::capture();
    let fixture = Fixture::new().await;
    let session = fixture.create_session().await;
    let mut socket = fixture
        .socket(&format!("/api/v1/sessions/{session}/ws"), &fixture.token)
        .await;
    assert_eq!(frame(&mut socket).await["type"], "subscribed");
    for method in [
        "display.blocks",
        "round_limit.reply",
        "permission.reply",
        "client_tools.bind",
        "client_tools.result",
        "client_tools.unbind",
        "client_tools.prepare",
        "client_tools.output",
        "client_tools.arguments",
        "client_tools.secret",
        "client_tools.secret_operation",
        "client_tools.decision",
    ] {
        let id = uuid::Uuid::new_v4().to_string();
        let mut body = command(&id, method);
        // Unknown fields drive each real fast-path validation handler. Neither
        // their names nor values may cross the diagnostic boundary.
        body["params"] = json!({"private-field-never-logged":"private-content-never-logged"});
        socket
            .send(Message::Text(body.to_string().into()))
            .await
            .unwrap();
        let reply = result(&mut socket).await;
        assert_eq!(reply["request_id"], id);
        assert_eq!(reply["ok"], false, "{method}: {reply}");
        let text = capture.text();
        let line = text
            .lines()
            .find(|line| line.contains(&id) && line.contains("WS command completed"))
            .unwrap();
        assert!(line.contains(method), "{line}");
        assert!(line.contains("success=false"), "{line}");
        assert!(
            line.contains(reply["error"]["code"].as_str().unwrap()),
            "{line}"
        );
        assert!(line.contains(&session), "{line}");
        assert!(line.contains("socket_id="), "{line}");
        assert!(line.contains("elapsed_ms="), "{line}");
    }
    let text = capture.text();
    assert!(!text.contains("private-field-never-logged"));
    assert!(!text.contains("private-content-never-logged"));
    close_client(&mut socket).await;
    fixture.close().await;
}
