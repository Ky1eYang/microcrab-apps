//! Optional shared provider exit-gate verification: no dummy selection, intact
//! history and turn-end fork reads, explicit `model_selection_required`, and
//! live recovery once an owner adds a valid `user:*` provider.
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_without_shared_provider_preserves_history_and_completes_after_owner_provider() {
    let root = tempfile::tempdir().unwrap();
    let mock = provider(10).await;
    let unused = provider(0).await;
    let owner = crate::auth::Principal::for_test("owner");

    // Seed one historical session with a real committed turn under a configured manager.
    let seeded_config = config(root.path(), &mock, &unused);
    let seeded = Manager::with_host(seeded_config.clone(), Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let seeded_managed = create(&seeded).await;
    let hist_id = seeded_managed.record.lock().await.id.clone();
    submit(&seeded, &seeded_managed, "historical question").await;
    let hist_blocks = seeded
        .command(
            &owner,
            &command("session.blocks", Some(&hist_id), json!({"limit": 20})),
        )
        .await
        .unwrap();
    let turn_end_msg_id = hist_blocks["items"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .and_then(|m| m["id"].as_str())
        .expect("assistant message in historical session")
        .to_owned();
    let hist_rev = seeded_managed.record.lock().await.revision;
    let hist_pin = seeded_managed.record.lock().await.model_selection.clone();
    let legacy_id = "legacy-unselected-session".to_owned();
    seeded
        .directory
        .create(crate::storage::domain::SessionRecord {
            version: crate::storage::domain::RECORD_VERSION,
            id: legacy_id.clone(),
            owner: "owner".into(),
            title: "Legacy".into(),
            project_id: Some("project".into()),
            project_root: root.path().to_string_lossy().into_owned(),
            agent: None,
            mode: None,
            model_selection: None,
            permissions: vec![],
            review: false,
            auto_compaction: None,
            prompt_config: None,
            pending_resolution: None,
            revision: 0,
            archived: false,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await
        .unwrap();
    seeded.close().await.unwrap();
    drop(seeded_managed);
    drop(seeded);
    assert_eq!(mock.wire.requests.lock().unwrap().len(), 1);
    mock.wire.requests.lock().unwrap().clear();

    // Restart with no shared provider or catalog.
    let mut cfg = seeded_config.clone();
    cfg.provider = None;
    cfg.provider_catalog = None;
    cfg.available_models.clear();
    assert!(!cfg.has_shared_provider());
    let manager = Manager::with_host(cfg, Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();

    // Authenticated configuration and discovery reads work cleanly with no dummy models.
    let listed = super::super::providers::command(&manager, "owner", "provider.list", json!({}))
        .await
        .unwrap();
    assert_eq!(listed["items"], json!([]));
    let models = manager
        .command(&owner, &command("model.list", None, json!({})))
        .await
        .unwrap();
    assert_eq!(models["items"], json!([]));
    assert!(models["default_model_selection"].is_null());
    let _meta = manager
        .command(&owner, &command("model.metadata", None, json!({})))
        .await
        .unwrap();
    let settings = manager
        .command(&owner, &command("settings.get", None, json!({})))
        .await
        .unwrap();
    assert!(settings["effective"]["model_selection"].is_null());
    let updated_settings = manager
        .command(
            &owner,
            &command(
                "settings.set",
                None,
                json!({"expected_revision": 0, "overrides": {"auto_naming": false}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(updated_settings["effective"]["auto_naming"], false);
    assert!(updated_settings["desired_effective"]["model_selection"].is_null());

    // session.create without a selection fails with model_selection_required and zero phantom sessions.
    let create_err = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({"project_id": "project", "operation_id": uuid::Uuid::new_v4().to_string()}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(create_err.code, "model_selection_required");
    assert_eq!(mock.wire.requests.lock().unwrap().len(), 0);

    // session.list keeps pinned historical session untouched and legacy session unselected (model: null).
    let sessions = manager
        .command(&owner, &command("session.list", None, json!({})))
        .await
        .unwrap();
    let items = sessions["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let hist_item = items.iter().find(|s| s["id"] == hist_id).unwrap();
    assert_eq!(hist_item["model_selection"], json!(hist_pin));
    let legacy_item = items.iter().find(|s| s["id"] == legacy_id).unwrap();
    assert!(legacy_item["model_selection"].is_null());
    assert!(legacy_item["model"].is_null());

    // Dormant history inspection and turn-end fork succeed without a shared provider.
    let hist_record = manager.record("owner", &hist_id).await.unwrap();
    let _sub = manager
        .inspect_subscription_with_lineage(&hist_record, None)
        .await
        .unwrap();
    let read_blocks = manager
        .command(
            &owner,
            &command("session.blocks", Some(&hist_id), json!({"limit": 20})),
        )
        .await
        .unwrap();
    assert!(!read_blocks["items"].as_array().unwrap().is_empty());
    let _state = manager
        .command(&owner, &command("state.get", Some(&hist_id), json!({})))
        .await
        .unwrap();
    let forked = manager
        .command(
            &owner,
            &command(
                "session.fork",
                Some(&hist_id),
                json!({
                    "operation_id": uuid::Uuid::new_v4().to_string(),
                    "expected_revision": hist_rev,
                    "target_message_id": turn_end_msg_id
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(forked["model_selection"], json!(hist_pin));

    // Model-dependent commands (including fallthrough activation) on the unselected
    // legacy session fail with model_selection_required before creating operations or outbound calls.
    for (method, params) in [
        ("session.open", json!({})),
        ("permission.get", json!({})),
        (
            "turn.submit",
            json!({"operation_id": uuid::Uuid::new_v4().to_string(), "input": microcrab_session::SessionInput::text("blocked")}),
        ),
        (
            "turn.retry",
            json!({"operation_id": uuid::Uuid::new_v4().to_string(), "failed_operation_id": uuid::Uuid::new_v4().to_string()}),
        ),
        (
            "inbox.resume",
            json!({"operation_id": uuid::Uuid::new_v4().to_string(), "expected_inbox_id": "0123456789abcdef0123456789abcdef", "item_id": 1, "expected_revision": 0}),
        ),
        (
            "turn.queue",
            json!({"operation_id": uuid::Uuid::new_v4().to_string(), "input": microcrab_session::SessionInput::text("blocked")}),
        ),
        (
            "turn.steer",
            json!({"operation_id": uuid::Uuid::new_v4().to_string(), "input": microcrab_session::SessionInput::text("blocked")}),
        ),
        (
            "session.compact",
            json!({"operation_id": uuid::Uuid::new_v4().to_string(), "instruction": ""}),
        ),
        (
            "session.slash",
            json!({"operation_id": uuid::Uuid::new_v4().to_string(), "commands": [{"command": "/compact", "raw_args": ""}]}),
        ),
    ] {
        let err = manager
            .command(&owner, &command(method, Some(&legacy_id), params))
            .await
            .unwrap_err();
        assert_eq!(err.code, "model_selection_required", "method={method}");
    }
    // Stale expected_revision on dormant session.set_model returns revision_conflict before model lookup.
    let stale_err = manager
        .command(
            &owner,
            &command(
                "session.set_model",
                Some(&legacy_id),
                json!({"expected_revision": 99, "provider_id": "user:missing", "model": "nope"}),
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(stale_err.code, "revision_conflict");
    assert!(
        manager
            .directory
            .list_operations("owner", &legacy_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(mock.wire.requests.lock().unwrap().len(), 0);

    // Add a valid personal provider without resetting or restarting Manager, then complete a real request.
    super::super::providers::command(
        &manager,
        "owner",
        "provider.set",
        json!({
            "provider_id": "user:personal",
            "expected_revision": 0,
            "provider": {
                "name": "Personal",
                "protocol": "openai-compatible",
                "auth": "bearer",
                "endpoint": mock.endpoint,
                "timeout_ms": 10000,
                "models": [{"id": "personal-model"}]
            },
            "api_key": "personal-secret"
        }),
    )
    .await
    .unwrap();
    let models_after = manager
        .command(&owner, &command("model.list", None, json!({})))
        .await
        .unwrap();
    assert_eq!(models_after["items"].as_array().unwrap().len(), 1);
    assert_eq!(models_after["items"][0]["provider_id"], "user:personal");

    // Set owner default selection and complete a turn on a new session.
    let chosen = selection("user:personal", "personal-model", None);
    manager
        .command(
            &owner,
            &command(
                "settings.set",
                None,
                json!({"expected_revision": 1, "overrides": {"model_selection": chosen}}),
            ),
        )
        .await
        .unwrap();
    let new_managed = create(&manager).await;
    submit(&manager, &new_managed, "after owner provider").await;
    {
        let reqs = mock.wire.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "Bearer personal-secret");
        assert_eq!(reqs[0].1["model"], "personal-model");
    }

    // Dormant unselected legacy session can now select the valid owner model and complete a turn without restarting.
    let legacy_selected = manager
        .command(
            &owner,
            &command(
                "session.set_model",
                Some(&legacy_id),
                json!({"expected_revision": 0, "provider_id": "user:personal", "model": "personal-model"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(legacy_selected["model_selection"], json!(chosen));
    assert_eq!(legacy_selected["model"], "personal-model");
    let legacy_record = manager.record("owner", &legacy_id).await.unwrap();
    let legacy_managed = manager
        .activate(legacy_record, false, None, true)
        .await
        .unwrap();
    submit(&manager, &legacy_managed, "legacy session recovered").await;
    assert_eq!(mock.wire.requests.lock().unwrap().len(), 2);

    manager.close().await.unwrap();
}
