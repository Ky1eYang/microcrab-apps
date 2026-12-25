use super::*;
use crate::config::{Config, Storage};
use microcrab_creator::{UsageAuditor, UsageLedger};
use serde_json::json;

mod recovery;

async fn create_session(storage: &crate::storage::app::AppStorage, owner: &str, session_id: &str) {
    use crate::storage::domain::directory::Directory;
    crate::storage::orchestrator::directory::AppDirectory::new(storage.clone())
        .create(crate::storage::domain::directory::SessionRecord {
            version: 1,
            id: session_id.into(),
            owner: owner.into(),
            title: session_id.into(),
            project_id: None,
            project_root: "/tmp/dash-live".into(),
            agent: None,
            mode: None,
            model_selection: None,
            auto_compaction: None,
            prompt_config: None,
            pending_resolution: None,
            permissions: Vec::new(),
            review: false,
            revision: 1,
            archived: false,
            created_at_ms: 100,
            updated_at_ms: 100,
        })
        .await
        .unwrap();
}

async fn open_session_usage(
    storage: &crate::storage::app::AppStorage,
    owner: &'static str,
    session_id: &'static str,
) -> (Dashboard, UsageMetricsBridge, UsageLedger) {
    create_session(storage, owner, session_id).await;
    let dashboard = Dashboard::open_with_storage(storage.clone()).await.unwrap();
    let bridge = UsageMetricsBridge::new();
    let dash_cb = dashboard.clone();
    let store = crate::storage::usage_bridge::usage_handle_with_bridge(
        storage,
        owner,
        session_id,
        "usage.jsonl",
        &bridge,
        Arc::new(move || dash_cb.notify_usage_stream(owner, session_id)),
    );
    let ledger = UsageLedger::open(store).await.unwrap();
    (dashboard, bridge, ledger)
}

