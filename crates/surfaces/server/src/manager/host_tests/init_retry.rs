//! Server-level retry authorization, durable deduplication and cold failure inspection.
use super::*;
use crate::storage::domain::{OperationRecord, RECORD_VERSION};
use microcrab_protocol::application::Command;
use microcrab_session::{
    Journal,
    runtime::{
        execution::ToolFailure,
        journal::{AgentInitRecord, AgentInitStatus},
    },
};
use serde_json::{Value, json};
#[path = "init_retry_fixture.rs"]
mod fixture;
#[path = "init_retry_phase_tests.rs"]
mod phase_tests;
fn command(method: &str, id: &str, params: Value) -> Command {
    serde_json::from_value(json!({"v":1,"type":"command","request_id":uuid::Uuid::new_v4().to_string(),"method":method,"session_id":id,"params":params})).unwrap()
}
#[tokio::test]
async fn cancelled_reference_load_requires_executor_again_before_first_attempt() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::configuration(root.path(), "execute", true);
    let path = root.path().join("project-a/AGENTS.md");
    std::fs::write(path, "# Local instructions\n").unwrap();
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let record = fixture::admit(&manager, "execute").await;
    let owner = Principal::for_test("owner");
    let open = command(commands::SESSION_OPEN, &record.id, json!({}));
    fixture::bind_id(&manager, &record.id).await;
    host.cancel_next_read.store(true, Ordering::SeqCst);
    let result = commands::execute(&manager, &owner, &open).await;
    assert!(!host.cancel_next_read.load(Ordering::SeqCst));
    let error = result.expect_err("reference loading must observe cancellation");
    assert_ne!(error.code, "agent_init_failed");
    let managed = fixture::live(&manager, &record.id).await;
    let record = managed.record.lock().await.clone();
    assert!(super::super::agent_init::deferred(&managed));
    assert!(managed.session.state().agent_init.is_empty());
    managed.client_tools.detach("executor").await.unwrap();
    let retry = command(
        commands::SESSION_RETRY_AGENT_INIT,
        &record.id,
        json!({"operation_id":uuid::Uuid::new_v4().to_string(),"expected_revision":record.revision}),
    );
    assert_eq!(
        commands::execute(&manager, &owner, &retry)
            .await
            .unwrap_err()
            .code,
        "agent_init_deferred"
    );
    assert_eq!(
        commands::execute(&manager, &owner, &open)
            .await
            .unwrap_err()
            .code,
        "executor_required"
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 0);
    fixture::bind(&manager, &managed).await;
    commands::execute(&manager, &owner, &open).await.unwrap();
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    assert_eq!(managed.session.state().agent_init[0].attempt, 1);
    manager.close().await.unwrap();
}

async fn save_unopened_fork(root: &std::path::Path, config: Config) -> (String, serde_json::Value) {
    use crate::manager::tests::fork::fork_model;
    let initial_host = fixture::host(root);
    let manager = Box::pin(Manager::initialize_test(
        config,
        initial_host.clone(),
        Some(fork_model()),
        true,
    ))
    .await
    .unwrap();
    let source_id = fixture::admit(&manager, "execute").await.id;
    let owner = Principal::for_test("owner");
    fixture::bind_id(&manager, &source_id).await;
    Box::pin(commands::execute(
        &manager,
        &owner,
        &command(commands::SESSION_OPEN, &source_id, json!({})),
    ))
    .await
    .unwrap();
    let source = fixture::live(&manager, &source_id).await;
    Box::pin(source.session.submit("Selected source input"))
        .await
        .unwrap();
    manager.refresh(&source).await.unwrap();
    let selected = serde_json::to_value(source.session.context_snapshot().unwrap()).unwrap();
    let revision = source.record.lock().await.revision;
    let fork = Box::pin(commands::execute(&manager, &owner, &command(commands::SESSION_FORK, &source_id,
        json!({"expected_revision": revision, "operation_id": uuid::Uuid::new_v4().to_string()}))))
        .await.unwrap();
    let id = fork["id"].as_str().unwrap();
    manager.close().await.unwrap();
    assert_eq!(initial_host.launches.load(Ordering::SeqCst), 1);
    (id.to_owned(), selected)
}

