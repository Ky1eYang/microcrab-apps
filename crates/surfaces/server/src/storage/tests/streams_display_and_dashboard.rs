//! Stream origin replay, Display dedup & nested bodies, Dashboard watermark, purge & derived usage.

pub(in crate::storage::tests) mod dashboard_purge;
mod usage_group;

pub(super) use super::harness::*;

async fn check_stream_origin_concurrent_replay(s: &AppStorage, label: &str) {
    let sid = format!("origin-race-{label}");
    AppDirectory::new(s.clone())
        .create(sample_session("owner", &sid, 0))
        .await
        .unwrap();
    let key = StreamKey {
        owner: "owner".into(),
        session_id: sid.clone(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let body = b"{\"usage\":\"winning-binding\"}".to_vec();
    let input = Digest32::of_bytes(&body);
    let contenders = 8usize;
    let barrier = Arc::new(Barrier::new(contenders));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..contenders {
        let store = s.clone();
        let key = key.clone();
        let body = body.clone();
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            store
                .backend()
                .append_event(
                    key,
                    0,
                    "same-origin".into(),
                    input,
                    &body,
                    "usage".into(),
                    None,
                    Some(input),
                    None,
                    1_000,
                    None,
                    Vec::new(),
                    Vec::new(),
                    None,
                )
                .await
        });
    }

    let mut inserted = 0usize;
    let mut replayed = 0usize;
    while let Some(result) = tasks.join_next().await {
        let outcome = result
            .unwrap()
            .unwrap_or_else(|error| panic!("{label}: same-binding append failed: {error}"));
        assert_eq!(
            outcome.value.0.seq, 1,
            "{label}: all contenders must observe the winning head"
        );
        assert_eq!(
            outcome.value.1.seq, 1,
            "{label}: all contenders must observe the persisted event"
        );
        assert_eq!(outcome.value.1.origin, "same-origin");
        if outcome.replayed {
            replayed += 1;
        } else {
            inserted += 1;
        }
    }
    assert_eq!(
        inserted, 1,
        "{label}: exactly one contender may insert the event"
    );
    assert_eq!(
        replayed,
        contenders - 1,
        "{label}: all same-binding losers must replay"
    );

    // Once a winner exists, concurrent callers with a changed binding must all
    // conflict without advancing the head or persisting the changed body.
    let changed_body = b"{\"usage\":\"changed-binding\"}".to_vec();
    let changed_input = Digest32::of_bytes(&changed_body);
    let barrier = Arc::new(Barrier::new(contenders));
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..contenders {
        let store = s.clone();
        let key = key.clone();
        let barrier = barrier.clone();
        let changed = index % 2 == 0;
        let body = if changed {
            changed_body.clone()
        } else {
            body.clone()
        };
        let input = if changed { changed_input } else { input };
        tasks.spawn(async move {
            barrier.wait().await;
            store
                .backend()
                .append_event(
                    key,
                    0,
                    "same-origin".into(),
                    input,
                    &body,
                    "usage".into(),
                    None,
                    Some(input),
                    None,
                    1_000,
                    None,
                    Vec::new(),
                    Vec::new(),
                    None,
                )
                .await
        });
    }
    let (mut matching_replays, mut binding_conflicts) = (0usize, 0usize);
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            Ok(outcome) => {
                assert!(
                    outcome.replayed,
                    "{label}: a matching existing origin must replay"
                );
                assert_eq!(outcome.value.0.seq, 1);
                matching_replays += 1;
            }
            Err(StoreError::Conflict(_)) => binding_conflicts += 1,
            Err(error) => panic!("{label}: unexpected changed-binding result: {error}"),
        }
    }
    assert_eq!(matching_replays, contenders / 2);
    assert_eq!(binding_conflicts, contenders / 2);
    assert_eq!(
        StreamPort::get_head(s.backend().as_ref(), &key)
            .await
            .unwrap()
            .unwrap()
            .seq,
        1
    );
    let events = s.backend().read_events(&key, 0, 16).await.unwrap();
    assert_eq!(
        events.len(),
        1,
        "{label}: conflicts must not append a second event"
    );
    let domain = ContentDomain::Session {
        owner: "owner".into(),
        session_id: sid,
    };
    assert!(
        s.backend()
            .get_bytes(&domain, changed_input)
            .await
            .unwrap()
            .is_none(),
        "{label}: changed-binding conflict must not persist content"
    );
}

#[tokio::test]
async fn stream_origin_concurrent_replay_memory() {
    let s = AppStorage::open_memory("origin-race-mem", CAP);
    check_stream_origin_concurrent_replay(&s, "memory").await;
    s.drain().await.unwrap();
}

