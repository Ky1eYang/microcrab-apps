//! A durable Session observation can outlive hard deletion. The worker may
//! never have received its in-memory wake, even when shutdown was clean.
use super::{
    Arc, AtomicUsize, Manager, Model, Notify, Semaphore, command, commands, has_unpurged_storage,
    manager,
};
use crate::manager::{
    dashboard::{DimensionMetrics, Event, Filter, Outcome, Source},
    deletion, now, open_app_storage,
};
use crate::storage::orchestrator::dashboard::AppDashboardStore;
use microcrab_storage::ir::{OwnerScope, SessionScope, StreamKey, StreamKind, StreamPort};
use uuid::Uuid;

const OWNER: &str = "owner";
const BODY: &[u8] = br#"{"samples":1,"input_tokens":5,"output_tokens":4,"total_tokens":9}"#;

fn dimensions(sid: &str, ts_ms: u64) -> Option<Vec<u8>> {
    Some(
        serde_json::to_vec(&DimensionMetrics {
            event_id: Uuid::new_v4(),
            ts_ms,
            request_id: None,
            source: Source::Session,
            source_id: sid.into(),
            source_label: None,
            provider_id: Some("provider".into()),
            model: Some("model".into()),
            protocol: None,
            outcome: Outcome::Accepted,
            status_code: Some(200),
            latency_ms: Some(12),
            ttft_ms: None,
        })
        .unwrap(),
    )
}

fn key(sid: &str) -> StreamKey {
    StreamKey {
        owner: OWNER.into(),
        session_id: sid.into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    }
}

async fn check_retained(manager: &Manager, root: &str, child: &str) {
    let rows = AppDashboardStore::new(manager.storage.clone())
        .read(&microcrab_host_protocol::sha256(OWNER.as_bytes()), 0, 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "expired and aggregate events must stay out");
    for (origin, sid) in [("live-root", root), ("live-child", child)] {
        let row = rows.iter().find(|row| row.origin == origin).unwrap();
        let event: Event = serde_json::from_slice(&row.metrics_bytes).unwrap();
        assert_eq!(row.session_ref.as_deref(), Some(sid));
        assert_eq!(event.source_id, sid);
        assert_eq!(event.usage.unwrap().total_tokens, Some(9));
        assert!(
            StreamPort::get_head(&**manager.storage.backend(), &key(sid))
                .await
                .unwrap()
                .is_none(),
            "source stream must be purged"
        );
    }
}

