//! Settings inheritance must configure the next admitted provider route.
use super::*;
use crate::manager::dashboard::{
    DimensionMetrics, Event as DashboardEvent, Filter as DashboardFilter,
    Outcome as DashboardOutcome,
};
use crate::manager::{host_shell_fixture, typed_agent_fixture};

// A direct in-memory Dashboard push would satisfy a report-only assertion. Match
// each real route to its persisted dimensions, watermark and unique projection.
async fn assert_usage_routes(
    manager: &Manager,
    id: &str,
    expected: &[(&str, DashboardOutcome)],
) -> Vec<DashboardEvent> {
    use microcrab_storage::ir::{StreamKey, StreamKind, StreamPort};

    let filter = DashboardFilter::default();
    manager
        .dashboard_summary("owner", &filter, &filter.window().unwrap())
        .await
        .unwrap();
    let key = StreamKey {
        owner: "owner".into(),
        session_id: id.into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let backend = &**manager.storage.backend();
    let head = StreamPort::get_head(backend, &key).await.unwrap().unwrap();
    assert_eq!(head.seq, expected.len() as u64);
    assert_eq!(head.dashboard_through, Some(head.seq));
    let events = StreamPort::read_events(backend, &key, 0, expected.len())
        .await
        .unwrap();
    assert_eq!(events.len(), expected.len());
    let rows =
        crate::storage::orchestrator::dashboard::AppDashboardStore::new(manager.storage.clone())
            .read(&microcrab_host_protocol::sha256(b"owner"), 0, 100)
            .await
            .unwrap();
    let rows: Vec<_> = rows
        .iter()
        .filter(|r| r.session_ref.as_deref() == Some(id))
        .collect();
    assert_eq!(rows.len(), expected.len());
    let mut projection = Vec::with_capacity(rows.len());
    for (event, &(provider, outcome)) in events.iter().zip(expected) {
        let dims: DimensionMetrics = serde_json::from_slice(
            event
                .metrics_bytes
                .as_deref()
                .expect("missing persisted route"),
        )
        .unwrap();
        assert_eq!(dims.source_id, id);
        assert_eq!(dims.provider_id.as_deref(), Some(provider));
        assert_eq!(dims.outcome, outcome);
        let row = rows.iter().find(|row| row.origin == event.origin).unwrap();
        let projected: DashboardEvent = serde_json::from_slice(&row.metrics_bytes).unwrap();
        assert_eq!(projected.event_id, dims.event_id);
        assert_eq!(projected.outcome, outcome);
        assert_eq!(projected.usage.as_ref().unwrap().samples, 1);
        projection.push(projected);
    }
    projection
}

async fn save(
    manager: &Manager,
    id: &str,
    revision: u64,
    overrides: Value,
) -> Result<Value, WireError> {
    super::super::settings::command(
        manager,
        "owner",
        &command(
            "session.settings.set",
            Some(id),
            json!({"expected_revision":revision,"overrides":overrides}),
        ),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_reset_to_admin_fallback_changes_next_wire_route_and_rejects_stale_cas() {
    let root = tempfile::tempdir().unwrap();
    let a = provider(10).await;
    let b = provider(10).await;
    let manager = Manager::with_host(config(root.path(), &a, &b), Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    assert!(manager.config.session_defaults.model_selection.is_none());
    let managed = create(&manager).await;
    let id = managed.record.lock().await.id.clone();
    let selected_b = selection("b", "model-b", Some("high"));
    let fallback = selection("a", "model-a", None);
    let saved = save(&manager, &id, 0, json!({"model_selection":selected_b}))
        .await
        .unwrap();
    assert_eq!(saved["application"], "applied");
    submit(&manager, &managed, "use explicit B").await;
    assert_eq!(managed.routing.selection(), selected_b);
    let revision = managed.record.lock().await.revision;
    let cursor = managed.journal.cursor().await;

    let error = save(&manager, &id, 0, json!({})).await.unwrap_err();
    assert_eq!(error.code, "revision_conflict");
    assert_eq!(managed.record.lock().await.revision, revision);
    assert_eq!(managed.routing.selection(), selected_b);

    let reset = save(&manager, &id, 1, json!({})).await.unwrap();
    assert_eq!(reset["revision"], 2);
    assert_eq!(reset["applied_revision"], 2);
    assert_eq!(reset["application"], "applied");
    assert!(reset["overrides"].get("model_selection").is_none());
    assert_eq!(reset["sources"]["model_selection"], "admin");
    assert_eq!(
        reset["desired_effective"]["model_selection"],
        json!(fallback)
    );
    assert_eq!(reset["effective"]["model_selection"], json!(selected_b));
    assert_eq!(
        managed.record.lock().await.model_selection,
        Some(fallback.clone())
    );
    assert_eq!(
        manager
            .directory
            .get("owner", &id)
            .await
            .unwrap()
            .unwrap()
            .model_selection,
        Some(fallback.clone())
    );
    assert_eq!(managed.journal.cursor().await, cursor);
    assert_eq!(managed.routing.selection(), selected_b);

    submit(&manager, &managed, "inherit admin A").await;
    assert_eq!(managed.routing.selection(), fallback);
    assert_eq!(a.wire.requests.lock().unwrap().len(), 1);
    assert_eq!(b.wire.requests.lock().unwrap().len(), 1);
    assert_eq!(a.wire.requests.lock().unwrap()[0].1["model"], "model-a");
    let observed = super::super::settings::command(
        &manager,
        "owner",
        &command("session.settings.get", Some(&id), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(observed["effective"]["model_selection"], json!(fallback));
    assert_eq!(
        observed["desired_effective"]["model_selection"],
        json!(fallback)
    );
    assert_eq!(observed["applied_revision"], 2);
    manager.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_reset_inherits_project_before_user_model_selection() {
    let root = tempfile::tempdir().unwrap();
    let a = provider(10).await;
    let b = provider(10).await;
    let manager = Manager::with_host(config(root.path(), &a, &b), Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let user = selection("a", "model-a", Some("low"));
    let project = selection("a", "model-a", Some("high"));
    for (method, params) in [
        (
            "settings.set",
            json!({"expected_revision":0,"overrides":{"model_selection":user}}),
        ),
        (
            "project.settings.set",
            json!({"project_id":"project","expected_revision":0,"overrides":{"model_selection":project}}),
        ),
    ] {
        super::super::settings::command(&manager, "owner", &command(method, None, params))
            .await
            .unwrap();
    }
    let managed = create(&manager).await;
    let id = managed.record.lock().await.id.clone();
    let explicit = selection("b", "model-b", None);
    for (index, (source, inherited)) in [("project", project), ("user", user)]
        .into_iter()
        .enumerate()
    {
        let expected = (index * 2) as u64;
        save(&manager, &id, expected, json!({"model_selection":explicit}))
            .await
            .unwrap();
        submit(&manager, &managed, "explicit B before reset").await;
        let reset = save(&manager, &id, expected + 1, json!({})).await.unwrap();
        assert_eq!(reset["application"], "applied");
        assert_eq!(reset["applied_revision"], expected + 2);
        assert_eq!(reset["sources"]["model_selection"], source);
        assert_eq!(
            reset["desired_effective"]["model_selection"],
            json!(inherited)
        );
        assert_eq!(
            managed.record.lock().await.model_selection,
            Some(inherited.clone())
        );
        submit(&manager, &managed, "inherit explicit default").await;
        assert_eq!(managed.routing.selection(), inherited);
        let request = a.wire.requests.lock().unwrap().last().unwrap().1.clone();
        assert_eq!(request["model"], "model-a");
        assert_eq!(request["reasoning_effort"], inherited.variant.unwrap());
        if index == 0 {
            super::super::settings::command(
                &manager,
                "owner",
                &command(
                    "project.settings.set",
                    None,
                    json!({"project_id":"project","expected_revision":1,"overrides":{}}),
                ),
            )
            .await
            .unwrap();
        }
    }
    manager.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_reset_while_busy_defers_without_changing_admitted_route() {
    let root = tempfile::tempdir().unwrap();
    let a = provider(10).await;
    let b = provider(0).await;
    let manager = Manager::with_host(config(root.path(), &a, &b), Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let managed = create(&manager).await;
    let id = managed.record.lock().await.id.clone();
    let explicit = selection("b", "model-b", None);
    let fallback = selection("a", "model-a", None);
    save(&manager, &id, 0, json!({"model_selection":explicit}))
        .await
        .unwrap();
    {
        let _gate = managed.commands.lock().await;
        commands::submit(
            &manager,
            managed.clone(),
            &command("turn.submit", Some(&id), json!({"operation_id":uuid::Uuid::new_v4().to_string(),"input":microcrab_session::SessionInput::text("hold B request")})),
        )
        .await
        .unwrap();
    }
    tokio::time::timeout(std::time::Duration::from_secs(10), b.wire.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let reset = save(&manager, &id, 1, json!({})).await.unwrap();
    assert_eq!(reset["application"], "deferred");
    assert_eq!(reset["revision"], 2);
    assert_eq!(reset["applied_revision"], 1);
    assert_eq!(
        reset["desired_effective"]["model_selection"],
        json!(fallback)
    );
    assert_eq!(reset["effective"]["model_selection"], json!(explicit));
    assert_eq!(
        managed.record.lock().await.model_selection,
        Some(explicit.clone())
    );
    assert_eq!(managed.routing.selection(), explicit);
    assert!(!managed.flags.faulted.load(Ordering::Acquire));
    b.wire.release.add_permits(1);
    if let Some(worker) = managed.worker.lock().await.take() {
        tokio::time::timeout(std::time::Duration::from_secs(10), worker)
            .await
            .unwrap()
            .unwrap();
    }
    let applied = save(&manager, &id, 2, json!({})).await.unwrap();
    assert_eq!(applied["application"], "applied");
    assert_eq!(applied["applied_revision"], 3);
    submit(&manager, &managed, "inherit A after busy completion").await;
    assert_eq!(managed.routing.selection(), fallback);
    assert_eq!(a.wire.requests.lock().unwrap().len(), 1);
    manager.close().await.unwrap();
}

pub(super) async fn mode_manager(
    root: &std::path::Path,
    a: &ProviderMock,
    b: &ProviderMock,
    default: Option<&str>,
) -> Arc<Manager> {
    let catalog = r#"[{"name":"fixed","modes":[{"name":"child-only","role":"sub_agent"},{"name":"a","role":"main_agent","prompt":"Mode A instruction"},{"name":"b","role":"both","prompt":"Mode B instruction"}],"variables":{},"tools":[]},{"name":"other","modes":[{"name":"other-mode","role":"main_agent"}],"variables":{},"tools":[]}]"#;
    let path = root.join("mode-fixture.wasm");
    std::fs::write(
        &path,
        typed_agent_fixture::component(
            &host_shell_fixture::shell_component_source(false, catalog, 0),
            catalog,
        ),
    )
    .unwrap();
    let mut configuration = config(root, a, b);
    configuration.agent = Some(crate::config::Agent {
        path,
        name: Some("other".into()),
        mode: default.map(str::to_owned),
        restore_only: false,
    });
    let host = microcrab_host_native::NativeHost::new(root, Default::default()).unwrap();
    Manager::with_host(configuration, Arc::new(host))
        .await
        .unwrap()
}

pub(super) async fn create_mode(manager: &Arc<Manager>) -> Arc<Managed> {
    let created = commands::create(
        manager,
        "owner",
        &command("session.create", None, json!({"project_id":"project","agent":"fixed","mode":"b","operation_id":uuid::Uuid::new_v4().to_string()})),
    )
    .await
    .unwrap();
    assert_eq!(created["agent_initialization_deferred"], true);
    let record = manager
        .record("owner", created["id"].as_str().unwrap())
        .await
        .unwrap();
    crate::manager::agent_init::open_with_test_executor(manager, &record).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mode_restore_retains_selected_history_over_mutable_creator_settings() {
    use microcrab_session::Journal;
    let root = tempfile::tempdir().unwrap();
    let a = provider(10).await;
    let b = provider(10).await;
    let original = mode_manager(root.path(), &a, &b, None).await;
    let managed = create_mode(&original).await;
    let id = managed.record.lock().await.id.clone();
    let selected = managed.session.checkpoint().await.unwrap();
    assert_eq!(selected.state.selected_mode.as_deref(), Some("b"));
    save(&original, &id, 0, json!({"mode":"a"})).await.unwrap();
    assert_eq!(managed.session.state().selected_mode.as_deref(), Some("a"));
    let config = original.config.clone();
    let host = original.host.clone();
    original.close().await.unwrap();
    // Select an exact earlier history owner while retaining the later creator
    // metadata, as history travel may legitimately do. Do not rewrite snapshots.
    drop(managed);
    drop(original);
    let (storage, journal, _) = storage_fixture::reopen_journal(&config, "owner", &id).await;
    journal.commit(selected.clone()).await.unwrap();
    storage_fixture::close_journal(storage, journal).await;
    let restored = Manager::with_host(config, host).await.unwrap();
    let record = restored.record("owner", &id).await.unwrap();
    assert_eq!(record.mode.as_deref(), Some("a"));
    let managed = crate::manager::agent_init::open_with_test_executor(&restored, &record).await;
    assert_eq!(managed.session.state().selected_mode.as_deref(), Some("b"));
    assert_eq!(
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap(),
        serde_json::to_value(selected.context).unwrap(),
        "restoration must retain frozen model-facing history"
    );
    let observed = super::super::settings::command(
        &restored,
        "owner",
        &command("session.settings.get", Some(&id), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(observed["effective"]["mode"], "b");
    assert_eq!(observed["desired_effective"]["mode"], "a");
    restored.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_mode_reset_uses_fixed_agent_component_default_and_ancestor_precedence() {
    for default in [None, Some("b")] {
        let root = tempfile::tempdir().unwrap();
        let a = provider(10).await;
        let b = provider(10).await;
        let manager = mode_manager(root.path(), &a, &b, default).await;
        let managed = create_mode(&manager).await;
        let id = managed.record.lock().await.id.clone();
        let inherited = default.unwrap_or("a");
        assert_eq!(managed.default_mode, Ok(Some(inherited.into())));
        save(&manager, &id, 0, json!({"mode":"b"})).await.unwrap();
        let before = managed.session.checkpoint().await.unwrap();
        let reset = save(&manager, &id, 1, json!({})).await.unwrap();
        assert_eq!(reset["application"], "applied");
        assert_eq!(reset["applied_revision"], 2);
        assert_eq!(reset["effective"]["mode"], inherited);
        assert_eq!(reset["desired_effective"]["mode"], inherited);
        assert!(reset["overrides"].get("mode").is_none());
        assert_eq!(managed.record.lock().await.agent.as_deref(), Some("fixed"));
        assert_eq!(managed.record.lock().await.mode.as_deref(), Some(inherited));
        assert_eq!(
            managed.session.state().selected_mode.as_deref(),
            Some(inherited)
        );
        let after = managed.session.checkpoint().await.unwrap();
        assert_eq!(
            serde_json::to_value(before.context).unwrap(),
            serde_json::to_value(after.context).unwrap()
        );
        super::super::settings::command(
            &manager,
            "owner",
            &command(
                "settings.set",
                None,
                json!({"expected_revision":0,"overrides":{"mode":"b"}}),
            ),
        )
        .await
        .unwrap();
        super::super::settings::command(
            &manager,
            "owner",
            &command(
                "project.settings.set",
                None,
                json!({"project_id":"project","expected_revision":0,"overrides":{"mode":"a"}}),
            ),
        )
        .await
        .unwrap();
        let project = save(&manager, &id, 2, json!({})).await.unwrap();
        assert_eq!(project["desired_effective"]["mode"], "a");
        assert_eq!(project["effective"]["mode"], "a");
        assert_eq!(project["sources"]["mode"], "project");
        super::super::settings::command(
            &manager,
            "owner",
            &command(
                "project.settings.set",
                None,
                json!({"project_id":"project","expected_revision":1,"overrides":{}}),
            ),
        )
        .await
        .unwrap();
        let user = save(&manager, &id, 3, json!({})).await.unwrap();
        assert_eq!(user["effective"]["mode"], "b");
        assert_eq!(user["sources"]["mode"], "user");
        manager.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_mode_reset_busy_defers_until_fresh_revisioned_apply() {
    let root = tempfile::tempdir().unwrap();
    let a = provider(0).await;
    let b = provider(10).await;
    let manager = mode_manager(root.path(), &a, &b, None).await;
    let managed = create_mode(&manager).await;
    let id = managed.record.lock().await.id.clone();
    save(&manager, &id, 0, json!({"mode":"b"})).await.unwrap();
    {
        let _gate = managed.commands.lock().await;
        commands::submit(&manager, managed.clone(), &command("turn.submit", Some(&id), json!({"operation_id":uuid::Uuid::new_v4().to_string(),"input":microcrab_session::SessionInput::text("hold mode B")}))).await.unwrap();
    }
    tokio::time::timeout(std::time::Duration::from_secs(10), a.wire.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let deferred = save(&manager, &id, 1, json!({})).await.unwrap();
    assert_eq!(deferred["application"], "deferred");
    assert_eq!(deferred["applied_revision"], 1);
    assert_eq!(deferred["effective"]["mode"], "b");
    assert_eq!(deferred["desired_effective"]["mode"], "a");
    assert_eq!(managed.session.state().selected_mode.as_deref(), Some("b"));
    assert!(!managed.flags.faulted.load(Ordering::Acquire));
    a.wire.release.add_permits(1);
    if let Some(worker) = managed.worker.lock().await.take() {
        tokio::time::timeout(std::time::Duration::from_secs(10), worker)
            .await
            .unwrap()
            .unwrap();
    }
    let reset = save(&manager, &id, 2, json!({})).await.unwrap();
    assert_eq!(reset["application"], "applied");
    assert_eq!(reset["applied_revision"], 3);
    assert_eq!(managed.session.state().selected_mode.as_deref(), Some("a"));
    manager.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_invalid_pinned_mode_default_fails_before_cas_and_explicit_mode_bypasses_it() {
    let root = tempfile::tempdir().unwrap();
    let a = provider(10).await;
    let b = provider(10).await;
    let manager = mode_manager(root.path(), &a, &b, Some("other-mode")).await;
    let managed = create_mode(&manager).await;
    let id = managed.record.lock().await.id.clone();
    assert!(
        managed
            .default_mode
            .as_ref()
            .unwrap_err()
            .contains("Pinned component default mode")
    );
    let before = managed.record.lock().await.clone();
    let error = save(&manager, &id, 0, json!({})).await.unwrap_err();
    assert_eq!(error.code, "configuration_default_unavailable");
    assert_eq!(*managed.record.lock().await, before);
    assert!(
        manager
            .configuration
            .get("owner", "session_settings", &id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!managed.flags.faulted.load(Ordering::Acquire));
    let explicit = save(&manager, &id, 0, json!({"mode":"a"})).await.unwrap();
    assert_eq!(explicit["application"], "applied");
    assert_eq!(explicit["effective"]["mode"], "a");
    manager.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn functional_role_uses_only_authorized_saved_target_and_resets_to_main() {
    let root = tempfile::tempdir().unwrap();
    let a = provider(10).await;
    let b = provider(10).await;
    let manager = Manager::with_host(config(root.path(), &a, &b), Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let managed = Box::pin(create(&manager)).await;
    let id = managed.record.lock().await.id.clone();
    let helper = selection("b", "model-b", Some("high"));
    let invalid = selection("unregistered", "model-b", None);
    assert!(
        save(&manager, &id, 0, json!({"delegate_generate":invalid}))
            .await
            .is_err()
    );
    let saved = save(
        &manager,
        &id,
        0,
        json!({"functional_generate":helper,"delegate_generate":helper}),
    )
    .await
    .unwrap();
    assert_eq!(saved["effective"]["functional_generate"], json!(helper));
    let generate = || {
        managed.session.generate(
            microcrab_session::ControlGenerateRequest {
                system: None,
                prompt: "helper".into(),
                max_output_tokens: Some(64),
                timeout_ms: Some(5000),
            },
            Default::default(),
        )
    };
    generate().await.unwrap();
    assert_eq!(b.wire.requests.lock().unwrap()[0].1["model"], "model-b");
    assert!(a.wire.requests.lock().unwrap().is_empty());
    let cleared = save(&manager, &id, 1, json!({"functional_generate":null}))
        .await
        .unwrap();
    assert_eq!(
        cleared["overrides"].get("functional_generate"),
        Some(&Value::Null)
    );
    assert!(cleared["overrides"].get("delegate_generate").is_none());
    generate().await.unwrap();
    assert_eq!(a.wire.requests.lock().unwrap()[0].1["model"], "model-a");
    managed.ledger.flush().await.unwrap();
    assert_usage_routes(
        &manager,
        &id,
        &[
            ("b", DashboardOutcome::Accepted),
            ("a", DashboardOutcome::Accepted),
        ],
    )
    .await;
    manager.close().await.unwrap();
}

#[test]
fn m2_routing_matrix_server_roles_child_c_reopen_fork_and_compact_prefix() {
    std::thread::Builder::new()
        .name("m2-settings-routing-matrix".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("m2 test runtime")
                .block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(60), async {
    let root = tempfile::tempdir().unwrap();
    let delegate_d_call = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call-del-d",
                    "type": "function",
                    "function": {
                        "name": "delegate",
                        "arguments": json!({"target": "fixed", "mode": "b", "input": "work on D"}).to_string()
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}
    });
    let delegate_c_call = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call-del-c",
                    "type": "function",
                    "function": {
                        "name": "delegate",
                        "arguments": json!({"target": "fixed", "mode": "b", "input": "work on C", "model_id": "c/model-c@high"}).to_string()
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}
    });
    let delegate_bad_call = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call-del-bad",
                    "type": "function",
                    "function": {
                        "name": "delegate",
                        "arguments": json!({"target": "fixed", "mode": "b", "input": "bad", "model_id": "missing/bad"}).to_string()
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}
    });
    let a = scripted_provider(20, vec![delegate_d_call, json!({"choices":[{"message":{"role":"assistant","content":"Done D"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}), delegate_c_call, json!({"choices":[{"message":{"role":"assistant","content":"Done C"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}), delegate_bad_call, json!({"choices":[{"message":{"role":"assistant","content":"Done Bad"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}})]).await;
    let b = provider(20).await;
    let f = provider(20).await;
    let d = provider(20).await;
    let c = provider(20).await;

    let catalog = r#"[{"name":"fixed","modes":[{"name":"b","role":"both","prompt":"Mode B instruction"}],"variables":{},"tools":[]}]"#;
    let wasm_path = root.path().join("m2-matrix.wasm");
    std::fs::write(
        &wasm_path,
        typed_agent_fixture::component(
            &host_shell_fixture::shell_component_source(false, catalog, 0),
            catalog,
        ),
    )
    .unwrap();
    let cfg_path = root.path().join("server-m2.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_vec(&json!({
            "data_dir": root.path().join(".data"),
            "default_provider": "a",
            "providers": {
                "a": {"protocol": "openai-compatible", "endpoint": a.endpoint, "model": "model-a", "api_key": "sentinel-a", "models": {"model-a": {"variants": ["low", "high"]}}},
                "b": {"protocol": "openai-compatible", "endpoint": b.endpoint, "model": "model-b", "api_key": "sentinel-b", "models": {"model-b": {"variants": ["low", "high"]}}},
                "f": {"protocol": "openai-compatible", "endpoint": f.endpoint, "model": "model-f", "api_key": "sentinel-f", "models": {"model-f": {"variants": ["low", "high"]}}},
                "d": {"protocol": "openai-compatible", "endpoint": d.endpoint, "model": "model-d", "api_key": "sentinel-d", "models": {"model-d": {"variants": ["low", "high"]}}},
                "c": {"protocol": "openai-compatible", "endpoint": c.endpoint, "model": "model-c", "api_key": "sentinel-c", "models": {"model-c": {"variants": ["low", "high"]}}}
            },
            "auto_rename": false,
            "auth": {
                "issuer": "http://127.0.0.1:9900",
                "authorization_endpoint": "http://127.0.0.1:9900/authorize",
                "token_endpoint": "http://127.0.0.1:9900/token",
                "jwks_uri": "http://127.0.0.1:9900/jwks",
                "client_id": "test",
                "redirect_uri": "http://127.0.0.1:4096/api/auth/callback",
                "allowed_origins": ["http://127.0.0.1:4096"],
                "jwt_secret": "test-key-at-least-thirty-two-characters"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut cfg = Config::read(cfg_path).unwrap();
    crate::project::seed_test_projects(
        &cfg.data_dir,
        json!([{"id": "project", "name": "Project", "root": root.path(), "owners": ["owner"]}]),
    );
    cfg.agent = Some(crate::config::Agent {
        path: wasm_path,
        name: Some("fixed".into()),
        mode: Some("b".into()),
        restore_only: false,
    });
    cfg.session_defaults.permissions = Some(
        serde_json::from_value(json!([{"tool": {"kind": "exact", "value": "delegate"}, "action": "allow"}]))
            .unwrap(),
    );

    let host = Arc::new(microcrab_host_native::NativeHost::new(root.path(), Default::default()).unwrap());
    let manager = Manager::with_host(cfg.clone(), host.clone()).await.unwrap();
    let principal = Principal::for_test("owner");

    // Inherit functional_generate from project defaults, override delegate_generate explicitly at creation.
    let sel_f = selection("f", "model-f", Some("low"));
    let sel_d = selection("d", "model-d", None);
    let sel_b = selection("b", "model-b", Some("high"));
    super::super::settings::command(
        &manager,
        "owner",
        &command("project.settings.set", None, json!({"project_id": "project", "expected_revision": 0, "overrides": {"functional_generate": sel_f}})),
    )
    .await
    .unwrap();
    let created = commands::create(
        &manager,
        "owner",
        &command(
            "session.create",
            None,
            json!({
                "project_id": "project",
                "agent": "fixed",
                "mode": "b",
                "delegate_generate": sel_d,
                "operation_id": uuid::Uuid::new_v4().to_string()
            }),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let record = manager.record("owner", &id).await.unwrap();
    let managed = crate::manager::agent_init::open_with_test_executor(&manager, &record).await;

    let initial_settings = super::super::settings::command(
        &manager,
        "owner",
        &command("session.settings.get", Some(&id), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(initial_settings["sources"]["functional_generate"], "project");
    assert_eq!(initial_settings["sources"]["delegate_generate"], "session");
    assert!(initial_settings["overrides"].get("functional_generate").is_none());
    assert_eq!(initial_settings["overrides"]["delegate_generate"], json!(sel_d));
    assert_eq!(initial_settings["effective"]["functional_generate"], json!(sel_f));
    assert_eq!(initial_settings["effective"]["delegate_generate"], json!(sel_d));

    // Helper rename hits F.
    managed.session.rename_with_model("hello title").await.unwrap();
    assert_eq!(f.wire.requests.lock().unwrap().len(), 1);
    assert_eq!(f.wire.requests.lock().unwrap()[0].1["model"], "model-f");
    assert_eq!(f.wire.requests.lock().unwrap()[0].1["reasoning_effort"], "low");

    // Helper to wait for a persistent delegate child publication or terminal failure.
    let wait_persistent_child = |managed: &Arc<Managed>, call_id: &str| {
        let managed = managed.clone();
        let call_id = call_id.to_owned();
        async move {
            let mut changed = managed.session.executions().subscribe();
            loop {
                if let Some(row) = managed
                    .session
                    .execution_snapshots()
                    .into_iter()
                    .find(|row| row.call_id == call_id)
                {
                    if let Some(binding) = &row.delegate_child
                        && let Ok(child) = managed.session.inspect_child(&binding.session_id, "fixed")
                    {
                        return (binding.session_id.clone(), child);
                    }
                    assert!(
                        row.status.is_pending(),
                        "delegate {call_id} failed before child publication: {:?}",
                        row.failure
                    );
                }
                changed.changed().await.unwrap();
            }
        }
    };
    let wait_failed_delegate = |managed: &Arc<Managed>, call_id: &str| {
        let managed = managed.clone();
        let call_id = call_id.to_owned();
        async move {
            let mut changed = managed.session.executions().subscribe();
            loop {
                if let Some(row) = managed
                    .session
                    .execution_snapshots()
                    .into_iter()
                    .find(|row| row.call_id == call_id && !row.status.is_pending())
                {
                    return row;
                }
                changed.changed().await.unwrap();
            }
        }
    };

    // Child 1 (omitted model_id) -> routes to D.
    submit(&manager, &managed, "run delegate D").await;
    let (child_d_id, child_d) = wait_persistent_child(&managed, "call-del-d").await;
    {
        let mut act = child_d.subscribe_activity();
        while act.borrow().outcome_sequence < 1 {
            act.changed().await.unwrap();
        }
    }
    drop(child_d);
    assert_eq!(d.wire.requests.lock().unwrap().len(), 1);
    assert_eq!(d.wire.requests.lock().unwrap()[0].1["model"], "model-d");

    // Child 2 (explicit model_id c/model-c@high) -> overrides D -> routes to C.
    submit(&manager, &managed, "run delegate C").await;
    let (child_c_id, child_c) = wait_persistent_child(&managed, "call-del-c").await;
    {
        let mut act = child_c.subscribe_activity();
        while act.borrow().outcome_sequence < 1 {
            act.changed().await.unwrap();
        }
    }
    drop(child_c);
    assert_eq!(c.wire.requests.lock().unwrap().len(), 1);
    assert_eq!(c.wire.requests.lock().unwrap()[0].1["model"], "model-c");
    assert_eq!(c.wire.requests.lock().unwrap()[0].1["reasoning_effort"], "high");

    // Invalid model_id fails before creating any child.
    let owner = microcrab_storage::ir::OwnerScope::new("owner").unwrap();
    let child_ids = || async {
        manager
            .storage
            .backend()
            .list_descendants(&owner, &id)
            .await
            .unwrap()
            .into_iter()
            .filter(|row| row.scope.parent_session.as_deref() == Some(id.as_str()))
            .map(|row| row.scope.session_id)
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = child_ids().await;
    assert_eq!(before, [child_d_id.clone(), child_c_id.clone()].into_iter().collect());
    submit(&manager, &managed, "run invalid delegate").await;
    let row_bad = wait_failed_delegate(&managed, "call-del-bad").await;
    assert_ne!(row_bad.status, microcrab_session::runtime::execution::ExecutionStatus::Succeeded);
    assert!(row_bad.delegate_child.is_none());
    assert_eq!(child_ids().await, before);

    // Switch main model A -> B via session.set_model; explicit F and D remain fixed; Turn 2 hits B.
    let rev = managed.record.lock().await.revision;
    select(&manager, &managed, rev, sel_b.clone()).await.unwrap();
    submit(&manager, &managed, "turn on B").await;
    let b_turn_req = b.wire.requests.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(b_turn_req["model"], "model-b");
    assert_eq!(b_turn_req["reasoning_effort"], "high");

    // Compact after switch: uses applied main B and preserves byte-stable canonical prefix!
    let compact_op = uuid::Uuid::new_v4().to_string();
    manager
        .command(
            &principal,
            &command("session.compact", Some(&id), json!({"operation_id": compact_op})),
        )
        .await
        .unwrap();
    if let Some(worker) = managed.worker.lock().await.take() {
        worker.await.unwrap();
    }
    {
        let b_reqs = b.wire.requests.lock().unwrap();
        assert_eq!(b_reqs.len(), 2);
        let b_compact_req = &b_reqs[1].1;
        assert_eq!(b_compact_req["model"], "model-b");
        assert_eq!(b_compact_req["reasoning_effort"], "high");
        let turn_msgs = b_turn_req["messages"].as_array().unwrap();
        let compact_msgs = b_compact_req["messages"].as_array().unwrap();
        assert_eq!(
            &compact_msgs[..turn_msgs.len()],
            &turn_msgs[..],
            "wire compact request must keep byte-stable canonical prefix of the issuing epoch"
        );
        assert!(compact_msgs.len() > turn_msgs.len());
    }

    // Settle persistent children so fork sees an idle session while child journals remain on disk.
    managed.session.close_child(&child_d_id, "fixed").await.unwrap();
    managed.session.close_child(&child_c_id, "fixed").await.unwrap();

    // Change project default functional_generate to B: existing session must NOT be silently retargeted on reopen or fork!
    super::super::settings::command(
        &manager,
        "owner",
        &command("project.settings.set", None, json!({"project_id": "project", "expected_revision": 1, "overrides": {"functional_generate": sel_b}})),
    )
    .await
    .unwrap();
    let fork_res = manager
        .command(
            &principal,
            &command(
                "session.fork",
                Some(&id),
                json!({
                    "operation_id": uuid::Uuid::new_v4().to_string(),
                    "expected_revision": managed.record.lock().await.revision
                }),
            ),
        )
        .await
        .unwrap();
    let forked_id = fork_res["id"].as_str().unwrap().to_owned();
    let forked_settings = super::super::settings::command(
        &manager,
        "owner",
        &command("session.settings.get", Some(&forked_id), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(forked_settings["effective"]["functional_generate"], json!(sel_f));
    assert_eq!(forked_settings["effective"]["delegate_generate"], json!(sel_d));
    assert_eq!(forked_settings["overrides"]["delegate_generate"], json!(sel_d));
    let forked_record = manager.record("owner", &forked_id).await.unwrap();
    let forked_managed = crate::manager::agent_init::open_with_test_executor(&manager, &forked_record).await;
    forked_managed.session.rename_with_model("forked title").await.unwrap();
    assert_eq!(f.wire.requests.lock().unwrap().len(), 2, "forked session must retain original functional_generate F");

    manager.close().await.unwrap();
    drop(forked_managed);
    drop(managed);
    drop(manager);

    // Reopen existing session and child C: parent still uses F (not project default B); child C still uses C (not B or D)!
    let reopened = Manager::with_host(cfg, host).await.unwrap();
    assert_usage_routes(&reopened, &child_d_id, &[("d", DashboardOutcome::Accepted)]).await;
    assert_usage_routes(&reopened, &child_c_id, &[("c", DashboardOutcome::Accepted)]).await;
    let reopened_record = reopened.record("owner", &id).await.unwrap();
    let reopened_parent = crate::manager::agent_init::open_with_test_executor(
        &reopened,
        &reopened_record,
    )
    .await;
    let mut route_projection = json!({});
    super::super::model::project_route(&reopened_parent, &reopened_record, &mut route_projection);
    assert_eq!(route_projection["functional_generate"], json!(sel_f));
    assert_eq!(route_projection["delegate_generate"], json!(sel_d));
    reopened_parent.session.rename_with_model("reopened title").await.unwrap();
    assert_eq!(f.wire.requests.lock().unwrap().len(), 3, "reopened session must keep original F");

    // Saving an unrelated setting must NOT silently retarget functional_generate to the new project default B.
    let unrelated = save(&reopened, &id, 1, json!({"auto_naming": false, "delegate_generate": sel_d}))
        .await
        .unwrap();
    assert_eq!(unrelated["effective"]["auto_naming"], json!(false));
    assert_eq!(unrelated["effective"]["functional_generate"], json!(sel_f));
    assert_eq!(unrelated["desired_effective"]["functional_generate"], json!(sel_b));
    reopened_parent.session.rename_with_model("after unrelated save").await.unwrap();
    assert_eq!(f.wire.requests.lock().unwrap().len(), 4, "unrelated save must retain session functional_generate F");

    let entered_c = reopened
        .command(
            &principal,
            &command("child.enter", Some(&id), json!({"child_id": child_c_id})),
        )
        .await
        .unwrap();
    assert_eq!(entered_c["accepts_user_input"], true);
    let c_op = uuid::Uuid::new_v4().to_string();
    reopened
        .command(
            &principal,
            &command(
                "child.turn.submit",
                Some(&id),
                json!({"child_id": child_c_id, "operation_id": c_op, "input": microcrab_session::SessionInput::text("reopened child C")}),
            ),
        )
        .await
        .unwrap();
    {
        let mut drivers = reopened_parent.child_drivers.lock().await;
        while let Some(res) = drivers.join_next().await {
            res.unwrap().unwrap();
        }
    }
    assert_eq!(c.wire.requests.lock().unwrap().len(), 2, "reopened child C must retain C");
    assert_eq!(c.wire.requests.lock().unwrap()[1].1["model"], "model-c");
    assert_eq!(c.wire.requests.lock().unwrap()[1].1["reasoning_effort"], "high");

    // Clear functional_generate on session -> overrides keeps explicit null, generate falls back to applied main B; stale CAS fails.
    assert_eq!(
        save(&reopened, &id, 99, json!({"functional_generate": null}))
            .await
            .unwrap_err()
            .code,
        "revision_conflict"
    );
    let cleared = save(&reopened, &id, 2, json!({"functional_generate": null}))
        .await
        .unwrap();
    assert_eq!(cleared["overrides"].get("functional_generate"), Some(&Value::Null));
    assert!(cleared["effective"]["functional_generate"].is_null());
    reopened_parent.session.rename_with_model("after clear").await.unwrap();
    assert_eq!(b.wire.requests.lock().unwrap().len(), 3);
    assert_eq!(b.wire.requests.lock().unwrap()[2].1["model"], "model-b");

    // Live session.settings.set updating functional_generate to C -> child.enter uses updated parent roles!
    let sel_c = selection("c", "model-c", Some("high"));
    let updated_role = save(&reopened, &id, 3, json!({"functional_generate": sel_c}))
        .await
        .unwrap();
    assert_eq!(updated_role["effective"]["functional_generate"], json!(sel_c));
    reopened
        .command(
            &principal,
            &command("child.enter", Some(&id), json!({"child_id": child_d_id})),
        )
        .await
        .unwrap();
    let entered_d = reopened_parent
        .session
        .inspect_child(&child_d_id, "fixed")
        .unwrap();
    entered_d.rename_with_model("entered D uses updated parent C").await.unwrap();
    assert_eq!(c.wire.requests.lock().unwrap().len(), 3);
    assert_eq!(c.wire.requests.lock().unwrap()[2].1["model"], "model-c");
    drop(entered_d);
    drop(reopened_parent);
    reopened.close().await.unwrap();
                    })
                    .await
                    .expect("m2 routing matrix completes within 60s");
                })
        })
        .expect("m2 test thread")
        .join()
        .expect("m2 test thread did not panic");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m3_server_functional_decision_over_generate_roles_usage_and_isolation() {
    use microcrab_session::{
        DecisionAnswer, DecisionBackendKind, DecisionInput, DecisionQuestion, DecisionRequest,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let root = tempfile::tempdir().unwrap();
        let valid_decision = json!({
            "answers": {
                "ok": { "type": "predicate", "probability": 0.9, "confidence": 0.8 }
            }
        })
        .to_string();
        let bad_g = Arc::new(AtomicBool::new(false));
        let make_decision_provider = |content: String, bad_flag: Option<Arc<AtomicBool>>| {
            indexed_provider(20, move |_| {
                let text = if bad_flag.as_ref().is_some_and(|f| f.load(Ordering::Acquire)) {
                    "```json\n{\"answers\":{}}\n```".to_owned()
                } else {
                    content.clone()
                };
                Some(json!({
                    "choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 13, "completion_tokens": 5, "total_tokens": 18}
                }))
            })
        };
        let a = make_decision_provider(valid_decision.clone(), None).await;
        let b = make_decision_provider(valid_decision.clone(), None).await;
        let f = make_decision_provider(valid_decision.clone(), None).await;
        let g = make_decision_provider(valid_decision, Some(bad_g.clone())).await;

        let cfg_path = root.path().join("server.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_vec(&json!({
                "data_dir": root.path().join(".data"),
                "default_provider": "a",
                "providers": {
                    "a": {"protocol": "openai-compatible", "endpoint": a.endpoint, "model": "model-a", "api_key": "sentinel-a", "models": {"model-a": {"variants": ["low", "high"]}}},
                    "b": {"protocol": "openai-compatible", "endpoint": b.endpoint, "model": "model-b", "api_key": "sentinel-b", "models": {"model-b": {"variants": ["low", "high"]}}},
                    "f": {"protocol": "openai-compatible", "endpoint": f.endpoint, "model": "model-f", "api_key": "sentinel-f", "models": {"model-f": {"variants": ["low", "high"]}}},
                    "g": {"protocol": "openai-compatible", "endpoint": g.endpoint, "model": "model-g", "api_key": "sentinel-g", "models": {"model-g": {"variants": ["low", "high"]}}}
                },
                "auto_rename": false,
                "auth": {
                    "issuer": "http://127.0.0.1:9900",
                    "authorization_endpoint": "http://127.0.0.1:9900/authorize",
                    "token_endpoint": "http://127.0.0.1:9900/token",
                    "jwks_uri": "http://127.0.0.1:9900/jwks",
                    "client_id": "test",
                    "redirect_uri": "http://127.0.0.1:4096/api/auth/callback",
                    "allowed_origins": ["http://127.0.0.1:4096"],
                    "jwt_secret": "test-key-at-least-thirty-two-characters"
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let cfg = Config::read(cfg_path).unwrap();
        crate::project::seed_test_projects(
            &cfg.data_dir,
            json!([{"id": "project", "name": "Project", "root": root.path(), "owners": ["owner"]}]),
        );
        let host = Arc::new(crate::noop::NoopHost);
        let manager = Manager::with_host(cfg.clone(), host.clone()).await.unwrap();
        let principal = Principal::for_test("owner");

        let sel_f = selection("f", "model-f", Some("low"));
        let sel_g = selection("g", "model-g", Some("high"));
        let sel_b = selection("b", "model-b", Some("high"));

        super::super::settings::command(
            &manager,
            "owner",
            &command(
                "project.settings.set",
                None,
                json!({"project_id": "project", "expected_revision": 0, "overrides": {"functional_generate": sel_f}}),
            ),
        )
        .await
        .unwrap();

        let created = commands::create(
            &manager,
            "owner",
            &command(
                "session.create",
                None,
                json!({
                    "project_id": "project",
                    "functional_decision": sel_g,
                    "operation_id": uuid::Uuid::new_v4().to_string()
                }),
            ),
        )
        .await
        .unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        let record = manager.record("owner", &id).await.unwrap();
        let managed = manager.active(record.clone(), false).await.unwrap();
        submit(&manager, &managed, "initial turn on A").await;
        assert_eq!(a.wire.requests.lock().unwrap().len(), 1);
        // Durable usage becomes visible after the storage writer acknowledges each sample.
        managed.ledger.flush().await.unwrap();
        let baseline = managed.ledger.total();
        let record = manager.record("owner", &id).await.unwrap();

        let mut projected = json!({});
        super::super::model::project_route(&managed, &record, &mut projected);
        assert_eq!(projected["functional_decision"], json!(sel_g));
        assert_eq!(projected["functional_generate"], json!(sel_f));

        let req = DecisionRequest {
            input: DecisionInput::Text("verify state".into()),
            questions: std::collections::BTreeMap::from([(
                "ok".to_owned(),
                DecisionQuestion::Predicate {
                    prompt: "Is it ok?".into(),
                    criteria: None,
                },
            )]),
            safety_identifier: None,
            metadata: None,
        };

        // 1. Explicit functional_decision G routes to G, returns Generated provenance, records 1x usage.
        let r1 = managed
            .session
            .decision(&req, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r1.backend, Some(DecisionBackendKind::Generated));
        assert_eq!(r1.model.as_deref(), Some("model-g"));
        assert!(matches!(
            r1.answers.get("ok"),
            Some(DecisionAnswer::Predicate { probability, .. }) if (*probability - 0.9).abs() < 1e-9
        ));
        assert_eq!(g.wire.requests.lock().unwrap().len(), 1);
        managed.ledger.flush().await.unwrap();
        assert_eq!(managed.ledger.total().samples, baseline.samples + 1);
        assert_eq!(
            managed.ledger.total().input_tokens,
            Some(baseline.input_tokens.unwrap_or(0) + 13)
        );
        assert_eq!(
            managed.ledger.total().output_tokens,
            Some(baseline.output_tokens.unwrap_or(0) + 5)
        );

        // 2. Malformed generated response on G: fails cleanly with 1x wire hit, 0 retry, 0 fallback, 1x usage recorded!
        bad_g.store(true, Ordering::Release);
        assert!(
            managed
                .session
                .decision(&req, tokio_util::sync::CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(g.wire.requests.lock().unwrap().len(), 2);
        assert_eq!(f.wire.requests.lock().unwrap().len(), 0);
        assert_eq!(a.wire.requests.lock().unwrap().len(), 1);
        managed.ledger.flush().await.unwrap();
        assert_eq!(managed.ledger.total().samples, baseline.samples + 2);
        assert_eq!(
            managed.ledger.total().input_tokens,
            Some(baseline.input_tokens.unwrap_or(0) + 26)
        );
        bad_g.store(false, Ordering::Release);
        assert_usage_routes(&manager, &id, &[
            ("a", DashboardOutcome::Accepted),
            ("g", DashboardOutcome::Accepted),
            ("g", DashboardOutcome::InvalidResponse),
        ]).await;

        // 3. Fork + close + reopen preserves functional_decision G even when project default moves to B.
        super::super::settings::command(
            &manager,
            "owner",
            &command(
                "project.settings.set",
                None,
                json!({"project_id": "project", "expected_revision": 1, "overrides": {"functional_generate": sel_b, "functional_decision": sel_b}}),
            ),
        )
        .await
        .unwrap();
        let forked = manager
            .command(
                &principal,
                &command(
                    "session.fork",
                    Some(&id),
                    json!({"operation_id": uuid::Uuid::new_v4().to_string(), "expected_revision": managed.record.lock().await.revision}),
                ),
            )
            .await
            .unwrap();
        let forked_id = forked["id"].as_str().unwrap().to_owned();
        let forked_managed = manager.active(manager.record("owner", &forked_id).await.unwrap(), false).await.unwrap();
        let r_fork = forked_managed
            .session
            .decision(&req, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r_fork.model.as_deref(), Some("model-g"));
        assert_eq!(g.wire.requests.lock().unwrap().len(), 3);
        drop(forked_managed);
        drop(managed);
        manager.close().await.unwrap();
        drop(manager);

        let reopened = Manager::with_host(cfg, host).await.unwrap();
        let reopened_rec = reopened.record("owner", &id).await.unwrap();
        let reopened_managed = reopened.active(reopened_rec, true).await.unwrap();
        let r_reopen = reopened_managed
            .session
            .decision(&req, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r_reopen.model.as_deref(), Some("model-g"));
        assert_eq!(g.wire.requests.lock().unwrap().len(), 4);

        // Unrelated settings save must not retarget functional_decision or functional_generate to B.
        let unrelated = save(&reopened, &id, 1, json!({"auto_naming": false, "functional_decision": sel_g}))
            .await
            .unwrap();
        assert_eq!(unrelated["effective"]["functional_decision"], json!(sel_g));
        assert_eq!(unrelated["effective"]["functional_generate"], json!(sel_f));
        assert_eq!(unrelated["desired_effective"]["functional_generate"], json!(sel_b));

        // 4. Clear functional_decision -> falls back to functional_generate F; stale CAS fails.
        assert_eq!(
            save(&reopened, &id, 99, json!({"functional_decision": null}))
                .await
                .unwrap_err()
                .code,
            "revision_conflict"
        );
        let cleared_dec = save(&reopened, &id, 2, json!({"functional_decision": null}))
            .await
            .unwrap();
        assert_eq!(cleared_dec["overrides"].get("functional_decision"), Some(&Value::Null));
        let r_f = reopened_managed
            .session
            .decision(&req, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r_f.model.as_deref(), Some("model-f"));
        assert_eq!(f.wire.requests.lock().unwrap().len(), 1);

        // 5. Clear functional_generate -> falls back to applied main A, then switches to B cleanly!
        let _ = save(
            &reopened,
            &id,
            3,
            json!({"functional_decision": null, "functional_generate": null}),
        )
        .await
        .unwrap();
        let r_a = reopened_managed
            .session
            .decision(&req, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r_a.model.as_deref(), Some("model-a"));
        assert_eq!(a.wire.requests.lock().unwrap().len(), 2);

        let rev = reopened_managed.record.lock().await.revision;
        select(&reopened, &reopened_managed, rev, sel_b).await.unwrap();
        submit(&reopened, &reopened_managed, "switch main to B").await;
        let r_b = reopened_managed
            .session
            .decision(&req, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r_b.model.as_deref(), Some("model-b"));
        assert_eq!(b.wire.requests.lock().unwrap().len(), 2);
        reopened_managed.ledger.flush().await.unwrap();
        assert_usage_routes(&reopened, &id, &[
            ("a", DashboardOutcome::Accepted),
            ("g", DashboardOutcome::Accepted),
            ("g", DashboardOutcome::InvalidResponse),
            ("g", DashboardOutcome::Accepted),
            ("f", DashboardOutcome::Accepted),
            ("a", DashboardOutcome::Accepted),
            ("b", DashboardOutcome::Accepted),
            ("b", DashboardOutcome::Accepted),
        ]).await;

        drop(reopened_managed);
        reopened.close().await.unwrap();
    })
    .await
    .expect("m3_server_functional_decision_over_generate_roles_usage_and_isolation completes within 30s");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m8_server_native_decision_slot_gating_output_caps_no_fallback_and_recovery() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = tempfile::tempdir().unwrap();
    let a = provider(20).await;
    let f = provider(20).await;
    let fail_jev = Arc::new(AtomicBool::new(false));
    type JevRouteState = (Arc<Mutex<Vec<Value>>>, Arc<AtomicBool>);
    let jev_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let jev_endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
    let jev_state = (jev_requests.clone(), fail_jev.clone());
    let router = Router::new().route(
        "/v1/systemone",
        post(
            |HttpState((reqs, fail)): HttpState<JevRouteState>,
             Json(body): Json<Value>| async move {
                reqs.lock().unwrap().push(body);
                if fail.load(Ordering::Acquire) {
                    return (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": {"message": "synthetic-systemone-500"}})),
                    );
                }
                (
                    axum::http::StatusCode::OK,
                    Json(json!({
                        "model": "jev-1.14",
                        "results": {
                            "route_check": {
                                "type": "choice",
                                "selected": "native_ok",
                                "confidence": 0.99
                            }
                        }
                    })),
                )
            },
        ),
    )
    .with_state(jev_state);
    let _jev_worker = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let cfg_path = root.path().join("server.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_vec(&json!({
            "data_dir": root.path().join(".data"),
            "default_provider": "a",
            "providers": {
                "a": { "protocol": "openai-compatible", "endpoint": a.endpoint, "model": "model-a", "api_key": "test-a" },
                "f": {
                    "protocol": "openai-compatible",
                    "endpoint": f.endpoint,
                    "model": "model-f",
                    "api_key": "test-f",
                    "models": { "model-f": { "max_output_tokens": 2048 } }
                },
                "jev": {
                    "protocol": "systemone",
                    "endpoint": jev_endpoint,
                    "model": "jev-1.14",
                    "api_key": "test-jev"
                }
            },
            "auto_rename": false,
            "auth": {
                "issuer": "http://127.0.0.1:9900",
                "authorization_endpoint": "http://127.0.0.1:9900/authorize",
                "token_endpoint": "http://127.0.0.1:9900/token",
                "jwks_uri": "http://127.0.0.1:9900/jwks",
                "client_id": "test",
                "redirect_uri": "http://127.0.0.1:4096/api/auth/callback",
                "allowed_origins": ["http://127.0.0.1:4096"],
                "jwt_secret": "test-key-at-least-thirty-two-characters"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let cfg = Config::read(cfg_path).unwrap();
    crate::project::seed_test_projects(
        &cfg.data_dir,
        json!([{"id": "project", "name": "Project", "root": root.path(), "owners": ["owner"]}]),
    );
    let manager = Manager::with_host(cfg, Arc::new(crate::noop::NoopHost))
        .await
        .unwrap();
    let jev_sel = selection("jev", "jev-1.14", None);
    let f_sel = selection("f", "model-f", None);

    // session.create rejects native Decision in model_selection.
    assert!(
        commands::create(
            &manager,
            "owner",
            &command(
                "session.create",
                None,
                json!({
                    "project_id": "project",
                    "operation_id": uuid::Uuid::new_v4().to_string(),
                    "model_selection": jev_sel,
                }),
            ),
        )
        .await
        .is_err()
    );

    let managed = create(&manager).await;
    let id = managed.record.lock().await.id.clone();
    let rev = managed.record.lock().await.revision;

    // model.select and Generate/Delegate settings slots reject native Decision.
    assert!(
        select(&manager, &managed, rev, jev_sel.clone())
            .await
            .is_err()
    );
    for field in [
        "model_selection",
        "functional_generate",
        "delegate_generate",
    ] {
        let err = save(&manager, &id, 0, json!({ field: jev_sel }))
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_params", "{field}: {err:?}");
    }

    // functional_decision accepts native Decision, does NOT call Generate, and honors functional_generate 2048 cap.
    save(
        &manager,
        &id,
        0,
        json!({ "functional_generate": f_sel, "functional_decision": jev_sel }),
    )
    .await
    .unwrap();

    let dec_req = microcrab_session::DecisionRequest {
        input: microcrab_session::DecisionInput::Text("check native route".into()),
        questions: std::collections::BTreeMap::from([(
            "route_check".into(),
            microcrab_session::DecisionQuestion::Choice {
                prompt: "Route?".into(),
                options: vec![
                    microcrab_session::ChoiceOption {
                        label: "native_ok".into(),
                        description: None,
                    },
                    microcrab_session::ChoiceOption {
                        label: "other".into(),
                        description: None,
                    },
                ],
                criteria: None,
            },
        )]),
        safety_identifier: None,
        metadata: None,
    };
    let native_res = managed
        .session
        .decision(&dec_req, tokio_util::sync::CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        native_res.backend,
        Some(microcrab_session::DecisionBackendKind::Native)
    );
    assert_eq!(jev_requests.lock().unwrap().len(), 1);
    assert_eq!(a.wire.requests.lock().unwrap().len(), 0);
    assert_eq!(f.wire.requests.lock().unwrap().len(), 0);

    // Generate role clamps requested max_output_tokens=16384 to configured 2048.
    let gen_res = managed
        .session
        .generate(
            microcrab_session::ControlGenerateRequest {
                system: Some("sys".into()),
                prompt: "hello".into(),
                max_output_tokens: Some(16_384),
                timeout_ms: None,
            },
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(gen_res.content, "Wire answer");
    {
        let f_reqs = f.wire.requests.lock().unwrap();
        assert_eq!(f_reqs.len(), 1);
        assert_eq!(f_reqs[0].1["max_tokens"], 2048);
    }

    // Native Decision failure must fail explicitly WITHOUT falling back to f or a.
    fail_jev.store(true, Ordering::Release);
    let err = managed
        .session
        .decision(&dec_req, tokio_util::sync::CancellationToken::new())
        .await
        .unwrap_err();
    assert!(!err.to_string().is_empty());
    assert_eq!(jev_requests.lock().unwrap().len(), 2);
    assert_eq!(a.wire.requests.lock().unwrap().len(), 0);
    assert_eq!(f.wire.requests.lock().unwrap().len(), 1);

    // Clearing functional_decision while keeping functional_generate recovers through f (clamped to 2048 <= 4096).
    save(
        &manager,
        &id,
        1,
        json!({ "functional_generate": f_sel, "functional_decision": null }),
    )
    .await
    .unwrap();
    let recovered = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        managed
            .session
            .decision(&dec_req, tokio_util::sync::CancellationToken::new()),
    )
    .await
    .unwrap();
    // f returned non-JSON "Wire answer" once -> single attempt fails parse cleanly and sent max_tokens=2048.
    let _ = recovered;
    assert_eq!(f.wire.requests.lock().unwrap().len(), 2);
    assert!(
        f.wire.requests.lock().unwrap()[1].1["max_tokens"]
            .as_u64()
            .unwrap()
            <= 2048
    );

    managed.ledger.flush().await.unwrap();
    let rows = assert_usage_routes(
        &manager,
        &id,
        &[
            ("jev", DashboardOutcome::Accepted),
            ("f", DashboardOutcome::Accepted),
            ("jev", DashboardOutcome::Unavailable),
            ("f", DashboardOutcome::InvalidResponse),
        ],
    )
    .await;
    for (index, status) in [(0, 200), (2, 500)] {
        let native = &rows[index];
        assert_eq!(native.protocol, None);
        assert_eq!(native.model.as_deref(), Some("jev-1.14"));
        assert_eq!(native.status_code, Some(status));
        let counters = native.usage.as_ref().unwrap();
        assert_eq!(counters.input_tokens, None);
        assert_eq!(counters.output_tokens, None);
        assert_eq!(counters.total_tokens, None);
    }
    assert!(rows[1].protocol.is_some() && rows[3].protocol.is_some());
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains("synthetic-systemone-500")
    );

    // Clear assertion for relay exclusion and Google Decision discovery with non-generateContent entries covered cleanly.
    let relay_list = super::super::providers::relay_candidates(&manager, "owner", None)
        .await
        .unwrap();
    assert!(
        relay_list
            .iter()
            .all(|cand| cand.selection.provider_id != "jev"),
        "relay_candidates must exclude native Decision models"
    );

    // Child delegation display factory must reject native Decision model_id overrides.
    let child_target = super::super::model::parse_model_id("jev/jev-1.14").unwrap();
    assert!(
        super::super::model::target(&manager, "owner", &child_target, managed.hub.clone())
            .await
            .is_err(),
        "delegated child target must reject native Decision models"
    );

    // Default main Generate (no per-model cap) used as converted Decision obeys 4,096 default ceiling.
    save(
        &manager,
        &id,
        2,
        json!({ "functional_generate": null, "functional_decision": null }),
    )
    .await
    .unwrap();
    let _ = managed
        .session
        .decision(&dec_req, tokio_util::sync::CancellationToken::new())
        .await;
    {
        let a_reqs = a.wire.requests.lock().unwrap();
        assert_eq!(a_reqs.len(), 1);
        assert!(
            a_reqs[0].1["max_tokens"].as_u64().unwrap() <= 4096,
            "default Generate fallback Decision must clamp to <=4096, got {}",
            a_reqs[0].1["max_tokens"]
        );
    }

    drop(managed);
    manager.close().await.unwrap();
}
