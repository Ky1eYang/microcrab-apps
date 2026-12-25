//! Simulate process loss after durable binding, before the first provider response.
//! Stop only the isolated fixture runtime. Live shutdown would settle this Turn.
use super::*;

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn a2a_file_dormant_empty_close_after_runtime_loss() {
    after_loss(Backend::persistent(Storage::File)).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn a2a_sqlite_dormant_empty_close_after_runtime_loss() {
    after_loss(Backend::persistent(Storage::Sqlite)).await;
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn a2a_postgres_dormant_empty_close_after_runtime_loss() {
    matrix::with_postgres(after_loss).await;
}

async fn after_loss(backend: Backend) {
    let (backend, root, sid, id, before) = tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let saved = runtime.block_on(async {
            let (client, mut rounds) = Rounds::new();
            let f = backend.open(client, None).await;
            set(&f, 0, true, true).await;
            let sid = create(&f).await;
            let start = call(
                &f,
                &sid,
                KEY,
                None,
                "message/send",
                message("before-loss", &["input"], false),
            )
            .await;
            let id = start["result"]["id"].as_str().unwrap().to_owned();
            rounds.round().await;
            let task = snapshot(&f, &sid, &id).await;
            assert_eq!(task["status"]["state"], "working");
            assert_eq!(task["artifacts"], json!([]));
            let before = durable(&f, &sid).await;
            (f._root, sid, id, before, rounds)
        });
        drop(runtime);
        let (root, sid, id, before, _rounds) = saved;
        (backend, root, sid, id, before)
    })
    .await
    .unwrap();
    let client = Arc::new(Counter::default());
    let f = backend.start(client.clone(), root, false).await;
    let params = json!({"id":id});
    let open = snapshot(&f, &sid, &id).await;
    assert_eq!(open["status"]["state"], "working");
    let closed = call(&f, &sid, KEY, None, CLOSE, params.clone()).await;
    assert_eq!(
        closed["result"],
        json!({"id":id,"contextId":sid,"state":"completed","closed":true,"reason":"no_reply_invoked"})
    );
    let f = backend.open(client.clone(), Some(f)).await;
    assert_eq!(
        call(&f, &sid, KEY, None, CLOSE, params.clone()).await,
        closed
    );
    let receipt = observe(&f, &sid, json!({"messageId":"before-loss"})).await;
    assert_eq!(receipt["result"]["taskId"], id);
    assert_eq!(receipt["result"]["reason"], "no_reply_invoked");
    let task = snapshot(&f, &sid, &id).await;
    assert_eq!(task["status"]["metadata"]["total_chunks"], 0);
    assert_eq!(task["artifacts"], json!([]));
    let response = send(
        &f,
        request(&sid, KEY, None).header("last-event-id", "1"),
        rpc_body(json!(7), "tasks/resubscribe", params),
    )
    .await;
    let mut stream = response.into_body().into_data_stream();
    let (cursor, terminal) = parse_a2a_sse(&sse_frame(&mut stream).await, &json!(7), None);
    assert_eq!(cursor, "2");
    assert_eq!(terminal["final"], true);
    assert_eq!(terminal["status"], task["status"]);
    assert!(stream.next().await.is_none());
    assert_eq!(durable(&f, &sid).await, before);
    assert_eq!(client.0.load(Ordering::SeqCst), 0);
    f.state.manager.close().await.unwrap();
}
