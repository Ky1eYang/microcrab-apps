//! S5 checks for terminal replay and durable progress at a fixed client count.
mod guarded;
#[cfg(feature = "storage-postgres")]
mod quota_race;

use super::*;
use crate::storage::load_metrics::{ACTIVE, Measurements, REPORT_CONFIG};
use microcrab_session::runtime::journal::{
    FileVersions,
    file_versions_types::{Authority, Entry, FileVersionHeader},
};
use tokio::task::JoinSet;

const OWNER: &str = "load-owner";
const SID: &str = "replay-session";
const OP: &str = "create-replay-session";
const RESULT: &[u8] = br#"{"created":true}"#;
const CONTENDERS: usize = 100;
const CLIENTS: [usize; 3] = [1, 8, 32];
const STEPS: usize = 4;
const AGENT: &str = "agt_0123456789abcdef";
const CARRIER: &[u8] = &[0x5a; 128];

fn owner() -> OwnerScope {
    OwnerScope::new(OWNER).unwrap()
}

fn domain(sid: &str) -> ContentDomain {
    ContentDomain::Session {
        owner: OWNER.into(),
        session_id: sid.into(),
    }
}

async fn admit(
    s: &AppStorage,
    title: &str,
) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>> {
    let scope = SessionScope {
        owner: OWNER.into(),
        session_id: SID.into(),
        root_session: SID.into(),
        parent_session: None,
        project_id: None,
    };
    let binding = RequestBinding {
        op_id: OP.into(),
        owner: OWNER.into(),
        target_kind: TargetKind::Session,
        session_id: Some(SID.into()),
        subject: None,
        method: "session.create".into(),
        input_hash: canonical_hash("session.create", &(OWNER, SID, title)).unwrap(),
    };
    s.backend()
        // A session moved to Ready must carry its settings snapshot. Keep the
        // fixture aligned with the production admission contract so this test
        // reaches the replay window it is intended to measure.
        .admit_session(
            scope,
            None,
            title.into(),
            Some(b"{}".to_vec()),
            None,
            binding,
            10,
        )
        .await
}

async fn settle(
    s: &AppStorage,
    result: &[u8],
) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>> {
    s.backend()
        .settle_session_operation(
            &owner(),
            OP,
            1,
            1,
            SessionStateKind::Ready,
            None,
            OperationPhase::Succeeded,
            Some(result.to_vec().into()),
            None,
            None,
            None,
            11,
        )
        .await
}

// The first race observes an admitted operation. A second race after reopen must
// return the settled descriptor and receipt to every observer, including timestamps.
async fn admission_race(s: &AppStorage, winners: usize) -> (SessionDescriptor, OperationEntry) {
    let barrier = Arc::new(Barrier::new(CONTENDERS));
    let mut tasks = JoinSet::new();
    for _ in 0..CONTENDERS {
        let (s, barrier) = (s.clone(), barrier.clone());
        tasks.spawn(async move {
            barrier.wait().await;
            admit(&s, "original").await.unwrap()
        });
    }
    let mut first = None;
    let mut inserted = 0;
    while let Some(task) = tasks.join_next().await {
        let out = task.unwrap();
        if out.replayed {
            assert!(out.writes.is_zero_business_write(), "{:?}", out.writes);
        } else {
            assert!(!out.writes.is_zero_business_write());
            inserted += 1;
        }
        if let Some(ref receipt) = first {
            assert_eq!(receipt, &out.value);
        } else {
            first = Some(out.value);
        }
    }
    assert_eq!(inserted, winners);
    first.unwrap()
}

fn versions() -> FileVersions {
    let header = FileVersionHeader {
        session: SID.into(),
        revision: 1,
        generation: 1,
        salt: uuid::Uuid::from_u128(42),
        authority: Some(Authority {
            host: "local".into(),
            epoch: 1,
        }),
    };
    let entries = ["a", "b"]
        .into_iter()
        .map(|digit| {
            let entry = Entry {
                generation: 1,
                path: format!("{digit}.txt"),
                version: digit.repeat(64),
                observed: true,
            };
            (format!("fv_{}", digit.repeat(16)), entry)
        })
        .collect();
    FileVersions::from_parts(header, entries)
}