async fn projection_restarts_and_isolates_owners(storage: Storage) {
    let directory = tempfile::tempdir().unwrap();
    let mut config: Config =
        serde_json::from_str(include_str!("../../../config.example.json")).unwrap();
    config.data_dir = directory.path().into();
    config.storage = storage;
    let storage = crate::manager::open_app_storage(&config).await.unwrap();
    let (dashboard, bridge, ledger) = open_session_usage(&storage, "../first-owner", "child").await;
    let route = Model {
        provider_id: "openai".into(),
        model: "gpt-example".into(),
        protocol: Some(Protocol::OpenaiCompatible),
    };
    let sink = SessionSink::new("session", bridge);
    let child = sink.for_session("child");
    let usage = UsageAuditor::new(
        ledger.clone(),
        UsageLedger::memory().unwrap(),
        Arc::new(microcrab_auditor::NoopAuditor),
    );
    let auditor = child.wrap(&usage, &route);
    auditor.publish(
        Moment::RequestPrepared,
        AuditBody {
            call_id: Some("try-1".into()),
            sent_request: Some("private-prompt".into()),
            ..AuditBody::default()
        },
    );
    auditor.publish(
        Moment::RoundCompleted,
        AuditBody {
            call_id: Some("try-1".into()),
            outcome: Some(AuditOutcome::Unavailable),
            response_status: Some(503),
            response: Some("private-error-body".into()),
            ..AuditBody::default()
        },
    );
    auditor.publish(
        Moment::RoundCompleted,
        AuditBody {
            call_id: Some("try-2".into()),
            outcome: Some(AuditOutcome::Accepted),
            response_status: Some(200),
            response: Some("private-response".into()),
            usage: Some(Usage {
                samples: 1,
                input_tokens: Some(12),
                cache_read_tokens: Some(0),
                provider_details: vec![json!({"private-provider":"detail"})],
                ..Usage::default()
            }),
            ..AuditBody::default()
        },
    );
    auditor.flush().await.unwrap();
    assert_eq!(ledger.total().samples, 2);
    ledger.close().await.unwrap();
    dashboard.record_relay(
        "second-owner",
        "key",
        "=FORMULA()",
        "request",
        route,
        Terminal {
            outcome: Outcome::Cancelled,
            status_code: None,
            latency_ms: Some(32),
            ttft_ms: None,
            usage: None,
        },
    );
    let first = dashboard.snapshot("../first-owner").await.unwrap();
    assert_eq!(first.rows.len(), 2);
    assert!(
        first
            .rows
            .iter()
            .all(|row| row.source == Source::Session && row.source_id == "child")
    );
    let json = serde_json::to_string(&first.rows).unwrap();
    assert!(!json.contains("private-"));
    assert!(!json.contains("provider_details"));
    assert!(!json.contains("first-owner"));
    assert_eq!(
        dashboard.snapshot("second-owner").await.unwrap().rows[0].source,
        Source::Relay
    );
    assert!(
        dashboard
            .snapshot("third-owner")
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    dashboard.close().await.unwrap();
    storage.drain().await.unwrap();
    drop(storage);
    let reopened = Dashboard::open(&config).await.unwrap();
    let rows = reopened.snapshot("../first-owner").await.unwrap();
    assert_eq!(rows.observed_since_ms, first.observed_since_ms);
    assert_eq!(
        rows.rows.iter().map(Event::key).collect::<Vec<_>>(),
        first.rows.iter().map(Event::key).collect::<Vec<_>>()
    );
    reopened.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn dashboard_file_durability_and_owner_isolation() {
    projection_restarts_and_isolates_owners(Storage::File).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn dashboard_sqlite_durability_and_owner_isolation() {
    projection_restarts_and_isolates_owners(Storage::Sqlite).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn dashboard_live_usage_bridge_projects_once_and_resumes_after_restart() {
    use crate::storage::app::AppStorage;
    use crate::storage::domain::directory::Directory;
    use microcrab_storage::ir::{StreamKey, StreamKind};

    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join("dash_live.sqlite");
    let storage = AppStorage::open_sqlite(&db_path, "dash-live", 64).unwrap();
    let (dashboard, bridge, ledger) = open_session_usage(&storage, "owner", "s1").await;
    let route = Model {
        provider_id: "openai".into(),
        model: "gpt-live".into(),
        protocol: Some(Protocol::OpenaiCompatible),
    };
    let sink = SessionSink::new("s1", bridge.clone());
    let usage = UsageAuditor::new(
        ledger.clone(),
        UsageLedger::memory().unwrap(),
        Arc::new(microcrab_auditor::NoopAuditor),
    );
    let auditor = sink.wrap(&usage, &route);
    let body = AuditBody {
        epoch: 1,
        turn_id: Some(2),
        round: Some(3),
        call_id: Some("call-live-1".into()),
        started_at_unix_ms: Some(crate::manager::now()),
        elapsed_ms: Some(25),
        outcome: Some(AuditOutcome::Accepted),
        response_status: Some(200),
        usage: Some(Usage {
            samples: 1,
            input_tokens: Some(11),
            output_tokens: Some(7),
            total_tokens: Some(18),
            ..Usage::default()
        }),
        ..AuditBody::default()
    };
    // Use the production synchronous auditor and asynchronous ledger. An exact
    // replay must carry the same dimensions and leave both counters and seq stable.
    auditor.publish(Moment::RoundCompleted, body.clone());
    // The inherited functional client was assembled for the root. Its exact
    // replay through the child's auditor must resolve to the same child fact.
    let inherited = SessionSink::new("root", bridge).for_role();
    inherited
        .wrap(&usage, &route)
        .publish(Moment::RoundCompleted, body);
    auditor.flush().await.unwrap();
    assert_eq!(ledger.total().samples, 1);
    ledger.close().await.unwrap();
    // Snapshot drains pending_streams atomically via project_usage_batch.
    let snap = dashboard.snapshot("owner").await.unwrap();
    assert_eq!(snap.rows.len(), 1);
    assert_eq!(snap.rows[0].source_id, "s1");
    assert_eq!(snap.rows[0].provider_id.as_deref(), Some("openai"));
    assert_eq!(
        snap.rows[0].usage.as_ref().and_then(|u| u.total_tokens),
        Some(18)
    );
    let key = StreamKey {
        owner: "owner".into(),
        session_id: "s1".into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let head = microcrab_storage::ir::StreamPort::get_head(&**storage.backend(), &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.dashboard_through, Some(1));
    // Verify persisted stream_events.metrics is dimension-only (no duplicated token counters).
    let persisted_evs =
        microcrab_storage::ir::StreamPort::read_events(&**storage.backend(), &key, 0, 10)
            .await
            .unwrap();
    assert_eq!(persisted_evs.len(), 1);
    let dim_json = String::from_utf8(persisted_evs[0].metrics_bytes.clone().unwrap()).unwrap();
    assert!(
        !dim_json.contains("input_tokens"),
        "stream_events.metrics must not duplicate counters"
    );
    assert!(
        !dim_json.contains("total_tokens"),
        "stream_events.metrics must not duplicate counters"
    );
    dashboard.close().await.unwrap();

    // True unnotified startup recovery: append to an inactive session's usage.jsonl with NO notify
    // and NO session reopen, then verify Dashboard::open_with_storage discovers & projects it automatically.
    crate::storage::orchestrator::directory::AppDirectory::new(storage.clone())
        .create(crate::storage::domain::directory::SessionRecord {
            version: 1,
            id: "s-unnotified".into(),
            owner: "owner".into(),
            title: "s-unnotified".into(),
            project_id: None,
            project_root: "/tmp/dash-live".into(),
            agent: None,
            mode: None,
            model_selection: None,
            auto_compaction: None,
            prompt_config: None,
            pending_resolution: None,
            permissions: Vec::new(),
            review: false,
            revision: 1,
            archived: false,
            created_at_ms: 100,
            updated_at_ms: 100,
        })
        .await
        .unwrap();
    let dims = DimensionMetrics {
        event_id: uuid::Uuid::new_v4(),
        ts_ms: crate::manager::now(),
        request_id: Some("call-unnotified-1".into()),
        source: Source::Session,
        source_id: "s-unnotified".into(),
        source_label: None,
        provider_id: Some("anthropic".into()),
        model: Some("claude-x".into()),
        protocol: Some(Protocol::OpenaiCompatible),
        outcome: Outcome::Accepted,
        status_code: Some(200),
        latency_ms: Some(33),
        ttft_ms: Some(9),
    };
    let dim_bytes = serde_json::to_vec(&dims).unwrap();
    let mut s = crate::storage::usage_bridge::usage_handle(
        &storage,
        "owner",
        "s-unnotified",
        "usage.jsonl",
    );
    s.append_with_metrics(
        "origin-unnotified-1",
        b"{\"samples\":1,\"input_tokens\":5,\"output_tokens\":4,\"total_tokens\":9}\n",
        Some(dim_bytes),
    )
    .await
    .unwrap();
    let reopened = Dashboard::open_with_storage(storage.clone()).await.unwrap();
    let snap2 = reopened.snapshot("owner").await.unwrap();
    assert_eq!(
        snap2.rows.len(),
        2,
        "startup scan must recover unnotified inactive session usage without duplicating s1"
    );
    let rec_row = snap2
        .rows
        .iter()
        .find(|r| r.source_id == "s-unnotified")
        .expect("unnotified session row must be projected automatically on startup");
    assert_eq!(rec_row.usage.as_ref().and_then(|u| u.total_tokens), Some(9));
    let un_key = StreamKey {
        owner: "owner".into(),
        session_id: "s-unnotified".into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let un_head = microcrab_storage::ir::StreamPort::get_head(&**storage.backend(), &un_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(un_head.dashboard_through, Some(1));
    reopened.close().await.unwrap();
    storage.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn session_auditor_forwards_lifecycle_observation_when_enabled() {
    let route = Model {
        provider_id: "openai".into(),
        model: "gpt-example".into(),
        protocol: Some(Protocol::OpenaiCompatible),
    };
    let sink = SessionSink::new("session", UsageMetricsBridge::new());

    let disabled = sink.wrap(&microcrab_auditor::NoopAuditor, &route);
    assert!(!disabled.observes_lifecycle());

    let (collector, mut rx) = microcrab_auditor::LifecycleCollector::new(4);
    let enabled = sink.wrap(&collector, &route);
    assert!(enabled.observes_lifecycle());
    let span = microcrab_auditor::LifecycleSpan::new(
        microcrab_auditor::next_span_id(),
        microcrab_auditor::LifecycleSpanKind::Turn,
        microcrab_auditor::LifecycleEventPhase::Started,
    );
    enabled.publish_lifecycle(span.clone());
    assert_eq!(rx.drain(), vec![span]);
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn dashboard_close_reports_unprojectable_persisted_usage() {
    use crate::storage::app::AppStorage;
    use crate::storage::domain::directory::Directory;
    use crate::storage::orchestrator::directory::AppDirectory;
    use microcrab_storage::ir::{StreamKey, StreamKind, StreamPort};

    let directory = tempfile::tempdir().unwrap();
    let storage =
        AppStorage::open_sqlite(directory.path().join("dashboard-close.sqlite"), "close", 32)
            .unwrap();
    AppDirectory::new(storage.clone())
        .create(crate::storage::domain::directory::SessionRecord {
            version: 1,
            id: "session".into(),
            owner: "owner".into(),
            title: "session".into(),
            project_id: None,
            project_root: "/tmp/dashboard-close".into(),
            agent: None,
            mode: None,
            model_selection: None,
            auto_compaction: None,
            prompt_config: None,
            pending_resolution: None,
            permissions: Vec::new(),
            review: false,
            revision: 1,
            archived: false,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await
        .unwrap();

    let dashboard = Dashboard::open_with_storage(storage.clone()).await.unwrap();
    let mut usage =
        crate::storage::usage_bridge::usage_handle(&storage, "owner", "session", "usage.jsonl");
    usage
        .append_with_metrics(
            "accepted-but-corrupt-metrics",
            br#"{"samples":1,"input_tokens":2}"#,
            Some(b"{".to_vec()),
        )
        .await
        .unwrap();

    // A full Event was previously accepted as a fallback, bypassing the
    // canonical body and copying arbitrary fields into Dashboard storage.
    let mut embedded =
        crate::storage::usage_bridge::usage_handle(&storage, "owner", "session", "embedded");
    let mut metrics = json!({
        "event_id": Uuid::new_v4(), "ts_ms": crate::manager::now(),
        "source": "session", "source_id": "session", "outcome": "accepted",
        "usage": {"samples": 1, "total_tokens": 999},
        "private": "must not be copied"
    });
    assert!(serde_json::from_value::<Event>(metrics.clone()).is_ok());
    embedded
        .append_with_metrics(
            "embedded",
            b"{",
            Some(serde_json::to_vec(&metrics).unwrap()),
        )
        .await
        .unwrap();
    metrics.as_object_mut().unwrap().remove("private");
    let mut duplicate =
        crate::storage::usage_bridge::usage_handle(&storage, "owner", "session", "duplicate");
    duplicate
        .append_with_metrics(
            "contradictory-counters",
            br#"{"samples":1,"total_tokens":2}"#,
            Some(serde_json::to_vec(&metrics).unwrap()),
        )
        .await
        .unwrap();

    assert!(
        dashboard.close().await.is_err(),
        "close must report a durable Usage event that cannot be projected"
    );
    assert!(
        dashboard.close().await.is_err(),
        "all close callers must observe the same final failure"
    );
    let key = StreamKey {
        owner: "owner".into(),
        session_id: "session".into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let head = StreamPort::get_head(&**storage.backend(), &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        head.seq, 1,
        "the accepted Usage event remains durably recorded"
    );
    assert_eq!(
        head.dashboard_through, None,
        "the failed projection cannot advance its watermark"
    );
    for ledger in ["embedded", "duplicate"] {
        let key = StreamKey {
            ledger: ledger.into(),
            ..key.clone()
        };
        let head = StreamPort::get_head(&**storage.backend(), &key)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(head.dashboard_through, None, "ledger {ledger}");
    }
    let rows = crate::storage::orchestrator::dashboard::AppDashboardStore::new(storage.clone())
        .read(&owner_key("owner"), 0, 10)
        .await
        .unwrap();
    assert!(rows.is_empty());
    storage.drain().await.unwrap();
}
