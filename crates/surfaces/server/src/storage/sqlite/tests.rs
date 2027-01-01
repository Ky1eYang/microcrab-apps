//! Durable SQLite 30-table adapter tests: reopen, schema refusal, O(1) inbox/redo,
//! content chunking/dedup/isolation, owner-only operations and ABA fencing.

mod pressure;

use super::*;
use crate::storage::domain::operations::{
    OperationPhase, OwnerOutcomePayload, OwnerReceipt, RequestBinding, TargetKind,
};
use std::collections::BTreeSet;
use tempfile::TempDir;

async fn admit_ready(store: &SqliteStorageInstance, owner: &str, sid: &str, op_id: &str) {
    let scope = SessionScope {
        owner: owner.into(),
        root_session: sid.into(),
        session_id: sid.into(),
        parent_session: None,
        project_id: None,
    };
    let binding = RequestBinding {
        op_id: op_id.into(),
        owner: owner.into(),
        target_kind: TargetKind::Session,
        session_id: Some(sid.into()),
        subject: None,
        method: "session.create".into(),
        input_hash: canonical_hash("admit", &(owner, sid)).expect("hash"),
    };
    let admitted = store
        .admit_session(
            scope,
            Some("coding".into()),
            "title".into(),
            Some(br#"{"mode":"default"}"#.to_vec()),
            None,
            binding,
            10,
        )
        .await
        .expect("admit");
    store
        .settle_session_operation(
            &OwnerScope::new(owner).expect("owner"),
            op_id,
            admitted.value.1.rev,
            admitted.value.0.rev,
            SessionStateKind::Ready,
            None,
            OperationPhase::Succeeded,
            Some(br#"{"ok":true}"#.to_vec().into()),
            None,
            None,
            None,
            11,
        )
        .await
        .expect("settle");
}

#[tokio::test]
async fn rejects_old_or_mixed_schema_without_modifying_bytes() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("legacy.sqlite");
    {
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch("CREATE TABLE microcrab_schema(component TEXT PRIMARY KEY, version INTEGER NOT NULL); INSERT INTO microcrab_schema VALUES ('old', 1);")
            .expect("seed legacy");
    }
    let before = std::fs::read(&db).expect("read before");
    let err = match SqliteStorageInstance::open(&db, "ns-1", 1024) {
        Ok(_) => panic!("must refuse legacy schema"),
        Err(e) => e,
    };
    assert!(matches!(err, StoreError::Unsupported(_)));
    let after = std::fs::read(&db).expect("read after");
    assert_eq!(before, after, "refused DB must remain byte-identical");
}

#[tokio::test]
async fn readonly_open_never_creates_missing_db_and_rejects_writes() {
    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("absent.sqlite");
    assert!(SqliteStorageInstance::open_readonly(&missing, "ns-1", 1024).is_err());
    assert!(!missing.exists(), "readonly open must never create files");

    let db = dir.path().join("store.sqlite");
    let writer = SqliteStorageInstance::open(&db, "ns-1", 1024).expect("open writer");
    admit_ready(&writer, "alice", "s1", "op-1").await;
    writer.drain().await.expect("drain");

    let ro = SqliteStorageInstance::open_readonly(&db, "ns-1", 1024).expect("open ro");
    let sess = ro
        .get_session(&OwnerScope::new("alice").expect("o"), "s1")
        .await
        .expect("read")
        .expect("exists");
    assert_eq!(sess.state, SessionStateKind::Ready);
    let write_err = ro
        .put_bytes(
            &ContentDomain::Session {
                owner: "alice".into(),
                session_id: "s1".into(),
            },
            b"nope",
        )
        .await
        .expect_err("must deny write on readonly");
    assert!(matches!(write_err, StoreError::DeniedScope(_)));
}

#[tokio::test]
async fn durable_reopen_aba_persistent_redo_and_o1_inbox() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("durable.sqlite");
    let owner = OwnerScope::new("alice").expect("owner");
    let payload_a = b"state-a".to_vec();
    let payload_b = b"state-b".to_vec();
    let node_a = Digest32::of_bytes(b"node-a");
    let node_b = Digest32::of_bytes(b"node-b");

    {
        let s = SqliteStorageInstance::open(&db, "ns-dur", 64).expect("open 1");
        assert!(s.is_durable().await);
        admit_ready(&s, "alice", "s1", "op-init").await;

        let commit = |cid: &str,
                      rev: u64,
                      sel: Option<Digest32>,
                      node: Digest32,
                      data: &[u8],
                      redo: RedoUpdate| {
            HistoryCommit {
                segments: Vec::new(),
                owner: "alice".into(),
                session_id: "s1".into(),
                commit_id: cid.into(),
                op_id: None,
                step: 0,
                input_hash: canonical_hash("c", &cid).expect("h"),
                expected_rev: rev,
                expected_selected: sel,
                node: HistoryNodeEntry {
                    owner: "alice".into(),
                    session_id: "s1".into(),
                    node,
                    parent_node: sel,
                    epoch: 1,
                    request_head: None,
                    kind: HistoryNodeKind::SessionPatch,
                    payload: Digest32::of_bytes(data),
                    header_bytes: b"h".to_vec(),
                    replay_nodes: 1,
                    replay_bytes: data.len() as u64,
                },
                payload_bytes: data.to_vec(),
                action: "append".into(),
                travel: None,
                redo_update: redo,
            }
        };

        s.commit_history(commit("c1", 0, None, node_a, &payload_a, RedoUpdate::Keep))
            .await
            .expect("c1");
        s.commit_history(commit(
            "c2",
            1,
            Some(node_a),
            node_b,
            &payload_b,
            RedoUpdate::Push(node_a),
        ))
        .await
        .expect("c2");
        let mut c3 = commit(
            "c3",
            2,
            Some(node_b),
            node_a,
            &payload_a,
            RedoUpdate::Push(node_b),
        );
        c3.node.parent_node = None;
        s.commit_history(c3).await.expect("c3");

        // Stale ABA write must conflict.
        assert!(
            s.commit_history(commit(
                "cStale",
                1,
                Some(node_a),
                Digest32::of_bytes(b"x"),
                b"x",
                RedoUpdate::Keep
            ))
            .await
            .is_err()
        );

        // O(1) inbox across 200 items + single consume.
        s.init_agent(&owner, "s1", "coding".into())
            .await
            .expect("init inbox");
        let mut rev = 0;
        for i in 1..=200u64 {
            let out = s
                .admit_message(
                    &owner,
                    "s1",
                    "coding",
                    format!("m-{i}"),
                    Digest32::of_bytes(format!("i-{i}").as_bytes()),
                    b"shared-body",
                    None,
                )
                .await
                .expect("admit msg");
            assert_eq!(out.writes.rows_updated, 1);
            assert_eq!(out.writes.rows_inserted, if i == 1 { 2 } else { 1 });
            rev = out.value.0.rev;
        }
        let consumed = s
            .consume_message(&owner, "s1", "m-50", rev)
            .await
            .expect("consume");
        assert_eq!(consumed.writes.rows_updated, 2);
        assert_eq!(consumed.writes.rows_inserted, 0);
        assert_eq!(consumed.writes.rows_deleted, 0);

        // Owner-only operation without fictitious session.
        let owner_op = s
            .execute_owner_operation(
                RequestBinding {
                    op_id: "owner-op-1".into(),
                    owner: "alice".into(),
                    target_kind: TargetKind::Configuration,
                    session_id: None,
                    subject: Some("provider:x".into()),
                    method: "config.set".into(),
                    input_hash: Digest32::of_bytes(b"cfg"),
                },
                OwnerReceipt {
                    object_id: "provider:x".into(),
                    committed_rev: 1,
                    outcome: "ok".into(),
                    payload: OwnerOutcomePayload::None,
                },
                OperationPhase::Succeeded,
                None,
                50,
            )
            .await
            .expect("owner op");
        assert!(!owner_op.replayed);

        // Multi-frame content > F=64.
        let big = vec![0x7eu8; 64 * 3 + 11];
        let d = ContentDomain::Session {
            owner: "alice".into(),
            session_id: "s1".into(),
        };
        let cref = s.put_bytes(&d, &big).await.expect("big put");
        assert_eq!(
            s.chunk_count(&d, cref.value.digest).await.expect("cc"),
            Some(4)
        );
        let hit = s.put_bytes(&d, &big).await.expect("big hit");
        assert!(hit.replayed && hit.writes.is_zero_business_write());

        s.drain().await.expect("drain 1");
    }

    // Reopen across process-like lifecycle and verify every durable fact survived.
    let s2 = SqliteStorageInstance::open(&db, "ns-dur", 64).expect("reopen");
    assert_eq!(s2.meta().await.expect("meta").writer_epoch, 2);
    assert_eq!(
        s2.get_redo_stack(&owner, "s1", 10).await.expect("redo"),
        vec![node_b, node_a]
    );
    let queued = s2.list_queued(&owner, "s1").await.expect("queued");
    assert_eq!(queued.len(), 199);
    let m50 = s2
        .get_message(&owner, "s1", "m-50")
        .await
        .expect("m50")
        .expect("present");
    assert_eq!(m50.status, InboxStatus::Consumed);
    assert!(m50.carrier.is_none());
    let op = s2
        .get_operation(&owner, "owner-op-1")
        .await
        .expect("op")
        .expect("exists");
    assert!(op.binding.session_id.is_none());
    s2.drain().await.expect("drain 2");
}

