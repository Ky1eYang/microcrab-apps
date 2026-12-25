use super::*;
const BASE: &str = "/api/v1/projects/workspace/external-speakers";

fn a2a_rpc_body(id: Value, method: &str, params: Value) -> Body {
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

fn a2a_text_message(message_id: &str, text: &str, context_id: Option<&str>) -> Value {
    let mut msg = json!({
        "kind": "message",
        "role": "user",
        "messageId": message_id,
        "parts": [{ "kind": "text", "text": text }]
    });
    if let Some(ctx) = context_id {
        msg["contextId"] = json!(ctx);
    }
    msg
}

#[tokio::test]
async fn a2a_checks_supplied_origin_before_bearer_and_returns_404_on_auth_failure() {
    let fixture = Fixture::new(false).await;
    let key = "a".repeat(43);
    for (method, uri) in [
        (
            "GET",
            "/api/v1/a2a/sessions/absent/.well-known/agent-card.json",
        ),
        ("POST", "/api/v1/a2a/sessions/absent"),
    ] {
        for origin in [
            None,
            Some("http://127.0.0.1:4096"),
            Some("https://untrusted.example"),
        ] {
            let mut request = Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", format!("Bearer {key}"));
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            let request = if method == "POST" {
                // Intentionally malformed JSON to prove auth/404 runs BEFORE body parsing.
                request
                    .header("content-type", "application/json")
                    .body(Body::from("{malformed"))
                    .unwrap()
            } else {
                request.body(Body::empty()).unwrap()
            };
            let response = fixture.router.clone().oneshot(request).await.unwrap();
            let expected = if origin == Some("https://untrusted.example") {
                StatusCode::FORBIDDEN
            } else {
                // Absent/allowed Origin reaches bearer/session gate -> unified 404 anti-enumeration.
                StatusCode::NOT_FOUND
            };
            assert_eq!(response.status(), expected, "{method} Origin={origin:?}");
            let response = body(response).await;
            assert_eq!(
                response["error"]["code"],
                if expected == StatusCode::FORBIDDEN {
                    "origin_not_allowed"
                } else {
                    "not_found"
                },
                "{method} Origin={origin:?}"
            );
        }
    }
    fixture.state.manager.close().await.unwrap();
}

struct InboxClient;
#[async_trait::async_trait]
impl microcrab_session::Client for InboxClient {
    async fn complete(
        &self,
        _: &microcrab_generate_transport::Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        Ok(microcrab_protocol::Response {
            provider_metadata: None,
            content: "inbox fixture completed".into(),
            tool_calls: vec![],
            usage: Default::default(),
        })
    }
}

#[tokio::test]
async fn a2a_card_rpc_idempotency_security_and_retired_routes() {
    let fixture = Fixture::with_client(true, Some(Arc::new(InboxClient))).await;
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
    let key = "a".repeat(43);
    let other = "b".repeat(43);
    let set = async |revision: u64, enabled: bool| {
        let response = fixture
            .request(
                "PUT",
                BASE,
                Some(json!({
                    "operation_id": uuid::Uuid::new_v4().to_string(),
                    "expected_revision": revision,
                    "enabled": enabled,
                    "speakers": {
                        "monitor": {"action": "set", "key": {"kind": "custom", "value": key}},
                        "other": {"action": "set", "key": {"kind": "custom", "value": other}}
                    }
                })),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    };

    let card_uri = format!("/api/v1/a2a/sessions/{id}/.well-known/agent-card.json");
    let rpc_uri = format!("/api/v1/a2a/sessions/{id}");

    // 1. Project toggle disabled -> unified 404 for card & rpc (even with valid bearer or owner cookie).
    let unauth_card = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&card_uri)
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_card.status(), StatusCode::NOT_FOUND);

    // Enable project external messaging.
    set(0, true).await;

    // 2. Owner cookie alone is NEVER accepted on A2A routes -> unified 404.
    let cookie_card = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&card_uri)
                .header("cookie", format!("microcrab_session={}", fixture.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_card.status(), StatusCode::NOT_FOUND);

    // 3. Valid speaker Bearer retrieves standard A2A v0.3.0 AgentCard.
    let card_resp = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&card_uri)
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(card_resp.status(), StatusCode::OK);
    let card = body(card_resp).await;
    assert_eq!(card["protocolVersion"], "0.3.0");
    assert_eq!(card["preferredTransport"], "JSONRPC");
    assert_eq!(card["supportsAuthenticatedExtendedCard"], false);
    assert_eq!(card["capabilities"]["streaming"], true);
    assert_eq!(card["capabilities"]["pushNotifications"], false);
    assert_eq!(card["capabilities"]["stateTransitionHistory"], false);
    assert_eq!(card["defaultInputModes"], json!(["text/plain"]));
    assert_eq!(card["defaultOutputModes"], json!(["text/plain"]));
    assert_eq!(
        card["url"],
        format!("http://127.0.0.1:4096/api/v1/a2a/sessions/{id}")
    );

    // 4. All five retired /inbox* routes return HTTP 404.
    let op = uuid::Uuid::new_v4().to_string();
    for (method, retired_uri) in [
        ("POST", format!("/api/v1/sessions/{id}/inbox")),
        ("GET", format!("/api/v1/sessions/{id}/inbox")),
        (
            "GET",
            format!("/api/v1/sessions/{id}/inbox/operations/{op}"),
        ),
        (
            "GET",
            format!("/api/v1/sessions/{id}/inbox/dialogues/0123abcd/reply"),
        ),
        (
            "POST",
            format!("/api/v1/sessions/{id}/inbox/replies/0123abcd/close"),
        ),
    ] {
        let resp = fixture
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(&retired_uri)
                    .header("authorization", format!("Bearer {key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "retired {method} {retired_uri}"
        );
    }

    let post_rpc = |bearer: &str, req_body: Body| {
        let router = fixture.router.clone();
        let uri = rpc_uri.clone();
        let auth = format!("Bearer {bearer}");
        async move {
            router
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header("authorization", auth)
                        .header("content-type", "application/json")
                        .body(req_body)
                        .unwrap(),
                )
                .await
                .unwrap()
        }
    };

    // 5. JSON-RPC error code matrix (-32700, -32600, -32601, -32602, -32001, -32002, -32003, -32004, -32005).
    let parse_err = body(post_rpc(&key, Body::from("{not-json")).await).await;
    assert_eq!(parse_err["error"]["code"], -32700);

    let invalid_req = body(
        post_rpc(
            &key,
            Body::from(r#"{"jsonrpc":"1.0","id":1,"method":"tasks/get"}"#),
        )
        .await,
    )
    .await;
    assert_eq!(invalid_req["error"]["code"], -32600);

    let no_method =
        body(post_rpc(&key, a2a_rpc_body(json!(2), "unknown/method", json!({}))).await).await;
    assert_eq!(no_method["error"]["code"], -32601);

    let wrong_ctx = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!(3),
                "message/send",
                json!({ "message": a2a_text_message("m-ctx", "hello", Some("other-session")) }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(wrong_ctx["error"]["code"], -32602);

    let non_text = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!(4),
                "message/send",
                json!({
                    "message": {
                        "kind": "message",
                        "role": "user",
                        "messageId": "m-file",
                        "parts": [{ "kind": "file", "file": { "uri": "https://example.com/a.bin" } }]
                    }
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(non_text["error"]["code"], -32005);

    let empty_parts = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!(5),
                "message/send",
                json!({
                    "message": {
                        "kind": "message",
                        "role": "user",
                        "messageId": "m-empty",
                        "parts": []
                    }
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(empty_parts["error"]["code"], -32005);

    let bad_output_mode = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!(6),
                "message/send",
                json!({
                    "message": a2a_text_message("m-mode", "hello", Some(id)),
                    "configuration": { "acceptedOutputModes": ["image/png"] }
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(bad_output_mode["error"]["code"], -32005);

    let with_task_id = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!(7),
                "message/send",
                json!({
                    "message": {
                        "kind": "message",
                        "role": "user",
                        "messageId": "m-tid",
                        "taskId": "0123abcd",
                        "parts": [{ "kind": "text", "text": "hello" }]
                    }
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(with_task_id["error"]["code"], -32004);

    let with_push = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!(8),
                "message/send",
                json!({
                    "message": a2a_text_message("m-push", "hello", Some(id)),
                    "configuration": { "pushNotificationConfig": { "url": "https://example.com/hook" } }
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(with_push["error"]["code"], -32003);

    let push_method = body(
        post_rpc(
            &key,
            a2a_rpc_body(json!(9), "tasks/pushNotificationConfig/set", json!({})),
        )
        .await,
    )
    .await;
    assert_eq!(push_method["error"]["code"], -32003);

    let cancel_err = body(
        post_rpc(
            &key,
            a2a_rpc_body(json!(10), "tasks/cancel", json!({ "id": "0123abcd" })),
        )
        .await,
    )
    .await;
    assert_eq!(cancel_err["error"]["code"], -32002);

    let missing_task = body(
        post_rpc(
            &key,
            a2a_rpc_body(json!(11), "tasks/get", json!({ "id": "0123abcd" })),
        )
        .await,
    )
    .await;
    assert_eq!(missing_task["error"]["code"], -32001);

    // 6. message/send with blocking=true settles and exposes no_reply_invoked; deterministic UUIDv5 replay returns same Task.id.
    let sent = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!("send-1"),
                "message/send",
                json!({
                    "message": a2a_text_message("msg-deterministic-1", "sensitive external text", Some(id)),
                    "configuration": { "blocking": true }
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(sent["jsonrpc"], "2.0");
    assert_eq!(sent["id"], "send-1");
    let task = &sent["result"];
    assert_eq!(task["kind"], "task");
    assert_eq!(task["contextId"], id);
    let task_id = task["id"].as_str().unwrap();
    assert_eq!(task_id.len(), 8);
    assert_eq!(task["status"]["state"], "completed");
    assert_eq!(
        task["status"]["metadata"]["microcrab_reason"],
        "no_reply_invoked"
    );
    assert_eq!(task["artifacts"], json!([]));

    // Idempotent replay with same messageId returns the exact same Task.id.
    let replayed = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!("send-1-replay"),
                "message/send",
                json!({
                    "message": a2a_text_message("msg-deterministic-1", "sensitive external text", Some(id))
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(replayed["result"]["id"], task_id);

    // Same messageId with different text -> idempotency conflict (-32602).
    let conflict = body(
        post_rpc(
            &key,
            a2a_rpc_body(
                json!("send-1-conflict"),
                "message/send",
                json!({
                    "message": a2a_text_message("msg-deterministic-1", "different text", Some(id))
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(conflict["error"]["code"], -32602);

    // 7. tasks/get succeeds for initiating speaker, returns -32001 for other speaker, 404 for unknown bearer.
    let got = body(
        post_rpc(
            &key,
            a2a_rpc_body(json!("get-1"), "tasks/get", json!({ "id": task_id })),
        )
        .await,
    )
    .await;
    assert_eq!(got["result"]["id"], task_id);
    assert_eq!(got["result"]["status"]["state"], "completed");

    let cross_speaker = body(
        post_rpc(
            &other,
            a2a_rpc_body(json!("get-2"), "tasks/get", json!({ "id": task_id })),
        )
        .await,
    )
    .await;
    assert_eq!(cross_speaker["error"]["code"], -32001);

    let bad_bearer = post_rpc(
        &"c".repeat(43),
        a2a_rpc_body(json!("get-3"), "tasks/get", json!({ "id": task_id })),
    )
    .await;
    assert_eq!(bad_bearer.status(), StatusCode::NOT_FOUND);

    // 8. Rotating key (even with identical literal bytes) creates a new credential incarnation -> -32001 on old task.
    set(1, true).await;
    let rotated = body(
        post_rpc(
            &key,
            a2a_rpc_body(json!("get-4"), "tasks/get", json!({ "id": task_id })),
        )
        .await,
    )
    .await;
    assert_eq!(rotated["error"]["code"], -32001);

    // 9. Disabling project toggle immediately rejects Card and RPC with 404.
    set(2, false).await;
    let disabled_rpc = post_rpc(
        &key,
        a2a_rpc_body(json!("get-5"), "tasks/get", json!({ "id": task_id })),
    )
    .await;
    assert_eq!(disabled_rpc.status(), StatusCode::NOT_FOUND);

    fixture.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn speaker_http_management_is_owner_authenticated_redacted_and_reconcilable() {
    let fixture = Fixture::new(false).await;
    let operation = uuid::Uuid::new_v4().to_string();
    let write = json!({"operation_id":operation,"expected_revision":0,"enabled":true,"speakers":{"monitor":{"action":"set","key":{"kind":"generated"}}}});
    let unauthenticated = fixture
        .router
        .clone()
        .oneshot(Request::builder().uri(BASE).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let no_origin = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(BASE)
                .header("cookie", format!("microcrab_session={}", fixture.token))
                .header("content-type", "application/json")
                .body(Body::from(write.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(no_origin.status(), StatusCode::FORBIDDEN);
    let initial = body(fixture.request("GET", BASE, None).await).await;
    assert_eq!(initial["revision"], 0);
    assert_eq!(initial["enabled"], false);
    assert_eq!(initial["disabled_reason"], "project_disabled");
    let missing_enabled = fixture
        .request(
            "PUT",
            BASE,
            Some(json!({
                "operation_id":operation,"expected_revision":0,"speakers":{}
            })),
        )
        .await;
    assert_eq!(missing_enabled.status(), StatusCode::BAD_REQUEST);
    let response = fixture.request("PUT", BASE, Some(write.clone())).await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body(response).await;
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["enabled"], true);
    assert!(saved.get("disabled_reason").is_none());
    let retry = body(fixture.request("PUT", BASE, Some(write)).await).await;
    assert_eq!(saved, retry);
    let receipt = fixture
        .request("GET", &format!("{BASE}/operations/{operation}"), None)
        .await;
    assert_eq!(receipt.status(), StatusCode::OK);
    assert_eq!(body(receipt).await, saved);
    let switched = fixture
        .request(
            "PUT",
            BASE,
            Some(json!({
                "operation_id":operation,"expected_revision":0,"enabled":false,
                "speakers":{"monitor":{"action":"set","key":{"kind":"generated"}}}
            })),
        )
        .await;
    assert_eq!(switched.status(), StatusCode::CONFLICT);
    assert_eq!(body(switched).await["error"]["code"], "operation_conflict");
    let unknown = fixture
        .request(
            "GET",
            &format!("{BASE}/operations/{}", uuid::Uuid::new_v4()),
            None,
        )
        .await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(unknown).await["error"]["code"], "operation_not_found");
    let reveal = fixture
        .request(
            "POST",
            &format!("{BASE}/key"),
            Some(json!({"identity":"monitor"})),
        )
        .await;
    assert_eq!(reveal.status(), StatusCode::OK);
    let reveal = body(reveal).await;
    let secret = reveal["key"].as_str().unwrap();
    assert_eq!(secret.len(), 43);
    assert!(!saved.to_string().contains(secret));
    assert!(
        !body(fixture.request("GET", BASE, None).await)
            .await
            .to_string()
            .contains(secret)
    );
    let intruder = fixture.state.auth.login_for_test("intruder");
    let forbidden = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("{BASE}/key"))
                .header("cookie", format!("microcrab_session={intruder}"))
                .header("origin", "http://127.0.0.1:4096")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"identity":"monitor"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::NOT_FOUND);
    assert!(!body(forbidden).await.to_string().contains(secret));
    let duplicate = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(BASE)
                .header("cookie", format!("microcrab_session={}", fixture.token))
                .header("origin", "http://127.0.0.1:4096")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"expected_revision":1,"expected_revision":0,"speakers":{}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::BAD_REQUEST);
    // The A2A endpoint rejects ambient owner cookies with unified HTTP 404.
    let a2a = fixture
        .request("POST", "/api/v1/a2a/sessions/absent", Some(json!({})))
        .await;
    assert_eq!(a2a.status(), StatusCode::NOT_FOUND);
    fixture.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn project_toggle_changes_provider_catalog_without_replacing_browser_tools() {
    struct Capture(tokio::sync::mpsc::UnboundedSender<microcrab_generate_transport::Content>);
    #[async_trait::async_trait]
    impl microcrab_session::Client for Capture {
        async fn complete(
            &self,
            content: &microcrab_generate_transport::Content,
            _: &dyn microcrab_auditor::Auditor,
            _: &dyn microcrab_auditor::VariableView,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
            self.0.send(content.clone()).unwrap();
            Ok(microcrab_protocol::Response {
                provider_metadata: None,
                content: "catalog capture".into(),
                tool_calls: vec![],
                usage: Default::default(),
            })
        }
    }
    let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let fixture = Fixture::with_client(true, Some(Arc::new(Capture(sent)))).await;
    let browser_tool = |name: &str| {
        json!({
            "name":name,"description":"Browser tool","parameters":{"type":"object","additionalProperties":false}
        })
    };
    let create = async |name: &str| {
        fixture
            .request(
                "POST",
                "/api/v1/sessions",
                Some(json!({
                    "project_id":"workspace", "operation_id":uuid::Uuid::new_v4().to_string(),
                    "client_tools":[browser_tool(name)]
                })),
            )
            .await
    };
    for reserved in ["reply_external_dialogue", "reply_external_speaker"] {
        assert_eq!(create(reserved).await.status(), StatusCode::BAD_REQUEST);
    }
    let created = create("browser_before").await;
    assert_eq!(created.status(), StatusCode::OK);
    let created = body(created).await;
    let id = created["id"].as_str().unwrap();
    let owner = crate::auth::Principal::for_test(&fixture.owner_of(&fixture.token));
    let toggle =
        async |revision, enabled| {
            let response = fixture.request("PUT", BASE, Some(json!({
            "operation_id":uuid::Uuid::new_v4().to_string(),"expected_revision":revision,
            "enabled":enabled,"speakers":{}
        }))).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(body(response).await["enabled"], enabled);
        };
    let submit = async |requests: &mut tokio::sync::mpsc::UnboundedReceiver<
        microcrab_generate_transport::Content,
    >| {
        let command = serde_json::from_value(json!({
            "v":1,"type":"command","request_id":uuid::Uuid::new_v4().to_string(),
            "method":"turn.submit","session_id":id,"params":{
                "operation_id":uuid::Uuid::new_v4().to_string(),"input":microcrab_session::SessionInput::text("catalog boundary")
            }
        })).unwrap();
        fixture
            .state
            .manager
            .command(&owner, &command)
            .await
            .unwrap();
        let content = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if fixture.inspect(id).await.unwrap()["session"]["status"] == "idle" {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        content
    };
    let off = submit(&mut requests).await;
    toggle(0, true).await;
    let on = submit(&mut requests).await;
    assert!(on.epoch > off.epoch);
    let expected_revision = fixture.inspect(id).await.unwrap()["session"]["revision"]
        .as_u64()
        .unwrap();
    let session_speakers = format!("/api/v1/sessions/{id}/external-speakers");
    let overridden = fixture.request("PUT", &session_speakers, Some(json!({
        "operation_id":uuid::Uuid::new_v4().to_string(),"expected_revision":1,"enabled":false,"speakers":{}
    }))).await;
    assert_eq!(overridden.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        body(fixture.request("GET", &session_speakers, None).await).await["enabled"],
        true
    );
    let replaced = fixture
        .request(
            "POST",
            &format!("/api/v1/sessions/{id}/client-tools"),
            Some(json!({
                "expected_revision":expected_revision,"definitions":[browser_tool("browser_after")]
            })),
        )
        .await;
    assert_eq!(replaced.status(), StatusCode::OK);
    let on_after_edit = submit(&mut requests).await;
    toggle(1, false).await;
    let off_again = submit(&mut requests).await;
    assert!(off_again.epoch > on_after_edit.epoch);
    for (capture, enabled, browser) in [
        (off, false, "browser_before"),
        (on, true, "browser_before"),
        (on_after_edit, true, "browser_after"),
        (off_again, false, "browser_after"),
    ] {
        assert_eq!(
            capture
                .tools
                .iter()
                .any(|tool| tool.name == "reply_external_dialogue"),
            enabled
        );
        assert!(
            !capture
                .tools
                .iter()
                .any(|tool| tool.name == "reply_external_speaker")
        );
        assert!(capture.tools.iter().any(|tool| tool.name == browser));
    }
    assert!(
        requests.try_recv().is_err(),
        "settings changes do not issue provider requests"
    );
    fixture.state.manager.close().await.unwrap();
}
