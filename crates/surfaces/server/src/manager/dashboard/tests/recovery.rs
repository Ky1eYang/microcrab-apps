//! Relay has no Usage source to replay. Reopen the actual storage authority
//! between delivery, unnotified Session catch-up, and retention checks.
use super::*;
use crate::storage::{app::AppStorage, orchestrator::dashboard::AppDashboardStore};
use microcrab_storage::ir::{StoreResult, StreamKey, StreamKind, StreamPort};

const OWNER: &str = "dashboard-owner";
const SESSION: &str = "dashboard-session";
const ORIGIN: &str = "same-origin";
const NAMESPACE: &str = "dashboard-recovery";
const FRAME_CAP: usize = 64 * 1024;
const BODY: &[u8] = br#"{"samples":1,"input_tokens":5,"output_tokens":4,"total_tokens":9}"#;

fn dimensions(origin: &str, ts_ms: u64) -> Option<Vec<u8>> {
    let dims = DimensionMetrics {
        event_id: stable_event_id(Source::Session, SESSION, origin),
        ts_ms,
        request_id: Some(origin.into()),
        source: Source::Session,
        source_id: SESSION.into(),
        source_label: None,
        provider_id: Some("session-provider".into()),
        model: Some("session-model".into()),
        protocol: None,
        outcome: Outcome::Accepted,
        status_code: Some(200),
        latency_ms: Some(41),
        ttft_ms: None,
    };
    Some(serde_json::to_vec(&dims).unwrap())
}

async fn check_head(storage: &AppStorage, ledger: &str, seq: u64, through: Option<u64>) {
    let key = StreamKey {
        owner: OWNER.into(),
        session_id: SESSION.into(),
        kind: StreamKind::Usage,
        ledger: ledger.into(),
    };
    let head = StreamPort::get_head(&**storage.backend(), &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (head.seq, head.dashboard_through),
        (seq, through),
        "{ledger}"
    );
}