#[test]
fn cold_fork_waits_for_binding_then_starts_once_without_retry() {
    std::thread::Builder::new()
        .name("cold-fork-test".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(16 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap()
                .block_on(cold_fork_waits_for_binding_then_starts_once_without_retry_impl())
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn cold_fork_waits_for_binding_then_starts_once_without_retry_impl() {
    use crate::manager::tests::fork::{assert_first_input_travel, fork_model};
    let root = tempfile::tempdir().unwrap();
    let config = fixture::configuration(root.path(), "execute", true);
    let (id, selected) = Box::pin(save_unopened_fork(root.path(), config.clone())).await;
    let id = id.as_str();
    let owner = Principal::for_test("owner");
    let host = fixture::host(root.path());
    let reopened = Box::pin(Manager::initialize_test(
        config.clone(),
        host.clone(),
        Some(fork_model()),
        true,
    ))
    .await
    .unwrap();
    let snapshot = Box::pin(reopened.subscribe(&owner, id))
        .await
        .unwrap()
        .snapshot;
    assert_eq!(snapshot["session"]["agent_initialization_deferred"], true);
    assert_eq!(snapshot["session"]["agent_init_retry_required"], false);
    let open = command(commands::SESSION_OPEN, id, json!({}));
    let error = Box::pin(commands::execute(&reopened, &owner, &open))
        .await
        .unwrap_err();
    assert_eq!(error.code, "executor_required");
    let pending = Box::pin(reopened.inspect_detached_head(id))
        .await
        .unwrap()
        .unwrap()
        .checkpoint
        .recover;
    assert!(pending.state.unstarted_agent_fork());
    assert_eq!(serde_json::to_value(&pending.context).unwrap(), selected);
    assert_eq!(host.launches.load(Ordering::SeqCst), 0);
    reopened.suspend_project("a").await;
    fixture::bind_id(&reopened, id).await;
    Box::pin(commands::execute(&reopened, &owner, &open))
        .await
        .unwrap();
    let managed = fixture::live(&reopened, id).await;
    assert!(!managed.flags.suspended.load(Ordering::Acquire));
    let head = Box::pin(reopened.inspect_detached_head(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        head.checkpoint.navigation_boundary,
        Some(microcrab_session::NavigationBoundary::EpochInitial)
    );
    Box::pin(commands::execute(&reopened, &owner, &open))
        .await
        .unwrap();
    let state = managed.session.state();
    assert!(!state.agent_initialization_pending);
    assert_eq!(state.agent_init.len(), 1);
    assert_eq!(state.agent_init[0].attempt, 1);
    assert!(matches!(state.agent_init[0].status, AgentInitStatus::Ready));
    assert_eq!(
        serde_json::to_value(managed.session.context_snapshot().unwrap()).unwrap(),
        selected
    );
    Box::pin(assert_first_input_travel(&managed, selected)).await;
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    reopened.close().await.unwrap();
    drop(managed);
    drop(reopened);
    let settled = Box::pin(Manager::with_host(config, host.clone()))
        .await
        .unwrap();
    fixture::bind_id(&settled, id).await;
    Box::pin(commands::execute(&settled, &owner, &open))
        .await
        .unwrap();
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    settled.close().await.unwrap();
}

#[tokio::test]
async fn init_retry_requires_owner_and_never_replays_an_admitted_receipt() {
    let root = tempfile::tempdir().unwrap();
    let mut configuration = config(root.path());
    configuration.storage = crate::config::Storage::File;
    let manager = Manager::with_host(configuration, Arc::new(TestHost))
        .await
        .unwrap();
    let managed = create(&manager, "a").await;
    let record = managed.record.lock().await.clone();
    let owner = Principal::for_test("owner");
    let retry = command(
        commands::SESSION_RETRY_AGENT_INIT,
        &record.id,
        json!({"operation_id":uuid::Uuid::new_v4().to_string(),"expected_revision":record.revision}),
    );
    assert!(
        commands::execute(&manager, &Principal::for_test("other"), &retry)
            .await
            .is_err()
    );
    assert_eq!(
        commands::execute(&manager, &owner, &retry)
            .await
            .unwrap_err()
            .code,
        "agent_init_ready"
    );
    let operation_id = retry.params["operation_id"].as_str().unwrap();
    assert!(
        manager
            .directory
            .get_operation("owner", operation_id)
            .await
            .unwrap()
            .is_none()
    );
    let mut operation = manager
        .directory
        .create_operation(OperationRecord {
            version: RECORD_VERSION,
            id: operation_id.into(),
            session_id: record.id.clone(),
            owner: "owner".into(),
            method: commands::SESSION_RETRY_AGENT_INIT.into(),
            payload_hash: commands::hash(&retry).unwrap(),
            status: "accepted".into(),
            result: None,
            revision: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await
        .unwrap();
    assert_eq!(
        commands::execute(&manager, &owner, &retry)
            .await
            .unwrap_err()
            .code,
        "operation_interrupted"
    );
    let error = super::super::agent_init::failure_records(&[AgentInitRecord {
        version: 1,
        component: "a".repeat(64),
        generation: 1,
        attempt: 1,
        cache_points: vec![],
        excluded_tools: vec![],
        status: AgentInitStatus::Failed {
            failure: ToolFailure::failed(
                "workspace_denied",
                "Initialization could not create the required file",
            ),
        },
    }])
    .unwrap();
    operation.status = "failed".into();
    operation.result = Some(json!({"error":error}));
    operation.revision = 1;
    manager
        .directory
        .replace_operation("owner", 0, operation)
        .await
        .unwrap();
    let repeated = commands::execute(&manager, &owner, &retry)
        .await
        .unwrap_err();
    assert_eq!(repeated.code, "agent_init_failed");
    assert_eq!(
        repeated.details.unwrap()["agent_init"][0]["status"]["failure"]["code"],
        "workspace_denied"
    );
    assert!(managed.session.state().agent_init.is_empty());
    manager.close().await.unwrap();
}
#[tokio::test]
async fn cold_init_failure_is_inspectable_and_ordinary_open_does_not_reset_evidence() {
    cold_failure(false).await;
}
#[tokio::test]
async fn pending_empty_init_is_inspectable_and_explicit_retry_remains_reachable() {
    cold_failure(true).await;
}
async fn cold_failure(pending_empty: bool) {
    let root = tempfile::tempdir().unwrap();
    let configuration = fixture::configuration(root.path(), "execute", false);
    let manager = Manager::with_host(configuration.clone(), fixture::host(root.path()))
        .await
        .unwrap();
    let pending = fixture::admit(&manager, "execute").await;
    fixture::bind_id(&manager, &pending.id).await;
    let managed = Box::pin(manager.activate_with_agent(
        pending,
        true,
        None,
        true,
        None,
        super::super::agent_init::Activation::Open,
    ))
    .await
    .unwrap();
    let record = managed.record.lock().await.clone();
    let mut checkpoint = managed.session.checkpoint().await.unwrap();
    manager.close().await.unwrap();
    // Publish test evidence as a new Journal checkpoint, without rewriting an
    // old node. The actual WASM component must preserve a failed/unknown fence.
    checkpoint.state.agent_initialization_pending = true;
    checkpoint.state.agent_init = if pending_empty {
        vec![]
    } else {
        vec![AgentInitRecord {
            version: 1,
            component: managed.component.clone().unwrap(),
            generation: 1,
            attempt: 1,
            cache_points: vec![],
            excluded_tools: vec![],
            status: AgentInitStatus::Failed {
                failure: ToolFailure::failed(
                    "init_denied",
                    "Required initialization operation was denied",
                ),
            },
        }]
    };
    drop(managed);
    drop(manager);
    let (storage, journal, _) =
        storage_fixture::reopen_journal(&configuration, &record.owner, &record.id).await;
    Journal::commit(&journal, checkpoint).await.unwrap();
    storage_fixture::close_journal(storage, journal).await;
    let reopened = Manager::with_host(configuration, fixture::host(root.path()))
        .await
        .unwrap();
    let owner = Principal::for_test("owner");
    let snapshot = reopened
        .subscribe(&owner, &record.id)
        .await
        .unwrap()
        .snapshot;
    assert_eq!(snapshot["session"]["agent_init_retry_required"], true);
    assert_eq!(snapshot["state"]["agent_initialization_pending"], true);
    assert_eq!(
        snapshot["state"]["agent_init"].as_array().unwrap().len(),
        if pending_empty { 0 } else { 1 }
    );
    let error = commands::execute(
        &reopened,
        &owner,
        &command(commands::SESSION_OPEN, &record.id, json!({})),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "agent_init_failed");
    if pending_empty {
        let details = error.details.unwrap();
        assert_eq!(details["agent_initialization_pending"], true);
        assert_eq!(details["reason"], "init_outcome_unknown");
    } else {
        assert_eq!(error.details.unwrap()["agent_init"][0]["attempt"], 1);
    }
    let state = commands::execute(
        &reopened,
        &owner,
        &command(commands::STATE_GET, &record.id, json!({})),
    )
    .await
    .unwrap();
    assert_eq!(state["agent_initialization_pending"], true);
    let inspection = commands::execute(
        &reopened,
        &owner,
        &command(commands::STATE_INSPECTION, &record.id, json!({})),
    )
    .await
    .unwrap();
    assert_eq!(inspection["values"]["agent_initialization_pending"], true);
    assert!(inspection["witness"]["checkpoint_id"].is_string());
    assert!(!reopened.registry.lock().unwrap().contains_key(&record.id));
    for (params, code) in [
        (json!({"set":{"must_not_commit":true}}), "closed"),
        (
            json!({"operation_id":uuid::Uuid::new_v4().to_string(),"expected":inspection["witness"],"change":{"set":{"must_not_commit":true}}}),
            "invalid_params",
        ),
    ] {
        let error = commands::execute(
            &reopened,
            &owner,
            &command("session.variables.patch", &record.id, params),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, code);
    }
    if pending_empty {
        assert!(state["agent_init"].as_array().unwrap().is_empty());
        let operation_id = uuid::Uuid::new_v4().to_string();
        let revision = reopened.record("owner", &record.id).await.unwrap().revision;
        let retry = command(
            commands::SESSION_RETRY_AGENT_INIT,
            &record.id,
            json!({"operation_id":operation_id,"expected_revision":revision}),
        );
        let denied = commands::execute(&reopened, &owner, &retry)
            .await
            .unwrap_err();
        assert_eq!(denied.code, "executor_required");
        assert!(
            reopened
                .directory
                .get_operation("owner", &operation_id)
                .await
                .unwrap()
                .is_none()
        );
        fixture::bind_id(&reopened, &record.id).await;
        commands::execute(&reopened, &owner, &retry).await.unwrap();
        let active = fixture::live(&reopened, &record.id).await;
        assert!(active.session.agent_initialization_complete());
        active.client_tools.detach("executor").await.unwrap();
        commands::execute(&reopened, &owner, &retry).await.unwrap();
        assert_eq!(active.session.state().agent_init[0].attempt, 1);
        assert!(
            reopened
                .directory
                .get_operation("owner", &operation_id)
                .await
                .unwrap()
                .is_some()
        );
    } else {
        assert_eq!(state["agent_init"][0]["attempt"], 1);
        assert_eq!(
            state["agent_init"][0]["status"]["failure"]["code"],
            "init_denied"
        );
    }
    reopened.close().await.unwrap();
}