async fn check_purge(storage: &str) {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _) = manager(model.clone(), storage).await;
    let created = commands::create(
        &manager,
        OWNER,
        &command(
            "session.create",
            None,
            serde_json::json!({"project_id":"project","operation_id":Uuid::new_v4().to_string()}),
        ),
    )
    .await
    .unwrap();
    let root = created["id"].as_str().unwrap();
    let child = Uuid::new_v4().simple().to_string();
    let mut other = manager.directory.get(OWNER, root).await.unwrap().unwrap();
    other.id = Uuid::new_v4().simple().to_string();
    let other = manager.directory.create(other).await.unwrap();
    manager
        .storage
        .backend()
        .ensure_child_session(
            SessionScope {
                owner: OWNER.into(),
                session_id: child.clone(),
                parent_session: Some(root.into()),
                root_session: root.into(),
                project_id: other.project_id.clone(),
            },
            now(),
        )
        .await
        .unwrap();

    // Finish startup discovery before injecting facts without a notification.
    let filter = Filter::default();
    manager
        .dashboard_summary(OWNER, &filter, &filter.window().unwrap())
        .await
        .unwrap();
    let mut usage =
        crate::storage::usage_bridge::usage_handle(&manager.storage, OWNER, root, "usage.jsonl");
    usage
        .append_with_metrics("live-root", BODY, dimensions(root, now()))
        .await
        .unwrap();
    usage
        .append_with_metrics("expired", BODY, dimensions(root, 1))
        .await
        .unwrap();
    drop(usage);
    crate::storage::usage_bridge::usage_handle(&manager.storage, OWNER, &child, "usage.jsonl")
        .append_with_metrics("live-child", BODY, dimensions(&child, now()))
        .await
        .unwrap();
    crate::storage::usage_bridge::usage_handle(
        &manager.storage,
        OWNER,
        root,
        "aggregate_usage.jsonl",
    )
    .append_with_metrics("aggregate", BODY, dimensions(root, now()))
    .await
    .unwrap();
    deletion::delete_session(&manager, OWNER, root, None)
        .await
        .unwrap();
    assert!(deletion::cleanup_settled(&manager, root).await);
    check_retained(&manager, root, &child).await;
    assert_eq!(
        deletion::delete_session(&manager, OWNER, root, None)
            .await
            .unwrap()["state"],
        deletion::tombstone::DELETED
    );

    // Simulate a crash after retirement and before scheduling any cleanup.
    let config = manager.config.clone();
    manager.close().await.unwrap();
    drop(manager);
    let storage = open_app_storage(&config).await.unwrap();
    let scope = OwnerScope::new(OWNER).unwrap();
    crate::storage::usage_bridge::usage_handle(&storage, OWNER, &other.id, "usage.jsonl")
        .append_with_metrics("corrupt", b"{", dimensions(&other.id, now()))
        .await
        .unwrap();
    storage
        .backend()
        .retire_directory_session(&scope, &other.id, other.revision, now())
        .await
        .unwrap();
    storage.drain().await.unwrap();
    drop(storage);
    let tree = config.data_dir.join("sessions").join(&other.id);
    tokio::fs::create_dir_all(&tree).await.unwrap();
    let marker = tree.join("retained-on-failure");
    tokio::fs::write(&marker, b"pending").await.unwrap();

    let reopened = Manager::with_client(config, model).await.unwrap();
    let stone = deletion::cleanup_outcome(&reopened, &other.id)
        .await
        .unwrap();
    assert_eq!(stone.state, deletion::tombstone::CLEANUP_PENDING);
    assert!(stone.failure.is_some());
    assert!(has_unpurged_storage(&reopened, OWNER, &other.id).await);
    assert!(
        marker.exists(),
        "cleanup must fail before removing local files"
    );
    let head = StreamPort::get_head(&**reopened.storage.backend(), &key(&other.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.seq, 1);
    assert_eq!(head.dashboard_through, None);
    check_retained(&reopened, root, &child).await;
    assert!(
        reopened.close().await.is_err(),
        "corrupt Usage must not be acknowledged"
    );
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_purge_preserves_unnotified_usage_and_restart_rejects_corruption() {
    check_purge("file").await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_purge_preserves_unnotified_usage_and_restart_rejects_corruption() {
    check_purge("sqlite").await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_delete_active_session_with_uncheckpointed_usage_purges_cleanly() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _) = manager(model, "sqlite").await;
    let created = commands::create(
        &manager,
        OWNER,
        &command(
            "session.create",
            None,
            serde_json::json!({"project_id":"project","operation_id":Uuid::new_v4().to_string()}),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let record = manager.record(OWNER, &id).await.unwrap();
    let managed = manager.active(record.clone(), true).await.unwrap();

    // Publish 1 sample (< 16 checkpoint threshold) so `managed.ledger.close()` hits
    // `advance_usage_checkpoint` after `remove_record` has already marked the session `retired`.
    managed.ledger.publish_origin(
        "active-delete-sample".into(),
        microcrab_protocol::Usage {
            samples: 1,
            input_tokens: Some(11),
            output_tokens: Some(7),
            total_tokens: Some(18),
            ..Default::default()
        },
    );
    // Wait for the sample to commit to `stream_events` WITHOUT flushing a checkpoint
    // (`since_checkpoint == 1 < 16`), so `managed.ledger.close()` hits `advance_usage_checkpoint`
    // after `remove_record` has already marked the session `retired`.
    let mut committed = false;
    for _ in 0..100 {
        if let Some(head) = StreamPort::get_head(&**manager.storage.backend(), &key(&id))
            .await
            .unwrap()
            && head.seq >= 1
        {
            assert!(
                head.checkpoint_seq.is_none(),
                "test requires uncheckpointed usage sample before delete"
            );
            committed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(committed, "usage sample did not commit before delete");

    let revision = manager
        .directory
        .get(OWNER, &id)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let ack = deletion::delete_session(&manager, OWNER, &id, Some(revision))
        .await
        .unwrap();
    assert_eq!(ack["deleted"], true);
    assert!(
        deletion::cleanup_settled(&manager, &id).await,
        "cleanup must settle without Error::Closed turning into sticky failure: {:?}",
        deletion::cleanup_outcome(&manager, &id)
            .await
            .map(|s| (s.state, s.failure))
    );
    let stone = deletion::cleanup_outcome(&manager, &id).await.unwrap();
    assert_eq!(stone.state, deletion::tombstone::DELETED);
    assert!(stone.failure.is_none());
    assert!(!has_unpurged_storage(&manager, OWNER, &id).await);
    assert!(
        StreamPort::get_head(&**manager.storage.backend(), &key(&id))
            .await
            .unwrap()
            .is_none(),
        "usage stream must be purged after destructive close"
    );
    manager.close().await.unwrap();
}
