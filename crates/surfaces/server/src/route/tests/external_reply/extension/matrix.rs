use super::*;

#[tokio::test]
async fn a2a_memory_matrix() {
    matrix(Backend::default()).await;
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn a2a_file_matrix() {
    matrix(Backend::persistent(Storage::File)).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn a2a_sqlite_matrix() {
    matrix(Backend::persistent(Storage::Sqlite)).await;
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn a2a_postgres_matrix() {
    with_postgres(matrix).await;
}

#[cfg(feature = "storage-postgres")]
pub(super) async fn with_postgres(case: impl AsyncFnOnce(Backend)) {
    let backend = Backend::persistent(Storage::Postgres);
    let sql = backend.postgres().await;
    let schema = backend.schema.clone().unwrap();
    sql.batch_execute(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .unwrap();
    use futures_util::FutureExt;
    let result = std::panic::AssertUnwindSafe(case(backend))
        .catch_unwind()
        .await;
    let count: i64 = sql
        .query_one(
            "SELECT count(*) FROM information_schema.tables
             WHERE table_schema = $1 AND table_type = 'BASE TABLE'",
            &[&schema],
        )
        .await
        .unwrap()
        .get(0);
    sql.batch_execute(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
        .await
        .unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    assert_eq!(count, 30);
}

async fn submit(f: &Fixture, sid: &str, op: Option<&str>, mid: &str, n: usize) -> Value {
    try_submit(f, sid, op, mid, n)
        .await
        .expect("single submission has reader capacity")
}

async fn try_submit(
    f: &Fixture,
    sid: &str,
    op: Option<&str>,
    mid: &str,
    n: usize,
) -> Option<Value> {
    let streaming = n % 2 == 1;
    let method = if streaming {
        "message/stream"
    } else {
        "message/send"
    };
    let req = request(sid, KEY, op);
    let params = message(mid, &["fixture-secret-text", "雪"], n % 4 < 2);
    let response = send(f, req, rpc_body(json!(n), method, params)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[HEADER], URI);
    if streaming && response.headers()["content-type"] == "text/event-stream" {
        let mut stream = response.into_body().into_data_stream();
        let (cursor, task) = parse_a2a_sse(&sse_frame(&mut stream).await, &json!(n), None);
        assert_eq!(cursor, "0");
        assert_eq!(task["status"]["state"], "submitted");
        Some(task)
    } else {
        let result = body(response).await;
        assert_eq!(result["id"], n);
        if let Some(error) = result.get("error") {
            // A saturated 32-reader pool may reject before any mutation. No retry.
            assert_eq!(
                error,
                &json!({"code":-32603,"message":"External dialogue reader capacity reached"})
            );
            return None;
        }
        assert!(!streaming);
        Some(result["result"].clone())
    }
}

async fn matrix(backend: Backend) {
    let client = Arc::new(Counter::default());
    let mut f = backend.open(client.clone(), None).await;
    set(&f, 0, true, true).await;
    let sid = create(&f).await;
    let rpc = format!("/api/v1/a2a/sessions/{sid}");
    let card = body(
        send(
            &f,
            Request::builder()
                .uri(format!("{rpc}/.well-known/agent-card.json"))
                .header("authorization", format!("Bearer {KEY}")),
            Body::empty(),
        )
        .await,
    )
    .await;
    let extension = &card["capabilities"]["extensions"][0];
    assert_eq!(extension["uri"], URI);
    assert_eq!(extension["required"], false);
    assert_eq!(extension["params"]["methods"], json!([OBSERVE, CLOSE]));
    let settings = body(
        f.request(
            "GET",
            &format!("/api/v1/sessions/{sid}/external-speakers"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(settings["a2a"]["rpc_url"], card["url"]);
    assert_eq!(
        settings["a2a"]["card_url"],
        format!("{ORIGIN}{rpc}/.well-known/agent-card.json")
    );
    for method in [OBSERVE, CLOSE] {
        let response = send(
            &f,
            rpc_request(&rpc, KEY),
            rpc_body(json!(7), method, json!({})),
        )
        .await;
        assert!(!response.headers().contains_key(HEADER));
        assert_eq!(body(response).await["error"]["code"], -32601);
    }
    let explicit = uuid::Uuid::new_v4().to_string();
    for invalid in [
        json!({}),
        json!({"operationId":explicit,"messageId":"x"}),
        json!({"operationId":explicit.to_uppercase()}),
        json!({"messageId":" "}),
        json!({"messageId":null}),
        json!({"operationId":"abcd"}),
    ] {
        assert_eq!(observe(&f, &sid, invalid).await["error"]["code"], -32602);
    }
    for invalid in [
        json!({}),
        json!({"id":"abcdef12","extra":0}),
        json!({"id":"ABCDEF12"}),
        json!({"id":"0"}),
    ] {
        assert_eq!(
            call(&f, &sid, KEY, None, CLOSE, invalid).await["error"]["code"],
            -32602
        );
    }
    assert_eq!(
        observe(&f, &sid, json!({"operationId":explicit})).await["error"]["code"],
        -32041
    );
    let owner = OwnerScope::new(f.owner_of(&f.token)).unwrap();
    let initial = InboxPort::get_head(f.state.manager.storage.backend().as_ref(), &owner, &sid)
        .await
        .unwrap();
    assert_eq!(initial.map_or(1, |head| head.next_ordinal), 1);
    assert_eq!(client.0.load(Ordering::SeqCst), 0);
    let mut count = 0;
    let mut saved = Vec::new();
    for explicit_mode in [true, false] {
        for concurrent in [false, true] {
            let mid = format!("input-{explicit_mode}-{concurrent}");
            let op = explicit_mode.then(|| uuid::Uuid::new_v4().to_string());
            let tasks = if concurrent {
                let contenders = futures_util::future::join_all(
                    (0..100).map(|n| try_submit(&f, &sid, op.as_deref(), &mid, n)),
                )
                .await;
                assert!(contenders.iter().step_by(2).any(Option::is_some));
                assert!(contenders.iter().skip(1).step_by(2).any(Option::is_some));
                let winners = contenders.into_iter().flatten().collect::<Vec<_>>();
                assert!(
                    winners.len() >= 32,
                    "only {} reached admission",
                    winners.len()
                );
                winners
            } else {
                let mut tasks = Vec::new();
                for n in 0..100 {
                    tasks.push(submit(&f, &sid, op.as_deref(), &mid, n).await);
                }
                tasks
            };
            let alias = tasks[0]["id"].as_str().unwrap();
            let operation = tasks[0]["metadata"][URI]["operationId"].as_str().unwrap();
            if let Some(op) = &op {
                assert_eq!(op, operation);
            }
            for task in &tasks {
                assert_eq!(task["id"], alias);
                assert_eq!(task["contextId"], sid);
                assert_eq!(
                    task["metadata"][URI],
                    json!({"operationId":operation,"messageId":mid})
                );
            }
            let selector = if explicit_mode {
                json!({"operationId":operation})
            } else {
                json!({"messageId":mid})
            };
            let receipt = settled(&f, &sid, selector.clone()).await;
            check_receipt(&receipt, &sid, alias, operation);
            assert_eq!(
                observe(&f, &sid, json!({"operationId":operation})).await["result"],
                receipt
            );
            if explicit_mode {
                assert_eq!(
                    observe(&f, &sid, json!({"messageId":mid})).await["error"]["code"],
                    -32041
                );
            }
            count += 1;
            let before = durable(&f, &sid).await;
            assert_eq!(before.1.len(), count);
            assert_eq!(before.1.last().unwrap().message_op, operation);
            assert_eq!(before.0.rev, 2 * count as u64);
            assert_eq!(client.0.load(Ordering::SeqCst), count);
            let task = snapshot(&f, &sid, alias).await;
            assert_eq!(task["artifacts"], json!([]));
            assert_eq!(
                task["status"]["metadata"]["microcrab_reason"],
                "no_reply_invoked"
            );
            assert_eq!(submit(&f, &sid, op.as_deref(), &mid, 124).await, task);
            for alternate in [
                message(&mid, &["fixture-secret-text ", "雪"], false),
                message(&mid, &["fixture-secret-text\n雪"], false),
            ] {
                let conflict = call(&f, &sid, KEY, op.as_deref(), "message/send", alternate).await;
                assert_eq!(conflict["error"]["code"], -32042, "{conflict}");
            }
            if explicit_mode {
                let changed = message("other-id", &["fixture-secret-text", "雪"], false);
                assert_eq!(
                    call(&f, &sid, KEY, op.as_deref(), "message/send", changed).await["error"]["code"],
                    -32042
                );
                assert_eq!(
                    call(
                        &f,
                        &sid,
                        OTHER,
                        op.as_deref(),
                        "message/send",
                        message(&mid, &["another"], false)
                    )
                    .await["error"]["code"],
                    -32041
                );
            }
            for _ in 0..2 {
                let closed = call(&f, &sid, KEY, None, CLOSE, json!({"id":alias})).await;
                assert_eq!(
                    closed["result"],
                    json!({"id":alias,"contextId":sid,"closed":true,"state":"completed","reason":"no_reply_invoked"})
                );
            }
            assert_eq!(durable(&f, &sid).await, before);
            assert_eq!(client.0.load(Ordering::SeqCst), count);
            saved.push((selector, receipt, task));
        }
    }
    // Neither an unread HTTP body nor a lost first SSE frame permits a new admission.
    for (idx, method) in ["message/send", "message/stream"].into_iter().enumerate() {
        let mid = format!("lost-{idx}");
        let op = (idx == 0).then_some(explicit.as_str());
        let selector = if idx == 0 {
            json!({"operationId":explicit})
        } else {
            json!({"messageId":mid})
        };
        let response = send(
            &f,
            request(&sid, KEY, op),
            rpc_body(json!(idx), method, message(&mid, &["same"], false)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        drop(response);
        let receipt = settled(&f, &sid, selector.clone()).await;
        let alias = receipt["taskId"].as_str().unwrap();
        let task = snapshot(&f, &sid, alias).await;
        saved.push((selector, receipt, task));
        count += 1;
    }
    let before = durable(&f, &sid).await;
    assert_eq!(before.1.len(), count);
    if backend.engine.is_some() {
        f = backend.open(client.clone(), Some(f)).await;
    }
    for (selector, receipt, task) in &saved {
        assert_eq!(
            observe(&f, &sid, selector.clone()).await["result"],
            *receipt
        );
        let alias = task["id"].as_str().unwrap();
        assert_eq!(snapshot(&f, &sid, alias).await, *task);
        let params = json!({"id":alias});
        for method in ["tasks/get", "tasks/resubscribe", CLOSE] {
            assert_eq!(
                call(&f, &sid, OTHER, None, method, params.clone()).await["error"]["code"],
                -32001
            );
        }
        assert_eq!(
            call(&f, &sid, OTHER, None, OBSERVE, selector.clone()).await["error"]["code"],
            -32041
        );
    }
    assert_eq!(client.0.load(Ordering::SeqCst), count);
    assert_eq!(durable(&f, &sid).await, before);
    let other_session = create(&f).await;
    assert_eq!(
        observe(&f, &other_session, json!({"operationId":explicit})).await["error"]["code"],
        -32041
    );
    let other_task = call(
        &f,
        &other_session,
        KEY,
        Some(&explicit),
        "message/send",
        message("lost-0", &["same"], true),
    )
    .await;
    assert_eq!(other_task["result"]["contextId"], other_session);
    assert_eq!(durable(&f, &other_session).await.1.len(), 1);
    if backend.engine.is_some() {
        f = super::interaction::dormant_close(&backend, f).await;
    }
    set(&f, 1, false, false).await;
    let denied = send(
        &f,
        request(&sid, KEY, None),
        rpc_body(json!(1), OBSERVE, saved[0].0.clone()),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    set(&f, 2, true, false).await;
    assert_eq!(
        observe(&f, &sid, saved[0].0.clone()).await["result"],
        saved[0].1
    );
    set(&f, 3, true, true).await;
    for (selector, _, task) in saved {
        assert_eq!(observe(&f, &sid, selector).await["error"]["code"], -32041);
        assert_eq!(
            call(&f, &sid, KEY, None, CLOSE, json!({"id":task["id"]})).await["error"]["code"],
            -32001
        );
    }
    assert_eq!(durable(&f, &sid).await, before);
    f.state.manager.close().await.unwrap();
}
