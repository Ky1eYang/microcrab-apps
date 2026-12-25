//! Exact input rollback is one owner-scoped mutation with lossless restore data.
use super::*;
use microcrab_protocol::{ImageSource, InputPart};
use serde_json::json;

mod epoch_tests;
mod inspection_continuity_tests;

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn stored_v5_session_stays_closed_and_exposes_only_a_safe_history_diagnostic() {
    use crate::manager::storage_fixture::stored_node;
    use microcrab_storage::ir::{Digest32, HistoryCommit, JournalPort, OwnerScope, RedoUpdate};

    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(1),
    });
    let (manager, _root) = manager(model.clone(), "file").await;
    let principal = crate::auth::Principal::for_test("owner");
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
    let managed = manager
        .active(manager.record("owner", id).await.unwrap(), true)
        .await
        .unwrap();
    managed.session.submit("v5 fixture").await.unwrap();
    manager
        .command(&principal, &command("session.close", Some(id), json!({})))
        .await
        .unwrap();

    let _gate = manager.journal_open_gate(id).lock_owned().await;
    // Publish an unsupported payload with a valid scoped identity. Recovery must
    // leave the selected row and its bytes intact without opening the runtime.
    let scope = OwnerScope::new("owner").unwrap();
    let backend = manager.storage.backend().as_ref();
    let head = JournalPort::get_head(backend, &scope, id).await.unwrap().unwrap();
    let selected = head.selected.unwrap();
    let (mut row, _) = stored_node(&manager.storage, "owner", id, &selected.to_hex()).await;
    let legacy = json!({"version":5,"kind":"checkpoint","parent":null,"checkpoint":{
        "session_id":id,"epoch":row.epoch,"request_head":null,
        "recover_ref":{"context_static_hash":"1".repeat(64),"item_chunk_hashes":[],"tail_hash":"2".repeat(64)}
    }});
    let node_bytes = serde_json::to_vec(&legacy).unwrap();
    row.payload = Digest32::of_bytes(&node_bytes);
    row.node = Digest32::of_bytes(&serde_json::to_vec(&(row.parent_node, row.payload)).unwrap());
    let legacy_id = row.node;
    backend.commit_history(HistoryCommit {
        owner: "owner".into(), session_id: id.into(), commit_id: "legacy-v5".into(),
        op_id: None, step: head.rev, input_hash: legacy_id, expected_rev: head.rev,
        expected_selected: Some(selected), node: row.clone(), payload_bytes: node_bytes.clone(),
        segments: Vec::new(), action: "commit".into(), travel: None, redo_update: RedoUpdate::Clear,
    }).await.unwrap();
    let before = JournalPort::get_head(backend, &scope, id).await.unwrap().unwrap();
    assert_eq!(before.selected, Some(legacy_id));
    drop(_gate);

    let subscription = manager.subscribe(&principal, id).await.unwrap();
    let snapshot = subscription.snapshot;
    assert_eq!(snapshot["session"]["id"], id);
    assert_eq!(snapshot["session"]["status"], "faulted");
    assert_eq!(snapshot["session"]["accepts_user_input"], false);
    assert_eq!(snapshot["messages"], json!([]));
    let meta = super::super::publication::meta(&snapshot);
    assert_eq!(meta.get("executions"), Some(&serde_json::Value::Null));
    assert_eq!(meta["executions_omitted"], true);
    assert_eq!(
        snapshot["history_recovery_error"],
        json!({
            "code":"history_recovery_unavailable","stage":"recovery"
        })
    );
    for (method, params) in [
        ("session.open", json!({})),
        (
            "history.travel",
            json!({"direction":"undo","operation_id":uuid::Uuid::new_v4()}),
        ),
    ] {
        assert!(
            manager
                .command(&principal, &command(method, Some(id), params))
                .await
                .is_err(),
            "{method}"
        );
    }
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert_eq!(JournalPort::get_head(backend, &scope, id).await.unwrap(), Some(before));
    assert_eq!(stored_node(&manager.storage, "owner", id, &legacy_id.to_hex()).await, (row, node_bytes));
    manager.close().await.unwrap();
}

