//! Exercise an actual POST stream over a stable partial reply. The additional
//! queue lives only in the disposable backend, after the last provider round.
use super::*;
use crate::manager::external_inbox::read_probe::{self, Reads};
use microcrab_storage::ir::{Digest32, InboxBatchCommit, InboxBatchRow};

async fn seed(f: &Fixture, sid: &str, depth: u64) {
    if depth == 1 {
        return;
    }
    let (head, _) = durable(f, sid).await;
    let carrier = br#"[{"external":{"identity":"speaker"}},"sample",null,{"identity":"speaker"}]"#;
    let hash = Digest32::of_bytes(carrier);
    let rows = (2..=depth)
        .map(|ordinal| {
            let message_op = format!("seed-{ordinal}");
            let dialogue_bytes = serde_json::to_vec(&json!({
                "receipt": {"operation_id":message_op, "status":"queued", "ordinal":ordinal},
                "digest":hash.to_hex(),
            }))
            .unwrap();
            InboxBatchRow {
                ordinal,
                message_op,
                input_hash: hash,
                carrier_bytes: Some(carrier.to_vec()),
                status: InboxStatus::Queued,
                dialogue_bytes: Some(dialogue_bytes),
            }
        })
        .collect();
    f.state
        .manager
        .storage
        .backend()
        .apply_inbox_batch(InboxBatchCommit {
            owner: OwnerScope::new(head.owner).unwrap(),
            session_id: sid.to_owned(),
            agent: head.agent,
            expected_rev: Some(head.rev),
            next_rev: head.rev + 1,
            next_ordinal: depth + 1,
            complete: false,
            rows,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a2a_memory_stable_reads_at_each_depth() {
    depths(Backend::default()).await;
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn a2a_file_stable_reads_at_each_depth() {
    depths(Backend::persistent(Storage::File)).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn a2a_sqlite_stable_reads_at_each_depth() {
    depths(Backend::persistent(Storage::Sqlite)).await;
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn a2a_postgres_stable_reads_at_each_depth() {
    matrix::with_postgres(depths).await;
}

async fn depths(backend: Backend) {
    let (client, mut rounds) = Rounds::new();
    let f = backend.open(client, None).await;
    for (revision, depth) in [(0, 1), (2, 100), (4, 10_000)] {
        set(&f, revision, true, revision == 0).await;
        let sid = create(&f).await;
        let id = partial(&f, &sid, &mut rounds, "poll").await;
        seed(&f, &sid, depth).await;
        read_probe::READS
            .scope(
                Default::default(),
                measure(&f, &sid, &id, depth, revision + 1),
            )
            .await;
    }
    f.state.manager.close().await.unwrap();
}

async fn measure(f: &Fixture, sid: &str, id: &str, depth: u64, revision: u64) {
    let start = std::time::Instant::now();
    let receipt = observe(f, sid, json!({"messageId":"poll"})).await;
    assert_eq!(receipt["result"]["taskId"], id);
    let lookup = read_probe::take();
    assert_eq!((lookup.keyed, lookup.alias_list, lookup.reply), (1, 0, 1));
    let key_us = start.elapsed().as_micros();
    let start = std::time::Instant::now();
    let response = send(
        f,
        request(sid, KEY, None),
        rpc_body(json!(5), "tasks/resubscribe", json!({"id":id})),
    )
    .await;
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let initial = read_probe::take();
    assert_eq!(
        (initial.keyed, initial.alias_list, initial.reply),
        (0, 1, 1)
    );
    let alias_us = start.elapsed().as_micros();
    let mut stream = response.into_body().into_data_stream();
    let start = std::time::Instant::now();
    let mut bytes = 0;
    for cursor in 0..3 {
        let frame = sse_frame(&mut stream).await;
        assert!(frame.starts_with(&format!("id: {cursor}\n")));
        bytes += frame.len();
    }
    let active = read_probe::take();
    assert_eq!(
        active,
        Reads {
            keyed: 3,
            reply: 3,
            ..Default::default()
        }
    );
    let active_us = start.elapsed().as_micros();
    // Wait for two actual observations instead of cutting a remote database
    // read in half at an arbitrary time boundary. An idle stream emits no data.
    let idle_polls = async {
        while read_probe::READS.with(|r| r.get().reply) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        item = stream.next() => panic!("unexpected idle stream output: {item:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), idle_polls) => result.unwrap(),
    }
    let idle = read_probe::take();
    assert_eq!(idle.keyed, 2, "{idle:?}");
    assert_eq!(
        idle,
        Reads {
            keyed: idle.keyed,
            reply: idle.keyed,
            ..Default::default()
        }
    );
    eprintln!(
        "a2a depth={depth} operation_us={key_us} alias_us={alias_us} three_frames_us={active_us} bytes={bytes} lookup={lookup:?} initial={initial:?} active={active:?} idle={idle:?}"
    );
    // The second read may still be waiting on SQL under the authority fence.
    // Poll the stream while revoking so that the read can release its guard.
    let ((), next) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(set(f, revision, false, false), stream.next())
    })
    .await
    .unwrap();
    assert!(next.is_none());
    let slots = (0..32)
        .map(|_| f.state.manager.reserve_external_reader().unwrap())
        .collect::<Vec<_>>();
    assert!(f.state.manager.reserve_external_reader().is_err());
    drop(slots);
}