#[tokio::test]
async fn stream_origin_concurrent_replay_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "origin-race-file", CAP).unwrap();
    check_stream_origin_concurrent_replay(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn stream_origin_concurrent_replay_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(
        dir.path().join("origin-race.sqlite"),
        "origin-race-sqlite",
        CAP,
    )
    .unwrap();
    check_stream_origin_concurrent_replay(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn stream_origin_concurrent_replay_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_origin_race_{}", uuid::Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let s = AppStorage::open_postgres(PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "origin-race-postgres".into(),
        frame_cap: CAP,
        max_conns: 16,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let result =
        tokio::spawn(
            async move { check_stream_origin_concurrent_replay(&runner, "postgres").await },
        )
        .await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    result.unwrap();
}


async fn check_display_dedup_and_dashboard(s: &AppStorage, label: &str) -> (usize, u64) {
    let _j = create(s, "disp-100").await;
    let provider = DisplayArchive::new(s.runtime_port(),
        DisplayScope::new("owner", "disp-100", "disp-100"),
    );
    let payload = "DISP-BODY-".repeat(410);
    let page = {
        let mut store = provider.open().await.unwrap();
        for seq in 1..=100u64 {
            let rec = ArchiveRecord {
                sequence: seq,
                attempt_id: "att-1".into(),
                event: json!({"phase":"text_delta","stream_offset":0,"text":payload}),
            };
            store.append(seq - 1, &rec).await.unwrap();
        }
        provider.query(0, Some(100), 128).await.unwrap().unwrap()
    };
    assert_eq!(page.records.len(), 100);
    assert_eq!(
        page.records[0].event["text"].as_str(),
        Some(payload.as_str())
    );
    assert_eq!(
        page.records[99].event["text"].as_str(),
        Some(payload.as_str())
    );
    // Verify Dashboard usage watermark monotonicity through AppDashboardStore.
    let dash = AppDashboardStore::new(s.clone());
    let usage_key = StreamKey {
        owner: "owner".into(),
        session_id: "disp-100".into(),
        kind: StreamKind::Usage,
        ledger: "default".into(),
    };
    let u1 = Digest32::of_bytes(b"u1");
    s.backend()
        .append_event(
            usage_key.clone(),
            0,
            "u1".into(),
            u1,
            b"{}",
            "usage".into(),
            None,
            None,
            None,
            10,
            None,
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    let u2 = Digest32::of_bytes(b"u2");
    s.backend()
        .append_event(
            usage_key.clone(),
            1,
            "u2".into(),
            u2,
            b"{}",
            "usage".into(),
            None,
            None,
            None,
            20,
            None,
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    assert!(
        dash.advance_usage_watermark(&usage_key, None, 3)
            .await
            .is_err()
    );
    let wm = dash
        .advance_usage_watermark(&usage_key, None, 2)
        .await
        .unwrap();
    assert_eq!(wm, 2);
    assert_eq!(
        dash.advance_usage_watermark(&usage_key, Some(2), 2)
            .await
            .unwrap(),
        2
    );
    assert!(
        dash.advance_usage_watermark(&usage_key, Some(2), 1)
            .await
            .is_err()
    );
    eprintln!("R8 display+dashboard {label} restored=100 watermark={wm}");
    (page.records.len(), wm)
}

#[tokio::test]
async fn display_100x_dedup_and_dashboard_memory() {
    let s = AppStorage::open_memory("disp-mem", CAP);
    check_display_dedup_and_dashboard(&s, "memory").await;
    s.drain().await.unwrap();
}

#[tokio::test]
async fn display_100x_dedup_and_dashboard_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "disp", CAP).unwrap();
    check_display_dedup_and_dashboard(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn display_100x_dedup_and_dashboard_sqlite() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("disp.sqlite");
    let s = AppStorage::open_sqlite(&db, "disp", CAP).unwrap();
    check_display_dedup_and_dashboard(&s, "sqlite").await;
    let conn = rusqlite::Connection::open(&db).unwrap();
    let stream_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM stream_events WHERE sid='disp-100' AND kind='display'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stream_count, 100);
    // Distinct 4 KiB payload blobs stored in `contents` must equal 1 (all 100 envelopes share one digest).
    let unique_large: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM contents WHERE scope='disp-100' AND length >= 4000",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        unique_large, 1,
        "100 identical Display event payloads must deduplicate to 1 object"
    );
    eprintln!(
        "R8 display sqlite dedup: stream_events={stream_count} unique_4k_contents={unique_large}"
    );
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn display_100x_dedup_and_dashboard_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_r8_{}", uuid::Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let s = AppStorage::open_postgres(PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "disp".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res =
        tokio::spawn(
            async move { check_display_dedup_and_dashboard(&runner, "postgres").await },
        )
        .await;
    let unique_large: i64 = admin
        .query_one(
            &format!("SELECT COUNT(*) FROM \"{schema}\".contents WHERE scope='disp-100' AND length >= 4000"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
    assert_eq!(
        unique_large, 1,
        "100 identical Display event payloads on PG must deduplicate to 1 object"
    );
    eprintln!("R8 display postgres dedup: unique_4k_contents={unique_large}");
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn producer_scale_metrics_sqlite() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("scale.sqlite");
    let s = AppStorage::open_sqlite(&db, "sc", CAP).unwrap();
    let j = create(&s, "scale-h").await;
    let mut h_report = Vec::new();
    let mut last_cp = String::new();
    let mut ctx = Context::new("SYS".into(), vec![], 4 * 1024 * 1024).unwrap();
    let mut limits = Limits::default();
    limits.max_context_bytes = 4 * 1024 * 1024;
    for step in 1..=1024usize {
        ctx.admit_user(format!("turn-{step}"), &json!({})).unwrap();
        let rec = Recover {
            prompt_config: None,
            state: SessionState::new(limits.clone()),
            context: ctx.snapshot().unwrap(),
            continuation: None,
            workspace: None,
            cache_report: None,
            agent: None,
        };
        j.commit(rec).await.unwrap();
        if matches!(step, 1 | 64 | 1024) {
            let cp = j.cursor().await.unwrap().checkpoint_id;
            let t = Instant::now();
            let (reopened, recovered) = CreatorJournal::open(s.runtime_port(), "owner", "scale-h", true,
            )
            .await
            .unwrap();
            assert!(recovered.is_some());
            assert_eq!(reopened.cursor().await.unwrap().checkpoint_id, cp);
            let cold_us = t.elapsed().as_micros();
            let bytes = std::fs::metadata(&db).unwrap().len();
            h_report.push((step, cold_us, bytes));
            last_cp = cp;
        }
    }
    assert!(!last_cp.is_empty());
    s.drain().await.unwrap();
    eprintln!("R8 SCALE H(step,cold_us,db_bytes)={h_report:?}");
}

// ---- Display: 100 distinct envelopes sharing one 4 KiB nested body + scope isolation ----
async fn check_display_100_nested_body_dedup_and_isolation(s: &AppStorage, label: &str) {
    let dir = AppDirectory::new(s.clone());
    dir.create(sample_session("owner", "sess-a", 0))
        .await
        .unwrap();
    dir.create(sample_session("owner", "sess-b", 0))
        .await
        .unwrap();
    let big = "D".repeat(4096);
    let scope_a = DisplayScope::new("owner", "sess-a", "sess-a");
    let scope_b = DisplayScope::new("owner", "sess-b", "sess-b");
    let s_blocking = s.clone();
    let big_blocking = big.clone();
    let originals = {
        let provider_a = DisplayArchive::new(s_blocking.runtime_port(), scope_a);
        let provider_b = DisplayArchive::new(s_blocking.runtime_port(), scope_b);
        let mut store_a = provider_a.open().await.unwrap();
        let mut store_b = provider_b.open().await.unwrap();
        let mut originals = Vec::new();
        for i in 0..100u64 {
            let record = ArchiveRecord {
                sequence: i + 1,
                attempt_id: format!("att-{i:03}"),
                event: serde_json::json!({
                    "phase": "text_delta",
                    "stream_offset": i * 100,
                    "text": "short",
                    "payload": { "body": big_blocking },
                }),
            };
            store_a.append(i, &record).await.unwrap();
            originals.push(record);
        }
        store_a.append(0, &originals[0]).await.unwrap();
        store_a.append(99, &originals[99]).await.unwrap();
        assert_eq!(store_a.revision().await.unwrap(), 100);
        // Scope B writes the same 4 KiB nested body; must stay strictly isolated to scope B.
        store_b
            .append(
                0,
                &ArchiveRecord {
                    sequence: 1,
                    attempt_id: "att-b-0".into(),
                    event: serde_json::json!({
                        "phase": "text_delta",
                        "stream_offset": 0,
                        "text": "short",
                        "payload": { "body": big_blocking },
                    }),
                },
            )
            .await
            .unwrap();
        assert!(store_b.append(0, &originals[0]).await.is_err());
        assert_eq!(store_b.revision().await.unwrap(), 1);
        originals
    };
    let head_before = StreamPort::get_head(
        s.backend().as_ref(),
        &StreamKey {
            owner: "owner".into(),
            session_id: "sess-a".into(),
            kind: StreamKind::Display,
            ledger: String::new(),
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(head_before.seq, 100);
    // Repeat the exact caller inputs on a reopened store and read the page
    // afterwards. No stale sequence may change the graph or its checkpoint.
    let disp_key = StreamKey {
        owner: "owner".into(),
        session_id: "sess-a".into(),
        kind: StreamKind::Display,
        ledger: String::new(),
    };
    let events_a = s.backend().read_events(&disp_key, 0, 128).await.unwrap();
    assert_eq!(events_a.len(), 100);
    let runner = s.clone();
    let (page_a, mut stale_writer) = {
        let provider = DisplayArchive::new(runner.runtime_port(),
            DisplayScope::new("owner", "sess-a", "sess-a"),
        );
        let mut reopened = provider.open().await.unwrap();
        for record in originals.iter().rev() {
            reopened.append(record.sequence - 1, record).await.unwrap();
        }
        let mut changed = originals[0].clone();
        changed.event["payload"]["body"] = json!("changed");
        assert!(matches!(
            reopened.append(0, &changed).await,
            Err(microcrab_session::Error::Protocol(_))
        ));
        let mut changed = originals[99].clone();
        changed.attempt_id.push_str("-changed");
        assert!(matches!(
            reopened.append(99, &changed).await,
            Err(microcrab_session::Error::Protocol(_))
        ));
        assert!(reopened.append(0, &originals[99]).await.is_err());
        assert_eq!(reopened.revision().await.unwrap(), 100);
        let wrong_root = DisplayArchive::new(runner.runtime_port(),
            DisplayScope::new("owner", "sess-b", "sess-a"),
        );
        assert!(wrong_root.open().await.is_err());
        assert!(wrong_root.query(0, None, 1).await.is_err());
        let page = provider.query(0, None, 100).await.unwrap().unwrap();
        assert_eq!(page.records, originals);
        assert_eq!((page.high_water, page.next_cursor), (100, None));
        (page, reopened)
    };
    assert_eq!(
        StreamPort::get_head(s.backend().as_ref(), &disp_key)
            .await
            .unwrap(),
        Some(head_before)
    );
    assert_eq!(
        s.backend().read_events(&disp_key, 0, 128).await.unwrap(),
        events_a
    );
    assert_eq!(page_a.records.len(), 100);
    for (idx, rec) in page_a.records.iter().enumerate() {
        assert_eq!(
            rec.event["payload"]["body"].as_str(),
            Some(big.as_str()),
            "{label}: nested body mismatch at {idx}"
        );
        assert_eq!(
            rec.event["stream_offset"].as_u64(),
            Some((idx as u64) * 100),
            "{label}: offset mismatch at {idx}"
        );
    }
    let big_digest = Digest32::of_bytes(&serde_json::to_vec(&big).unwrap());
    let dom_a = ContentDomain::Session {
        owner: "owner".into(),
        session_id: "sess-a".into(),
    };
    let dom_b = ContentDomain::Session {
        owner: "owner".into(),
        session_id: "sess-b".into(),
    };
    let raw_big = Digest32::of_bytes(big.as_bytes());
    assert!(
        s.backend()
            .get_bytes(&dom_a, raw_big)
            .await
            .unwrap()
            .is_some()
            || s.backend()
                .get_bytes(&dom_a, big_digest)
                .await
                .unwrap()
                .is_some(),
        "{label}: missing body in scope A"
    );
    assert!(
        s.backend()
            .get_bytes(&dom_b, raw_big)
            .await
            .unwrap()
            .is_some()
            || s.backend()
                .get_bytes(&dom_b, big_digest)
                .await
                .unwrap()
                .is_some(),
        "{label}: missing body in scope B"
    );
    let owner = OwnerScope::new("owner").unwrap();
    let session = s.backend()
        .get_session(&owner, "sess-a")
        .await
        .unwrap()
        .unwrap();
    s.backend()
        .retire_directory_session(&owner, "sess-a", session.rev, 200)
        .await
        .unwrap();
    let old = page_a.records[0].clone();
    let replay = stale_writer.append(0, &old).await;
    assert!(matches!(replay, Err(microcrab_session::Error::Closed)));
    eprintln!("Display 100-message nested body dedup + scope isolation passed on {label}");
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn display_100_nested_dedup_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "d100", CAP).unwrap();
    check_display_100_nested_body_dedup_and_isolation(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn display_100_nested_dedup_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("d100.sqlite"), "d100", CAP).unwrap();
    check_display_100_nested_body_dedup_and_isolation(&s, "sqlite").await;
    // Verify exact SQLite count: only 1 content row of length 4096 inside sess-a.
    let conn = rusqlite::Connection::open(dir.path().join("d100.sqlite")).unwrap();
    let count_a: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM contents WHERE owner='owner' AND scope LIKE '%sess-a%' AND length>=4096",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let count_b: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM contents WHERE owner='owner' AND scope LIKE '%sess-b%' AND length>=4096",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        count_a, 1,
        "scope A must hold exactly one 4 KiB body across 100 distinct events"
    );
    assert_eq!(count_b, 1, "scope B must hold its own isolated 4 KiB body");
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn display_100_nested_dedup_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_d100_{}", uuid::Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let s = AppStorage::open_postgres(PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "d100".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res = tokio::spawn(async move {
        check_display_100_nested_body_dedup_and_isolation(&runner, "postgres").await;
    })
    .await;
    let row = admin
        .query_one(
            &format!("SELECT COUNT(*) FROM {schema}.contents WHERE owner='owner' AND scope LIKE '%sess-a%' AND length>=4096"),
            &[],
        )
        .await
        .unwrap();
    let count_a: i64 = row.get(0);
    let row_b = admin
        .query_one(
            &format!("SELECT COUNT(*) FROM {schema}.contents WHERE owner='owner' AND scope LIKE '%sess-b%' AND length>=4096"),
            &[],
        )
        .await
        .unwrap();
    let count_b: i64 = row_b.get(0);
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
    assert_eq!(
        count_a, 1,
        "PG scope A must hold exactly one 4 KiB body across 100 distinct events"
    );
    assert_eq!(
        count_b, 1,
        "PG scope B must hold its own isolated 4 KiB body"
    );
}

