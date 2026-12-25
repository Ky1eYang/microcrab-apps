//! The last purge transaction must independently protect outstanding Usage.
use super::{
    AppDirectory, AppStorage, Digest32, Directory, OwnerScope, SessionScope, StoreError, StreamKey,
    StreamKind, StreamPort, sample_session,
};
use crate::manager::dashboard::{Counters, DimensionMetrics, Outcome, Source};
use crate::storage::orchestrator::dashboard::AppDashboardStore;

const OWNER: &str = "dash-purge-owner";
const ROOT: &str = "dash-purge-root";
const CHILD: &str = "dash-purge-child";
const OTHER: &str = "dash-purge-other";

async fn append(
    store: &AppStorage,
    sid: &str,
    ledger: &str,
    metrics: Option<Vec<u8>>,
) -> StreamKey {
    let key = StreamKey {
        owner: OWNER.into(),
        session_id: sid.into(),
        kind: StreamKind::Usage,
        ledger: ledger.into(),
    };
    let body = br#"{"samples":1,"input_tokens":2}"#;
    let hash = Digest32::of_bytes(body);
    store
        .backend()
        .append_event(
            key.clone(),
            0,
            sid.into(),
            hash,
            body,
            "usage".into(),
            None,
            Some(hash),
            None,
            100,
            metrics,
            Vec::new(),
            Vec::new(),
            None,
        )
        .await
        .unwrap();
    key
}

pub(in crate::storage::tests) async fn verify(store: &AppStorage) {
    let db = store.backend();
    let owner = OwnerScope::new(OWNER).unwrap();
    let directory = AppDirectory::new(store.clone());
    let root = directory
        .create(sample_session(OWNER, ROOT, 1))
        .await
        .unwrap();
    directory
        .create(sample_session(OWNER, OTHER, 1))
        .await
        .unwrap();
    db.ensure_child_session(
        SessionScope {
            owner: OWNER.into(),
            session_id: CHILD.into(),
            root_session: ROOT.into(),
            parent_session: Some(ROOT.into()),
            project_id: None,
        },
        100,
    )
    .await
    .unwrap();
    let dims = DimensionMetrics {
        event_id: uuid::Uuid::new_v4(),
        ts_ms: 100,
        request_id: None,
        source: Source::Session,
        source_id: CHILD.into(),
        source_label: None,
        provider_id: None,
        model: None,
        protocol: None,
        outcome: Outcome::Accepted,
        status_code: Some(200),
        latency_ms: None,
        ttft_ms: None,
    };
    let child = append(
        store,
        CHILD,
        "usage.jsonl",
        Some(serde_json::to_vec(&dims).unwrap()),
    )
    .await;
    let other = append(store, OTHER, "usage.jsonl", Some(b"{".to_vec())).await;
    append(store, ROOT, "aggregate_usage.jsonl", Some(b"{".to_vec())).await;
    append(store, ROOT, "internal", None).await;
    directory.remove(OWNER, ROOT, root.revision).await.unwrap();
    assert_eq!(
        db.verify_purge_eligible(&owner, ROOT).await.unwrap(),
        vec![child.clone()]
    );
    assert!(matches!(
        db.purge_retired_root(&owner, ROOT).await,
        Err(StoreError::Pending(_))
    ));
    assert!(StreamPort::get_head(&**db, &child).await.unwrap().is_some());

    let usage = microcrab_protocol::Usage {
        samples: 1,
        input_tokens: Some(2),
        ..Default::default()
    };
    let event = dims.into_event(Some(Counters::from(&usage)));
    let hash = microcrab_host_protocol::sha256(OWNER.as_bytes());
    let row = AppDashboardStore::build_row(
        &hash,
        "session",
        CHILD,
        100,
        Some(CHILD.into()),
        CHILD.into(),
        serde_json::to_vec(&event).unwrap(),
        1000,
    );
    let dashboard = AppDashboardStore::new(store.clone());
    dashboard
        .project_usage_batch(&child, None, 1, vec![row.clone()], 0, 10)
        .await
        .unwrap();
    assert!(
        db.verify_purge_eligible(&owner, ROOT)
            .await
            .unwrap()
            .is_empty()
    );
    db.purge_retired_root(&owner, ROOT).await.unwrap();
    assert!(StreamPort::get_head(&**db, &child).await.unwrap().is_none());
    assert!(StreamPort::get_head(&**db, &other).await.unwrap().is_some());
    assert_eq!(dashboard.read(&hash, 0, 10).await.unwrap(), vec![row]);
}