async fn usage(s: &AppStorage, body: &[u8]) -> CommitOutcome<(StreamHeadEntry, StreamEventEntry)> {
    let key = StreamKey {
        owner: OWNER.into(),
        session_id: SID.into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let digest = Digest32::of_bytes(body);
    s.backend()
        .append_event(
            key,
            0,
            "usage-origin".into(),
            digest,
            body,
            "usage".into(),
            None,
            Some(digest),
            None,
            12,
            None,
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap()
}

struct Settled {
    receipt: (SessionDescriptor, OperationEntry),
    guarded: guarded::Receipts,
    event: StreamEventEntry,
    head: StreamHeadEntry,
    body: Vec<u8>,
}

async fn seed(s: &AppStorage, label: &str) -> Settled {
    eprintln!(
        "[S5] backend={label} server_version={} schema_format={} os={} arch={} workers=4 carrier_bytes={} max_outstanding_per_client=1",
        env!("CARGO_PKG_VERSION"),
        crate::storage::schema::SCHEMA_FORMAT_VERSION,
        std::env::consts::OS,
        std::env::consts::ARCH,
        CARRIER.len()
    );
    let (creating, operation) = admission_race(s, 1).await;
    assert_eq!(creating.pending_op.as_deref(), Some(OP));
    assert_eq!(operation.phase, OperationPhase::Admitted);
    assert_eq!((creating.rev, operation.rev), (1, 1));
    let terminal = settle(s, RESULT).await.unwrap();
    assert!(!terminal.replayed);
    let (session, operation) = &terminal.value;
    assert_eq!(session.state, SessionStateKind::Ready);
    assert!(session.pending_op.is_none());
    assert_eq!((session.rev, operation.rev), (2, 2));
    assert_eq!(operation.phase, OperationPhase::Succeeded);
    assert_eq!(operation.result, Some(Digest32::of_bytes(RESULT)));
    let guarded = guarded::seed(s).await;
    RuntimeJournalBackend::new(s.runtime_port(), OWNER, SID)
        .store_file_versions(SID, versions())
        .await
        .unwrap();
    let body = serde_json::to_vec(&json!({"usage": "x".repeat(CAP)})).unwrap();
    let first = usage(s, &body).await;
    assert!(!first.replayed);
    let (mut head, event) = first.value;
    assert_eq!(head.seq, 1);
    assert_eq!(event.body, Digest32::of_bytes(&body));
    s.backend()
        .advance_dashboard_through(&head.key, None, 1)
        .await
        .unwrap();
    head.dashboard_through = Some(1);
    for clients in CLIENTS {
        for hot in [false, true] {
            load(s, label, clients, hot).await;
        }
    }
    s.drain().await.unwrap();
    Settled {
        receipt: terminal.value,
        guarded,
        event,
        head,
        body,
    }
}

async fn verify(s: &AppStorage, label: &str, expected: Settled) {
    let start = Instant::now();
    for clients in CLIENTS {
        for hot in [false, true] {
            verify_queues(s, clients, hot).await;
        }
    }
    eprintln!(
        "[S5] backend={label} recovered_inbox_check_us={} rss_current_peak_kib={:?}",
        start.elapsed().as_micros(),
        runtime_scale::rss_kib()
    );
    guarded::verify(s, label, expected.guarded).await;
    for _ in 0..CONTENDERS {
        let out = admit(s, "original").await.unwrap();
        assert!(
            out.replayed && out.writes.is_zero_business_write(),
            "{:?}",
            out.writes
        );
        assert_eq!(out.value, expected.receipt);
    }
    assert_eq!(admission_race(s, 0).await, expected.receipt);
    assert!(matches!(
        admit(s, "changed").await,
        Err(StoreError::Conflict(_))
    ));
    let replay = settle(s, RESULT).await.unwrap();
    assert!(replay.replayed && replay.writes.is_zero_business_write());
    assert_eq!(replay.value, expected.receipt);
    assert!(matches!(
        settle(s, b"other").await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        s.backend()
            .get_session(&owner(), SID)
            .await
            .unwrap()
            .unwrap(),
        expected.receipt.0
    );
    assert_eq!(
        s.backend()
            .get_operation(&owner(), OP)
            .await
            .unwrap()
            .unwrap(),
        expected.receipt.1
    );
    assert_eq!(
        s.backend()
            .list_session_operations(&owner(), SID)
            .await
            .unwrap(),
        vec![expected.receipt.1]
    );
    assert_eq!(
        s.backend()
            .get_bytes(&domain(SID), Digest32::of_bytes(RESULT))
            .await
            .unwrap()
            .unwrap(),
        RESULT
    );
    let duplicate = usage(s, &expected.body).await;
    assert!(duplicate.replayed && duplicate.writes.is_zero_business_write());
    assert_eq!(duplicate.value.0, expected.head);
    assert_eq!(duplicate.value.1, expected.event);
    assert_eq!(
        s.backend()
            .advance_dashboard_through(&expected.head.key, Some(1), 1)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        StreamPort::get_head(s.backend().as_ref(), &expected.head.key)
            .await
            .unwrap()
            .unwrap(),
        expected.head
    );
    assert_eq!(
        s.backend()
            .read_events(&expected.head.key, 0, 2)
            .await
            .unwrap(),
        vec![expected.event]
    );
    let hit = s
        .backend()
        .put_bytes(&domain(SID), &expected.body)
        .await
        .unwrap();
    assert!(hit.replayed && hit.writes.is_zero_business_write());
    assert_eq!(hit.value.digest, Digest32::of_bytes(&expected.body));
    let bytes = s
        .backend()
        .get_bytes(&domain(SID), hit.value.digest)
        .await
        .unwrap()
        .unwrap();
    assert!(bytes == expected.body, "multi-frame body changed");
    let journal = RuntimeJournalBackend::new(s.runtime_port(), OWNER, SID);
    journal.store_file_versions(SID, versions()).await.unwrap();
    assert_eq!(
        journal.load_file_versions().await.unwrap().unwrap(),
        versions()
    );
    eprintln!(
        "[S5] backend={label} first_race={CONTENDERS} winners=1 sequential={CONTENDERS} replay_race={CONTENDERS} terminal=1 replay_business_writes=0"
    );
}

fn queue_id(clients: usize, hot: bool, client: usize) -> String {
    if hot {
        format!("hot-{clients}")
    } else {
        format!("ind-{clients}-{client}")
    }
}

// Every client owns one outstanding request at a time. Contention must never
// silently drop a message or return a receipt belonging to another client.
async fn load(s: &AppStorage, label: &str, clients: usize, hot: bool) {
    let directory = AppDirectory::new(s.clone());
    let sessions = if hot { 1 } else { clients };
    for c in 0..sessions {
        let sid = queue_id(clients, hot, c);
        directory
            .create(sample_session(OWNER, &sid, 0))
            .await
            .unwrap();
        let head = REPORT_CONFIG
            .scope(
                clients == CLIENTS[0] && !hot && c == 0,
                s.backend().init_agent(&owner(), &sid, AGENT.into()),
            )
            .await
            .unwrap();
        assert!(!head.replayed && head.value.rev == 0 && head.value.next_ordinal == 1);
    }
    let digest = Digest32::of_bytes(CARRIER);
    let barrier = Arc::new(Barrier::new(clients + 1));
    let measurements = Arc::new(Measurements::default());
    // Use the first participant past the barrier as a common clock. Even a
    // client scheduled late for its first operation contributes its full delay.
    let release = Arc::new(std::sync::OnceLock::new());
    let mut tasks = JoinSet::new();
    for c in 0..clients {
        let (s, barrier) = (s.clone(), barrier.clone());
        let sid = queue_id(clients, hot, c);
        let release = release.clone();
        tasks.spawn(ACTIVE.scope(measurements.clone(), async move {
            let mut samples = Vec::with_capacity(STEPS);
            let owner = owner();
            barrier.wait().await;
            let origin = *release.get_or_init(Instant::now);
            let client_start = Instant::now();
            for step in 0..STEPS {
                let op = format!("message-{c}-{step}");
                let start = Instant::now();
                let out = s
                    .backend()
                    .admit_message(&owner, &sid, AGENT, op.clone(), digest, CARRIER, None)
                    .await
                    .unwrap();
                let done = Instant::now();
                samples.push((
                    (done - start).as_micros(),
                    (done - origin).as_micros(),
                    out.writes,
                ));
                let (head, row) = out.value;
                assert!(!out.replayed);
                assert_eq!(row.message_op, op);
                assert_eq!(row.session_id, sid);
                assert_eq!(head.rev, row.receipt_seq);
                assert_eq!(head.next_ordinal, row.ordinal + 1);
                assert_eq!(
                    out.writes.rows_inserted,
                    1 + out.writes.content_manifests_added
                );
                assert_eq!((out.writes.rows_updated, out.writes.rows_deleted), (1, 0));
            }
            (c, client_start.elapsed().as_micros(), samples)
        }));
    }
    let mut elapsed = Vec::with_capacity(clients * STEPS);
    let (mut slowest_client, mut max_rows, mut max_bytes, mut allocated) =
        (0u128, 0u64, 0u64, 0u64);
    let mut progress = vec![Vec::with_capacity(STEPS); clients];
    let mut max_gap_us = 0;
    barrier.wait().await;
    let start = *release.get_or_init(Instant::now);
    while let Some(task) = tasks.join_next().await {
        let (client, client_us, samples) = task.unwrap();
        slowest_client = slowest_client.max(client_us);
        let mut previous = 0;
        for (us, completion_us, writes) in samples {
            elapsed.push(us);
            max_gap_us = max_gap_us.max(completion_us - previous);
            previous = completion_us;
            progress[client].push(completion_us);
            max_rows = max_rows.max(writes.total_row_mutations());
            max_bytes = max_bytes.max(writes.content_bytes_added);
            allocated += writes.content_bytes_added;
        }
    }
    let duration = start.elapsed();
    assert!(progress.iter().all(|times| times.len() == STEPS));
    let (last_client, max_completion_us) = progress
        .iter()
        .enumerate()
        .map(|(client, times)| (client, times[STEPS - 1]))
        .max_by_key(|&(_, time)| time)
        .unwrap();
    assert_eq!(elapsed.len(), clients * STEPS);
    assert_eq!(allocated, (sessions * CARRIER.len()) as u64);
    elapsed.sort_unstable();
    let p = |percent: usize| elapsed[(elapsed.len() * percent).div_ceil(100) - 1];
    let ops_per_sec = elapsed.len() as f64 / duration.as_secs_f64();
    eprintln!(
        "[S5] backend={label} hot={hot} clients={clients} steps={STEPS} warmup=0 frame_cap={CAP} ops_per_sec={ops_per_sec:.2} p50_us={} p95_us={} p99_us={} max_client_us={slowest_client} max_rows={max_rows} max_new_payload_bytes={max_bytes} rss_current_peak_kib={:?}",
        p(50),
        p(95),
        p(99),
        runtime_scale::rss_kib()
    );
    eprintln!(
        "[S5] backend={label} hot={hot} clients={clients} all_completed={clients} last_client={last_client} max_completion_us={max_completion_us} max_progress_gap_us={max_gap_us} completion_us_by_client_step={progress:?}"
    );
    measurements.report(label, clients, hot, STEPS);
}

async fn verify_queues(s: &AppStorage, clients: usize, hot: bool) {
    let mut queues = BTreeMap::<String, BTreeMap<String, (usize, usize)>>::new();
    let mut next_step = vec![0; clients];
    for c in 0..clients {
        let ops = queues.entry(queue_id(clients, hot, c)).or_default();
        for step in 0..STEPS {
            assert!(
                ops.insert(format!("message-{c}-{step}"), (c, step))
                    .is_none()
            );
        }
    }
    let digest = Digest32::of_bytes(CARRIER);
    for (sid, mut ops) in queues {
        let head = InboxPort::get_head(s.backend().as_ref(), &owner(), &sid)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(head.rev, ops.len() as u64);
        assert_eq!(head.next_ordinal, head.rev + 1);
        let rows = s.backend().list_queued(&owner(), &sid).await.unwrap();
        assert_eq!(rows.len(), ops.len());
        for (index, row) in rows.into_iter().enumerate() {
            assert_eq!(row.owner, OWNER);
            assert_eq!(row.session_id, sid);
            assert_eq!(row.agent, AGENT);
            assert_eq!(row.ordinal, index as u64 + 1);
            assert_eq!(row.receipt_seq, row.ordinal);
            assert_eq!(row.status, InboxStatus::Queued);
            assert_eq!((row.carrier, row.input_hash), (Some(digest), digest));
            let (client, step) = ops.remove(&row.message_op).unwrap_or_else(|| {
                panic!("{sid} duplicate or foreign operation {}", row.message_op)
            });
            assert_eq!(step, next_step[client], "{sid} reordered client {client}");
            next_step[client] += 1;
        }
        assert!(ops.is_empty(), "{sid} missing operations {ops:?}");
        let bytes = s
            .backend()
            .get_bytes(&domain(&sid), digest)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes, CARRIER);
    }
    assert_eq!(next_step, vec![STEPS; clients]);
}

// Compare the complete synthetic store after reopening so writer-epoch changes
// are outside the replay window. The append-only WAL exposes identical rewrites.
#[cfg(feature = "storage-file")]
fn files(
    root: &std::path::Path,
) -> BTreeMap<std::path::PathBuf, (Digest32, std::time::SystemTime)> {
    let mut snapshot = BTreeMap::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            snapshot.extend(files(&entry.path()));
        } else {
            let metadata = entry.metadata().unwrap();
            // An empty exclusive lease has no bytes to read. Windows rejects
            // even a zero-length read while its writer owns the lock. Keep the
            // path, empty digest and mtime in both snapshots like every file.
            let bytes = if metadata.len() == 0 {
                Vec::new()
            } else {
                std::fs::read(entry.path()).unwrap()
            };
            snapshot.insert(
                entry.path(),
                (Digest32::of_bytes(&bytes), metadata.modified().unwrap()),
            );
        }
    }
    snapshot
}