// ---- P0-3: >512 aggregate_usage.jsonl streams MUST NOT starve lagging usage.jsonl ----
async fn check_520_aggregates_do_not_starve_usage(s: &AppStorage, label: &str) {
    let dir = AppDirectory::new(s.clone());
    let body = b"{\"input_tokens\":5,\"output_tokens\":5,\"total_tokens\":10}";
    let d_body = Digest32::of_bytes(body);
    for i in 0..520u32 {
        let sid = format!("a-agg-{i:04}");
        dir.create(sample_session("owner", &sid, 0)).await.unwrap();
        s.backend()
            .append_event(
                StreamKey {
                    owner: "owner".into(),
                    session_id: sid,
                    kind: StreamKind::Usage,
                    ledger: "aggregate_usage.jsonl".into(),
                },
                0,
                format!("agg-{i}"),
                d_body,
                body,
                "usage".into(),
                None,
                Some(d_body),
                None,
                1000,
                None,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await
            .unwrap();
    }
    let target_sid = "z-real-lagging";
    dir.create(sample_session("owner", target_sid, 0))
        .await
        .unwrap();
    let target_key = StreamKey {
        owner: "owner".into(),
        session_id: target_sid.into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    s.backend()
        .append_event(
            target_key.clone(),
            0,
            "real-1".into(),
            d_body,
            body,
            "usage".into(),
            None,
            Some(d_body),
            None,
            2000,
            None,
            Vec::new(),
            Vec::new(),
            None,
        )
        .await
        .unwrap();
    let lagging = s.backend().list_lagging_usage_streams(256).await.unwrap();
    assert!(
        lagging.iter().any(|k| k == &target_key),
        "{label}: lagging usage.jsonl was starved by 520 aggregate streams (got {} rows)",
        lagging.len()
    );
    eprintln!(
        "P0-3 SQL filter-before-LIMIT passed on {label}: found z-real-lagging past 520 aggregates"
    );
}

#[tokio::test]
async fn dashboard_520_aggregates_do_not_starve_usage_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "aggf", CAP).unwrap();
    check_520_aggregates_do_not_starve_usage(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn dashboard_520_aggregates_do_not_starve_usage_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("aggs.sqlite"), "aggs", CAP).unwrap();
    check_520_aggregates_do_not_starve_usage(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn dashboard_520_aggregates_do_not_starve_usage_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_agg_{}", uuid::Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let s = AppStorage::open_postgres(PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "aggp".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res = tokio::spawn(async move {
        check_520_aggregates_do_not_starve_usage(&runner, "postgres").await
    })
    .await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
}
