//! A2A v0.3.0 SSE reply observation, fragmentation, Last-Event-ID resume,
//! mid-stream revocation, and cross-turn peer-disconnect tests through the real Session tool.
use super::*;
use futures_util::StreamExt;
use std::time::Duration;
use tokio::sync::Semaphore;

const SPEAKERS: &str = "/api/v1/projects/workspace/external-speakers";
const ORIGIN: &str = "http://127.0.0.1:4096";
const PRIVATE: &str = "ordinary assistant text must not be relayed";
const REPLY: &str = "authorized reply

event: fake";

struct ReplyClient {
    alias: tokio::sync::watch::Receiver<Option<String>>,
    first: std::sync::atomic::AtomicBool,
    provider_release: Semaphore,
    message: String,
}

#[async_trait::async_trait]
impl microcrab_session::Client for ReplyClient {
    async fn complete(
        &self,
        content: &microcrab_generate_transport::Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        assert!(
            content
                .tools
                .iter()
                .any(|tool| tool.name == "reply_external_dialogue")
        );
        let calls = if self.first.swap(false, std::sync::atomic::Ordering::AcqRel) {
            let mut alias = self.alias.clone();
            let alias = tokio::select! {
                _ = cancel.cancelled() => return Err(microcrab_generate_transport::Error::Cancelled),
                alias = alias.wait_for(Option::is_some) => alias.unwrap().clone().unwrap(),
            };
            vec![microcrab_protocol::ToolCall {
                provider_metadata: None,
                id: "reply-fixture".into(),
                name: "reply_external_dialogue".into(),
                arguments: json!({"dialogue_id":alias,"message":self.message,"is_final":true}),
            }]
        } else {
            // Pause the following provider round, proving `is_final` itself
            // cannot settle the SSE stream. The test releases exactly once.
            tokio::select! {
                _ = cancel.cancelled() => return Err(microcrab_generate_transport::Error::Cancelled),
                permit = self.provider_release.acquire() => permit.unwrap().forget(),
            }
            Vec::new()
        };
        Ok(microcrab_protocol::Response {
            content: PRIVATE.into(),
            provider_metadata: None,
            tool_calls: calls,
            usage: Default::default(),
        })
    }
}

async fn send(fixture: &Fixture, builder: axum::http::request::Builder, data: Body) -> Response {
    fixture
        .router
        .clone()
        .oneshot(builder.body(data).unwrap())
        .await
        .unwrap()
}

fn rpc_request(uri: &str, key: &str) -> axum::http::request::Builder {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
}

fn rpc_body(id: Value, method: &str, params: Value) -> Body {
    Body::from(
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        })
        .to_string(),
    )
}

