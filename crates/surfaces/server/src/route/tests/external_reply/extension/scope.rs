//! Prove that the HTTP gate excludes non-root Sessions and fences the
//! credential incarnation across asynchronous input and durable admission.
use super::*;
use crate::storage::{domain::Directory, orchestrator::directory::AppDirectory};
use tokio::sync::oneshot;
use uuid::Uuid;

async fn card(f: &Fixture, sid: &str, key: &str) -> Response {
    send(
        f,
        Request::builder()
            .uri(format!(
                "/api/v1/a2a/sessions/{sid}/.well-known/agent-card.json"
            ))
            .header("authorization", format!("Bearer {key}")),
        Body::empty(),
    )
    .await
}

#[tokio::test]
async fn a2a_scope_denies_child_and_projectless_sessions_even_with_a_retained_key() {
    let client = Arc::new(Counter::default());
    let f = Backend::default().open(client.clone(), None).await;
    set(&f, 0, true, true).await;
    let root = create(&f).await;
    assert_eq!(card(&f, &root, KEY).await.status(), StatusCode::OK);
    let owner = f.owner_of(&f.token);
    let storage = f.state.manager.storage.clone();
    let parent = microcrab_creator::delegate::ParentLineageScope::new(&owner, &root, &root);
    let child = crate::manager::test_child_journals(storage.clone(), &owner, &root)
        .reserve(&parent)
        .await
        .unwrap()
        .unwrap()
        .child_session;
    let children = body(
        f.request("GET", &format!("/api/v1/sessions/{root}/children"), None)
            .await,
    )
    .await;
    assert_eq!(children["children"][0]["id"], child);

    // A disconnected Browser Sandbox may retain Session-layer bindings. Its
    // credential must be distinct from any existing Project-level key.
    const LOCAL: &str = "ccccccccccccccccccccccccccccccccccccccccccc";
    let sid = Uuid::new_v4().to_string();
    let record = serde_json::from_value(json!({
        "version":1,"id":sid,"owner":owner,"title":"Conversation","project_id":null,
        "project_root":"/workspace","agent":null,"mode":null,"permissions":[],
        "review":false,"revision":0,"archived":false,"created_at_ms":1,"updated_at_ms":1
    }))
    .unwrap();
    AppDirectory::new(storage.clone())
        .create(record)
        .await
        .unwrap();
    let settings = format!("/api/v1/sessions/{sid}/external-speakers");
    let initial = body(f.request("GET", &settings, None).await).await;
    assert_eq!(initial["disabled_reason"], "no_project");
    let saved = f
        .request(
            "PUT",
            &settings,
            Some(json!({
                "operation_id":Uuid::new_v4().to_string(),"expected_revision":initial["revision"],
                "speakers":{"monitor":{"action":"set","key":{"kind":"custom","value":LOCAL}}}
            })),
        )
        .await;
    assert_eq!(saved.status(), StatusCode::OK);
    let snapshot = body(f.request("GET", &settings, None).await).await;
    assert_eq!(snapshot["speakers"][0]["identity"], "monitor");
    assert_eq!(snapshot["enabled"], false);
    assert!(snapshot.get("a2a").is_none());
    let scope = OwnerScope::new(owner).unwrap();
    for (id, key) in [(child.as_str(), KEY), (sid.as_str(), LOCAL)] {
        assert_eq!(card(&f, id, key).await.status(), StatusCode::NOT_FOUND);
        let before = InboxPort::get_head(storage.backend().as_ref(), &scope, id)
            .await
            .unwrap();
        for data in [
            Body::from("{"),
            rpc_body(
                json!(42),
                "message/send",
                message("denied", &["text"], false),
            ),
        ] {
            let response = send(&f, request(id, key, None), data).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert!(!response.headers().contains_key(HEADER));
        }
        assert_eq!(
            InboxPort::get_head(storage.backend().as_ref(), &scope, id)
                .await
                .unwrap(),
            before
        );
    }
    assert_eq!(client.0.load(Ordering::SeqCst), 0);
    f.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn a2a_scope_rechecks_rotation_after_http_authentication_before_admission() {
    let client = Arc::new(Counter::default());
    let f = Backend::default().open(client.clone(), None).await;
    set(&f, 0, true, true).await;
    let sid = create(&f).await;
    let owner = OwnerScope::new(f.owner_of(&f.token)).unwrap();
    let store = f.state.manager.storage.backend().as_ref();
    let before = InboxPort::get_head(store, &owner, &sid).await.unwrap();
    for (i, method) in ["message/send", "message/stream"].into_iter().enumerate() {
        let id = Uuid::new_v4().to_string();
        let key = (i == 0).then_some(id.as_str());
        let (started, authenticated) = oneshot::channel();
        let (release, rotated) = oneshot::channel();
        let payload = json!({"jsonrpc":"2.0","id":42,"method":method,"params":message(&id, &["denied"], false)}).to_string();
        // The handler authenticates before it polls the request body. Do not
        // replace this synchronization with a sleep or a scheduler heuristic.
        let data = Body::from_stream(futures_util::stream::once(async move {
            started.send(()).unwrap();
            rotated.await.unwrap();
            Ok::<_, std::io::Error>(axum::body::Bytes::from(payload))
        }));
        let response = tokio::time::timeout(Duration::from_secs(10), async {
            let (response, ()) = tokio::join!(send(&f, request(&sid, KEY, key), data), async {
                authenticated.await.unwrap();
                set(&f, i as u64 + 1, true, true).await;
                release.send(()).unwrap();
            });
            response
        })
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!response.headers().contains_key(HEADER));
        assert_eq!(card(&f, &sid, KEY).await.status(), StatusCode::OK);
        let selector = if let Some(operation) = key {
            json!({"operationId":operation})
        } else {
            json!({"messageId":id})
        };
        assert_eq!(observe(&f, &sid, selector).await["error"]["code"], -32041);
        assert_eq!(
            InboxPort::get_head(store, &owner, &sid).await.unwrap(),
            before
        );
    }
    assert_eq!(client.0.load(Ordering::SeqCst), 0);
    f.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn a2a_scope_simultaneous_conflicting_admissions_preserve_one_winner() {
    let client = Arc::new(Counter::default());
    let f = Backend::default().open(client.clone(), None).await;
    set(&f, 0, true, true).await;
    let sid = create(&f).await;
    for (i, explicit) in [true, false].into_iter().enumerate() {
        let operation = Uuid::new_v4().to_string();
        let key = explicit.then_some(operation.as_str());
        let mid = format!("mixed-{i}");
        let left = message(&mid, &["same", "text"], false);
        let right = message(&mid, &["same\ntext"], false);
        let (a, b) = tokio::join!(
            call(&f, &sid, KEY, key, "message/send", left.clone()),
            call(&f, &sid, KEY, key, "message/send", right.clone()),
        );
        let (won, lost, winning, losing) = if a.get("result").is_some() {
            (a, b, left, right)
        } else {
            (b, a, right, left)
        };
        assert_eq!(lost["error"]["code"], -32042);
        let selector = if explicit {
            json!({"operationId":operation})
        } else {
            json!({"messageId":mid})
        };
        let receipt = settled(&f, &sid, selector).await;
        assert_eq!(won["result"]["id"], receipt["taskId"]);
        let before = durable(&f, &sid).await;
        assert_eq!(before.1.len(), i + 1);
        assert_eq!(before.0.rev, 2 * (i as u64 + 1));
        assert_eq!(
            call(&f, &sid, KEY, key, "message/send", losing).await["error"]["code"],
            -32042
        );
        assert_eq!(
            call(&f, &sid, KEY, key, "message/send", winning).await["result"]["id"],
            receipt["taskId"]
        );
        assert_eq!(durable(&f, &sid).await, before);
        assert_eq!(client.0.load(Ordering::SeqCst), i + 1);
    }
    f.state.manager.close().await.unwrap();
}
