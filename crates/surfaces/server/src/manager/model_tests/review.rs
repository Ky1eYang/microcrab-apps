//! Actual Ask review requests follow M3 Functional Decision / main wire target, including restore.
use super::*;

async fn review_provider() -> ProviderMock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let wire = Arc::new(Wire {
        requests: Mutex::new(vec![]),
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
    });
    let router = Router::new().route("/chat/completions", post(|HttpState(wire): HttpState<Arc<Wire>>, headers: HeaderMap, Json(body): Json<Value>| async move {
        let review = body.get("tools").is_none();
        // State injection also uses user wire messages. Locate the actual fixture
        // input rather than assuming the last wire message is a tool result.
        let messages = body["messages"].as_array().unwrap();
        let input = messages.iter().rposition(|message| message["role"] == "user" && message["content"].to_string().contains("private conversation seed"));
        let output = messages.iter().rposition(|message| message["role"] == "tool");
        let completed = matches!((input, output), (Some(input), Some(output)) if output > input);
        let message = if review {
            let reply = json!({
                "answers": {
                    "action_review": {
                        "type": "choice",
                        "selected": "allow_once"
                    }
                }
            })
            .to_string();
            json!({"role":"assistant","content":reply})
        } else if completed {
            json!({"role":"assistant","content":"Reviewed operation finished"})
        } else {
            json!({"role":"assistant","tool_calls":[{"id":format!("sleep-call-{}", uuid::Uuid::new_v4()),"type":"function","function":{"name":"sleep","arguments":"{\"time_ms\":1}"}}]})
        };
        let authorization = headers.get("authorization").unwrap().to_str().unwrap().to_owned();
        wire.requests.lock().unwrap().push((authorization, body));
        Json(json!({"choices":[{"message":message,"finish_reason":if review || completed {"stop"} else {"tool_calls"}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}))
    })).with_state(wire.clone());
    let worker = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    ProviderMock {
        endpoint,
        wire,
        worker,
    }
}

fn assert_review_wire(
    provider: &ProviderMock,
    model: &str,
    credential: &str,
    variant: Option<&str>,
    expected_inputs: &[&str],
) {
    let requests = provider.wire.requests.lock().unwrap();
    let reviews = requests
        .iter()
        .filter(|(_, body)| body.get("tools").is_none())
        .collect::<Vec<_>>();
    assert_eq!(reviews.len(), expected_inputs.len());
    for ((authorization, body), input) in reviews.into_iter().zip(expected_inputs) {
        assert_eq!(authorization, credential);
        assert_eq!(body["model"], model);
        assert_eq!(
            body.get("reasoning_effort").and_then(Value::as_str),
            variant
        );
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        let sys = messages[0]["content"].as_str().unwrap();
        assert!(sys.contains("microcrab-decision-generated/v1"));
        assert_eq!(messages[1]["role"], "user");
        let payload: Value = serde_json::from_str(messages[1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(payload["input"]["operation_kind"], "tool");
        assert_eq!(payload["input"]["tool_name"], "sleep");
        assert_eq!(payload["input"]["tool_arguments"], json!({"time_ms": 1}));
        assert_eq!(payload["input"]["latest_direct_user_text"], *input);
        assert_eq!(payload.to_string().matches("private conversation seed").count(), 1);
        assert!(!payload.to_string().contains("sleep-call-"));
        assert!(!payload.to_string().contains("future_grant"));
        let question = &payload["questions"]["action_review"];
        assert_eq!(question["type"], "choice");
        let labels = question["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|opt| opt["label"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            vec![
                "allow_once",
                "deny_unexpected_disclosure",
                "deny_unexpected_mutation",
                "deny_scope_exceeded",
                "deny_intent_conflict",
                "ask_uncertain",
            ]
        );
    }
}

async fn bind_review_executor(managed: &Arc<Managed>) {
    managed
        .client_tools
        .bind(
            "review-socket",
            &super::super::client_tools::BindRequest {
                client_id: "review-browser".into(),
                catalog_digest: managed.client_tools.snapshot().await.catalog_digest,
            },
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_review_uses_current_wire_model_after_selection_and_restore() {
    let root = tempfile::tempdir().unwrap();
    let a = review_provider().await;
    let b = review_provider().await;
    let config = config(root.path(), &a, &b);
    let manager = Manager::with_host(config.clone(), Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let managed = create(&manager).await;
    bind_review_executor(&managed).await;
    let id = managed.record.lock().await.id.clone();
    let principal = crate::auth::Principal::for_test("owner");
    let initial = commands::execute(
        &manager,
        &principal,
        &command("permission.get", Some(&id), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(initial["config"]["review"], true);
    assert!(initial["config"].get("review_model").is_none());
    assert!(manager.record("owner", &id).await.unwrap().review);
    // Select Ask without changing the creation default under test.
    commands::execute(
        &manager,
        &principal,
        &command(
            "permission.set",
            Some(&id),
            json!({
                "expected_revision":initial["revision"],
                "overrides":[{"tool":{"kind":"exact","value":"sleep"},"args":[],"action":"ask"}],
                "review":initial["config"]["review"]
            }),
        ),
    )
    .await
    .unwrap();
    submit(&manager, &managed, "private conversation seed first").await;
    assert!(!managed.session.has_continuation());
    assert_review_wire(
        &a,
        "model-a",
        "Bearer test-a",
        None,
        &["private conversation seed first"],
    );
    let revision = managed.record.lock().await.revision;
    select(
        &manager,
        &managed,
        revision,
        selection("b", "model-b", Some("high")),
    )
    .await
    .unwrap();
    submit(&manager, &managed, "private conversation seed second").await;
    assert!(!managed.session.has_continuation());
    assert_review_wire(
        &b,
        "model-b",
        "Bearer test-b",
        Some("high"),
        &["private conversation seed second"],
    );
    assert!(managed.session.messages().iter().all(|message| {
        !serde_json::to_string(message)
            .unwrap()
            .contains("allow_once")
    }));
    manager.close().await.unwrap();
    drop(managed);
    drop(manager);
    let reopened = Manager::with_host(config, Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let restored = reopened
        .active(reopened.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();
    bind_review_executor(&restored).await;
    let policy = restored.session.permission_controller().snapshot().unwrap();
    assert!(policy.config.review);
    submit(
        &reopened,
        &restored,
        "private conversation seed after restore",
    )
    .await;
    assert!(!restored.session.has_continuation());
    assert_review_wire(
        &a,
        "model-a",
        "Bearer test-a",
        None,
        &["private conversation seed first"],
    );
    assert_review_wire(
        &b,
        "model-b",
        "Bearer test-b",
        Some("high"),
        &[
            "private conversation seed second",
            "private conversation seed after restore",
        ],
    );
    drop(restored);
    reopened.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn action_review_prefers_functional_decision_over_generate_and_main() {
    let root = tempfile::tempdir().unwrap();
    let a = review_provider().await;
    let f = review_provider().await;
    let g = review_provider().await;
    let cfg_path = root.path().join("server.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_vec(&json!({
            "data_dir": root.path().join(".data"),
            "default_provider": "a",
            "providers": {
                "a": {"protocol": "openai-compatible", "endpoint": a.endpoint, "model": "model-a", "api_key": "test-a", "models": {"model-a": {"variants": ["high"]}}},
                "f": {"protocol": "openai-compatible", "endpoint": f.endpoint, "model": "model-f", "api_key": "test-f", "models": {"model-f": {"variants": ["low"]}}},
                "g": {"protocol": "openai-compatible", "endpoint": g.endpoint, "model": "model-g", "api_key": "test-g", "models": {"model-g": {"variants": ["high"]}}}
            },
            "auto_rename": false,
            "auth": {
                "issuer": "http://127.0.0.1:9900",
                "authorization_endpoint": "http://127.0.0.1:9900/authorize",
                "token_endpoint": "http://127.0.0.1:9900/token",
                "jwks_uri": "http://127.0.0.1:9900/jwks",
                "client_id": "test",
                "redirect_uri": "http://127.0.0.1:4096/api/auth/callback",
                "allowed_origins": ["http://127.0.0.1:4096"],
                "jwt_secret": "test-key-at-least-thirty-two-characters"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let config = Config::read(cfg_path).unwrap();
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([{"id": "project", "name": "Project", "root": root.path(), "owners": ["owner"]}]),
    );
    let manager = Manager::with_host(config, Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let principal = crate::auth::Principal::for_test("owner");
    super::super::settings::command(
        &manager,
        "owner",
        &command(
            "project.settings.set",
            None,
            json!({
                "project_id": "project",
                "expected_revision": 0,
                "overrides": {
                    "functional_generate": selection("f", "model-f", Some("low")),
                    "functional_decision": selection("g", "model-g", Some("high"))
                }
            }),
        ),
    )
    .await
    .unwrap();
    let created = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({"project_id": "project", "operation_id": uuid::Uuid::new_v4().to_string()}),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let managed = manager
        .active(manager.record("owner", &id).await.unwrap(), false)
        .await
        .unwrap();
    bind_review_executor(&managed).await;
    let initial = commands::execute(
        &manager,
        &principal,
        &command("permission.get", Some(&id), json!({})),
    )
    .await
    .unwrap();
    commands::execute(
        &manager,
        &principal,
        &command(
            "permission.set",
            Some(&id),
            json!({
                "expected_revision": initial["revision"],
                "overrides": [{"tool": {"kind": "exact", "value": "sleep"}, "args": [], "action": "ask"}],
                "review": true
            }),
        ),
    )
    .await
    .unwrap();
    submit(&manager, &managed, "private conversation seed third-provider").await;
    assert_review_wire(&a, "model-a", "Bearer test-a", None, &[]);
    assert_review_wire(&f, "model-f", "Bearer test-f", Some("low"), &[]);
    assert_review_wire(
        &g,
        "model-g",
        "Bearer test-g",
        Some("high"),
        &["private conversation seed third-provider"],
    );
    drop(managed);
    manager.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m8_action_review_runs_through_native_decision_protocols_without_generate_fallback() {
    use std::sync::atomic::{AtomicBool, Ordering};

    async fn native_decision_mock(
        path: &'static str,
        model_id: &'static str,
        expected_key_header: &'static str,
        expected_key_value: &'static str,
        fail: Arc<AtomicBool>,
    ) -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}{}", listener.local_addr().unwrap(), path);
        let reqs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let reqs_clone = reqs.clone();
        let router = Router::new()
            .route(
                path,
                post(
                    move |headers: HeaderMap, Json(body): Json<Value>| {
                        let reqs = reqs_clone.clone();
                        let fail = fail.clone();
                        async move {
                            assert_eq!(
                                headers.get(expected_key_header).and_then(|v| v.to_str().ok()),
                                Some(expected_key_value)
                            );
                            reqs.lock().unwrap().push(body);
                            if fail.load(Ordering::Acquire) {
                                return (
                                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                                    Json(json!({"error": {"message": "native decision down"}})),
                                );
                            }
                            let body_json = match path {
                                "/v1/decisions" => json!({
                                    "model": model_id,
                                    "answers": [{
                                        "name": "action_review",
                                        "type": "choice",
                                        "choice": "allow_once",
                                        "confidence": 0.96
                                    }]
                                }),
                                "/v1beta/decisions" => json!({
                                    "model": model_id,
                                    "answers": {
                                        "action_review": {
                                            "type": "choice",
                                            "choice": "allow_once",
                                            "confidence": 0.96
                                        }
                                    }
                                }),
                                _ => json!({
                                    "model": model_id,
                                    "results": {
                                        "action_review": {
                                            "type": "choice",
                                            "selected": "allow_once",
                                            "confidence": 0.96
                                        }
                                    }
                                }),
                            };
                            (axum::http::StatusCode::OK, Json(body_json))
                        }
                    },
                ),
            );
        let worker = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        (endpoint, reqs, worker)
    }

    let root = tempfile::tempdir().unwrap();
    let main_gen = review_provider().await;
    let fail = Arc::new(AtomicBool::new(false));
    let (sys_ep, sys_reqs, _sys_w) =
        native_decision_mock("/v1/systemone", "jev-1.14", "authorization", "Bearer key-sys", fail.clone()).await;
    let (oai_ep, oai_reqs, _oai_w) =
        native_decision_mock("/v1/decisions", "oai-dec", "authorization", "Bearer key-oai", fail.clone()).await;
    let (goo_ep, goo_reqs, _goo_w) =
        native_decision_mock("/v1beta/decisions", "g-dec", "x-goog-api-key", "key-goo", fail.clone()).await;

    let cfg_path = root.path().join("server.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_vec(&json!({
            "data_dir": root.path().join(".data"),
            "default_provider": "a",
            "providers": {
                "a": {"protocol": "openai-compatible", "endpoint": main_gen.endpoint, "model": "model-a", "api_key": "test-a"},
                "sys": {"protocol": "systemone", "endpoint": sys_ep, "model": "jev-1.14", "api_key": "key-sys"},
                "oai": {"protocol": "openai-decision", "endpoint": oai_ep, "model": "oai-dec", "api_key": "key-oai"},
                "goo": {"protocol": "google-decision", "endpoint": goo_ep, "model": "g-dec", "api_key": "key-goo", "auth": "native"}
            },
            "auto_rename": false,
            "auth": {
                "issuer": "http://127.0.0.1:9900",
                "authorization_endpoint": "http://127.0.0.1:9900/authorize",
                "token_endpoint": "http://127.0.0.1:9900/token",
                "jwks_uri": "http://127.0.0.1:9900/jwks",
                "client_id": "test",
                "redirect_uri": "http://127.0.0.1:4096/api/auth/callback",
                "allowed_origins": ["http://127.0.0.1:4096"],
                "jwt_secret": "test-key-at-least-thirty-two-characters"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let cfg = Config::read(cfg_path).unwrap();
    crate::project::seed_test_projects(
        &cfg.data_dir,
        json!([{"id": "project", "name": "Project", "root": root.path(), "owners": ["owner"]}]),
    );
    let manager = Manager::with_host(cfg, Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let principal = crate::auth::Principal::for_test("owner");
    let created = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({"project_id": "project", "operation_id": uuid::Uuid::new_v4().to_string()}),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let managed = manager
        .active(manager.record("owner", &id).await.unwrap(), false)
        .await
        .unwrap();
    bind_review_executor(&managed).await;
    let initial = commands::execute(
        &manager,
        &principal,
        &command("permission.get", Some(&id), json!({})),
    )
    .await
    .unwrap();
    commands::execute(
        &manager,
        &principal,
        &command(
            "permission.set",
            Some(&id),
            json!({
                "expected_revision": initial["revision"],
                "overrides": [{"tool": {"kind": "exact", "value": "sleep"}, "args": [], "action": "ask"}],
                "review": true
            }),
        ),
    )
    .await
    .unwrap();

    for (rev, prov, model_id, reqs) in [
        (0u64, "sys", "jev-1.14", &sys_reqs),
        (1u64, "oai", "oai-dec", &oai_reqs),
        (2u64, "goo", "g-dec", &goo_reqs),
    ] {
        super::super::settings::command(
            &manager,
            "owner",
            &command(
                "session.settings.set",
                Some(&id),
                json!({
                    "expected_revision": rev,
                    "overrides": {
                        "functional_decision": selection(prov, model_id, None),
                        "permissions": [{"tool": {"kind": "exact", "value": "sleep"}, "args": [], "action": "ask"}],
                        "review": true
                    }
                }),
            ),
        )
        .await
        .unwrap();
        submit(&manager, &managed, &format!("private conversation seed {prov}")).await;
        assert_eq!(reqs.lock().unwrap().len(), 1, "expected 1 native review hit for {prov}");
        let epoch = managed.session.state().epoch_id;
        let audit = commands::execute(
            &manager,
            &principal,
            &command(
                "audit.requests",
                Some(&id),
                json!({"epoch":epoch,"internal_assistants":true}),
            ),
        )
        .await
        .unwrap();
        let row = audit["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|attempt| {
                attempt["decision"]["backend"] == "native"
                    && attempt["decision"]["model"] == model_id
            })
            .expect("the dispatched native decision must appear in Trajectory discovery");
        let detail = commands::execute(
            &manager,
            &principal,
            &command(
                "audit.requests",
                Some(&id),
                json!({
                    "epoch":epoch, "subagent":row["subagent"], "request_hash":row["request_hash"]
                }),
            ),
        )
        .await
        .unwrap();
        let attempt = &detail["attempts"][0];
        assert_eq!(
            serde_json::from_str::<Value>(attempt["sent_request"].as_str().unwrap()).unwrap(),
            reqs.lock().unwrap()[0]
        );
        assert!(
            attempt["response_raw"]
                .as_str()
                .unwrap()
                .contains("allow_once")
        );
        assert_eq!(
            attempt["decision"]["question_ids"],
            json!(["action_review"])
        );
    }
    // Zero Generate review hits (every main_gen request must have `tools`).
    assert!(
        main_gen
            .wire
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|(_, body)| body.get("tools").is_some()),
        "native Decision action_review must never call Generate review"
    );

    // Native Decision failure during action_review must NOT fall back to main_gen.
    fail.store(true, Ordering::Release);
    let op = uuid::Uuid::new_v4().to_string();
    {
        let _gate = managed.commands.lock().await;
        commands::submit(
            &manager,
            managed.clone(),
            &command(
                "turn.submit",
                Some(&id),
                json!({
                    "operation_id": op,
                    "input": microcrab_session::SessionInput::text("private conversation seed fail")
                }),
            ),
        )
        .await
        .unwrap();
    }
    for _ in 0..40 {
        if goo_reqs.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(goo_reqs.lock().unwrap().len(), 2);
    if let Some(worker) = managed.worker.lock().await.take() {
        worker.abort();
    }
    assert!(
        main_gen
            .wire
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|(_, body)| body.get("tools").is_some()),
        "failed Native Decision action_review must never fall back to Generate"
    );

    drop(managed);
    manager.close().await.unwrap();
}
