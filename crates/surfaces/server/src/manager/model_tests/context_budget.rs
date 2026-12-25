//! Provider request byte limits and parallel tool rounds through the assembled Server.
use super::*;
use microcrab_auditor::Auditor;
use std::time::Duration;

async fn wait_retry(managed: &Managed) -> Value {
    let mut events = managed.hub.subscribe().receiver;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snapshot = managed.hub.snapshot();
            if snapshot["session"]["retry_ready"] == true
                && snapshot["session"]["retry_operation_id"].is_string()
            {
                break snapshot;
            }
            events.recv().await.unwrap();
        }
    })
    .await
    .expect("pre-effect failure publishes retry identity")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_request_byte_limit_preserves_failure_receipt_and_pinned_retry() {
    const LEGACY_CONTEXT_BYTES: usize = 1024;
    const REQUEST_CAP: u64 = 6144;
    let text = format!("provider request fixture {}", "\"\n".repeat(2048));
    assert!(text.len() > LEGACY_CONTEXT_BYTES);
    assert!((text.len() as u64) < REQUEST_CAP);
    assert!(serde_json::to_vec(&text).unwrap().len() as u64 > REQUEST_CAP);

    for method in ["turn.submit", "turn.queue"] {
        let root = tempfile::tempdir().unwrap();
        let a = raw_body_provider().await;
        let b = provider(1).await;
        config(root.path(), &a, &b);
        let path = root.path().join("server.json");
        let config = provider_request_cap(&path, REQUEST_CAP);
        let manager = Manager::with_host(config.clone(), Arc::new(crate::noop::NoopHost))
            .await
            .unwrap();
        let managed = create(&manager).await;
        let id = managed.record.lock().await.id.clone();
        let route = managed.routing.selection();
        let route_witness = managed.routing.witness();
        let mut checkpoint = managed.session.checkpoint().await.unwrap();
        checkpoint.state.limits.max_context_bytes = LEGACY_CONTEXT_BYTES;
        checkpoint.context.max_bytes = LEGACY_CONTEXT_BYTES;
        manager.close().await.unwrap();
        drop(managed);
        drop(manager);

        let (storage, journal, _) = storage_fixture::reopen_journal(&config, "owner", &id).await;
        journal
            .prepare_model_route(route.clone(), Some(route_witness))
            .await;
        microcrab_session::Journal::commit(&journal, checkpoint)
            .await
            .unwrap();
        storage_fixture::close_journal(storage, journal).await;

        let manager = Manager::with_host(config, Arc::new(crate::noop::NoopHost))
            .await
            .unwrap();
        let managed = manager
            .active(manager.record("owner", &id).await.unwrap(), true)
            .await
            .unwrap();
        let checkpoint =
            serde_json::to_value(managed.journal.head_recover().await.unwrap().unwrap()).unwrap();
        assert_eq!(checkpoint["context"]["max_bytes"], LEGACY_CONTEXT_BYTES);
        assert_eq!(
            checkpoint["state"]["limits"]["max_context_bytes"],
            LEGACY_CONTEXT_BYTES
        );
        assert_eq!(
            managed.session.context_snapshot().unwrap().max_bytes,
            LEGACY_CONTEXT_BYTES
        );

        let owner = crate::auth::Principal::for_test("owner");
        let submitted_id = uuid::Uuid::new_v4().to_string();
        let admission = manager
            .command(
                &owner,
                &command(
                    method,
                    Some(&id),
                    json!({
                        "operation_id":submitted_id,
                        "input":microcrab_session::SessionInput::text(text.as_str()),
                    }),
                ),
            )
            .await
            .unwrap();
        assert_eq!(admission["id"], submitted_id);
        assert_eq!(admission["method"], method);
        if method == "turn.submit" {
            assert_eq!(admission["status"], "accepted");
            join_turn_worker(&managed).await;
        } else {
            assert_eq!(admission["status"], "completed");
            assert_eq!(
                admission["result"],
                json!({"admitted":true,"storage":"session_memory"})
            );
        }

        let snapshot = wait_retry(&managed).await;
        let failure_id = snapshot["session"]["retry_operation_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let failure = manager
            .directory
            .get_operation("owner", &failure_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failure.status, "failed");
        if method == "turn.submit" {
            assert_eq!(failure.id, submitted_id);
            assert_eq!(failure.method, "turn.submit");
        } else {
            assert_ne!(failure.id, submitted_id);
            assert_eq!(failure.method, "turn.inbox");
        }
        let result = failure.result.unwrap();
        let required = result["error"]["details"]["required_bytes"]
            .as_u64()
            .unwrap();
        assert!(required > REQUEST_CAP);
        let error = json!({
            "code":"request_too_large",
            "message":"Provider request byte budget exceeded",
            "retryable":false,
            "details":{
                "reason":"provider_request", "pre_effect":true, "sent":false,
                "required_bytes":required, "budget_bytes":REQUEST_CAP,
            },
        });
        assert_eq!(result["error"], error);
        assert_eq!(result["retry_ready"], true);
        assert!(result["retry_witness"].is_string());
        assert!(result["partial_output"].is_null());
        assert_failure_projection(&snapshot, &failure_id, &error);
        assert!(managed.session.retry_ready());
        assert!(!managed.flags.faulted.load(Ordering::Acquire));
        assert!(managed.session.execution_snapshots().is_empty());
        assert!(a.wire.requests.lock().unwrap().is_empty());
        assert!(b.wire.requests.lock().unwrap().is_empty());

        let failure_cursor = managed.journal.cursor().await;
        let head = managed.journal.head_recover().await.unwrap().unwrap();
        assert!(head.continuation.as_ref().unwrap().request_prepared);
        let head = serde_json::to_value(head).unwrap();
        let chosen = selection("b", "model-b", Some("high"));
        let revision = managed.record.lock().await.revision;
        let pending = select(&manager, &managed, revision, chosen.clone())
            .await
            .unwrap();
        assert_eq!(pending["session"]["model_selection"], json!(chosen));
        assert_eq!(pending["session"]["applied_model_selection"], json!(route));
        assert_eq!(pending["session"]["turn_model_selection"], json!(route));
        assert_eq!(pending["session"]["pending_model_change"], true);
        assert_eq!(managed.journal.cursor().await, failure_cursor);
        manager.close().await.unwrap();
        drop(managed);
        drop(manager);

        // Restoring A preserves the exact route while permitting its updated cap.
        let config = provider_request_cap(&path, required);
        let manager = Manager::with_host(config, Arc::new(crate::noop::NoopHost))
            .await
            .unwrap();
        let record = manager.record("owner", &id).await.unwrap();
        let offline = manager.inspect(&record).await.unwrap();
        assert_failure_projection(&offline, &failure_id, &error);
        let managed = manager.active(record, true).await.unwrap();
        assert_eq!(managed.routing.selection(), route);
        assert_eq!(managed.journal.cursor().await, failure_cursor);
        let restored_head = managed.journal.head_recover().await.unwrap().unwrap();
        assert_eq!(serde_json::to_value(restored_head).unwrap(), head);
        assert!(a.wire.requests.lock().unwrap().is_empty());
        assert!(b.wire.requests.lock().unwrap().is_empty());

        let retry_id = uuid::Uuid::new_v4().to_string();
        let retry = manager
            .command(
                &owner,
                &command(
                    "turn.retry",
                    Some(&id),
                    json!({"operation_id":retry_id,"failed_operation_id":failure_id}),
                ),
            )
            .await
            .unwrap();
        assert_eq!(retry["status"], "accepted");
        assert_eq!(retry["result"]["retry_of_operation_id"], failure_id);
        join_turn_worker(&managed).await;
        let settled_retry = manager
            .directory
            .get_operation("owner", &retry_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settled_retry.status, "completed");
        assert_eq!(
            settled_retry.result.unwrap()["retry_of_operation_id"],
            failure_id
        );
        assert!(!managed.session.retry_ready());
        assert_eq!(managed.routing.selection(), route);
        {
            let requests = a.wire.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            let (authorization, raw_body) = &requests[0];
            assert_eq!(authorization, "Bearer test-a");
            let raw_body = raw_body.as_str().unwrap();
            assert_eq!(raw_body.len() as u64, required);
            let body: Value = serde_json::from_str(raw_body).unwrap();
            assert_eq!(body["model"], "model-a");
            let original_input_count: usize = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "user")
                .filter_map(|message| message["content"].as_str())
                .map(|content| content.matches(text.as_str()).count())
                .sum();
            assert_eq!(original_input_count, 1);
        }
        assert!(b.wire.requests.lock().unwrap().is_empty());

        let epoch = managed.session.state().epoch_id;
        submit(&manager, &managed, "fresh input after recovered request").await;
        assert_eq!(managed.routing.selection(), chosen);
        assert!(managed.session.state().epoch_id > epoch);
        assert!(!managed.session.retry_ready());
        assert!(!managed.flags.faulted.load(Ordering::Acquire));
        assert_eq!(a.wire.requests.lock().unwrap().len(), 1);
        {
            let requests = b.wire.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].0, "Bearer test-b");
            assert_eq!(requests[0].1["model"], "model-b");
            assert_eq!(requests[0].1["reasoning_effort"], "high");
        }
        manager.close().await.unwrap();
    }
}