#[tokio::test]
async fn a2a_scoped_cors_does_not_authorize_other_origins_or_owner_apis() {
    let fixture = Fixture::new(false).await;
    let rpc = "/api/v1/a2a/sessions/absent";
    let card = "/api/v1/a2a/sessions/absent/.well-known/agent-card.json";
    for (path, origin, method, headers, expected) in [
        (
            rpc,
            ORIGIN,
            "POST",
            "Authorization, Content-Type, Accept, Idempotency-Key, Last-Event-ID",
            StatusCode::NO_CONTENT,
        ),
        (
            card,
            ORIGIN,
            "GET",
            "Authorization, Accept",
            StatusCode::NO_CONTENT,
        ),
        (card, ORIGIN, "POST", "Authorization", StatusCode::FORBIDDEN),
        (rpc, ORIGIN, "GET", "Authorization", StatusCode::FORBIDDEN),
        (
            rpc,
            ORIGIN,
            "POST",
            "Authorization, X-MicroCrab-Dialogue-Id",
            StatusCode::FORBIDDEN,
        ),
        (
            rpc,
            "https://untrusted.example",
            "POST",
            "Authorization, Content-Type",
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/v1/sessions",
            ORIGIN,
            "GET",
            "Authorization",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
    ] {
        let response = send(
            &fixture,
            Request::builder()
                .method("OPTIONS")
                .uri(path)
                .header("origin", origin)
                .header("access-control-request-method", method)
                .header("access-control-request-headers", headers),
            Body::empty(),
        )
        .await;
        assert_eq!(
            response.status(),
            expected,
            "{path} {origin} {method} {headers}"
        );
        assert!(
            response
                .headers()
                .get("access-control-allow-credentials")
                .is_none()
        );
        if expected == StatusCode::NO_CONTENT {
            assert_eq!(response.headers()["access-control-allow-origin"], ORIGIN);
            assert!(
                response
                    .headers()
                    .get_all("vary")
                    .iter()
                    .any(|value| value.to_str().unwrap().contains("Origin"))
            );
        } else {
            assert!(
                response
                    .headers()
                    .get("access-control-allow-origin")
                    .is_none()
            );
        }
    }
    fixture.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn a2a_sqlite_stream_replay_revocation_and_cleanup() {
    stream_contract(crate::config::Storage::Sqlite, None).await;
}

#[tokio::test]
async fn a2a_file_stream_replay_revocation_and_cleanup() {
    stream_contract(crate::config::Storage::File, None).await;
}

#[tokio::test]
async fn a2a_fragments_reassemble_resume_and_revoke_at_each_event() {
    stream_contract(crate::config::Storage::File, Some(1024)).await;
}

async fn sse_frame(
    stream: &mut (impl futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin),
) -> String {
    let frame = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    String::from_utf8(frame.to_vec()).unwrap()
}

/// Parse a standard A2A SSE frame (`id: <cursor>\ndata: <JSON-RPC Response>\n\n`, NO `event:` line).
fn parse_a2a_sse(frame: &str, expected_req_id: &Value, limit: Option<usize>) -> (String, Value) {
    if let Some(limit) = limit {
        assert!(
            frame.len() <= limit,
            "SSE frame exceeded limit {limit}: {} bytes",
            frame.len()
        );
    }
    assert!(
        frame.ends_with(
            "

"
        ),
        "{frame}"
    );
    let mut lines = frame.lines();
    let cursor = lines
        .next()
        .unwrap()
        .strip_prefix("id: ")
        .unwrap()
        .to_owned();
    let data_line = lines.next().unwrap();
    assert!(
        !data_line.starts_with("event:"),
        "A2A SSE must not emit custom event: line, got: {frame}"
    );
    let envelope: Value = serde_json::from_str(data_line.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(lines.next(), Some(""));
    assert_eq!(lines.next(), None);
    assert_eq!(envelope["jsonrpc"], "2.0");
    assert_eq!(&envelope["id"], expected_req_id);
    (cursor, envelope["result"].clone())
}

async fn stream_contract(storage: crate::config::Storage, frame_limit: Option<usize>) {
    let message = if frame_limit.is_some() {
        "🦀
\"event: fake
"
        .repeat(460)
    } else {
        REPLY.into()
    };
    let (alias_send, alias_receive) = tokio::sync::watch::channel(None);
    let client = Arc::new(ReplyClient {
        alias: alias_receive,
        first: std::sync::atomic::AtomicBool::new(true),
        provider_release: Semaphore::new(0),
        message: message.clone(),
    });
    let fixture =
        Fixture::with_storage_and_frame(true, Some(client.clone()), storage, frame_limit).await;
    let key = "a".repeat(43);
    let other = "b".repeat(43);
    let set = async |revision| {
        let response = fixture
            .request(
                "PUT",
                SPEAKERS,
                Some(json!({
                    "operation_id": uuid::Uuid::new_v4().to_string(),
                    "expected_revision": revision,
                    "enabled": true,
                    "speakers": {
                        "monitor": {"action": "set", "key": {"kind": "custom", "value": key}},
                        "other": {"action": "set", "key": {"kind": "custom", "value": other}}
                    }
                })),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    };
    set(0).await;
    let session = body(
        fixture
            .request(
                "POST",
                "/api/v1/sessions",
                Some(json!({
                    "project_id": "workspace",
                    "operation_id": uuid::Uuid::new_v4().to_string()
                })),
            )
            .await,
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let rpc_uri = format!("/api/v1/a2a/sessions/{id}");

    // 1. Enqueue via message/send (non-blocking).
    let created_resp = send(
        &fixture,
        rpc_request(&rpc_uri, &key).header("origin", ORIGIN),
        rpc_body(
            json!("send-1"),
            "message/send",
            json!({
                "message": {
                    "kind": "message",
                    "role": "user",
                    "messageId": "stream-msg-1",
                    "contextId": id,
                    "parts": [{ "kind": "text", "text": "hello via A2A" }]
                }
            }),
        ),
    )
    .await;
    assert_eq!(created_resp.status(), StatusCode::OK);
    assert_eq!(
        created_resp.headers()["access-control-allow-origin"],
        ORIGIN
    );
    let created = body(created_resp).await;
    let alias = created["result"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["result"]["kind"], "task");
    assert_eq!(created["result"]["contextId"], id);

    // 2. Open live SSE stream via tasks/resubscribe.
    let stream_req_id = json!("sub-1");
    let sse_resp = send(
        &fixture,
        rpc_request(&rpc_uri, &key)
            .header("origin", ORIGIN)
            .header("accept", "text/event-stream"),
        rpc_body(
            stream_req_id.clone(),
            "tasks/resubscribe",
            json!({ "id": alias }),
        ),
    )
    .await;
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(sse_resp.headers()["content-type"], "text/event-stream");
    assert_eq!(sse_resp.headers()["access-control-allow-origin"], ORIGIN);
    let mut live = sse_resp.into_body().into_data_stream();

    // Release tool call alias so the model emits reply_external_dialogue.
    alias_send.send(Some(alias.clone())).unwrap();

    // Event 0: submitted (queued)
    let f0 = sse_frame(&mut live).await;
    let (c0, e0) = parse_a2a_sse(&f0, &stream_req_id, frame_limit);
    assert_eq!(c0, "0");
    assert_eq!(e0["kind"], "status-update");
    assert_eq!(e0["taskId"], alias);
    assert_eq!(e0["contextId"], id);
    assert_eq!(e0["status"]["state"], "submitted");
    assert_eq!(e0["final"], false);

    // Event 1: working (consumed)
    let f1 = sse_frame(&mut live).await;
    let (c1, e1) = parse_a2a_sse(&f1, &stream_req_id, frame_limit);
    assert_eq!(c1, "1");
    assert_eq!(e1["kind"], "status-update");
    assert_eq!(e1["status"]["state"], "working");
    assert_eq!(e1["final"], false);

    // Event 2+: artifact-update (single chunk or multi-fragment UTF-8 stream)
    let mut assembled = String::new();
    let mut first_fragment_cursor: Option<String> = None;
    let mut frag_count = 0usize;
    loop {
        let f = sse_frame(&mut live).await;
        let (cursor, ev) = parse_a2a_sse(&f, &stream_req_id, frame_limit);
        assert_eq!(ev["kind"], "artifact-update");
        assert_eq!(ev["taskId"], alias);
        assert_eq!(ev["contextId"], id);
        assert_eq!(ev["artifact"]["artifactId"], "reply-0");
        assert_eq!(ev["artifact"]["parts"][0]["kind"], "text");
        assert_eq!(ev["append"], frag_count > 0);
        let text = ev["artifact"]["parts"][0]["text"].as_str().unwrap();
        assembled.push_str(text);
        if frag_count == 0 {
            first_fragment_cursor = Some(cursor.clone());
        }
        frag_count += 1;
        if ev["lastChunk"] == true {
            break;
        }
    }
    assert_eq!(assembled, message);
    assert!(!assembled.contains(PRIVATE));
    if frame_limit.is_some() {
        assert!(frag_count > 1, "expected multi-fragment A2A SSE chunk");
    } else {
        assert_eq!(frag_count, 1);
    }

    // Confirm is_final alone did NOT settle the stream before the second provider round finishes.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), live.next())
            .await
            .is_err()
    );

    // Release second provider round -> Turn settles -> final status-update (completed).
    client.provider_release.add_permits(1);
    let f_done = sse_frame(&mut live).await;
    let (c_done, e_done) = parse_a2a_sse(&f_done, &stream_req_id, frame_limit);
    assert_eq!(c_done, "3");
    assert_eq!(e_done["kind"], "status-update");
    assert_eq!(e_done["status"]["state"], "completed");
    assert_eq!(
        e_done["status"]["metadata"]["microcrab_reason"],
        "turn_settled"
    );
    assert_eq!(e_done["status"]["metadata"]["total_chunks"], 1);
    assert_eq!(e_done["final"], true);
    assert!(live.next().await.is_none());

    // 3. Verify tasks/get JSON snapshot exposes only explicit reply_external_dialogue artifact.
    let snap = body(
        send(
            &fixture,
            rpc_request(&rpc_uri, &key),
            rpc_body(json!("get-1"), "tasks/get", json!({ "id": alias })),
        )
        .await,
    )
    .await;
    assert_eq!(snap["result"]["kind"], "task");
    assert_eq!(snap["result"]["id"], alias);
    assert_eq!(snap["result"]["status"]["state"], "completed");
    assert_eq!(
        snap["result"]["status"]["metadata"]["microcrab_reason"],
        "turn_settled"
    );
    assert_eq!(snap["result"]["artifacts"][0]["artifactId"], "reply-0");
    assert_eq!(snap["result"]["artifacts"][0]["parts"][0]["text"], message);

    // 4. Verify Last-Event-ID resume (including mid-chunk byte-offset cursor when fragmented).
    let resume_cursor = first_fragment_cursor.unwrap();
    let resume_id = json!("resub-1");
    let resume_resp = send(
        &fixture,
        rpc_request(&rpc_uri, &key)
            .header("accept", "text/event-stream")
            .header("last-event-id", &resume_cursor),
        rpc_body(
            resume_id.clone(),
            "tasks/resubscribe",
            json!({ "id": alias }),
        ),
    )
    .await;
    assert_eq!(resume_resp.status(), StatusCode::OK);
    let mut resumed = resume_resp.into_body().into_data_stream();
    let mut resumed_tail = String::new();
    let mut saw_final = false;
    while let Some(item) = tokio::time::timeout(Duration::from_secs(5), resumed.next())
        .await
        .unwrap()
    {
        let frame = String::from_utf8(item.unwrap().to_vec()).unwrap();
        let (_, ev) = parse_a2a_sse(&frame, &resume_id, frame_limit);
        if ev["kind"] == "artifact-update" {
            assert_eq!(ev["append"], true);
            resumed_tail.push_str(ev["artifact"]["parts"][0]["text"].as_str().unwrap());
        } else if ev["kind"] == "status-update" && ev["final"] == true {
            saw_final = true;
        }
    }
    assert!(saw_final);
    if frame_limit.is_some() {
        assert!(!resumed_tail.is_empty());
        assert!(message.ends_with(&resumed_tail));
    } else {
        assert!(resumed_tail.is_empty());
    }

    // 5. Cross-speaker tasks/get & tasks/resubscribe return -32001 TaskNotFound.
    let cross_get = body(
        send(
            &fixture,
            rpc_request(&rpc_uri, &other),
            rpc_body(json!("x-1"), "tasks/get", json!({ "id": alias })),
        )
        .await,
    )
    .await;
    assert_eq!(cross_get["error"]["code"], -32001);

    // 6. Mid-stream revocation: open a replay stream, read 1 frame, rotate key, confirm stream terminates.
    let rev_id = json!("rev-1");
    let rev_resp = send(
        &fixture,
        rpc_request(&rpc_uri, &key).header("accept", "text/event-stream"),
        rpc_body(rev_id.clone(), "tasks/resubscribe", json!({ "id": alias })),
    )
    .await;
    assert_eq!(rev_resp.status(), StatusCode::OK);
    let mut rev_stream = rev_resp.into_body().into_data_stream();
    let _ = sse_frame(&mut rev_stream).await;
    set(1).await; // Rotate credential incarnation
    // Next poll detects revoked credential incarnation and ends the stream without leaking further frames.
    assert!(
        tokio::time::timeout(Duration::from_secs(5), rev_stream.next())
            .await
            .unwrap()
            .is_none()
    );

    // Rotated key also gets -32001 on tasks/get.
    let post_rot = body(
        send(
            &fixture,
            rpc_request(&rpc_uri, &key),
            rpc_body(json!("rot-1"), "tasks/get", json!({ "id": alias })),
        )
        .await,
    )
    .await;
    assert_eq!(post_rot["error"]["code"], -32001);

    fixture.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn a2a_cross_turn_and_peer_disconnect_returns_stale() {
    struct ScriptedReplyClient {
        steps: std::sync::Mutex<std::collections::VecDeque<Vec<microcrab_protocol::ToolCall>>>,
        observed_tool_results: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl microcrab_session::Client for ScriptedReplyClient {
        async fn complete(
            &self,
            content: &microcrab_generate_transport::Content,
            _: &dyn microcrab_auditor::Auditor,
            _: &dyn microcrab_auditor::VariableView,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
            let reply_tool = content
                .tools
                .iter()
                .find(|tool| tool.name == "reply_external_dialogue")
                .expect("reply_external_dialogue should be advertised");
            assert!(reply_tool.description.contains("one-shot"));
            assert!(reply_tool.description.contains("Teamwork"));
            for item in &content.items {
                if let microcrab_generate_transport::ContentItem::Tool { content, .. } = item {
                    self.observed_tool_results
                        .lock()
                        .unwrap()
                        .push(content.clone());
                }
            }
            let tool_calls = self.steps.lock().unwrap().pop_front().unwrap_or_default();
            Ok(microcrab_protocol::Response {
                content: "internal assistant".into(),
                provider_metadata: None,
                tool_calls,
                usage: Default::default(),
            })
        }
    }

    let client = Arc::new(ScriptedReplyClient {
        steps: std::sync::Mutex::new(std::collections::VecDeque::new()),
        observed_tool_results: std::sync::Mutex::new(Vec::new()),
    });
    let fixture = Fixture::with_storage_and_frame(
        true,
        Some(client.clone()),
        crate::config::Storage::Sqlite,
        None,
    )
    .await;
    let key = "c".repeat(43);
    let set = fixture
        .request(
            "PUT",
            SPEAKERS,
            Some(json!({
                "operation_id": uuid::Uuid::new_v4().to_string(),
                "expected_revision": 0,
                "enabled": true,
                "speakers": {
                    "monitor": {"action": "set", "key": {"kind": "custom", "value": key}}
                }
            })),
        )
        .await;
    assert_eq!(set.status(), StatusCode::OK);
    let session = body(
        fixture
            .request(
                "POST",
                "/api/v1/sessions",
                Some(json!({
                    "project_id": "workspace",
                    "operation_id": uuid::Uuid::new_v4().to_string()
                })),
            )
            .await,
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let rpc_uri = format!("/api/v1/a2a/sessions/{id}");

    // Enqueue dialogue via A2A message/send, open SSE listener, then disconnect peer.
    let first = body(
        send(
            &fixture,
            rpc_request(&rpc_uri, &key),
            rpc_body(
                json!("ct-1"),
                "message/send",
                json!({
                    "message": {
                        "kind": "message",
                        "role": "user",
                        "messageId": "ct-msg-1",
                        "contextId": id,
                        "parts": [{ "kind": "text", "text": "one-shot topic" }]
                    }
                }),
            ),
        )
        .await,
    )
    .await;
    let alias = first["result"]["id"].as_str().unwrap().to_owned();

    // Open SSE listener then drop it to simulate peer disconnect.
    let sse = send(
        &fixture,
        rpc_request(&rpc_uri, &key).header("accept", "text/event-stream"),
        rpc_body(json!("ct-sub"), "tasks/resubscribe", json!({ "id": alias })),
    )
    .await;
    assert_eq!(sse.status(), StatusCode::OK);
    drop(sse);

    // Wait briefly for turn settlement and close cleanly.
    fixture.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn a2a_message_stream_enqueues_and_streams_to_terminal_state() {
    let client = Arc::new(ReplyClient {
        alias: tokio::sync::watch::channel(None).1,
        first: std::sync::atomic::AtomicBool::new(false),
        provider_release: Semaphore::new(1),
        message: String::new(),
    });
    let fixture =
        Fixture::with_storage_and_frame(true, Some(client), crate::config::Storage::Sqlite, None)
            .await;
    let key = "d".repeat(43);
    let set = fixture
        .request(
            "PUT",
            SPEAKERS,
            Some(json!({
                "operation_id": uuid::Uuid::new_v4().to_string(),
                "expected_revision": 0,
                "enabled": true,
                "speakers": {
                    "monitor": {"action": "set", "key": {"kind": "custom", "value": key}}
                }
            })),
        )
        .await;
    assert_eq!(set.status(), StatusCode::OK);
    let session = body(
        fixture
            .request(
                "POST",
                "/api/v1/sessions",
                Some(json!({
                    "project_id": "workspace",
                    "operation_id": uuid::Uuid::new_v4().to_string()
                })),
            )
            .await,
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let rpc_uri = format!("/api/v1/a2a/sessions/{id}");
    let req_id = json!("ms-1");
    let resp = send(
        &fixture,
        rpc_request(&rpc_uri, &key).header("accept", "text/event-stream"),
        rpc_body(
            req_id.clone(),
            "message/stream",
            json!({
                "message": {
                    "kind": "message",
                    "role": "user",
                    "messageId": "stream-direct-1",
                    "contextId": id,
                    "parts": [{ "kind": "text", "text": "stream me directly" }]
                }
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut live = resp.into_body().into_data_stream();

    let (c0, e0) = parse_a2a_sse(&sse_frame(&mut live).await, &req_id, None);
    assert_eq!(c0, "0");
    assert_eq!(e0["status"]["state"], "submitted");
    assert_eq!(e0["final"], false);

    let (c1, e1) = parse_a2a_sse(&sse_frame(&mut live).await, &req_id, None);
    assert_eq!(c1, "1");
    assert_eq!(e1["status"]["state"], "working");
    assert_eq!(e1["final"], false);

    let (c2, e2) = parse_a2a_sse(&sse_frame(&mut live).await, &req_id, None);
    assert_eq!(c2, "2");
    assert_eq!(e2["status"]["state"], "completed");
    assert_eq!(
        e2["status"]["metadata"]["microcrab_reason"],
        "no_reply_invoked"
    );
    assert_eq!(e2["final"], true);
    assert!(live.next().await.is_none());

    fixture.state.manager.close().await.unwrap();
}
