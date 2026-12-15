//! HTTP reply observation through the real Session tool and durable backend.
use super::*;
use futures_util::StreamExt;
use std::time::Duration;
use tokio::sync::Semaphore;

const SPEAKERS: &str = "/api/v1/projects/workspace/external-speakers";
const ORIGIN: &str = "http://127.0.0.1:4096";
const PRIVATE: &str = "ordinary assistant text must not be relayed";
const REPLY: &str = "authorized reply\n\nevent: fake";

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

fn observe(uri: &str, key: &str) -> axum::http::request::Builder {
    Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {key}"))
}

#[tokio::test]
async fn external_reply_scoped_cors_does_not_authorize_other_origins_or_owner_apis() {
    let fixture = Fixture::new(false).await;
    let inbox = "/api/v1/sessions/absent/inbox";
    for (path, origin, method, headers, expected) in [
        (
            inbox,
            ORIGIN,
            "GET",
            "Authorization, X-MicroCrab-Dialogue-Id, Last-Event-ID",
            StatusCode::NO_CONTENT,
        ),
        (
            inbox,
            ORIGIN,
            "POST",
            "Authorization, Content-Type, Idempotency-Key",
            StatusCode::NO_CONTENT,
        ),
        (
            inbox,
            ORIGIN,
            "GET",
            "X-Unrecognized",
            StatusCode::FORBIDDEN,
        ),
        (
            inbox,
            "https://other.invalid",
            "GET",
            "Authorization",
            StatusCode::FORBIDDEN,
        ),
        (
            SPEAKERS,
            ORIGIN,
            "PUT",
            "Content-Type",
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
        assert_eq!(response.status(), expected);
        assert_eq!(
            response
                .headers()
                .get("access-control-allow-origin")
                .and_then(|h| h.to_str().ok()),
            (path == inbox && origin == ORIGIN).then_some(origin)
        );
        assert!(
            !response
                .headers()
                .contains_key("access-control-allow-credentials")
        );
    }
    fixture.state.manager.close().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn external_reply_sqlite_stream_replay_revocation_and_cleanup() {
    stream_contract(crate::config::Storage::Sqlite, None).await;
}

#[tokio::test]
async fn external_reply_file_stream_replay_revocation_and_cleanup() {
    stream_contract(crate::config::Storage::File, None).await;
}

#[tokio::test]
async fn external_reply_fragments_reassemble_resume_and_revoke_at_each_event() {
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

fn fragment(frame: &str, alias: &str, offset: usize, limit: usize) -> (String, Value) {
    assert!(frame.len() <= limit);
    assert!(frame.ends_with("\n\n"), "{frame}");
    let mut lines = frame.lines();
    let cursor = lines
        .next()
        .unwrap()
        .strip_prefix("id: ")
        .unwrap()
        .to_owned();
    assert_eq!(lines.next().unwrap(), "event: chunk_fragment");
    let data: Value =
        serde_json::from_str(lines.next().unwrap().strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(lines.next(), Some(""));
    assert_eq!(lines.next(), None);
    assert_eq!(data["dialogue_id"], alias);
    assert_eq!(data["index"], 0);
    assert_eq!(data["event_index"], 2);
    assert_eq!(data["offset"], offset);
    assert_eq!(data["is_final"], true);
    assert_eq!(
        cursor,
        format!("2:{}", offset + data["message"].as_str().unwrap().len())
    );
    (cursor, data)
}

async fn stream_contract(storage: crate::config::Storage, frame_limit: Option<usize>) {
    let message = if frame_limit.is_some() {
        "🦀\u{1}\n\\\"event: fake\n".repeat(460)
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
        let response = fixture.request("PUT", SPEAKERS, Some(json!({
            "operation_id": uuid::Uuid::new_v4().to_string(), "expected_revision": revision, "enabled": true,
            "speakers": {
                "monitor": {"action":"set","key":{"kind":"custom","value":key}},
                "other": {"action":"set","key":{"kind":"custom","value":other}}
            }
        }))).await;
        assert_eq!(response.status(), StatusCode::OK);
    };
    set(0).await;
    let session = body(
        fixture
            .request(
                "POST",
                "/api/v1/sessions",
                Some(json!({
                    "project_id":"workspace", "operation_id":uuid::Uuid::new_v4().to_string()
                })),
            )
            .await,
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let inbox = format!("/api/v1/sessions/{id}/inbox");
    let receipt = send(
        &fixture,
        observe(&inbox, &key)
            .method("POST")
            .header("idempotency-key", uuid::Uuid::new_v4().to_string())
            .header("content-type", "application/json"),
        Body::from(r#"{"body":"private external input"}"#),
    )
    .await;
    assert_eq!(receipt.status(), StatusCode::ACCEPTED);
    let receipt = body(receipt).await;
    let alias = receipt["dialogue_id"].as_str().unwrap();
    let path = format!("{inbox}/dialogues/{alias}/reply");
    assert_eq!(
        fixture.request("GET", &path, None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&fixture, observe(&path, &other), Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let json = body(send(&fixture, observe(&path, &key), Body::empty()).await).await;
    assert!(matches!(
        json["status"].as_str(),
        Some("queued" | "consumed")
    ));
    assert_eq!(json["chunks"], json!([]));
    assert!(json["aggregated_reply"].is_null());

    let response = send(
        &fixture,
        observe(&inbox, &key)
            .header("x-microcrab-dialogue-id", alias)
            .header("origin", ORIGIN)
            .header("accept", "text/event-stream"),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["access-control-allow-origin"], ORIGIN);
    let mut receiver = response.into_body().into_data_stream();
    let queued = receiver.next().await.unwrap().unwrap();
    let queued = std::str::from_utf8(&queued).unwrap();
    assert!(queued.contains("id: 0") && queued.contains("event: queued") && queued.contains(alias));
    drop(receiver); // no shared cancellation of the underlying Session

    let owner = fixture
        .state
        .auth
        .authenticate(&{
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                "cookie",
                format!("microcrab_session={}", fixture.token)
                    .parse()
                    .unwrap(),
            );
            headers
        })
        .unwrap();
    let command = |method, params| {
        serde_json::from_value(json!({
            "v":1,"type":"command","request_id":uuid::Uuid::new_v4().to_string(),
            "method":method,"session_id":id,"params":params
        }))
        .unwrap()
    };
    alias_send.send(Some(alias.to_owned())).unwrap();
    let resumed = send(
        &fixture,
        observe(&path, &key)
            .header("accept", "text/event-stream")
            .header("last-event-id", "0"),
        Body::empty(),
    )
    .await;
    assert_eq!(resumed.status(), StatusCode::OK);
    let mut resumed_stream = resumed.into_body().into_data_stream();
    let mut resumed = sse_frame(&mut resumed_stream).await;
    assert!(resumed.contains("event: consumed"));
    if let Some(limit) = frame_limit {
        let first = sse_frame(&mut resumed_stream).await;
        let (cursor, first) = fragment(&first, alias, 0, limit);
        assert_eq!(first["end"], false);
        let mut reconstructed = first["message"].as_str().unwrap().to_owned();
        drop(resumed_stream);
        for invalid in [
            "1:4".to_owned(),
            "2:0".into(),
            "2:01".into(),
            "2:1".into(),
            format!("2:{}", message.len() + 1),
        ] {
            let invalid = send(
                &fixture,
                observe(&path, &key)
                    .header("accept", "text/event-stream")
                    .header("last-event-id", invalid),
                Body::empty(),
            )
            .await;
            assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        }
        let resume = async |cursor: String| {
            let response = send(
                &fixture,
                observe(&path, &key)
                    .header("accept", "text/event-stream")
                    .header("last-event-id", cursor),
                Body::empty(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            response.into_body().into_data_stream()
        };
        resumed_stream = resume(cursor).await;
        let last = loop {
            let frame = sse_frame(&mut resumed_stream).await;
            let (cursor, data) = fragment(&frame, alias, reconstructed.len(), limit);
            assert_eq!(data["at_ms"], first["at_ms"]);
            reconstructed.push_str(data["message"].as_str().unwrap());
            if data["end"] == true {
                break cursor;
            }
        };
        assert_eq!(reconstructed, message);
        drop(resumed_stream);
        resumed_stream = resume(last).await;
    } else {
        let event = sse_frame(&mut resumed_stream).await;
        assert!(event.contains("event: chunk"), "{event}");
        resumed.push_str(&event);
    }
    let in_progress = body(send(&fixture, observe(&path, &key), Body::empty()).await).await;
    assert_eq!(in_progress["status"], "consumed");
    assert_eq!(in_progress["chunks"][0]["is_final"], true);
    let toggle =
        async |revision, enabled| {
            fixture.request("PUT", SPEAKERS, Some(json!({
            "operation_id":uuid::Uuid::new_v4().to_string(), "expected_revision":revision,
            "enabled":enabled, "speakers":{
                "monitor":{"action":"set","key":{"kind":"keep"}},
                "other":{"action":"set","key":{"kind":"keep"}}
            }
        }))).await
        };
    let busy = toggle(1, false).await;
    assert_eq!(busy.status(), StatusCode::CONFLICT);
    assert_eq!(
        body(busy).await["error"]["code"],
        "project_external_messaging_busy"
    );
    let unchanged = body(fixture.request("GET", SPEAKERS, None).await).await;
    assert_eq!(unchanged["revision"], 1);
    assert_eq!(unchanged["enabled"], true);
    client.provider_release.add_permits(1);
    let bytes = tokio::time::timeout(Duration::from_secs(5), resumed_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let done = std::str::from_utf8(&bytes).unwrap();
    assert!(
        done.contains("event: done") && done.contains("id: 3"),
        "{done}"
    );
    resumed.push_str(done);
    assert!(resumed_stream.next().await.is_none());
    assert!(resumed.contains("id: 1",), "{resumed}");
    if frame_limit.is_none() {
        assert!(resumed.contains("id: 2"), "{resumed}");
        assert!(resumed.contains("authorized reply\\n\\nevent: fake"));
    }
    assert!(!resumed.contains("event: queued"));
    assert!(!resumed.contains(PRIVATE));
    assert_eq!(resumed.matches("\nevent: fake").count(), 0);

    fixture
        .state
        .manager
        .command(&owner, &command("session.close", json!({})))
        .await
        .unwrap();
    let replay = body(send(&fixture, observe(&path, &key), Body::empty()).await).await;
    assert_eq!(replay["status"], "completed");
    assert_eq!(replay["chunks"][0]["message"], message);
    assert_eq!(replay["chunks"][0]["index"], 0);
    assert_eq!(replay["chunks"][0]["is_final"], true);
    assert_eq!(replay["reason"], "turn_settled");
    assert_eq!(replay["aggregated_reply"], message);
    assert!(!replay.to_string().contains(PRIVATE));
    let late = send(
        &fixture,
        observe(&path, &key)
            .header("accept", "text/event-stream")
            .header(
                "last-event-id",
                if frame_limit.is_some() { "1" } else { "2" },
            ),
        Body::empty(),
    )
    .await;
    let mut late = late.into_body().into_data_stream();
    if let Some(limit) = frame_limit {
        let first = sse_frame(&mut late).await;
        assert_eq!(fragment(&first, alias, 0, limit).1["end"], false);
    }
    let disabled = toggle(1, false).await;
    assert_eq!(disabled.status(), StatusCode::OK);
    let disabled = body(disabled).await;
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["disabled_reason"], "project_disabled");
    assert!(
        tokio::time::timeout(Duration::from_secs(5), late.next())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        send(&fixture, observe(&path, &key), Body::empty())
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(toggle(2, true).await.status(), StatusCode::OK);
    assert_eq!(
        body(send(&fixture, observe(&path, &key), Body::empty()).await).await["aggregated_reply"],
        message
    );
    set(3).await; // same bytes, newly effective credential incarnation
    assert_eq!(
        send(&fixture, observe(&path, &key), Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let current = fixture.inspect(id).await.unwrap();
    let revision = current["session"]["revision"].as_u64().unwrap();
    let session_path = format!("/api/v1/sessions/{id}");
    let remove = async || {
        body(
            fixture
                .request(
                    "DELETE",
                    &session_path,
                    Some(json!({"expected_revision":revision})),
                )
                .await,
        )
        .await
    };
    assert_eq!(remove().await["deleted"], true);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let receipt = remove().await;
            if receipt["state"] == "deleted" {
                break;
            }
            assert!(receipt["failure"].is_null(), "{receipt}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        send(&fixture, observe(&path, &key), Body::empty())
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    fixture.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn external_reply_cross_turn_and_peer_disconnect_or_close_returns_stale() {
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
                    "monitor": {"action":"set","key":{"kind":"custom","value":key}}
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
                    "project_id":"workspace",
                    "operation_id":uuid::Uuid::new_v4().to_string()
                })),
            )
            .await,
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let inbox = format!("/api/v1/sessions/{id}/inbox");

    let owner = fixture
        .state
        .auth
        .authenticate(&{
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                "cookie",
                format!("microcrab_session={}", fixture.token)
                    .parse()
                    .unwrap(),
            );
            headers
        })
        .unwrap();

    // 1. Enqueue first dialogue, emit non-final chunk in Turn 1, then close via /close.
    let first_receipt = body(
        send(
            &fixture,
            observe(&inbox, &key)
                .method("POST")
                .header("idempotency-key", uuid::Uuid::new_v4().to_string())
                .header("content-type", "application/json"),
            Body::from(r#"{"body":"topic one"}"#),
        )
        .await,
    )
    .await;
    let alias_one = first_receipt["dialogue_id"].as_str().unwrap().to_owned();
    client.steps.lock().unwrap().push_back(vec![microcrab_protocol::ToolCall {
        provider_metadata: None,
        id: "t1-nonfinal".into(),
        name: "reply_external_dialogue".into(),
        arguments: json!({"dialogue_id": alias_one, "message": "turn 1 progress", "is_final": false}),
    }]);
    client.steps.lock().unwrap().push_back(Vec::new());

    let reply_path_one = format!("{inbox}/dialogues/{alias_one}/reply");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = body(send(&fixture, observe(&reply_path_one, &key), Body::empty()).await).await;
            if snap["chunks"].as_array().is_some_and(|c| c.len() == 1) {
                assert_eq!(snap["status"], "consumed");
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let close_path = format!("{inbox}/replies/{alias_one}/close");
    let closed = send(
        &fixture,
        observe(&close_path, &key).method("POST"),
        Body::empty(),
    )
    .await;
    assert_eq!(closed.status(), StatusCode::OK);
    let closed_json = body(closed).await;
    assert_eq!(closed_json["status"], "closed");
    let after_close =
        body(send(&fixture, observe(&reply_path_one, &key), Body::empty()).await).await;
    assert_eq!(after_close["status"], "completed");

    let wait_idle = async || {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(view) = fixture.inspect(id).await
                    && view["session"]["status"] == "idle"
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    };
    wait_idle().await;

    // 2. User turn tries to reply to the closed dialogue -> dialogue_stale tool exception.
    client.steps.lock().unwrap().push_back(vec![microcrab_protocol::ToolCall {
        provider_metadata: None,
        id: "t2-stale-close".into(),
        name: "reply_external_dialogue".into(),
        arguments: json!({"dialogue_id": alias_one, "message": "late reply", "is_final": true}),
    }]);
    client.steps.lock().unwrap().push_back(Vec::new());
    let send_cmd: microcrab_protocol::application::Command = serde_json::from_value(json!({
        "v":1, "type":"command", "request_id":uuid::Uuid::new_v4().to_string(),
        "method":"turn.submit", "session_id":id, "params":{
            "input": microcrab_session::SessionInput::text("follow up"),
            "operation_id": uuid::Uuid::new_v4().to_string()
        }
    }))
    .unwrap();
    fixture.state.manager.command(&owner, &send_cmd).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if client
                .observed_tool_results
                .lock()
                .unwrap()
                .iter()
                .any(|item| item.contains("dialogue_finalized"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    // 3. Second dialogue: simulate SSE peer disconnect past grace window -> dialogue_stale.
    let second_receipt = body(
        send(
            &fixture,
            observe(&inbox, &key)
                .method("POST")
                .header("idempotency-key", uuid::Uuid::new_v4().to_string())
                .header("content-type", "application/json"),
            Body::from(r#"{"body":"topic two"}"#),
        )
        .await,
    )
    .await;
    let alias_two = second_receipt["dialogue_id"].as_str().unwrap().to_owned();
    client.steps.lock().unwrap().push_back(vec![microcrab_protocol::ToolCall {
        provider_metadata: None,
        id: "t3-nonfinal".into(),
        name: "reply_external_dialogue".into(),
        arguments: json!({"dialogue_id": alias_two, "message": "initial", "is_final": false}),
    }]);
    client.steps.lock().unwrap().push_back(Vec::new());
    let reply_path_two = format!("{inbox}/dialogues/{alias_two}/reply");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = body(send(&fixture, observe(&reply_path_two, &key), Body::empty()).await).await;
            if snap["chunks"].as_array().is_some_and(|c| c.len() == 1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    fixture.state.manager.mark_dialogue_disconnected_for_test(
        id,
        &alias_two,
        Duration::from_secs(31),
    );
    wait_idle().await;
    client.observed_tool_results.lock().unwrap().clear();
    client.steps.lock().unwrap().push_back(vec![microcrab_protocol::ToolCall {
        provider_metadata: None,
        id: "t4-stale-drop".into(),
        name: "reply_external_dialogue".into(),
        arguments: json!({"dialogue_id": alias_two, "message": "after disconnect", "is_final": true}),
    }]);
    client.steps.lock().unwrap().push_back(Vec::new());
    let send_cmd_two: microcrab_protocol::application::Command = serde_json::from_value(json!({
        "v":1, "type":"command", "request_id":uuid::Uuid::new_v4().to_string(),
        "method":"turn.submit", "session_id":id, "params":{
            "input": microcrab_session::SessionInput::text("follow up 2"),
            "operation_id": uuid::Uuid::new_v4().to_string()
        }
    }))
    .unwrap();
    fixture
        .state
        .manager
        .command(&owner, &send_cmd_two)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if client
                .observed_tool_results
                .lock()
                .unwrap()
                .iter()
                .any(|item| item.contains("dialogue_stale"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    fixture.state.manager.close().await.unwrap();
}
