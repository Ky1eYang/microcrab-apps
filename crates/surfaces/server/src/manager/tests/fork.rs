//! Fork creator isolation and receipt behavior across both durable journal backends.
use super::*;
use serde_json::json;

pub(in crate::manager) fn fork_model() -> Arc<dyn microcrab_session::Client> {
    Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(8),
    })
}

async fn fork_contract(storage: &str) {
    let model = fork_model();
    let (manager, _root) = manager(model.clone(), storage).await;
    let create = command(
        "session.create",
        None,
        json!({
            "project_id":"project", "title":"Selected source", "operation_id":uuid::Uuid::new_v4().to_string(),
            "client_tools":[{"name":"external_note","description":"Frozen external metadata", "parameters":{"type":"object"}, "reclaimable":true}]
        }),
    );
    let created = commands::create(&manager, "owner", &create).await.unwrap();
    let source_id = created["id"].as_str().unwrap();
    let source = manager
        .active(manager.record("owner", source_id).await.unwrap(), true)
        .await
        .unwrap();
    source
        .session
        .submit("Visible selected transcript")
        .await
        .unwrap();
    manager.refresh(&source).await.unwrap();
    let selected_context =
        serde_json::to_value(source.session.context_snapshot().unwrap()).unwrap();
    let source_cursor = source.journal.cursor().await;
    let source_catalog = source.client_tools.snapshot().await;
    let source_record = source.record.lock().await.clone();
    let fork_command = command(
        "session.fork",
        Some(source_id),
        json!({
            "operation_id":uuid::Uuid::new_v4().to_string(),
            "expected_revision":source_record.revision, "title":"Fork title"
        }),
    );
    let forked = super::super::fork::execute(&manager, "owner", &fork_command)
        .await
        .unwrap();
    let id = forked["id"].as_str().unwrap();
    assert_ne!(id, source_id);
    assert_eq!(forked["title"], "Fork title");
    let destination = manager
        .active(manager.record("owner", id).await.unwrap(), true)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(destination.session.context_snapshot().unwrap()).unwrap(),
        selected_context
    );
    assert_eq!(source.journal.cursor().await, source_cursor);
    assert_eq!(
        serde_json::to_value(source.session.context_snapshot().unwrap()).unwrap(),
        selected_context
    );
    assert!(destination.session.executions().snapshot().is_empty());
    assert!(!destination.session.has_continuation());
    let record = destination.record.lock().await.clone();
    assert_eq!(record.model_selection, source_record.model_selection);
    assert_eq!(record.permissions, source_record.permissions);
    assert_eq!(record.review, source_record.review);
    assert_eq!(record.agent, source_record.agent);
    assert_eq!(record.mode, source_record.mode);
    assert_eq!(record.project_id, source_record.project_id);
    assert_eq!(record.project_root, source_record.project_root);
    assert_eq!(record.owner, source_record.owner);
    assert_eq!(record.revision, 0);
    let bridge = destination.client_tools.snapshot().await;
    assert_eq!(bridge.definitions, source_catalog.definitions);
    assert_eq!(bridge.catalog_digest, source_catalog.catalog_digest);
    assert!(bridge.calls.is_empty());
    assert!(bridge.pending.is_empty());
    assert!(bridge.lease_id.is_none());
    let mut source_pin = manager.pins.component(source_id).await.unwrap().unwrap();
    source_pin.session_id = id.into();
    assert_eq!(manager.pins.component(id).await.unwrap(), Some(source_pin));
    assert!(destination.journal.cursor().await.is_some());
    assert_eq!(
        serde_json::to_value(destination.journal.history_available().await.unwrap()).unwrap(),
        json!({"undo":false,"redo":false})
    );
    assert_eq!(
        destination.hub.snapshot()["history_available"],
        json!({"undo":false,"redo":false})
    );
    // Retry must not capture the now different source or reapply revision preconditions.
    source.session.submit("Later source message").await.unwrap();
    assert_eq!(
        super::super::fork::execute(&manager, "owner", &fork_command)
            .await
            .unwrap(),
        forked
    );
    assert_eq!(
        serde_json::to_value(destination.session.context_snapshot().unwrap()).unwrap(),
        selected_context
    );
    let mut changed = fork_command.clone();
    changed.params["title"] = json!("another payload");
    assert_eq!(
        super::super::fork::execute(&manager, "owner", &changed)
            .await
            .unwrap_err()
            .code,
        "operation_conflict"
    );
    assert_eq!(
        super::super::fork::execute(&manager, "intruder", &fork_command)
            .await
            .unwrap_err()
            .code,
        "not_found"
    );
    let config = manager.config.clone();
    manager.close().await.unwrap();
    drop(destination);
    drop(source);
    drop(manager);
    let reopened = Manager::with_client(config, model).await.unwrap();
    // Receipt replay does not need to open source or destination.
    assert_eq!(
        super::super::fork::execute(&reopened, "owner", &fork_command)
            .await
            .unwrap(),
        forked
    );
    let record = reopened.record("owner", id).await.unwrap();
    let snapshot = reopened.inspect(&record).await.unwrap();
    assert_eq!(
        snapshot["history_available"],
        json!({"undo":false,"redo":false})
    );
    assert!(
        snapshot["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["text"] == "Visible selected transcript")
    );
    let restored = reopened.active(record, true).await.unwrap();
    assert_eq!(
        serde_json::to_value(restored.session.context_snapshot().unwrap()).unwrap(),
        selected_context
    );
    assert_eq!(
        serde_json::to_value(restored.journal.history_available().await.unwrap()).unwrap(),
        json!({"undo":false,"redo":false})
    );
    assert_first_input_travel(&restored, selected_context).await;
    reopened.close().await.unwrap();
}