fn provider_request_cap(path: &std::path::Path, cap: u64) -> Config {
    let mut settings: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    settings["storage"] = json!("file");
    settings["providers"]["a"]["max_request_bytes"] = json!(cap);
    std::fs::write(path, serde_json::to_vec(&settings).unwrap()).unwrap();
    Config::read(path).unwrap()
}

async fn join_turn_worker(managed: &Managed) {
    let worker = managed.worker.lock().await.take().unwrap();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("turn worker settles")
        .unwrap();
}

fn assert_failure_projection(snapshot: &Value, failure_id: &str, error: &Value) {
    assert_eq!(snapshot["session"]["retry_operation_id"], failure_id);
    let operation = snapshot["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["id"] == failure_id)
        .unwrap();
    assert_eq!(&operation["result"]["error"], error);
    assert!(operation["result"].get("retry_witness").is_none());
}

async fn raw_body_provider() -> ProviderMock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let wire = Arc::new(Wire {
        requests: Mutex::new(vec![]),
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
    });
    let router = Router::new()
        .route("/chat/completions", post(
            |HttpState(wire): HttpState<Arc<Wire>>, headers: HeaderMap, body: axum::body::Bytes| async move {
                let authorization = headers["authorization"].to_str().unwrap().to_owned();
                // Keep the exact JSON string for byte counts instead of reserializing it.
                let body = std::str::from_utf8(&body).unwrap();
                wire.requests.lock().unwrap().push((authorization, Value::String(body.to_owned())));
                Json(json!({
                    "choices":[{"message":{"role":"assistant","content":"Provider answer"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2},
                }))
            },
        ))
        .with_state(wire.clone());
    let worker = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    ProviderMock {
        endpoint,
        wire,
        worker,
    }
}

async fn parallel_provider_tool(calls: usize, controlled: bool) -> ProviderMock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let wire = Arc::new(Wire {
        requests: Mutex::new(vec![]),
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
    });
    let router = Router::new().route("/chat/completions", post(move |HttpState(wire): HttpState<Arc<Wire>>, headers: HeaderMap, Json(body): Json<Value>| async move {
        let first = {
            let mut requests = wire.requests.lock().unwrap();
            requests.push((headers.get("authorization").unwrap().to_str().unwrap().to_owned(), body));
            requests.len() == 1
        };
        if first {
            if controlled {
                wire.entered.add_permits(1);
                wire.release.acquire().await.unwrap().forget();
            }
            let tool_calls: Vec<_> = (0..calls).map(|index| json!({"id":format!("parallel-{index}"),"type":"function","function":{"name":if controlled {"controlled_result"} else {"sleep"},"arguments":if controlled {"{}"} else {"{\"time_ms\":1}"}}})).collect();
            Json(json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":tool_calls},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}))
        } else {
            Json(json!({"choices":[{"message":{"role":"assistant","content":"Parallel calls completed"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}))
        }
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_default_retrying_provider_admits_eight_and_sixteen_parallel_tool_calls() {
    // Repeat independent Session creations so an intermittent owner handoff is
    // exercised without retrying or weakening a rejected admission.
    for (cycle, calls) in [8, 16].into_iter().cycle().take(8).enumerate() {
        let root = tempfile::tempdir().unwrap();
        let a = parallel_provider_tool(calls, true).await;
        let b = provider(0).await;
        let manager =
            Manager::with_host(config(root.path(), &a, &b), Arc::new(crate::noop::NoopHost))
                .await
                .unwrap();
        let created = commands::create(&manager, "owner", &command("session.create", None,
            json!({"project_id":"project","operation_id":uuid::Uuid::new_v4().to_string(),"client_tools":[{
                "name":"controlled_result","description":"Deterministic ordered tool result fixture",
                "parameters":{"type":"object","additionalProperties":false},"reclaimable":true,
                "permissions":[{"tool":{"kind":"exact","value":"controlled_result"},"args":[],"action":"allow"}]
            }]}))).await.unwrap();
        let managed = manager
            .active(
                manager
                    .record("owner", created["id"].as_str().unwrap())
                    .await
                    .unwrap(),
                true,
            )
            .await
            .unwrap();
        let bound = managed
            .client_tools
            .bind(
                "parallel-fixture-socket",
                &super::super::client_tools::BindRequest {
                    client_id: "parallel-fixture-client".into(),
                    catalog_digest: managed.client_tools.snapshot().await.catalog_digest,
                },
            )
            .await
            .unwrap();
        let limits = managed.session.state().limits;
        assert_eq!(limits.max_context_bytes, 64 * 1024 * 1024);
        assert_eq!(limits.max_tool_output_bytes, 64 * 1024);
        assert_eq!(limits.max_tool_calls_per_round, 16);
        let id = managed.record.lock().await.id.clone();
        let operation = uuid::Uuid::new_v4().to_string();
        {
            let _gate = managed.commands.lock().await;
            let result = commands::submit(&manager, managed.clone(), &command("turn.submit", Some(&id),
                json!({"operation_id":operation,"input":microcrab_session::SessionInput::text("parallel tool fixture")}))).await;
            if let Err(error) = result {
                // Capture live owners before awaiting storage or running cleanup.
                // A rejected stream reservation returns a failed receipt; Err(busy)
                // can instead come from idle admission or pre-stream view refresh.
                let inbox = managed.session.inbox_snapshot();
                let state = managed.session.state();
                let snapshot = managed.hub.snapshot();
                let owners = json!({
                    "cycle":cycle,"calls":calls,
                    "hub_operation":managed.hub.operation(),
                    "inbox":{
                        "active":inbox.active,"paused":inbox.paused,
                        "items":inbox.items.len(),"used_bytes":inbox.used_bytes,
                        "execution_started_at_ms":inbox.execution_started_at_ms,
                        "execution_ended_at_ms":inbox.execution_ended_at_ms,
                    },
                    "state":{
                        "epoch":state.epoch_id,"turn":state.turn_id,"round":state.round_id,
                        "executions":state.executions.len(),"agent_init":state.agent_init.len(),
                        "agent_initialization_pending":state.agent_initialization_pending,
                        "retry_ready":managed.session.retry_ready(),
                    },
                    "flags":{
                        "closing":managed.flags.closing.load(Ordering::Acquire),
                        "faulted":managed.flags.faulted.load(Ordering::Acquire),
                        "suspended":managed.flags.suspended.load(Ordering::Acquire),
                    },
                    "hub_status":snapshot["session"]["status"],
                    "hub_retry_ready":snapshot["session"]["retry_ready"],
                });
                let receipt = manager
                    .directory
                    .get_operation("owner", &operation)
                    .await
                    .unwrap();
                let receipt = receipt.map(|receipt| {
                    json!({
                        "status":receipt.status,
                        "error":receipt.result.as_ref().and_then(|result| result.get("error")),
                    })
                });
                panic!(
                    "parallel fixture submit failed: {error:?}; owners={owners}; receipt={receipt:?}"
                );
            }
        }
        tokio::time::timeout(Duration::from_secs(5), a.wire.entered.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
        tokio::time::timeout(Duration::from_secs(5), managed.auditor.flush())
            .await
            .unwrap()
            .unwrap();
        a.wire.release.add_permits(1);
        // A provider batch contains N calls; Runtime executes Final results in
        // order. Pending follows ToolCall; the next pending also follows the
        // previous ToolResult, so each flush bounds this fixture's audit burst.
        let mut invocation_ids = std::collections::HashSet::new();
        for index in 0..calls {
            let call = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(call) = managed
                        .client_tools
                        .snapshot()
                        .await
                        .pending
                        .into_iter()
                        .find(|call| call.call_id == format!("parallel-{index}"))
                    {
                        break call;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("ordered client invocation is pending");
            assert!(
                invocation_ids.insert(call.invocation_id.clone()),
                "distinct durable invocation per provider call"
            );
            tokio::time::timeout(Duration::from_secs(5), managed.auditor.flush())
                .await
                .unwrap()
                .unwrap();
            managed
                .client_tools
                .result(
                    "parallel-fixture-socket",
                    &super::super::client_tools::ResultRequest {
                        lease_id: bound.lease_id.clone().unwrap(),
                        invocation_id: call.invocation_id,
                        result: Some(json!({"success":true,"cancelled":false})),
                        error: None,
                    },
                )
                .await
                .unwrap();
        }
        assert_eq!(invocation_ids.len(), calls);
        let worker = managed.worker.lock().await.take().unwrap();
        tokio::time::timeout(Duration::from_secs(15), worker)
            .await
            .expect("parallel round settles")
            .unwrap();
        let receipt = manager
            .directory
            .get_operation("owner", &operation)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt.status,
            "completed",
            "receipt={receipt:?}; cycle={cycle}; calls={calls}; faulted={}; closing={}; suspended={}; hub_operation={:?}; inbox={:?}; epoch_turn_round={:?}; executions={}; retry_ready={}; provider_requests={}",
            managed.flags.faulted.load(Ordering::Acquire),
            managed.flags.closing.load(Ordering::Acquire),
            managed.flags.suspended.load(Ordering::Acquire),
            managed.hub.operation(),
            managed.session.inbox_snapshot(),
            {
                let state = managed.session.state();
                (state.epoch_id, state.turn_id, state.round_id)
            },
            managed.session.execution_snapshots().len(),
            managed.session.retry_ready(),
            a.wire.requests.lock().unwrap().len()
        );
        assert!(!managed.flags.faulted.load(Ordering::Acquire));
        assert!(!managed.session.retry_ready());
        assert_eq!(managed.hub.snapshot()["session"]["retry_ready"], false);
        {
            let requests = a.wire.requests.lock().unwrap();
            assert_eq!(
                requests.len(),
                2,
                "no implicit replay or extra provider round"
            );
            let results: Vec<_> = requests[1].1["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "tool")
                .collect();
            assert_eq!(results.len(), calls);
            for (index, result) in results.iter().enumerate() {
                assert_eq!(result["tool_call_id"], format!("parallel-{index}"));
                let body: Value =
                    serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
                assert_eq!(body["success"], true);
                assert_eq!(body["cancelled"], false);
            }
        }
        assert!(b.wire.requests.lock().unwrap().is_empty());
        let snapshot = managed.hub.snapshot();
        assert_eq!(
            snapshot["messages"].as_array().unwrap().last().unwrap()["text"],
            "Parallel calls completed"
        );
        manager.close().await.unwrap();
    }
}