async fn check_recovery<F>(open: impl Fn() -> F)
where
    F: std::future::Future<Output = StoreResult<AppStorage>>,
{
    let owner = owner_key(OWNER);
    let activation = crate::manager::now() - DAY_MS;
    let relay = {
        let storage = open().await.unwrap();
        create_session(&storage, OWNER, SESSION).await;
        let store = AppDashboardStore::new(storage.clone());
        assert_eq!(
            store.activation_since_ms(activation).await.unwrap(),
            activation
        );
        let dashboard = Dashboard::open_with_storage(storage.clone()).await.unwrap();
        dashboard.record_relay(
            OWNER,
            "relay-key",
            "Relay",
            ORIGIN,
            Model {
                provider_id: "relay-provider".into(),
                model: "relay-model".into(),
                protocol: Some(Protocol::OpenaiCompatible),
            },
            Terminal {
                outcome: Outcome::Cancelled,
                status_code: None,
                latency_ms: Some(32),
                ttft_ms: None,
                usage: None,
            },
        );
        let snapshot = dashboard.snapshot(OWNER).await.unwrap();
        assert_eq!(snapshot.rows.len(), 1);
        let event = &snapshot.rows[0];
        assert_eq!(event.source, Source::Relay);
        assert_eq!(
            event.event_id,
            stable_event_id(Source::Relay, "relay-key", ORIGIN)
        );
        assert!(event.usage.is_none());
        assert!(event.ts_ms > activation);
        let mut old = event.clone();
        old.request_id = Some("older-relay".into());
        old.event_id = stable_event_id(Source::Relay, "relay-key", "older-relay");
        old.ts_ms = activation - 1;
        dashboard.record(owner.clone(), old);
        dashboard.close().await.unwrap();
        let rows = store.read(&owner, 0, CAPACITY).await.unwrap();
        assert_eq!(rows.len(), 1, "no Relay backfill before activation");
        let relay = &rows[0];
        assert_eq!(relay.origin, ORIGIN);
        assert_eq!(relay.source, "relay");
        assert_eq!(relay.session_ref, None);
        assert_eq!(relay.metrics_bytes, serde_json::to_vec(event).unwrap());
        assert_eq!(relay.occurred_ms, event.ts_ms);
        assert_eq!(relay.expires_ms, event.ts_ms + RETENTION_MS);

        // Both observations fall inside the retention period, but only the
        // second one belongs to this Dashboard's activation window.
        let mut usage =
            crate::storage::usage_bridge::usage_handle(&storage, OWNER, SESSION, "usage.jsonl");
        usage
            .append_with_metrics("older", BODY, dimensions("older", activation - 1))
            .await
            .unwrap();
        usage
            .append_with_metrics(ORIGIN, BODY, dimensions(ORIGIN, activation))
            .await
            .unwrap();
        crate::storage::usage_bridge::usage_handle(
            &storage,
            OWNER,
            SESSION,
            "aggregate_usage.jsonl",
        )
        .append_with_metrics(ORIGIN, BODY, None)
        .await
        .unwrap();
        check_head(&storage, "usage.jsonl", 2, None).await;
        storage.drain().await.unwrap();
        relay.clone()
    };

    let projected = {
        let storage = open().await.unwrap();
        let store = AppDashboardStore::new(storage.clone());
        assert_eq!(
            store.read(&owner, 0, CAPACITY).await.unwrap(),
            [relay.clone()]
        );
        let dashboard = Dashboard::open_with_storage(storage.clone()).await.unwrap();
        // No notification or active Session. Discovery must run before Read.
        let snapshot = dashboard.snapshot(OWNER).await.unwrap();
        assert_eq!(snapshot.observed_since_ms, activation);
        assert_eq!(snapshot.rows.len(), 2);
        let session = snapshot
            .rows
            .iter()
            .find(|ev| ev.source == Source::Session)
            .unwrap();
        assert_eq!(session.ts_ms, activation);
        assert_eq!(
            session.event_id,
            stable_event_id(Source::Session, SESSION, ORIGIN)
        );
        assert_eq!(session.usage.as_ref().unwrap().total_tokens, Some(9));
        let rows = store.read(&owner, 0, CAPACITY).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], relay);
        assert_eq!(rows[1].origin, ORIGIN);
        assert_eq!(rows[1].session_ref.as_deref(), Some(SESSION));
        check_head(&storage, "usage.jsonl", 2, Some(2)).await;
        check_head(&storage, "aggregate_usage.jsonl", 1, None).await;

        // Replay the exact persisted deliveries, including the Relay timestamp.
        let mut usage =
            crate::storage::usage_bridge::usage_handle(&storage, OWNER, SESSION, "usage.jsonl");
        usage.recover_entries().await.unwrap();
        let (_, replayed) = usage
            .append_with_metrics(ORIGIN, BODY, dimensions(ORIGIN, activation))
            .await
            .unwrap();
        assert!(replayed);
        dashboard.notify_usage_stream(OWNER, SESSION);
        dashboard.record(
            owner.clone(),
            serde_json::from_slice(&relay.metrics_bytes).unwrap(),
        );
        assert_eq!(dashboard.snapshot(OWNER).await.unwrap().rows.len(), 2);
        assert_eq!(dashboard.dropped_relay_count(), 0);
        dashboard.close().await.unwrap();
        assert_eq!(store.read(&owner, 0, CAPACITY).await.unwrap(), rows);
        storage.drain().await.unwrap();
        rows
    };

    let storage = open().await.unwrap();
    let store = AppDashboardStore::new(storage.clone());
    let dashboard = Dashboard::open_with_storage(storage.clone()).await.unwrap();
    assert_eq!(dashboard.snapshot(OWNER).await.unwrap().rows.len(), 2);
    dashboard.close().await.unwrap();
    assert_eq!(store.read(&owner, 0, CAPACITY).await.unwrap(), projected);
    check_head(&storage, "usage.jsonl", 2, Some(2)).await;
    check_head(&storage, "aggregate_usage.jsonl", 1, None).await;

    // Move the inclusive occurrence cutoff instead of sleeping for 30 days.
    // Read with cutoff 0 to check physical removal as well as API filtering.
    assert_eq!(store.prune(relay.occurred_ms).await.unwrap(), 1);
    assert_eq!(
        store.read(&owner, 0, CAPACITY).await.unwrap(),
        [relay.clone()]
    );
    let expired = relay.occurred_ms + 1;
    assert_eq!(store.prune(expired).await.unwrap(), 1);
    assert_eq!(
        store
            .record_batch(&owner, vec![relay], expired, CAPACITY)
            .await
            .unwrap(),
        0
    );
    assert!(store.read(&owner, 0, CAPACITY).await.unwrap().is_empty());
    storage.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_survives_usage_recovery_file() {
    let dir = tempfile::tempdir().unwrap();
    check_recovery(|| std::future::ready(AppStorage::open_file(dir.path(), NAMESPACE, FRAME_CAP)))
        .await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_survives_usage_recovery_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dashboard.sqlite");
    check_recovery(|| std::future::ready(AppStorage::open_sqlite(&path, NAMESPACE, FRAME_CAP)))
        .await;
}

#[cfg(feature = "storage-postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn relay_survives_usage_recovery_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_dashboard_{}", Uuid::new_v4().simple());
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
    let options = crate::storage::app::PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: NAMESPACE.into(),
        frame_cap: FRAME_CAP,
        max_conns: 4,
        read_only: false,
    };
    let result = tokio::spawn(async move {
        check_recovery(|| AppStorage::open_postgres(options.clone())).await;
    })
    .await;
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    result.unwrap();
}