#[tokio::test]
async fn reader_pool_reuses_connections_allows_wal_checkpoint_and_batches_content_and_events() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("pool.sqlite");
    let store = SqliteStorageInstance::open(&db, "ns-pool", 1024).expect("open");
    let owner = OwnerScope::new("alice").expect("owner");
    admit_ready(&store, "alice", "s1", "op-1").await;

    // Concurrent reads reuse pooled read-only connections.
    let mut joins = Vec::new();
    for _ in 0..24 {
        let s = store.clone();
        let o = owner.clone();
        joins.push(tokio::spawn(async move {
            s.get_session(&o, "s1")
                .await
                .expect("read")
                .expect("exists")
        }));
    }
    for j in joins {
        assert_eq!(j.await.expect("join").state, SessionStateKind::Ready);
    }
    let pooled_after_reads = store.reader_pool.lock().unwrap().len();
    assert!(
        (1..=DEFAULT_READER_POOL_CAP).contains(&pooled_after_reads),
        "expected bounded pooled readers, got {pooled_after_reads}"
    );

    // WAL checkpoint is not starved while pooled readers are idle.
    // Run on a standalone autocommit connection (SQLite forbids wal_checkpoint
    // inside an active write transaction).
    let ckpt_conn = Connection::open(&db).expect("open checkpoint conn");
    let checkpoint_busy: i64 = ckpt_conn
        .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| r.get(0))
        .expect("wal checkpoint");
    drop(ckpt_conn);
    assert_eq!(
        checkpoint_busy, 0,
        "idle pooled readers must not block WAL checkpoint"
    );

    // ContentPort::get_bytes_batch returns exact bytes keyed by digest.
    let domain = ContentDomain::Session {
        owner: "alice".into(),
        session_id: "s1".into(),
    };
    let a = store
        .put_bytes(&domain, b"alpha")
        .await
        .expect("put a")
        .value
        .digest;
    let b = store
        .put_bytes(&domain, b"beta")
        .await
        .expect("put b")
        .value
        .digest;
    let missing = Digest32::of_bytes(b"missing");
    let batch = store
        .get_bytes_batch(&domain, &[b, missing, a, b])
        .await
        .expect("get_bytes_batch");
    assert_eq!(batch.len(), 2);
    assert_eq!(batch.get(&a), Some(&b"alpha".to_vec()));
    assert_eq!(batch.get(&b), Some(&b"beta".to_vec()));
    assert!(!batch.contains_key(&missing));

    // StreamPort::append_segmented_events_batch commits atomically and only
    // advances checkpoint_seq when checkpoint_bytes is Some.
    let key = StreamKey {
        owner: "alice".into(),
        session_id: "s1".into(),
        kind: StreamKind::Display,
        ledger: String::new(),
    };
    let make_event = |seq: u64, with_cp: bool| {
        let body = format!(
            r#"{{"sequence":{seq},"attempt_id":"a1","event":{{"phase":"reasoning_delta","text":"c{seq}"}}}}"#
        );
        let details = EventDetails::Display {
            attempt: Some("a1".into()),
            blocks: vec![],
            links: vec![],
            checkpoint: with_cp.then(|| format!(r#"{{"meta":{{"sequence":{seq}}}}}"#).into_bytes()),
        };
        OwnedSegmentedEvent {
            key: key.clone(),
            expected_seq: seq - 1,
            origin: format!("origin-{seq}"),
            input_hash: Digest32::of_bytes(body.as_bytes()),
            envelope_bytes: body.into_bytes(),
            extra_blobs: vec![],
            occurred_ms: seq,
            details,
        }
    };
    let outcomes = store
        .append_segmented_events_batch(vec![
            make_event(1, false),
            make_event(2, true),
            make_event(3, false),
        ])
        .await
        .expect("append batch");
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[0].value.0.checkpoint_seq, None);
    assert_eq!(outcomes[1].value.0.checkpoint_seq, Some(2));
    assert_eq!(
        outcomes[2].value.0.checkpoint_seq,
        Some(2),
        "checkpoint_seq must not advance when checkpoint_bytes is None"
    );

    // drain() closes pooled readers cleanly.
    store.drain().await.expect("drain");
    assert_eq!(store.reader_pool.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn display_6000_events_checkpoint_graph_open_and_query_stay_fast() {
    use microcrab_creator::display::DisplayRecorder;
    use microcrab_storage::display::{ArchiveRecord, DisplayArchive, DisplayScope};

    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("perf6k.sqlite");
    let store = Arc::new(SqliteStorageInstance::open(&db, "ns-perf", 16 * 1024).expect("open"));
    admit_ready(&store, "alice", "s1", "op-1").await;

    let archive = DisplayArchive::new(store.clone(), DisplayScope::new("alice", "s1", "s1"));
    let mut writer = archive.open().await.expect("open writer");
    let mut scratch = writer.graph().clone();
    let total = 6_000u64;
    let start_write = std::time::Instant::now();
    let mut seq = 0u64;
    let mut offset = 0u64;
    while seq < total {
        let batch_start = seq;
        let mut batch = Vec::with_capacity(512);
        let end = (seq + 512).min(total);
        for next in (seq + 1)..=end {
            let text = format!("tok-{next} ");
            let mut rec = ArchiveRecord {
                sequence: next,
                attempt_id: "a1".into(),
                event: serde_json::json!({
                    "phase": "reasoning_delta",
                    "display_graph_version": 1,
                    "text": text,
                    "stream_offset": offset,
                }),
            };
            offset += rec.event["text"].as_str().unwrap().len() as u64;
            scratch.decorate(&mut rec, next).expect("decorate");
            scratch.apply(&rec).expect("apply");
            batch.push(rec);
        }
        writer
            .append_batch(batch_start, &batch)
            .await
            .expect("append_batch");
        seq = end;
    }
    writer.flush().await.expect("flush");
    let write_elapsed = start_write.elapsed();

    let start_graph = std::time::Instant::now();
    let graph = archive
        .graph_at(Some(total))
        .await
        .expect("graph_at")
        .expect("graph exists");
    let graph_elapsed = start_graph.elapsed();
    assert_eq!(graph.high_water, total);
    assert_eq!(graph.selected_head, scratch.selected_head);
    assert!(graph.open_offsets().is_some());

    let start_open = std::time::Instant::now();
    let recorder = DisplayRecorder::open(
        archive.clone(),
        Arc::new(|_| serde_json::json!({})),
        Arc::new(|_| {}),
        Arc::new(|_| {}),
    )
    .await
    .expect("cold open");
    let open_elapsed = start_open.elapsed();
    recorder.flush().await.expect("flush");
    assert_eq!(archive.revision().await.expect("rev"), Some(total));

    let start_query = std::time::Instant::now();
    let page = archive
        .query(0, Some(total), 128)
        .await
        .expect("query")
        .expect("page");
    let query_elapsed = start_query.elapsed();
    assert_eq!(page.records.len(), 128);

    assert!(
        graph_elapsed.as_secs_f64() < 1.0
            && open_elapsed.as_secs_f64() < 1.0
            && query_elapsed.as_secs_f64() < 1.0,
        "expected sub-second ops on 6000 events: write={write_elapsed:?} graph={graph_elapsed:?} open={open_elapsed:?} query={query_elapsed:?}"
    );
    store.drain().await.expect("drain");
}

#[tokio::test]
#[ignore = "requires MC_BENCH_DB env var pointing to an isolated DB copy"]
async fn bench_live_db_copy() {
    use microcrab_creator::display::DisplayRecorder;
    use microcrab_storage::display::{ArchiveRecord, DisplayArchive, DisplayScope};

    let db_path = std::env::var("MC_BENCH_DB").expect("MC_BENCH_DB required");
    let namespace = std::env::var("MC_BENCH_NS").unwrap_or_else(|_| "default".into());
    let owner = std::env::var("MC_BENCH_OWNER").unwrap_or_else(|_| "local".into());
    let store = Arc::new(
        SqliteStorageInstance::open_default(&db_path, &namespace).expect("open bench copy"),
    );

    for sid in [
        "49c2e72c-aa41-47f7-a3be-89624c55966d",
        "6e8c5c81-0dff-4cde-98c6-d5ecbade36d3",
    ] {
        let archive = DisplayArchive::new(store.clone(), DisplayScope::new(&owner, sid, sid));
        let rev = archive.revision().await.expect("rev");
        let Some(high) = rev else {
            println!("BENCH sid={sid} missing");
            continue;
        };

        let t0 = std::time::Instant::now();
        let graph = match archive.graph_at(None).await {
            Ok(Some(g)) => g,
            Ok(None) => {
                println!("BENCH sid={sid} graph_at returned None");
                continue;
            }
            Err(e) => {
                panic!("graph_at sid={sid} failed: {e:?}");
            }
        };
        let graph_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = std::time::Instant::now();
        let recorder = match DisplayRecorder::open(
            archive.clone(),
            Arc::new(|_| serde_json::json!({})),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                panic!("cold open sid={sid} failed: {e:?}");
            }
        };
        let open_ms = t1.elapsed().as_secs_f64() * 1000.0;
        let _ = recorder.close().await;

        let t2 = std::time::Instant::now();
        let page = archive
            .query(0, Some(high), 128)
            .await
            .expect("query")
            .expect("page");
        let query_ms = t2.elapsed().as_secs_f64() * 1000.0;

        let t3 = std::time::Instant::now();
        let mut cursor = 0u64;
        let mut total_rows = 0u64;
        while cursor < high {
            let p = archive
                .query(cursor, Some(high), 128)
                .await
                .expect("scan")
                .expect("page");
            if p.records.is_empty() {
                break;
            }
            cursor = p.records.last().unwrap().sequence;
            total_rows += p.records.len() as u64;
            if p.next_cursor.is_none() {
                break;
            }
        }
        let full_scan_ms = t3.elapsed().as_secs_f64() * 1000.0;

        println!(
            "BENCH sid={sid} high={high} blocks={} checkpoints={} open_offsets_present={} page_len={} total_rows={total_rows} graph_ms={graph_ms:.2} open_ms={open_ms:.2} query128_ms={query_ms:.2} full_scan_ms={full_scan_ms:.2}",
            graph.blocks.len(),
            graph.checkpoints.len(),
            graph.open_offsets().is_some(),
            page.records.len(),
        );

        // Also benchmark batched write of 6,094 synthetic fork_record rows into a fresh temp session.
        if sid == "49c2e72c-aa41-47f7-a3be-89624c55966d" {
            let target_sid = "bench-fork-target-00000000000000";
            admit_ready(&store, &owner, target_sid, "bench-fork-op").await;
            let dst = DisplayArchive::new(
                store.clone(),
                DisplayScope::new(&owner, target_sid, target_sid),
            );
            let mut writer = dst.open().await.expect("open dst");
            let tw = std::time::Instant::now();
            let total = 6_094u64;
            let mut seq = 0u64;
            while seq < total {
                let start = seq;
                let end = (seq + 512).min(total);
                let batch: Vec<ArchiveRecord> = ((seq + 1)..=end)
                    .map(|n| ArchiveRecord {
                        sequence: n,
                        attempt_id: "bench-a".into(),
                        event: serde_json::json!({
                            "phase": "fork_record",
                            "display_graph_version": 1,
                            "source_session_id": sid,
                            "source_sequence": n,
                            "source_high_water": high,
                            "source_attempt_id": "bench-a",
                        }),
                    })
                    .collect();
                writer
                    .append_batch(start, &batch)
                    .await
                    .expect("append_batch");
                seq = end;
            }
            writer.flush().await.expect("flush dst");
            let batch_write_ms = tw.elapsed().as_secs_f64() * 1000.0;
            println!("BENCH batched_fork_write rows={total} batch_write_ms={batch_write_ms:.2}");
        }
    }
    store.drain().await.expect("drain");
}

fn m3a_pseudo_random(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push((x >> 24) as u8);
    }
    out
}

