//! Exercise the HTTP body lazily. A slow consumer must not retain a write lock
//! or receive a previously authorized backlog after deletion or shutdown.
use super::*;

#[tokio::test]
async fn a2a_backpressured_observers_release_on_deletion_and_drain() {
    for delete in [true, false] {
        let (client, mut rounds) = Rounds::new();
        let f = Backend::default().open(client, None).await;
        set(&f, 0, true, true).await;
        let sid = create(&f).await;
        let id = partial(&f, &sid, &mut rounds, "slow").await;
        let before = durable(&f, &sid).await;
        let mut streams = Vec::new();
        for i in 0..32 {
            let response = send(
                &f,
                request(&sid, KEY, None),
                rpc_body(json!(i), "tasks/resubscribe", json!({"id":id})),
            )
            .await;
            assert_eq!(response.headers()["content-type"], "text/event-stream");
            let mut stream = response.into_body().into_data_stream();
            if i % 2 == 0 {
                let (cursor, _) = parse_a2a_sse(&sse_frame(&mut stream).await, &json!(i), None);
                assert_eq!(cursor, "0");
            }
            streams.push(stream);
        }
        let manager = &f.state.manager;
        assert!(manager.reserve_external_reader().is_err());
        let over = call(&f, &sid, KEY, None, "tasks/get", json!({"id":id})).await;
        assert_eq!(over["error"]["code"], -32603);
        // An unpolled body counts against capacity. Its drop releases exactly one slot.
        drop(streams.pop().unwrap());
        let permit = manager.reserve_external_reader().unwrap();
        assert!(manager.reserve_external_reader().is_err());
        drop(permit);
        assert_eq!(durable(&f, &sid).await, before);
        if delete {
            let revision = f.inspect(&sid).await.unwrap()["session"]["revision"]
                .as_u64()
                .unwrap();
            let deleted = tokio::time::timeout(
                Duration::from_secs(10),
                f.request(
                    "DELETE",
                    &format!("/api/v1/sessions/{sid}"),
                    Some(json!({"expected_revision":revision})),
                ),
            )
            .await
            .unwrap();
            assert_eq!(deleted.status(), StatusCode::OK);
            assert_eq!(body(deleted).await["deleted"], true);
        } else {
            manager.stop_external_reply_reads();
        }
        for mut stream in streams {
            assert!(
                tokio::time::timeout(Duration::from_secs(2), stream.next())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        if delete {
            let slots = (0..32)
                .map(|_| manager.reserve_external_reader().unwrap())
                .collect::<Vec<_>>();
            drop(slots);
            let response = send(
                &f,
                request(&sid, KEY, None),
                rpc_body(json!(1), "tasks/get", json!({"id":id})),
            )
            .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        } else {
            assert_eq!(
                manager.reserve_external_reader().unwrap_err().code,
                "closed"
            );
            assert_eq!(durable(&f, &sid).await, before);
        }
        assert!(rounds.observed.try_recv().is_err());
        manager.close().await.unwrap();
    }
}