#[cfg(feature = "storage-file")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_load_file() {
    let dir = TempDir::new().unwrap();
    eprintln!("[S5] backend=file wal=MCF3WAL durability=sync_all_per_transaction");
    let open = || AppStorage::open_file(dir.path(), "s5-replay", CAP).unwrap();
    let expected = seed(&open(), "file").await;
    let start = Instant::now();
    let s = open();
    eprintln!(
        "[S5] backend=file reopen_us={}",
        start.elapsed().as_micros()
    );
    let before = files(dir.path());
    verify(&s, "file", expected).await;
    s.drain().await.unwrap();
    assert_eq!(files(dir.path()), before);
}

// AFTER ROW guards catch churn even when all primary keys and row counts survive.
// They are installed only after the cold open, on the disposable test instance.
#[cfg(feature = "storage-sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_load_sqlite() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("load.sqlite");
    let open = || AppStorage::open_sqlite(&db, "s5-replay", CAP).unwrap();
    let expected = seed(&open(), "sqlite").await;
    let start = Instant::now();
    let s = open();
    eprintln!(
        "[S5] backend=sqlite reopen_us={}",
        start.elapsed().as_micros()
    );
    let mut guards = String::from("BEGIN;");
    for table in crate::storage::schema::TABLES {
        let name = table.name;
        for action in ["INSERT", "UPDATE", "DELETE"] {
            guards.push_str(&format!(
                "CREATE TRIGGER guard_{action}_{name} AFTER {action} ON [{name}]
                 BEGIN SELECT RAISE(ABORT, 'replay {action} on {name}'); END;"
            ));
        }
    }
    guards.push_str("COMMIT;");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(&guards)
        .unwrap();
    verify(&s, "sqlite", expected).await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn replay_load_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_s5_{}", uuid::Uuid::new_v4().simple());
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
    let admin = Arc::new(admin);
    let result = {
        let (admin, schema) = (admin.clone(), schema.clone());
        tokio::spawn(async move {
            let options = PostgresOpenOptions {
                url,
                schema: schema.clone(),
                namespace: "s5-replay".into(),
                frame_cap: CAP,
                max_conns: 16,
                read_only: false,
            };
            eprintln!("[S5] backend=postgres pool_cap={}", options.max_conns);
            let expected = seed(
                &AppStorage::open_postgres(options.clone()).await.unwrap(),
                "postgres",
            )
            .await;
            let start = Instant::now();
            let s = AppStorage::open_postgres(options).await.unwrap();
            eprintln!(
                "[S5] backend=postgres reopen_us={}",
                start.elapsed().as_micros()
            );
            quota_race::simultaneous_deletes(&s, &admin, &schema).await;
            let mut guards = format!(
                "CREATE FUNCTION {schema}.fail_write() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN RAISE EXCEPTION 'replay % on %', TG_OP, TG_TABLE_NAME; END; $$;"
            );
            for table in crate::storage::schema::TABLES {
                guards.push_str(&format!(
                    "CREATE TRIGGER guard_write AFTER INSERT OR UPDATE OR DELETE ON {schema}.{}
                     FOR EACH ROW EXECUTE FUNCTION {schema}.fail_write();",
                    table.name
                ));
            }
            admin.batch_execute(&guards).await.unwrap();
            verify(&s, "postgres", expected).await;
            s.drain().await.unwrap();
        })
        .await
    };
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    result.unwrap();
}