pub(in crate::manager) async fn assert_first_input_travel(
    restored: &Managed,
    selected_context: serde_json::Value,
) {
    Box::pin(restored.session.submit("First destination input"))
        .await
        .unwrap();
    let after = restored.session.context_snapshot().unwrap();
    let (index, input) = after
        .items
        .iter()
        .enumerate()
        .rev()
        .find(|(_, item)| {
            matches!(
                item,
                microcrab_session::context::ContentItem::User { source: None, .. }
            )
        })
        .unwrap();
    let before = restored
        .journal
        .prepare_undo_input_from_context(
            restored.journal.cursor().await.unwrap(),
            &after,
            index,
            input,
        )
        .await
        .unwrap();
    Box::pin(restored.session.recover(before)).await.unwrap();
    assert_eq!(
        serde_json::to_value(restored.session.context_snapshot().unwrap()).unwrap(),
        selected_context
    );
    let redo = restored
        .journal
        .prepare_travel(microcrab_storage::Travel::Redo)
        .await
        .unwrap();
    Box::pin(restored.session.recover(redo)).await.unwrap();
    assert_eq!(
        serde_json::to_value(restored.session.context_snapshot().unwrap()).unwrap(),
        serde_json::to_value(after).unwrap()
    );
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_fork_is_independent_root_and_receipt_survives_source_advance_and_restart() {
    fork_contract("file").await;
}
#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_fork_is_independent_root_and_receipt_survives_source_advance_and_restart() {
    fork_contract("sqlite").await;
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn fork_revision_and_closed_source_rejections_create_no_destination() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _) = manager(model, "file").await;
    let created = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({"project_id":"project","operation_id":uuid::Uuid::new_v4().to_string()}),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap();
    let request = command(
        "session.fork",
        Some(id),
        json!({"operation_id":uuid::Uuid::new_v4().to_string(),"expected_revision":999}),
    );
    assert_eq!(
        super::super::fork::execute(&manager, "owner", &request)
            .await
            .unwrap_err()
            .code,
        "revision_conflict"
    );
    assert!(
        manager
            .directory
            .get_operation("owner", request.params["operation_id"].as_str().unwrap())
            .await
            .unwrap()
            .is_none()
    );
    let source = manager
        .active(manager.record("owner", id).await.unwrap(), true)
        .await
        .unwrap();
    let submit = command(
        "turn.submit",
        Some(id),
        json!({"operation_id":uuid::Uuid::new_v4().to_string(),"input":microcrab_session::SessionInput::text("pending")}),
    );
    commands::submit(&manager, source.clone(), &submit)
        .await
        .unwrap();
    let pending = command(
        "session.fork",
        Some(id),
        json!({"operation_id":uuid::Uuid::new_v4().to_string()}),
    );
    assert_eq!(
        super::super::fork::execute(&manager, "owner", &pending)
            .await
            .unwrap_err()
            .code,
        "busy"
    );
    assert_eq!(manager.directory.list("owner").await.unwrap().len(), 1);
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_historical_turn_fork_works_while_dormant_or_busy_and_numbers_default_title() {
    let model = fork_model();
    let (manager, _root) = manager(model.clone(), "sqlite").await;
    let created = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({
                "project_id":"project",
                "title":"History source",
                "operation_id":uuid::Uuid::new_v4().to_string(),
            }),
        ),
    )
    .await
    .unwrap();
    let source_id = created["id"].as_str().unwrap().to_owned();
    let source = manager
        .active(manager.record("owner", &source_id).await.unwrap(), true)
        .await
        .unwrap();

    // Commit Turn 1 and capture its settled assistant message id + checkpoint id.
    source.session.submit("Turn 1 prompt").await.unwrap();
    manager.refresh(&source).await.unwrap();
    let turn1_cursor = source.journal.cursor().await.unwrap();
    let turn1_context = serde_json::to_value(source.session.context_snapshot().unwrap()).unwrap();
    let turn1_msg_id = source.hub.snapshot()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let turn1_high = source.hub.display_high_water();
    // Ensure a display_checkpoint exists for turn 1 (commit observer normally does this).
    if turn1_high > 0 {
        let archive = super::super::display::source_with_storage(
            &manager.storage,
            "owner",
            &source_id,
            &source_id,
        );
        let graph = archive.graph_at(Some(turn1_high)).await.unwrap().unwrap();
        assert!(
            graph.checkpoint_head(&turn1_cursor.checkpoint_id).is_some(),
            "expected display_checkpoint recorded for Turn 1"
        );
    }

    // Advance source with Turn 2 so Turn 1 is strictly historical.
    source.session.submit("Turn 2 prompt").await.unwrap();
    manager.refresh(&source).await.unwrap();
    let turn2_cursor = source.journal.cursor().await.unwrap();
    let turn2_context = serde_json::to_value(source.session.context_snapshot().unwrap()).unwrap();

    // 1. Historical Turn-end fork while source is BUSY running a newer operation.
    let busy_op_id = uuid::Uuid::new_v4().to_string();
    source.hub.set_operation(Some(busy_op_id));

    let fork_busy_cmd = command(
        "session.fork",
        Some(&source_id),
        json!({
            "operation_id": uuid::Uuid::new_v4().to_string(),
            "target_message_id": turn1_msg_id,
            "expected_checkpoint_id": turn2_cursor.checkpoint_id,
        }),
    );
    let forked_busy = super::super::fork::execute(&manager, "owner", &fork_busy_cmd)
        .await
        .unwrap();
    let forked_busy_id = forked_busy["id"].as_str().unwrap().to_owned();
    assert_eq!(forked_busy["title"], "History source (2)");
    source.hub.set_operation(None);

    let dest_busy = manager
        .active(
            manager.record("owner", &forked_busy_id).await.unwrap(),
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(dest_busy.session.context_snapshot().unwrap()).unwrap(),
        turn1_context
    );
    assert!(dest_busy.session.executions().snapshot().is_empty());
    assert!(!dest_busy.session.has_continuation());
    assert_eq!(source.journal.cursor().await.as_ref(), Some(&turn2_cursor));
    assert_eq!(
        serde_json::to_value(source.session.context_snapshot().unwrap()).unwrap(),
        turn2_context
    );

    // 2. Stale expected_checkpoint_id fails closed with history_conflict.
    let stale_cmd = command(
        "session.fork",
        Some(&source_id),
        json!({
            "operation_id": uuid::Uuid::new_v4().to_string(),
            "target_message_id": turn1_msg_id,
            "expected_checkpoint_id": "b".repeat(64),
        }),
    );
    assert_eq!(
        super::super::fork::execute(&manager, "owner", &stale_cmd)
            .await
            .unwrap_err()
            .code,
        "history_conflict"
    );

    // 3. Historical Turn-end fork while source is DORMANT/CLOSED (fresh manager).
    let config = manager.config.clone();
    manager.close().await.unwrap();
    drop(dest_busy);
    drop(source);
    drop(manager);

    let reopened = Manager::with_client(config, model).await.unwrap();
    let fork_dormant_cmd = command(
        "session.fork",
        Some(&source_id),
        json!({
            "operation_id": uuid::Uuid::new_v4().to_string(),
            "target_message_id": turn1_msg_id,
            "expected_checkpoint_id": turn2_cursor.checkpoint_id,
        }),
    );
    let forked_dormant = super::super::fork::execute(&reopened, "owner", &fork_dormant_cmd)
        .await
        .unwrap();
    assert_eq!(forked_dormant["title"], "History source (3)");
    let forked_dormant_id = forked_dormant["id"].as_str().unwrap().to_owned();
    let dest_dormant = reopened
        .active(
            reopened.record("owner", &forked_dormant_id).await.unwrap(),
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(dest_dormant.session.context_snapshot().unwrap()).unwrap(),
        turn1_context
    );
    reopened.close().await.unwrap();
}