#[tokio::test]
async fn v3_pragmas_wal_governance_and_index_audit() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("v3.sqlite");
    let store = SqliteStorageInstance::open_default(&db, "ns-v3").expect("open v3");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("ro");
    let format: i64 = conn
        .query_row(
            "SELECT format FROM store_meta WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .expect("format");
    assert_eq!(format, 4);
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .expect("journal_mode");
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    let auto_vac: i64 = conn
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .expect("auto_vacuum");
    assert_eq!(auto_vac, 2, "auto_vacuum must be INCREMENTAL (2)");

    // Verify dead stream_events indexes are removed and ix_stream_body stays.
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='stream_events'")
        .expect("indexes");
    let indexes: BTreeSet<String> = stmt
        .query_map([], |r| r.get(0))
        .expect("map")
        .collect::<Result<_, _>>()
        .expect("collect");
    assert!(!indexes.contains("ix_stream_req_hash"));
    assert!(!indexes.contains("ix_stream_turn_pos"));
    assert!(indexes.contains("ix_stream_body"));
    drop(stmt);
    drop(conn);

    // Check writer-connection PRAGMAs via run_write/read invariant helper.
    store
        .run_write(|tx| {
            let sync: i64 = tx
                .query_row("PRAGMA synchronous", [], |r| r.get(0))
                .map_err(map_sql_err)?;
            assert_eq!(sync, 2, "PRAGMA synchronous must remain FULL (2)");
            let limit: i64 = tx
                .query_row("PRAGMA journal_size_limit", [], |r| r.get(0))
                .map_err(map_sql_err)?;
            assert_eq!(limit, 16 * 1024 * 1024);
            Ok(())
        })
        .await
        .expect("writer pragmas");

    // Write > 20 MiB of incompressible data and verify automatic WAL governance caps <= 16 MiB.
    let scope = ContentDomain::OwnerLibrary {
        owner: "wal-test".into(),
    };
    for i in 0..24u64 {
        let payload = m3a_pseudo_random(DEFAULT_CHUNK_BYTES, 0x1234_5678_9abc_def0 ^ (i + 1));
        store.put_bytes(&scope, &payload).await.expect("put 1mib");
    }
    let wal = dir.path().join("v3.sqlite-wal");
    let wal_auto_len = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    assert!(
        wal_auto_len <= 16 * 1024 * 1024,
        "automatic WAL governance must cap <= 16 MiB without explicit checkpoint, got {wal_auto_len}"
    );
    store.checkpoint_truncate().await.expect("checkpoint");
    let wal_len = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    assert!(
        wal_len <= 16 * 1024 * 1024,
        "WAL must be <= 16 MiB after checkpoint, got {wal_len}"
    );
    store.drain().await.expect("drain");
    let wal_after_drain = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    assert_eq!(wal_after_drain, 0, "WAL must be 0 B after clean drain");
}

#[tokio::test]
async fn v3_incompressible_1mib_chunk_round_trips_as_raw_frame() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("raw1m.sqlite");
    let store = SqliteStorageInstance::open_default(&db, "ns-raw").expect("open");
    let scope = ContentDomain::OwnerLibrary {
        owner: "raw-owner".into(),
    };
    let payload = m3a_pseudo_random(DEFAULT_CHUNK_BYTES, 0xfeed_face_cafe_babe);
    let expected_digest = Digest32::of_bytes(&payload);
    let cref = store.put_bytes(&scope, &payload).await.expect("put").value;
    assert_eq!(cref.digest, expected_digest);
    assert_eq!(cref.length, DEFAULT_CHUNK_BYTES as u64);

    let got = store
        .get_bytes(&scope, expected_digest)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(got, payload);

    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("ro");
    let (stored_len, tag): (i64, Vec<u8>) = conn
        .query_row(
            "SELECT length(inline_bytes), substr(inline_bytes, 1, 1) FROM contents WHERE owner = 'raw-owner'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("raw row");
    assert_eq!(stored_len, (DEFAULT_CHUNK_BYTES + 1) as i64);
    assert_eq!(tag, vec![0x00]);
    drop(conn);
    store.drain().await.expect("drain");
}