fn history_png(bytes: usize) -> Vec<u8> {
    // Complete 1x1 PNG; trailing padding retains the large-input/frame scenario.
    use base64::Engine as _;
    let mut data = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j7S8AAAAASUVORK5CYII=")
        .unwrap();
    data.resize(bytes.max(data.len()), 7);
    data
}

async fn targeted_undo_contract(storage: &str) {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(8),
    });
    let (manager, _root) = manager(model.clone(), storage).await;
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
    let managed = manager
        .active(manager.record("owner", id).await.unwrap(), true)
        .await
        .unwrap();
    let mut original = microcrab_session::SessionInput::text("First input\nwith formatting");
    original.parts.push(InputPart::Image {
        source: ImageSource::Data {
            media_type: "image/png".into(),
            data: history_png(0),
        },
    });
    managed.session.submit(original.clone()).await.unwrap();
    let first_head = managed.journal.cursor().await.unwrap();
    managed.session.submit("Second input").await.unwrap();
    let selected = manager.refresh(&managed).await.unwrap();
    let selected_context =
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap();
    let first_id = selected["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let last_id = selected["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let head = managed.journal.cursor().await.unwrap();
    let principal = crate::auth::Principal::for_test("owner");
    for params in [
        json!({"direction":"undo","message_id":first_id,"expected_checkpoint_id":first_head.checkpoint_id}),
        json!({"direction":"undo","message_id":"foreign-user-id","expected_checkpoint_id":head.checkpoint_id}),
        json!({"direction":"undo","message_id":first_id}),
        json!({"direction":"redo","message_id":first_id,"expected_checkpoint_id":head.checkpoint_id}),
    ] {
        assert!(
            commands::execute(
                &manager,
                &principal,
                &command("history.travel", Some(id), params)
            )
            .await
            .is_err()
        );
        assert_eq!(managed.journal.cursor().await.as_ref(), Some(&head));
        assert_eq!(
            serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap(),
            selected_context
        );
    }
    let target = command(
        "history.travel",
        Some(id),
        json!({"direction":"undo","message_id":first_id,"expected_checkpoint_id":head.checkpoint_id}),
    );
    assert!(
        commands::execute(
            &manager,
            &crate::auth::Principal::for_test("intruder"),
            &target
        )
        .await
        .is_err()
    );
    let undone = commands::execute(&manager, &principal, &target)
        .await
        .unwrap();
    assert_eq!(
        undone["restored_input"],
        json!({"message_id":first_id,"parts":original.parts})
    );
    assert!(
        !undone["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "user")
    );
    assert_eq!(undone["history_available"]["redo"], true);
    let duplicate = commands::execute(&manager, &principal, &target)
        .await
        .unwrap();
    assert_eq!(duplicate["id"], target.request_id);
    assert_eq!(duplicate["status"], "applied");
    assert_eq!(
        duplicate["result"]["restored_input"],
        undone["restored_input"]
    );
    let stale = command("history.travel", Some(id), target.params.clone());
    assert_eq!(
        commands::execute(&manager, &principal, &stale)
            .await
            .unwrap_err()
            .code,
        "history_conflict",
    );
    let redone = commands::execute(
        &manager,
        &principal,
        &command("history.travel", Some(id), json!({"direction":"redo"})),
    )
    .await
    .unwrap();
    assert!(redone.get("restored_input").is_none());
    assert_eq!(managed.journal.cursor().await.as_ref(), Some(&head));
    assert_eq!(
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap(),
        selected_context
    );
    // Targeting the last input preserves the first complete turn, not just its text.
    let mut tabs = [managed.hub.subscribe(), managed.hub.subscribe()];
    let operation_id = uuid::Uuid::new_v4().to_string();
    let targeted_last = command(
        "history.travel",
        Some(id),
        json!({
            "operation_id":operation_id,"direction":"undo","message_id":last_id,
            "expected_checkpoint_id":head.checkpoint_id
        }),
    );
    let undone_last = commands::execute(&manager, &principal, &targeted_last)
        .await
        .unwrap();
    assert_eq!(undone_last["status"], "applied");
    assert_eq!(managed.journal.cursor().await.as_ref(), Some(&first_head));
    assert_eq!(
        undone_last["result"]["restored_input"]["parts"],
        json!([{"type":"text","text":"Second input"}])
    );
    let witness = manager.inspect_last_travel(id).await.unwrap().unwrap();
    assert_eq!(witness.operation_id.to_string(), operation_id);
    assert_eq!(witness.target, first_head);
    for tab in &mut tabs {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let notification = tab.receiver.recv().await.unwrap();
                if notification.event.payload()["transition"]["operation_id"] == operation_id {
                    break notification.event;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(event.name(), "blocks.upsert");
        assert!(event.payload()["transition"]["retained_message_id"].is_string());
        assert!(
            event.payload()["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| { !selected["messages"].as_array().unwrap().contains(row) })
        );
    }
    let observed = commands::execute(
        &manager,
        &principal,
        &command("turn.get", Some(id), json!({"operation_id":operation_id})),
    )
    .await
    .unwrap();
    assert_eq!(observed, undone_last);
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);
    let mut remote = microcrab_session::SessionInput::text("Historical remote image");
    remote.parts.push(InputPart::Image {
        source: ImageSource::Url {
            url: "https://example.invalid/image.png".into(),
        },
    });
    managed.session.submit(remote).await.unwrap();
    let remote_snapshot = manager.refresh(&managed).await.unwrap();
    let remote_head = managed.journal.cursor().await.unwrap();
    let remote_id = remote_snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let error = commands::execute(&manager, &principal, &command("history.travel", Some(id), json!({"direction":"undo","message_id":remote_id,"expected_checkpoint_id":remote_head.checkpoint_id}))).await.unwrap_err();
    assert_eq!(error.code, "unsupported_history_input");
    assert_eq!(managed.journal.cursor().await.as_ref(), Some(&remote_head));
    // Rejection left no pending transaction; legacy checkpoint undo still works.
    let legacy = commands::execute(
        &manager,
        &principal,
        &command("history.travel", Some(id), json!({"direction":"undo"})),
    )
    .await
    .unwrap();
    assert!(legacy.get("restored_input").is_none());
    assert_eq!(managed.journal.cursor().await.as_ref(), Some(&first_head));
    // Equal input bytes remain two distinct Turns. Skip only this Turn's
    // pre-request admission checkpoint, never the previous identical input.
    managed
        .session
        .submit("identical repeated input")
        .await
        .unwrap();
    let repeated_first = managed.journal.cursor().await.unwrap();
    let repeated_first_context =
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap();
    managed
        .session
        .submit("identical repeated input")
        .await
        .unwrap();
    let repeated_second = managed.journal.cursor().await.unwrap();
    let repeated_second_context =
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap();
    commands::execute(
        &manager,
        &principal,
        &command("history.travel", Some(id), json!({"direction":"undo"})),
    )
    .await
    .unwrap();
    assert_eq!(
        managed.journal.cursor().await.as_ref(),
        Some(&repeated_first)
    );
    assert_eq!(
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap(),
        repeated_first_context
    );
    commands::execute(
        &manager,
        &principal,
        &command("history.travel", Some(id), json!({"direction":"redo"})),
    )
    .await
    .unwrap();
    assert_eq!(
        managed.journal.cursor().await.as_ref(),
        Some(&repeated_second)
    );
    assert_eq!(
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap(),
        repeated_second_context
    );
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn targeted_undo_file_preserves_input_identity_and_redo() {
    targeted_undo_contract("file").await;
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn restored_inline_image_keeps_near_limit_state_and_full_input() {
    use microcrab_session::{Journal, context::Context};

    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _root) = manager(model.clone(), "file").await;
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
    let managed = manager
        .active(manager.record("owner", id).await.unwrap(), true)
        .await
        .unwrap();
    let frame_budget = microcrab_protocol::application::MAX_FRAME_BYTES - 16 * 1024;
    let initial = manager.refresh(&managed).await.unwrap();
    let large = "x".repeat(frame_budget - serde_json::to_vec(&initial).unwrap().len() - 32 * 1024);
    managed
        .session
        .state_handle()
        .inject("near_frame", json!(large))
        .await
        .unwrap();
    let before = managed.session.checkpoint_navigation().await.unwrap();
    let boundary = managed.journal.cursor().await.unwrap();
    let mut original = microcrab_session::SessionInput::text("Restore this image completely");
    original.parts.push(InputPart::Image {
        source: ImageSource::Data {
            media_type: "image/png".into(),
            data: history_png(32 * 1024),
        },
    });
    // Model-facing custom values are injected only at the next boundary. Keep
    // this deliberately small Context while exercising the real large State DTO.
    let mut context = Context::from_snapshot(before.context.clone()).unwrap();
    context
        .admit_user(
            original.clone(),
            &before
                .context
                .committed_state
                .clone()
                .unwrap_or_else(|| json!({})),
        )
        .unwrap();
    let mut source = before;
    source.context = context.snapshot().unwrap();
    managed.journal.commit(source).await.unwrap();
    let head = managed.journal.cursor().await.unwrap();
    let source = managed
        .journal
        .prepare_travel(microcrab_storage::Travel::To {
            checkpoint_id: head.checkpoint_id.clone(),
        })
        .await
        .unwrap();
    managed.session.recover(source).await.unwrap();
    let source_snapshot = manager.refresh(&managed).await.unwrap();
    assert_ne!(source_snapshot["state_omitted"], true);
    let message_id = source_snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let principal = crate::auth::Principal::for_test("owner");
    let response = commands::execute(&manager, &principal, &command("history.travel", Some(id), json!({"direction":"undo","message_id":message_id,"expected_checkpoint_id":head.checkpoint_id}))).await.unwrap();
    assert_eq!(managed.journal.cursor().await.as_ref(), Some(&boundary));
    assert_eq!(response["state"]["near_frame"], large);
    assert_eq!(
        response["restored_input"],
        json!({"message_id":message_id,"parts":original.parts})
    );
    assert!(serde_json::to_vec(&response).unwrap().len() > frame_budget);
    let state = commands::execute(
        &manager,
        &principal,
        &command("state.get", Some(id), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(state["near_frame"].as_str().unwrap(), large);
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn dormant_subscription_keeps_large_execution_and_full_state() {
    use microcrab_session::{
        Journal,
        context::Context,
        runtime::execution::{ExecutionId, ExecutionSnapshot, ExecutionStatus},
    };

    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _) = manager(model.clone(), "file").await;
    let created = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({
                "project_id":"project","operation_id":uuid::Uuid::new_v4().to_string()
            }),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap();
    let record = manager.record("owner", id).await.unwrap();
    let managed = manager.active(record.clone(), true).await.unwrap();
    let frame_budget = microcrab_protocol::application::MAX_FRAME_BYTES - 16 * 1024;
    let near_frame = "x".repeat(frame_budget - 64 * 1024);
    managed
        .session
        .state_handle()
        .inject("near_frame", json!(near_frame))
        .await
        .unwrap();
    let mut source = managed.session.checkpoint().await.unwrap();
    let mut context = Context::from_snapshot(source.context.clone()).unwrap();
    context
        .admit_user(
            microcrab_session::SessionInput::text("Keep this dormant conversation visible"),
            &source
                .context
                .committed_state
                .clone()
                .unwrap_or_else(|| json!({})),
        )
        .unwrap();
    source.context = context.snapshot().unwrap();
    let large_tool = "t".repeat(microcrab_protocol::application::MAX_FRAME_BYTES);
    let mut execution = ExecutionSnapshot::new(
        id.into(),
        "large-metadata".into(),
        large_tool.clone(),
        "main".into(),
        None,
    );
    execution.execution_id = ExecutionId(1);
    execution.status = ExecutionStatus::Succeeded;
    execution.result = Some("completed".into());
    source.state.executions.push(execution);
    commands::close_session(&manager, &managed, "owner", id, None)
        .await
        .unwrap();
    drop(managed);
    // Publish the synthetic recovery only after close has released its writer.
    let (journal, _) = manager.inspect_journal(&record).await.unwrap();
    journal.commit(source).await.unwrap();
    journal.close().await.unwrap();
    let principal = crate::auth::Principal::for_test("owner");
    let subscription = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        manager.subscribe(&principal, id),
    )
    .await
    .expect("large dormant subscription must settle")
    .unwrap();
    assert_eq!(subscription.snapshot["state"]["near_frame"], near_frame);
    assert!(
        subscription.snapshot["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["text"] == "Keep this dormant conversation visible")
    );
    assert!(serde_json::to_vec(&subscription.snapshot).unwrap().len() > frame_budget);
    assert!(manager.registry.lock().unwrap().is_empty());
    let state = commands::execute(
        &manager,
        &principal,
        &command("state.get", Some(id), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(state["near_frame"].as_str().unwrap(), near_frame);
    assert!(
        state.get("executions").is_none(),
        "Final invocation history is separate from readable State"
    );
    assert_eq!(subscription.snapshot["executions"][0]["tool"], large_tool);
    assert_eq!(subscription.snapshot["executions_omitted"], false);
    let history_error = commands::execute(
        &manager,
        &principal,
        &command(
            commands::EXECUTIONS_LIST,
            Some(id),
            json!({"cursor":0,"limit":64}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(history_error.code, "execution_metadata_too_large");
    assert!(history_error.message.contains("execution 1"));
    assert!(history_error.message.contains("65536-byte"));
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn dormant_subscription_keeps_oversized_metadata_without_activating_runtime() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _) = manager(model.clone(), "file").await;
    let created = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({
                "project_id":"project","operation_id":uuid::Uuid::new_v4().to_string()
            }),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap();
    let managed = manager
        .active(manager.record("owner", id).await.unwrap(), true)
        .await
        .unwrap();
    commands::close_session(&manager, &managed, "owner", id, None)
        .await
        .unwrap();
    drop(managed);
    let mut operation = manager
        .directory
        .list_operations("owner", id)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    operation.id = uuid::Uuid::new_v4().to_string();
    operation.method = "turn.submit".into();
    operation.status = "failed".into();
    operation.revision = 0;
    operation.result = Some(json!({"error":{"code":"test_failure", "message":
        "x".repeat(microcrab_protocol::application::MAX_FRAME_BYTES)
    }}));
    manager.directory.create_operation(operation).await.unwrap();
    let principal = crate::auth::Principal::for_test("owner");
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        manager.subscribe(&principal, id),
    )
    .await
    .expect("dormant subscription must settle")
    .unwrap();
    assert!(serde_json::to_vec(&result.snapshot).unwrap().len()
        > microcrab_protocol::application::MAX_FRAME_BYTES);
    assert!(manager.read_hubs.lock().unwrap().contains_key(id));
    assert!(manager.registry.lock().unwrap().is_empty());
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn dormant_subscription_capacity_tracks_live_owners_and_delete_retires_index() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (original, _root) = manager(model.clone(), "file").await;
    let mut config = original.config.clone();
    config.max_active_sessions = 1;
    original.close().await.unwrap();
    let manager = Manager::with_client(config, model.clone()).await.unwrap();
    let principal = crate::auth::Principal::for_test("owner");
    let mut records = Vec::new();
    for _ in 0..4 {
        let created = commands::create(
            &manager,
            "owner",
            &command(
                "session.create",
                None,
                json!({
                    "project_id":"project","operation_id":uuid::Uuid::new_v4().to_string()
                }),
            ),
        )
        .await
        .unwrap();
        let id = created["id"].as_str().unwrap();
        super::super::deletion::archive_session(&manager, "owner", id, None)
            .await
            .unwrap();
        let record = manager.record("owner", id).await.unwrap();
        // Resolve the deferred probe first: this test measures subscriptions,
        // independently of the bounded history worker's temporary ownership.
        manager.inspect(&record).await.unwrap();
        records.push(record);
    }
    let first = manager.subscribe(&principal, &records[0].id).await.unwrap();
    let second = manager.subscribe(&principal, &records[0].id).await.unwrap();
    assert_eq!(first.generation, second.generation);
    assert!(Arc::ptr_eq(
        first._observation_owner.as_ref().unwrap(),
        second._observation_owner.as_ref().unwrap(),
    ));
    let weak = Arc::downgrade(first._observation_owner.as_ref().unwrap());
    let concurrent = manager.subscribe(&principal, &records[1].id).await.unwrap();
    drop(concurrent);
    drop(first);
    assert!(
        weak.upgrade().is_some(),
        "another subscriber still owns this Hub"
    );
    drop(second);
    assert!(
        weak.upgrade().is_none(),
        "last disconnect releases snapshot bytes"
    );
    for record in &records[1..] {
        let subscription = manager.subscribe(&principal, &record.id).await.unwrap();
        drop(subscription);
    }
    let subscription = manager.subscribe(&principal, &records[0].id).await.unwrap();
    super::super::deletion::delete_session(&manager, "owner", &records[0].id, None)
        .await
        .unwrap();
    assert!(
        !manager
            .read_hubs
            .lock()
            .unwrap()
            .contains_key(&records[0].id)
    );
    assert!(super::super::deletion::cleanup_settled(&manager, &records[0].id).await);
    drop(subscription);
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn targeted_undo_sqlite_preserves_input_identity_and_redo() {
    targeted_undo_contract("sqlite").await;
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn travel_rejects_pre_effect_mutation_without_changing_head() {
    use microcrab_session::Journal;
    use microcrab_session::runtime::journal::{
        AgentMutationRecord, HostEffectReceipt, HostEffectStatus, MutationInvocation,
    };

    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(1),
    });
    let (manager, _root) = manager(model.clone(), "file").await;
    let principal = crate::auth::Principal::for_test("owner");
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
    let id = created["id"].as_str().unwrap().to_owned();
    let managed = manager
        .active(manager.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();
    managed.session.submit("turn 1").await.unwrap();
    let base_recover = managed.session.checkpoint_navigation().await.unwrap();
    let mut ctx = microcrab_session::context::Context::from_snapshot(base_recover.context.clone()).unwrap();
    ctx.admit_user("turn 2", &serde_json::json!({})).unwrap();
    let mut mutated_recover = base_recover;
    mutated_recover.context = ctx.snapshot().unwrap();
    let mutation = AgentMutationRecord {
        version: 1,
        invocation: MutationInvocation {
            epoch_id: mutated_recover.state.epoch_id,
            turn_id: 2,
            round_id: 1,
            call_id: "call-pre-effect".into(),
            tool_name: "write".into(),
        },
        component: "a".repeat(64),
        host_authority: "host-1".into(),
        affected_paths: vec!["src/main.rs".into()],
        arguments_json: r#"{"path":"src/main.rs","content":"hi"}"#.into(),
        result_json: r#"{"file_hash":"fv_0"}"#.into(),
        before_sha256: "1".repeat(64),
        after_sha256: "2".repeat(64),
        batch_before_root: None,
        batch_after_root: None,
        controlled_state_before: None,
        controlled_state_after: None,
        evidence: Vec::new(),
        receipts: vec![HostEffectReceipt {
            sequence: 1,
            kind: "write".into(),
            paths: vec!["src/main.rs".into()],
            status: HostEffectStatus::Committed,
            version: Some("c".repeat(64)),
            bytes: 2,
            source_removed: false,
            destination_written: true,
            diagnostic: None,
        }],
    };
    managed
        .journal
        .commit_with_mutations(
            mutated_recover.clone(),
            Some(microcrab_session::NavigationBoundary::InterTurn),
            vec![mutation],
        )
        .await
        .unwrap();
    let head = managed.journal.cursor().await.unwrap();
    let prepared = managed
        .journal
        .prepare_travel(microcrab_storage::Travel::To {
            checkpoint_id: head.checkpoint_id.clone(),
        })
        .await
        .unwrap();
    managed.session.recover(prepared).await.unwrap();

    let op_id = uuid::Uuid::new_v4().to_string();
    let receipt = commands::execute(
        &manager,
        &principal,
        &command(
            "history.travel",
            Some(&id),
            json!({
                "direction":"undo",
                "expected_checkpoint_id":head.checkpoint_id,
                "operation_id":op_id
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(receipt["status"], "rejected");
    assert_eq!(receipt["result"]["error"]["code"], "travel_rejected");
    assert_eq!(managed.journal.cursor().await.as_ref(), Some(&head));

    let err = commands::execute(
        &manager,
        &principal,
        &command(
            "history.travel",
            Some(&id),
            json!({"direction":"undo","expected_checkpoint_id":head.checkpoint_id}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "travel_rejected");
    assert_eq!(managed.journal.cursor().await.as_ref(), Some(&head));

    let snapshot = manager.refresh(&managed).await.unwrap();
    assert!(snapshot["travel_failure"].is_null());
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn travel_failure_disables_undo_invalidates_dormant_cache_and_allows_continuation() {
    use microcrab_session::Journal;
    use microcrab_session::runtime::journal::{
        MutationDirection, MutationInvocation, TravelFailureRecord,
    };

    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(2),
    });
    let (manager, _root) = manager(model.clone(), "file").await;
    let principal = crate::auth::Principal::for_test("owner");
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
    let id = created["id"].as_str().unwrap().to_owned();
    let managed = manager
        .active(manager.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();
    managed.session.submit("turn 1").await.unwrap();
    managed.session.submit("turn 2").await.unwrap();
    let head = managed.journal.cursor().await.unwrap();

    manager
        .command(&principal, &command("session.close", Some(&id), json!({})))
        .await
        .unwrap();
    let record = manager.record("owner", &id).await.unwrap();
    let initial_dormant = manager.inspect(&record).await.unwrap();
    assert!(initial_dormant["travel_failure"].is_null());
    assert_eq!(initial_dormant["history_available"]["undo"], true);

    let reopened = manager.active(record.clone(), true).await.unwrap();
    let failure = TravelFailureRecord {
        operation_id: uuid::Uuid::new_v4().to_string(),
        direction: MutationDirection::Undo,
        expected_head: head.checkpoint_id.clone(),
        target_head: "d".repeat(64),
        failed_invocation: MutationInvocation {
            epoch_id: 1,
            turn_id: 2,
            round_id: 1,
            call_id: "call-failed-1".into(),
            tool_name: "write".into(),
        },
        last_verified_step: Some(0),
        known_effects: Vec::new(),
        uncertain_effects: Vec::new(),
        failure_code: "travel_compensation_failed".into(),
        failure_message: "checksum mismatch during rollback".into(),
    };
    {
        let mut ledger = reopened
            .journal
            .load_mutation_ledger(&id)
            .await
            .unwrap()
            .unwrap_or_else(|| microcrab_session::runtime::journal::MutationLedger::new(&id));
        ledger.travel_failure = Some(failure.clone());
        ledger.advance().unwrap();
        reopened
            .journal
            .commit_mutation_ledger(&id, ledger)
            .await
            .unwrap();
    }
    manager
        .command(&principal, &command("session.close", Some(&id), json!({})))
        .await
        .unwrap();

    // manifest.json did not change, only mutation-ledger.json did; dormant cache must invalidate.
    let updated_dormant = manager.inspect(&record).await.unwrap();
    assert_eq!(
        updated_dormant["travel_failure"]["failure_code"],
        "travel_compensation_failed"
    );
    assert_eq!(
        updated_dormant["travel_failure"]["failure_message"],
        "checksum mismatch during rollback"
    );
    assert_eq!(updated_dormant["history_available"]["undo"], false);

    let live = manager.active(record, true).await.unwrap();
    let refreshed = manager.refresh(&live).await.unwrap();
    assert_eq!(
        refreshed["travel_failure"]["failure_code"],
        "travel_compensation_failed"
    );
    assert_eq!(refreshed["history_available"]["undo"], false);

    let err = commands::execute(
        &manager,
        &principal,
        &command(
            "history.travel",
            Some(&id),
            json!({"direction":"undo","expected_checkpoint_id":head.checkpoint_id}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "invalid_request");
    assert!(err.message.contains("history travel is disabled"));

    model.release.add_permits(1);
    live.session
        .submit("continue on successor branch")
        .await
        .unwrap();
    assert_ne!(live.journal.cursor().await.as_ref(), Some(&head));
    manager.close().await.unwrap();
}
