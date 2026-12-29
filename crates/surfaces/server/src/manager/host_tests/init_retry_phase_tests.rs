//! Real imported process tests across Server create/bind/open phases.
use super::*;
use crate::manager::{agent_init::ExecutionRoute, assembly};

struct EchoModel(std::sync::atomic::AtomicBool);

#[tokio::test]
async fn disconnected_controller_retires_only_matching_resolve_cleanup_on_shutdown() {
    use assembly::resolution::{PendingCleanup, settle_cleanup};
    use microcrab_session::runtime::execution::process::ProcessRegistry;
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let manager = Manager::new(config.clone()).await.unwrap();
    let owner = Principal::for_test("owner");
    manager.binding_scope("owner", "a").await.unwrap();
    let (generation, responder) =
        attach_fixture(&manager, &owner, "socket", descriptor("host")).await;
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let host = manager.project_host("owner", "a").await.unwrap();
    let processes = ProcessRegistry::new(id.clone(), Some(host.clone()), Default::default());
    let operation = record.pending_resolution.as_deref().unwrap();
    PendingCleanup::retain(&manager, &record, host, processes, operation, generation)
        .await
        .unwrap();
    manager.routes.lock().await.get_mut("a").unwrap().ready = false;
    assert_eq!(
        settle_cleanup(&manager, "owner", id)
            .await
            .unwrap_err()
            .code,
        "cleanup_pending"
    );
    let kind = "session_resolve_cleanup";
    let original = manager
        .configuration
        .get("owner", kind, id)
        .await
        .unwrap()
        .unwrap();
    let mut other = original.value.clone().unwrap();
    other["operation_id"] = json!(uuid::Uuid::new_v4().to_string());
    let changed = manager
        .configuration
        .compare_exchange("owner", kind, id, original.revision, Some(other))
        .await
        .unwrap();
    manager.detach_socket("socket", None).await;
    assert!(!manager.routes.lock().await["a"].remote.is_connected());
    assert_eq!(
        settle_cleanup(&manager, "owner", id)
            .await
            .unwrap_err()
            .code,
        "cleanup_pending"
    );
    manager
        .configuration
        .compare_exchange("owner", kind, id, changed.revision, original.value)
        .await
        .unwrap();
    manager.close().await.unwrap();
    assert!(manager.resolution_cleanup.lock().unwrap().is_empty());
    responder.abort();
    let _ = responder.await;
    drop(manager);
    let reopened = Manager::new(config).await.unwrap();
    assert!(
        reopened
            .configuration
            .get("owner", kind, id)
            .await
            .unwrap()
            .unwrap()
            .value
            .is_none()
    );
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn cold_restore_release_must_settle_before_archive() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let owner = Principal::for_test("owner");
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let id = fixture::admit(&manager, "restricted").await.id;
    let open = command(commands::SESSION_OPEN, &id, json!({}));
    fixture::bind_id(&manager, &id).await;
    Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap();
    manager.close().await.unwrap();
    drop(manager);

    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    fixture::bind_id(&manager, &id).await;
    host.reject_release.store(true, Ordering::Release);
    Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap_err();
    let saved = manager.record("owner", &id).await.unwrap();
    assert!(saved.pending_resolution.is_none());
    let archive =
        || crate::manager::deletion::archive_session(&manager, "owner", &id, Some(saved.revision));
    assert_eq!(
        Box::pin(archive()).await.unwrap_err().code,
        "cleanup_pending"
    );
    assert!(!manager.record("owner", &id).await.unwrap().archived);
    host.reject_release.store(false, Ordering::Release);
    Box::pin(archive()).await.unwrap();
    assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    manager.close().await.unwrap();
}

#[tokio::test]
async fn lost_guest_keeps_process_until_release_ack() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    fixture::bind_id(&manager, id).await;
    let open = command(commands::SESSION_OPEN, id, json!({}));
    let retry = |revision: u64| {
        command(
            commands::SESSION_RETRY_AGENT_INIT,
            id,
            json!({
                "operation_id":uuid::Uuid::new_v4().to_string(), "expected_revision":revision
            }),
        )
    };
    host.reject_release.store(true, Ordering::Release);
    let refused = Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap_err();
    assert_eq!(refused.details.unwrap()["guest_rebuild_session_id"], *id);
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    let original = host.releases.lock().unwrap()[0];
    let failed = retry(record.revision);
    let error = Box::pin(commands::execute(&manager, &owner, &failed))
        .await
        .unwrap_err();
    let current = manager.record("owner", id).await.unwrap();
    assert_eq!(
        Box::pin(crate::manager::deletion::archive_session(
            &manager,
            "owner",
            id,
            Some(current.revision)
        ))
        .await
        .unwrap_err()
        .code,
        "cleanup_pending"
    );
    assert!(!manager.record("owner", id).await.unwrap().archived);
    let launches = host.launches.load(Ordering::SeqCst);
    host.reject_release.store(false, Ordering::Release);
    assert_eq!(launches, 1, "a pending release must fence the next Resolve");
    assert_eq!(error.code, "cleanup_pending");
    assert!(
        host.releases
            .lock()
            .unwrap()
            .iter()
            .all(|handle| *handle == original)
    );
    let before = host.releases.lock().unwrap().len();
    let snapshot = manager.subscribe(&owner, id).await.unwrap().snapshot;
    assert_eq!(snapshot["session"]["accepts_user_input"], false);
    assert!(
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .is_err()
    );
    assert!(
        Box::pin(commands::execute(&manager, &owner, &failed))
            .await
            .is_err()
    );
    assert_eq!(host.releases.lock().unwrap().len(), before);
    let current = snapshot["session"]["revision"].as_u64().unwrap();
    Box::pin(commands::execute(&manager, &owner, &retry(current)))
        .await
        .unwrap();
    assert_eq!(host.releases.lock().unwrap()[before], original);
    assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    assert!(
        manager
            .configuration
            .get("owner", "session_resolve_cleanup", id)
            .await
            .unwrap()
            .unwrap()
            .value
            .is_none()
    );
    assert_eq!(
        manager
            .configuration
            .get("owner", "session_initial_resolve", id)
            .await
            .unwrap()
            .unwrap()
            .value
            .unwrap()["cleanup_pending"],
        true
    );
    assert!(!host.has_running_processes() && !host.has_unresolved_cleanup());
    manager.close().await.unwrap();
}

#[tokio::test]
async fn lost_guest_after_restart_cannot_assume_process_release() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    fixture::bind_id(&manager, id).await;
    host.reject_release.store(true, Ordering::Release);
    let open = command(commands::SESSION_OPEN, id, json!({}));
    Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap_err();
    let marker = manager
        .configuration
        .get("owner", "session_resolve_cleanup", id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        marker.value.as_ref().unwrap()["operation_id"],
        json!(record.pending_resolution)
    );
    assert!(manager.close().await.is_err());
    drop(manager);
    drop(host);

    let replacement = fixture::host(root.path());
    let manager = Manager::with_host(config, replacement.clone())
        .await
        .unwrap();
    let snapshot = manager.subscribe(&owner, id).await.unwrap().snapshot;
    assert_eq!(snapshot["session"]["accepts_user_input"], false);
    assert_eq!(snapshot["session"]["agent_init_retry_required"], true);
    fixture::bind_id(&manager, id).await;
    let retry = command(
        commands::SESSION_RETRY_AGENT_INIT,
        id,
        json!({
            "operation_id":uuid::Uuid::new_v4().to_string(), "expected_revision":record.revision
        }),
    );
    let error = Box::pin(commands::execute(&manager, &owner, &retry))
        .await
        .unwrap_err();
    assert_eq!(error.code, "cleanup_pending");
    assert_eq!(
        Box::pin(crate::manager::deletion::archive_session(
            &manager, "owner", id, None
        ))
        .await
        .unwrap_err()
        .code,
        "cleanup_pending"
    );
    Box::pin(assert_delete_quarantined(&manager, id)).await;
    assert_eq!(
        manager
            .configuration
            .get("owner", "session_resolve_cleanup", id)
            .await
            .unwrap()
            .unwrap()
            .value,
        marker.value
    );
    assert_eq!(replacement.launches.load(Ordering::SeqCst), 0);
    assert!(replacement.releases.lock().unwrap().is_empty());
    manager.close().await.unwrap();
}

async fn assert_delete_quarantined(manager: &Manager, id: &str) {
    use crate::manager::deletion;
    let ack = deletion::delete_session(manager, "owner", id, None)
        .await
        .unwrap();
    assert_eq!(ack["deleted"], true);
    assert_eq!(ack["state"], "cleanup_pending");
    assert!(manager.directory.get("owner", id).await.unwrap().is_none());
    let stone = deletion::cleanup_outcome(manager, id).await.unwrap();
    assert_eq!(stone.state, "cleanup_pending");
    assert_eq!(stone.failure.unwrap()["code"], "cleanup_pending");
}

#[tokio::test]
async fn lost_guest_delete_reconciles_without_restarting_guest() {
    use crate::manager::deletion;
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    fixture::bind_id(&manager, id).await;
    let owner = Principal::for_test("owner");
    host.reject_release.store(true, Ordering::Release);
    let open = command(commands::SESSION_OPEN, id, json!({}));
    Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap_err();
    let original = host.releases.lock().unwrap()[0];
    Box::pin(assert_delete_quarantined(&manager, id)).await;
    let before = host.releases.lock().unwrap().len();
    host.reject_release.store(false, Ordering::Release);
    assert!(
        Box::pin(deletion::delete_session(&manager, "other", id, None))
            .await
            .is_err()
    );
    assert_eq!(host.releases.lock().unwrap().len(), before);
    Box::pin(deletion::delete_session(&manager, "owner", id, None))
        .await
        .unwrap();
    assert!(deletion::cleanup_settled(&manager, id).await);
    assert_eq!(host.releases.lock().unwrap()[before], original);
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    assert!(!host.has_running_processes() && !host.has_unresolved_cleanup());
    manager.close().await.unwrap();
}

#[tokio::test]
async fn failed_rebuild_publishes_revision_to_attached_owner() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let path = config.agent.as_ref().unwrap().path.clone();
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    fixture::bind_id(&manager, id).await;
    let route = ExecutionRoute::capture(&manager, &record).await.unwrap();
    drop(
        Box::pin(assembly::PreparedAgent::open_pending(
            &manager,
            record.clone(),
            None,
            &route,
        ))
        .await
        .unwrap(),
    );
    let mut sub = manager.subscribe(&owner, id).await.unwrap();
    let retry = |revision: u64| {
        command(
            commands::SESSION_RETRY_AGENT_INIT,
            id,
            json!({
                "operation_id":uuid::Uuid::new_v4().to_string(), "expected_revision":revision
            }),
        )
    };
    let unavailable = root.path().join("temporarily-unregistered.wasm");
    std::fs::rename(&path, &unavailable).unwrap();
    let first = retry(record.revision);
    let error = Box::pin(commands::execute(&manager, &owner, &first))
        .await
        .unwrap_err();
    assert!(
        error.message.contains("pinned agent component unavailable"),
        "{error:?}"
    );
    let mut next = None;
    while let Ok(event) = sub.receiver.try_recv() {
        if let crate::manager::SessionRuntimeEvent::SessionMeta(meta) = event.event
            && meta["session"]["agent_init_retry_required"] == true
        {
            next = meta["session"]["revision"].as_u64();
        }
    }
    assert_eq!(next, Some(record.revision + 1));
    std::fs::rename(&unavailable, &path).unwrap();
    assert!(
        Box::pin(commands::execute(&manager, &owner, &first))
            .await
            .is_err()
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    Box::pin(commands::execute(&manager, &owner, &retry(next.unwrap())))
        .await
        .unwrap();
    assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    manager.close().await.unwrap();
}

#[tokio::test]
async fn lost_guest_after_initial_journal_commit() {
    Box::pin(unpublished_head(crate::config::Storage::File, false)).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn lost_guest_after_initial_sqlite_commit() {
    Box::pin(unpublished_head(crate::config::Storage::Sqlite, false)).await;
}

#[tokio::test]
async fn lost_guest_with_started_head_preserves_history_without_resolving() {
    Box::pin(unpublished_head(crate::config::Storage::File, true)).await;
}

async fn unpublished_head(storage: crate::config::Storage, started: bool) {
    let root = tempfile::tempdir().unwrap();
    let mut config = fixture::configured_guest(root.path(), "restricted", true, true);
    config.storage = storage;
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    fixture::bind_id(&manager, id).await;
    let stale = ExecutionRoute::capture(&manager, &record).await.unwrap();
    manager
        .client_tools(id)
        .await
        .unwrap()
        .detach("executor")
        .await
        .unwrap();
    fixture::bind_id(&manager, id).await;
    assert!(!stale.current());
    assert!(
        Box::pin(assembly::PreparedAgent::open_pending(
            &manager,
            record.clone(),
            None,
            &stale
        ))
        .await
        .is_err()
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 0);
    let route = ExecutionRoute::capture(&manager, &record).await.unwrap();
    let (next, guest, restore) = Box::pin(assembly::PreparedAgent::open_pending(
        &manager,
        record.clone(),
        None,
        &route,
    ))
    .await
    .unwrap();
    assert!(!restore);
    let managed = Box::pin(assembly::create_from(
        &manager,
        next,
        false,
        None,
        Some(guest),
    ))
    .await
    .unwrap();
    Journal::commit(
        &managed.journal,
        managed.session.checkpoint().await.unwrap(),
    )
    .await
    .unwrap();
    if started {
        Box::pin(managed.session.start()).await.unwrap();
    }
    manager.close_managed(&managed).await.unwrap();
    drop(managed);
    manager.close().await.unwrap();
    drop(manager);
    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let head = manager.inspect_detached_head(id).await.unwrap().unwrap();
    assert_eq!(
        head.checkpoint.recover.state.agent_initialization_pending,
        !started
    );
    let snapshot = manager.subscribe(&owner, id).await.unwrap().snapshot;
    assert_eq!(snapshot["session"]["agent_init_retry_required"], true);
    assert_eq!(snapshot["session"]["accepts_user_input"], false);
    assert_eq!(snapshot["state"]["agent_initialization_pending"], !started);
    assert_eq!(
        host.launches.load(Ordering::SeqCst),
        if started { 2 } else { 1 }
    );
    fixture::bind_id(&manager, id).await;
    let request = || {
        command(
            commands::SESSION_RETRY_AGENT_INIT,
            id,
            json!({"operation_id":uuid::Uuid::new_v4().to_string(),"expected_revision":record.revision}),
        )
    };
    let a = request();
    let b = request();
    let (first, second) = tokio::join!(
        Box::pin(commands::execute(&manager, &owner, &a)),
        Box::pin(commands::execute(&manager, &owner, &b))
    );
    if started {
        assert!(first.is_err() && second.is_err());
        assert_eq!(host.launches.load(Ordering::SeqCst), 2);
        assert_eq!(
            manager.inspect_detached_cursor(id).await.unwrap(),
            Some(head.cursor)
        );
        assert!(!snapshot["executions"].as_array().unwrap().is_empty());
    } else {
        let (success, failure, retry) = if first.is_ok() {
            (first, second, a)
        } else {
            (second, first, b)
        };
        assert!(
            success.is_ok(),
            "{:?}, {:?}",
            success.as_ref().err(),
            failure.as_ref().err()
        );
        assert!(failure.is_err());
        Box::pin(commands::execute(&manager, &owner, &retry))
            .await
            .unwrap();
        assert_eq!(
            host.launches.load(Ordering::SeqCst),
            3,
            "two resolutions and exactly one initialization"
        );
        assert!(
            fixture::live(&manager, id)
                .await
                .session
                .agent_initialization_complete()
        );
    }
    manager.close().await.unwrap();
}

#[tokio::test]
async fn lost_guest_rebuild_after_resolved_before_publication() {
    Box::pin(lost_guest(crate::config::Storage::File, "resolved")).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn lost_guest_rebuild_after_interrupted_intent() {
    Box::pin(lost_guest(crate::config::Storage::Sqlite, "intent")).await;
}

async fn lost_guest(storage: crate::config::Storage, status: &str) {
    let root = tempfile::tempdir().unwrap();
    let mut config = fixture::resolve_fixture(root.path());
    config.storage = storage;
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    let original = record.pending_resolution.as_ref().unwrap();
    let digest = manager
        .pins
        .component(id)
        .await
        .unwrap()
        .unwrap()
        .component_digest;
    let evidence = json!({"operation_id":original,"session_id":id,"agent":record.agent,"mode":record.mode,
        "execution_id":1,"subject":{"kind":"agent_lifecycle","event":"resolve","component":digest},
        "call_id":format!("resolve:{original}"),"status":status});
    manager
        .configuration
        .compare_exchange(
            "owner",
            "session_initial_resolve",
            id,
            0,
            Some(evidence.clone()),
        )
        .await
        .unwrap();
    manager.close().await.unwrap();
    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    assert!(manager.inspect_detached_head(id).await.unwrap().is_none());
    let snapshot = manager.subscribe(&owner, id).await.unwrap().snapshot;
    assert_eq!(snapshot["session"]["agent_init_retry_required"], true);
    assert_eq!(snapshot["session"]["agent_initialization_deferred"], false);
    assert_eq!(snapshot["session"]["accepts_user_input"], false);
    assert!(
        snapshot["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == *original)
    );
    let op = uuid::Uuid::new_v4().to_string();
    let retry = command(
        commands::SESSION_RETRY_AGENT_INIT,
        id,
        json!({"operation_id":op,"expected_revision":record.revision}),
    );
    assert_eq!(
        Box::pin(commands::execute(&manager, &owner, &retry))
            .await
            .unwrap_err()
            .code,
        "executor_required"
    );
    assert!(
        manager
            .directory
            .get_operation("owner", &op)
            .await
            .unwrap()
            .is_none()
    );
    fixture::bind_id(&manager, id).await;
    assert!(
        Box::pin(commands::execute(
            &manager,
            &Principal::for_test("other"),
            &retry
        ))
        .await
        .is_err()
    );
    let stale = command(
        commands::SESSION_RETRY_AGENT_INIT,
        id,
        json!({"operation_id":op,"expected_revision":record.revision + 1}),
    );
    assert_eq!(
        Box::pin(commands::execute(&manager, &owner, &stale))
            .await
            .unwrap_err()
            .code,
        "revision_conflict"
    );
    for request in [
        command(commands::SESSION_OPEN, id, json!({})),
        command(
            commands::TURN_SUBMIT,
            id,
            json!({"operation_id":uuid::Uuid::new_v4().to_string(),"input":microcrab_session::SessionInput::text("blocked")}),
        ),
    ] {
        let error = Box::pin(commands::execute(&manager, &owner, &request))
            .await
            .unwrap_err();
        assert_eq!(error.code, "agent_init_failed");
        assert_eq!(error.details.unwrap()["reason"], "guest_rebuild_required");
    }
    assert_eq!(host.launches.load(Ordering::SeqCst), 0);
    let rival_id = uuid::Uuid::new_v4().to_string();
    let rival = command(
        commands::SESSION_RETRY_AGENT_INIT,
        id,
        json!({
            "operation_id":rival_id, "expected_revision":record.revision,
        }),
    );
    let (left, right) = tokio::join!(
        Box::pin(commands::execute(&manager, &owner, &retry)),
        Box::pin(commands::execute(&manager, &owner, &rival)),
    );
    let (op, winner, loser, error) = match (left, right) {
        (Ok(_), Err(error)) => (op, retry, rival_id, error),
        (Err(error), Ok(_)) => (rival_id, rival, op, error),
        _ => panic!("exactly one rebuild must publish"),
    };
    assert_eq!(error.code, "revision_conflict");
    assert!(
        manager
            .directory
            .get_operation("owner", &loser)
            .await
            .unwrap()
            .is_none(),
        "losing concurrent rebuild must not persist an accepted retry operation receipt"
    );
    assert!(
        !manager
            .directory
            .list_operations("owner", id)
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.id == loser),
        "list_operations must remain clean of losing concurrent rebuild"
    );
    assert!(
        manager
            .configuration
            .get("owner", "session_initial_resolve", &format!("{id}:{loser}"))
            .await
            .unwrap()
            .is_none()
    );
    let ready = Box::pin(commands::execute(&manager, &owner, &winner))
        .await
        .unwrap();
    assert_eq!(ready["session"]["agent_init_retry_required"], false);
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    assert_eq!(
        manager
            .directory
            .get_operation("owner", &op)
            .await
            .unwrap()
            .unwrap()
            .status,
        "completed"
    );
    assert_eq!(
        manager
            .configuration
            .get("owner", "session_initial_resolve", id)
            .await
            .unwrap()
            .unwrap()
            .value,
        Some(evidence)
    );
    let attempt = manager
        .configuration
        .get("owner", "session_initial_resolve", &format!("{id}:{op}"))
        .await
        .unwrap()
        .unwrap()
        .value
        .unwrap();
    assert_eq!(attempt["operation_id"], op);
    assert_eq!(attempt["status"], "resolved");
    assert!(
        fixture::live(&manager, id)
            .await
            .session
            .agent_initialization_complete()
    );
    assert!(!host.has_running_processes() && !host.has_unresolved_cleanup());
    manager.close().await.unwrap();
}

#[tokio::test]
async fn interrupted_cold_resolve_requires_explicit_rebuild() {
    for status in ["intent", "resolved"] {
        Box::pin(assert_cold_rebuild(status)).await;
    }
}

async fn assert_cold_rebuild(status: &str) {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    let open = command(commands::SESSION_OPEN, id, json!({}));
    fixture::bind_id(&manager, id).await;
    Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap();
    let initial = fixture::live(&manager, id)
        .await
        .session
        .state()
        .agent_init
        .clone();
    let mut evidence = manager
        .configuration
        .get("owner", "session_initial_resolve", id)
        .await
        .unwrap()
        .unwrap()
        .value
        .unwrap();
    let previous = uuid::Uuid::new_v4().to_string();
    evidence["operation_id"] = json!(previous);
    evidence["call_id"] = json!(format!("resolve:{previous}"));
    evidence["status"] = json!(status);
    let key = format!("{id}:{previous}");
    manager
        .configuration
        .compare_exchange(
            "owner",
            "session_restore_resolve",
            &key,
            0,
            Some(evidence.clone()),
        )
        .await
        .unwrap();
    manager
        .configuration
        .compare_exchange(
            "owner",
            "session_restore_pending",
            id,
            0,
            Some(json!(previous)),
        )
        .await
        .unwrap();
    manager.close().await.unwrap();
    drop(manager);

    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let snapshot = manager.subscribe(&owner, id).await.unwrap().snapshot;
    assert_eq!(snapshot["session"]["accepts_user_input"], false);
    assert_eq!(snapshot["session"]["agent_init_retry_required"], true);
    fixture::bind_id(&manager, id).await;
    assert_eq!(
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap_err()
            .code,
        "agent_init_failed"
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    let retry = command(
        commands::SESSION_RETRY_AGENT_INIT,
        id,
        json!({
            "operation_id":uuid::Uuid::new_v4().to_string(), "expected_revision":snapshot["session"]["revision"]
        }),
    );
    for _ in 0..2 {
        Box::pin(commands::execute(&manager, &owner, &retry))
            .await
            .unwrap();
    }
    assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    assert_eq!(
        json!(fixture::live(&manager, id).await.session.state().agent_init),
        json!(initial)
    );
    assert_eq!(
        manager
            .configuration
            .get("owner", "session_restore_resolve", &key)
            .await
            .unwrap()
            .unwrap()
            .value,
        Some(evidence)
    );
    assert!(
        manager
            .configuration
            .get("owner", "session_restore_pending", id)
            .await
            .unwrap()
            .unwrap()
            .value
            .is_none()
    );
    manager.close().await.unwrap();
}

#[tokio::test]
async fn cold_resolve_losing_its_executor_does_not_publish_or_replay() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let id = fixture::admit(&manager, "restricted").await.id;
    let owner = Principal::for_test("owner");
    let open = command(commands::SESSION_OPEN, &id, json!({}));
    fixture::bind_id(&manager, &id).await;
    Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap();
    manager.close().await.unwrap();

    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let mut observer = manager.subscribe(&owner, &id).await.unwrap();
    fixture::bind_id(&manager, &id).await;
    let tools = manager.client_tools(&id).await.unwrap();
    let lease = tools.executor_changes();
    assert!(lease.borrow().is_some());
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    *host.detach_on_launch.lock().unwrap() = Some(tools);
    let result = Box::pin(commands::execute(&manager, &owner, &open)).await;
    let published = crate::manager::settings::active(&manager, &id)
        .await
        .is_some();
    if result.is_ok() || published {
        manager.close().await.unwrap();
    }
    assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    assert!(lease.has_changed().unwrap() && lease.borrow().is_none());
    assert!(
        !published,
        "Resolution published after the executor was lost"
    );
    assert!(
        result.is_err(),
        "Open reported success without a live Session"
    );
    let lost = result.unwrap_err();
    assert_eq!(lost.code, "operation_failed");
    assert!(lost.message.contains("execution route changed"), "{lost:?}");
    assert_eq!(lost.details.unwrap()["guest_rebuild_session_id"], id);
    assert!(
        crate::manager::settings::active(&manager, &id)
            .await
            .is_none()
    );
    assert!(!host.has_running_processes() && !host.has_unresolved_cleanup());
    assert!(
        std::iter::from_fn(|| observer.receiver.try_recv().ok()).any(|event| matches!(
            event.event, crate::manager::SessionRuntimeEvent::SessionMeta(meta)
                if meta["session"]["agent_init_retry_required"] == true
        ))
    );
    fixture::bind_id(&manager, &id).await;
    let refused = Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap_err();
    assert_eq!(refused.code, "agent_init_failed");
    assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    manager.close().await.unwrap();
}

#[test]
fn established_guest_resolves_once_on_bound_cold_open() {
    std::thread::Builder::new()
        .name("established-guest-cold-open-test".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(16 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap()
                .block_on(established_guest_resolves_once_on_bound_cold_open_impl())
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn established_guest_resolves_once_on_bound_cold_open_impl() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    let open = command(commands::SESSION_OPEN, id, json!({}));
    fixture::bind_id(&manager, id).await;
    Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap();
    let initial = manager
        .configuration
        .get("owner", "session_initial_resolve", id)
        .await
        .unwrap()
        .unwrap();
    let init = fixture::live(&manager, id)
        .await
        .session
        .state()
        .agent_init
        .clone();
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    manager.close().await.unwrap();
    drop(manager);

    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    drop(manager.subscribe(&owner, id).await.unwrap());
    assert_eq!(
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap_err()
            .code,
        "executor_required"
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    fixture::bind_id(&manager, id).await;
    // Lose the captured binding after admission, before entering Guest Resolve.
    let saved = manager.record("owner", id).await.unwrap();
    let route = ExecutionRoute::capture(&manager, &saved).await.unwrap();
    manager
        .client_tools(id)
        .await
        .unwrap()
        .detach("executor")
        .await
        .unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let result = Box::pin(assembly::create_admitted(
        &manager,
        saved.clone(),
        true,
        None,
        None,
        Some((&operation, &route)),
    ))
    .await;
    assert!(result.is_err());
    assert!(
        assembly::resolution::undispatched_restore(&manager, "owner", id, &operation)
            .await
            .unwrap()
    );
    assert!(
        !assembly::resolution::interrupted(&manager, &saved)
            .await
            .unwrap()
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    fixture::bind_id(&manager, id).await;
    for _ in 0..2 {
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap();
        assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    }
    let restored = fixture::live(&manager, id).await;
    assert_eq!(json!(restored.session.state().agent_init), json!(init));
    assert_eq!(
        manager
            .configuration
            .get("owner", "session_initial_resolve", id)
            .await
            .unwrap()
            .unwrap()
            .value,
        initial.value
    );
    assert!(!host.has_running_processes() && !host.has_unresolved_cleanup());
    manager.close().await.unwrap();
}

#[test]
fn fork_with_host_resolve_waits_for_its_own_executor() {
    std::thread::Builder::new()
        .name("fork-host-resolve-test".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(16 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap()
                .block_on(fork_with_host_resolve_waits_for_its_own_executor_impl())
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn fork_with_host_resolve_waits_for_its_own_executor_impl() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let owner = Principal::for_test("owner");
    let source = fixture::admit(&manager, "restricted").await.id;
    fixture::bind_id(&manager, &source).await;
    Box::pin(commands::execute(
        &manager,
        &owner,
        &command(commands::SESSION_OPEN, &source, json!({})),
    ))
    .await
    .unwrap();
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    let revision = manager.record("owner", &source).await.unwrap().revision;
    let fork = command(
        commands::SESSION_FORK,
        &source,
        json!({
            "expected_revision":revision, "operation_id":uuid::Uuid::new_v4().to_string(),
        }),
    );
    let destination = Box::pin(commands::execute(&manager, &owner, &fork))
        .await
        .unwrap();
    let id = destination["id"].as_str().unwrap();
    assert_eq!(destination["agent_initialization_deferred"], true);
    for method in [
        commands::STATE_GET,
        commands::STATE_METADATA,
        commands::STATE_INSPECTION,
    ] {
        let result = Box::pin(commands::execute(
            &manager,
            &owner,
            &command(method, id, json!({})),
        ))
        .await
        .unwrap();
        if method == commands::STATE_INSPECTION {
            assert!(result["witness"]["checkpoint_id"].is_string());
            assert!(result["witness"].get("runtime_instance_id").is_none());
            assert_eq!(result["values"]["agent_initialization_pending"], true);
            assert!(
                result["descriptors"]
                    .as_object()
                    .unwrap()
                    .values()
                    .all(|d| d["editable"] == false)
            );
        }
    }
    assert!(!manager.registry.lock().unwrap().contains_key(id));
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    let open = command(commands::SESSION_OPEN, id, json!({}));
    assert_eq!(
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap_err()
            .code,
        "executor_required"
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    fixture::bind_id(&manager, id).await;
    for _ in 0..2 {
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap();
        assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    }
    let initial = fixture::live(&manager, id)
        .await
        .session
        .state()
        .agent_init
        .clone();
    manager.close().await.unwrap();

    let restarted = Manager::with_host(config, host.clone()).await.unwrap();
    let inspect = command(commands::STATE_INSPECTION, id, json!({}));
    let saved = Box::pin(commands::execute(&restarted, &owner, &inspect))
        .await
        .unwrap();
    assert!(saved["witness"]["checkpoint_id"].is_string());
    assert_eq!(saved["values"]["agent_initialization_pending"], false);
    assert_eq!(saved["values"]["agent_init"], json!(initial));
    let record = restarted.record("owner", id).await.unwrap();
    assert_eq!(
        restarted.active(record, true).await.err().unwrap().code,
        "agent_init_deferred"
    );
    assert!(!restarted.registry.lock().unwrap().contains_key(id));
    assert_eq!(
        Box::pin(commands::execute(&restarted, &owner, &open))
            .await
            .unwrap_err()
            .code,
        "executor_required"
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 2);
    fixture::bind_id(&restarted, id).await;
    Box::pin(commands::execute(&restarted, &owner, &open))
        .await
        .unwrap();
    let live = Box::pin(commands::execute(&restarted, &owner, &inspect))
        .await
        .unwrap();
    assert!(live["witness"]["runtime_instance_id"].is_string());
    assert_eq!(live["values"]["agent_init"], json!(initial));
    assert_eq!(host.launches.load(Ordering::SeqCst), 3);
    restarted.close().await.unwrap();
}

#[tokio::test]
async fn effectful_resolve_waits_across_restart_and_runs_once_on_owner_open() {
    Box::pin(assert_deferred_resolution(crate::config::Storage::File)).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_first_open_needs_no_existing_journal_tables() {
    Box::pin(assert_deferred_resolution(crate::config::Storage::Sqlite)).await;
}

async fn assert_deferred_resolution(storage: crate::config::Storage) {
    let root = tempfile::tempdir().unwrap();
    let mut config = fixture::resolve_fixture(root.path());
    config.storage = storage;
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    let open = command(commands::SESSION_OPEN, id, json!({}));
    assert_eq!(
        manager.inspect(&record).await.unwrap()["session"]["agent_initialization_deferred"],
        true
    );
    let receipt = manager
        .directory
        .get_operation("owner", record.pending_resolution.as_ref().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.status, "completed");
    assert_eq!(
        receipt.revision, 0,
        "deferred creation must publish one terminal receipt"
    );
    assert_eq!(receipt.result.unwrap()["id"], *id);
    assert_eq!(host.launches.load(Ordering::SeqCst), 0);
    manager.close().await.unwrap();

    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let subscription = manager.subscribe(&owner, id).await.unwrap();
    assert_eq!(subscription.snapshot["session"]["agent_init_pending"], true);
    assert_eq!(subscription.snapshot["session"]["mode"], "restricted");
    assert_eq!(
        subscription.snapshot["session"]["component"],
        json!(
            manager
                .pins
                .component(id)
                .await
                .unwrap()
                .unwrap()
                .component_digest
        )
    );
    drop(subscription);
    assert_eq!(
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap_err()
            .code,
        "executor_required"
    );
    fixture::bind_id(&manager, id).await;
    assert!(
        Box::pin(commands::execute(
            &manager,
            &Principal::for_test("other"),
            &open
        ))
        .await
        .is_err()
    );
    assert_eq!(host.launches.load(Ordering::SeqCst), 0);
    for _ in 0..2 {
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap();
        assert_eq!(host.launches.load(Ordering::SeqCst), 1);
        assert!(!host.has_running_processes() && !host.has_unresolved_cleanup());
    }
    let managed = fixture::live(&manager, id).await;
    assert!(managed.session.agent_initialization_complete());
    let evidence = manager
        .configuration
        .get("owner", "session_initial_resolve", id)
        .await
        .unwrap()
        .unwrap()
        .value
        .unwrap();
    assert_eq!(evidence["operation_id"], json!(record.pending_resolution));
    assert_eq!(evidence["status"], "resolved");
    assert!(
        manager
            .configuration
            .get("other", "session_initial_resolve", id)
            .await
            .unwrap()
            .is_none()
    );
    manager.close().await.unwrap();
}

#[async_trait::async_trait]
impl microcrab_session::Client for EchoModel {
    async fn complete(
        &self,
        _: &microcrab_session::context::Content,
        _: &dyn microcrab_session::Auditor,
        _: &dyn microcrab_session::VariableView,
        _: CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        let call = self
            .0
            .swap(false, Ordering::AcqRel)
            .then(|| microcrab_protocol::ToolCall {
                id: "restricted-echo".into(),
                name: "echo".into(),
                arguments: json!({}),
                provider_metadata: None,
            });
        Ok(microcrab_protocol::Response {
            content: "fixture".into(),
            tool_calls: call.into_iter().collect(),
            provider_metadata: None,
            usage: Default::default(),
        })
    }
}

#[tokio::test]
async fn personal_upload_trusts_creation_only_for_its_owner_and_keeps_tool_denial() {
    let root = tempfile::tempdir().unwrap();
    let mut config = fixture::configuration(root.path(), "restricted", true);
    let bytes = std::fs::read(config.agent.take().unwrap().path).unwrap();
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([{
            "id":"a", "name":"Project A", "root":root.path().join("project-a"),
            "owners":["owner", "other"], "provisional":true
        }]),
    );
    let host = fixture::host(root.path());
    let model = Arc::new(EchoModel(std::sync::atomic::AtomicBool::new(true)));
    let manager = Manager::initialize_test(config, host.clone(), Some(model), true)
        .await
        .unwrap();
    let owner = Principal::for_test("owner");
    let upload = manager
        .user_agents_upload(&owner, Some("personal.wasm"), bytes, None)
        .await
        .unwrap();
    assert_eq!(upload["entry"]["source"], "personal");
    let digest = upload["entry"]["sha256"].as_str().unwrap();
    let other = fixture::admit_component(&manager, "other", "restricted", Some(digest)).await;
    assert_eq!(other.err().unwrap().code, "component_unavailable");
    let id = fixture::admit_component(&manager, "owner", "restricted", Some(digest))
        .await
        .unwrap()
        .id;
    assert_eq!(host.launches.load(Ordering::SeqCst), 0);
    fixture::bind_id(&manager, &id).await;
    let open = command(commands::SESSION_OPEN, &id, json!({}));
    let (managed, mut events) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap();
        let managed = fixture::live(&manager, &id).await;
        assert_eq!(managed.component.as_deref(), Some(digest));
        let events = managed.hub.subscribe();
        assert!(managed.session.agent_initialization_complete());
        assert_eq!(host.launches.load(Ordering::SeqCst), 1);
        Box::pin(managed.session.submit("invoke echo"))
            .await
            .unwrap();
        (managed, events)
    })
    .await
    .expect("neither registered creation nor denied tool should wait for approval");
    while let Ok(event) = events.receiver.try_recv() {
        assert!(!matches!(
            event.event,
            crate::manager::SessionRuntimeEvent::PermissionRequested(_)
        ));
    }
    let context = serde_json::to_string(&managed.session.context_snapshot().unwrap()).unwrap();
    assert!(context.contains("restricted-echo"));
    assert!(context.contains("permission_denied"), "{context}");
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    manager.close().await.unwrap();
}

#[tokio::test]
async fn registered_creation_needs_an_executor_but_no_permission_reply() {
    for mode in ["restricted", "ask"] {
        Box::pin(assert_registered_creation(mode)).await;
    }
}

async fn assert_registered_creation(mode: &str) {
    let root = tempfile::tempdir().unwrap();
    let configuration = fixture::configuration(root.path(), mode, true);
    let host = fixture::host(root.path());
    let manager = Manager::with_host(configuration, host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, mode).await;
    let owner = Principal::for_test("owner");
    let id = record.id.clone();
    assert_eq!(record.mode.as_deref(), Some(mode));
    assert_eq!(host.launches.load(Ordering::SeqCst), 0);
    let before = manager.inspect(&record).await.unwrap();
    assert_eq!(before["session"]["agent_initialization_deferred"], true);
    let open = command(commands::SESSION_OPEN, &id, json!({}));
    assert_eq!(
        Box::pin(commands::execute(&manager, &owner, &open))
            .await
            .unwrap_err()
            .code,
        "executor_required"
    );
    assert!(
        manager
            .configuration
            .get("owner", "session_initial_resolve", &id)
            .await
            .unwrap()
            .is_none()
    );
    let _lease = fixture::bind_id(&manager, &id).await;
    let managed = Box::pin(manager.activate_with_agent(
        record,
        true,
        None,
        true,
        None,
        super::super::super::agent_init::Activation::Open,
    ))
    .await
    .unwrap();
    assert!(super::super::super::agent_init::deferred(&managed));
    assert!(managed.session.state().agent_init.is_empty());
    assert_eq!(managed.session.state().selected_mode.as_deref(), Some(mode));
    let mut subscription = managed.hub.subscribe();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Box::pin(commands::execute(&manager, &owner, &open)),
    )
    .await
    .expect("creation must not wait for user approval")
    .unwrap();
    while let Ok(event) = subscription.receiver.try_recv() {
        assert!(!matches!(
            event.event,
            crate::manager::SessionRuntimeEvent::PermissionRequested(_)
        ));
    }
    assert!(!super::super::super::agent_init::deferred(&managed));
    assert_eq!(managed.session.state().agent_init.len(), 1);
    assert!(matches!(
        managed.session.state().agent_init[0].status,
        AgentInitStatus::Ready
    ));
    assert_eq!(host.launches.load(Ordering::SeqCst), 1);
    assert!(managed.session.agent_initialization_complete());

    commands::execute(
        &manager,
        &owner,
        &command(commands::SESSION_OPEN, &id, json!({})),
    )
    .await
    .unwrap();
    assert_eq!(
        host.launches.load(Ordering::SeqCst),
        1,
        "ordinary reopen cannot replay initialization effects"
    );

    // Inspect actual Manager publications after the real WASM initialization,
    // rather than reconstructing its execution row in a transport mock.
    let initialization = managed.session.state().agent_init[0].clone();
    let initialization_row = |snapshot: &Value| {
        let raw = snapshot["executions"]
            .as_array()
            .expect("subscription must retain execution metadata")
            .iter()
            .find(|row| row["subject"]["kind"] == "agent_init")
            .expect("subscription must retain the lifecycle execution");
        let row: microcrab_session::runtime::execution::ExecutionSnapshot =
            serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(row.session_id, id);
        assert!(row.execution_id.0 > 0);
        assert!(!row.call_id.is_empty());
        assert_eq!(row.tool, "");
        assert_eq!(
            row.subject,
            microcrab_session::policy::InvocationSubject::AgentInit {
                component: initialization.component.clone(),
                generation: initialization.generation,
                attempt: initialization.attempt,
            }
        );
        assert!(raw.get("arguments").is_none());
        assert!(raw.get("invocation_result").is_none());
        raw.clone()
    };
    let active = manager.subscribe(&owner, &id).await.unwrap();
    let active_initialization = initialization_row(&active.snapshot);
    drop(active);

    commands::execute(
        &manager,
        &owner,
        &command(commands::SESSION_CLOSE, &id, json!({})),
    )
    .await
    .unwrap();
    let dormant = manager.subscribe(&owner, &id).await.unwrap();
    let dormant_initialization = initialization_row(&dormant.snapshot);
    for field in ["execution_id", "session_id", "call_id", "subject", "tool"] {
        assert_eq!(
            active_initialization[field], dormant_initialization[field],
            "dormant subscription must preserve initialization {field}"
        );
    }
    assert_eq!(
        host.launches.load(Ordering::SeqCst),
        1,
        "active and dormant subscriptions cannot replay initialization effects"
    );
    manager.close().await.unwrap();
}

#[tokio::test]
async fn retain_with_existing_durable_cleanup_marker_does_not_poison_registry() {
    use assembly::resolution::{PendingCleanup, settle_cleanup};
    use microcrab_session::runtime::execution::process::ProcessRegistry;
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config, host.clone()).await.unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let prior = manager
        .configuration
        .compare_exchange(
            "owner",
            "session_resolve_cleanup",
            id,
            0,
            Some(json!({"operation_id":"prior-op","server_instance":manager.instance,"connection_generation":0})),
        )
        .await
        .unwrap();
    let processes = ProcessRegistry::new(id.clone(), Some(host.clone()), Default::default());
    let err = PendingCleanup::retain(
        &manager,
        &record,
        host.clone(),
        processes.clone(),
        "new-op",
        0,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("Previous Resolve cleanup still pending"),
        "{err}"
    );
    assert!(
        manager.resolution_cleanup.lock().unwrap().is_empty(),
        "rejected retain must not insert into in-memory resolution_cleanup"
    );
    assert_eq!(
        settle_cleanup(&manager, "owner", id)
            .await
            .unwrap_err()
            .code,
        "cleanup_pending"
    );
    manager
        .configuration
        .compare_exchange("owner", "session_resolve_cleanup", id, prior.revision, None)
        .await
        .unwrap();
    PendingCleanup::retain(&manager, &record, host, processes, "new-op", 0)
        .await
        .unwrap();
    settle_cleanup(&manager, "owner", id).await.unwrap();
    assert!(manager.resolution_cleanup.lock().unwrap().is_empty());
    manager.close().await.unwrap();
}

#[tokio::test]
async fn interrupted_pending_resolution_projects_retry_across_dormant_views() {
    let root = tempfile::tempdir().unwrap();
    let config = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = &record.id;
    let owner = Principal::for_test("owner");
    let original = record.pending_resolution.as_ref().unwrap();
    let digest = manager
        .pins
        .component(id)
        .await
        .unwrap()
        .unwrap()
        .component_digest;
    let evidence = json!({"operation_id":original,"session_id":id,"agent":record.agent,"mode":record.mode,
        "execution_id":1,"subject":{"kind":"agent_lifecycle","event":"resolve","component":digest},
        "call_id":format!("resolve:{original}"),"status":"intent"});
    manager
        .configuration
        .compare_exchange("owner", "session_initial_resolve", id, 0, Some(evidence))
        .await
        .unwrap();
    manager.close().await.unwrap();

    let manager = Manager::with_host(config, host).await.unwrap();
    let list_cmd: Command = serde_json::from_value(json!({
        "v": 1, "type": "command", "request_id": uuid::Uuid::new_v4().to_string(),
        "method": commands::SESSION_LIST, "params": {}
    }))
    .unwrap();
    let list = Box::pin(commands::execute(&manager, &owner, &list_cmd))
        .await
        .unwrap();
    let item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == *id)
        .unwrap();
    assert_eq!(item["agent_init_retry_required"], true);
    assert_eq!(item["agent_initialization_deferred"], false);
    assert_eq!(item["accepts_user_input"], false);

    let rename = command(
        commands::SESSION_RENAME,
        id,
        json!({"title":"Interrupted","expected_revision":record.revision}),
    );
    let renamed = Box::pin(commands::execute(&manager, &owner, &rename))
        .await
        .unwrap();
    assert_eq!(renamed["agent_init_retry_required"], true);
    assert_eq!(renamed["agent_initialization_deferred"], false);

    let perms = Box::pin(commands::execute(
        &manager,
        &owner,
        &command(commands::PERMISSION_GET, id, json!({})),
    ))
    .await
    .unwrap();
    assert_eq!(perms["agent_init_retry_required"], true);
    assert_eq!(perms["agent_initialization_deferred"], false);

    // An in-flight initial session.open holds slot.active while session_initial_resolve
    // already exists. session.list must not mistake that active opening for an
    // interrupted dormant resolution.
    let slot = Arc::new(super::super::super::Slot {
        project_id: record.project_id.clone(),
        session_id: id.clone(),
        active: tokio::sync::Mutex::new(None),
        pending_suspension: std::sync::Mutex::new(None),
        initializing: std::sync::atomic::AtomicBool::new(false),
        initialization_deferred: std::sync::atomic::AtomicBool::new(false),
        last_activity_ms: std::sync::atomic::AtomicU64::new(super::super::super::now()),
        pending_attaches: std::sync::atomic::AtomicUsize::new(0),
    });
    manager
        .registry
        .lock()
        .unwrap()
        .insert(id.clone(), slot.clone());
    let active_guard = slot.active.lock().await;
    let in_flight_list = Box::pin(commands::execute(&manager, &owner, &list_cmd))
        .await
        .unwrap();
    let in_flight_item = in_flight_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == *id)
        .unwrap();
    assert_eq!(in_flight_item["agent_init_retry_required"], false);
    assert_eq!(in_flight_item["agent_init_pending"], true);
    drop(active_guard);

    let after_unlock_list = Box::pin(commands::execute(&manager, &owner, &list_cmd))
        .await
        .unwrap();
    let after_unlock_item = after_unlock_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == *id)
        .unwrap();
    assert_eq!(after_unlock_item["agent_init_retry_required"], true);
    assert_eq!(after_unlock_item["agent_initialization_deferred"], false);
    manager.registry.lock().unwrap().remove(id);
    manager.close().await.unwrap();
}

#[tokio::test]
async fn retain_handles_storage_failures_by_generation() {
    use assembly::resolution::PendingCleanup;
    use microcrab_session::runtime::execution::process::ProcessRegistry;

    // Leave the in-memory configuration readable, but make the next File transaction fail.
    fn block_wal_append(manager: &Manager) {
        let wal = manager.config.data_dir.join("storage/wal.log");
        std::fs::rename(&wal, wal.with_extension("saved")).unwrap();
        std::fs::create_dir(&wal).unwrap();
    }

    // 1. generation == 0 rolls back resolution_cleanup when compare_exchange fails.
    let root0 = tempfile::tempdir().unwrap();
    let config0 = fixture::resolve_fixture(root0.path());
    let host0 = fixture::host(root0.path());
    let manager0 = Manager::with_host(config0, host0.clone()).await.unwrap();
    let record0 = fixture::admit(&manager0, "restricted").await;
    block_wal_append(&manager0);
    let processes0 =
        ProcessRegistry::new(record0.id.clone(), Some(host0.clone()), Default::default());
    assert!(matches!(
        PendingCleanup::retain(&manager0, &record0, host0, processes0, "cas-fail-0", 0).await,
        Err(microcrab_session::Error::ExecutionInterrupted)
    ));
    assert!(
        manager0.resolution_cleanup.lock().unwrap().is_empty(),
        "generation == 0 must remove its transient cleanup entry on compare_exchange failure"
    );

    // 2. generation != 0 keeps live owner in resolution_cleanup when compare_exchange fails.
    let root1 = tempfile::tempdir().unwrap();
    let config1 = fixture::resolve_fixture(root1.path());
    let host1 = fixture::host(root1.path());
    let manager1 = Manager::with_host(config1, host1.clone()).await.unwrap();
    let record1 = fixture::admit(&manager1, "restricted").await;
    block_wal_append(&manager1);
    let processes1 =
        ProcessRegistry::new(record1.id.clone(), Some(host1.clone()), Default::default());
    assert!(matches!(
        PendingCleanup::retain(&manager1, &record1, host1, processes1, "cas-fail-1", 1).await,
        Err(microcrab_session::Error::ExecutionInterrupted)
    ));
    assert!(
        manager1
            .resolution_cleanup
            .lock()
            .unwrap()
            .contains_key(&("owner".into(), record1.id.clone())),
        "generation != 0 must retain live cleanup owner on compare_exchange failure"
    );

    // 3. generation != 0 keeps live owner in resolution_cleanup when configuration.get fails.
    let root2 = tempfile::tempdir().unwrap();
    let config2 = fixture::resolve_fixture(root2.path());
    let host2 = fixture::host(root2.path());
    let manager2 = Manager::with_host(config2, host2.clone()).await.unwrap();
    let record2 = fixture::admit(&manager2, "restricted").await;
    // Inject invalid serialized JSON beneath the configuration adapter. Closing the
    // adapter itself leaves the shared store available to the rest of the Manager.
    manager2
        .storage
        .backend()
        .cas_configuration(
            &microcrab_storage::ir::OwnerScope::new("owner").unwrap(),
            "session_resolve_cleanup".into(),
            record2.id.clone(),
            0,
            false,
            Some(vec![b'{']),
        )
        .await
        .unwrap();
    let processes2 =
        ProcessRegistry::new(record2.id.clone(), Some(host2.clone()), Default::default());
    assert!(matches!(
        PendingCleanup::retain(&manager2, &record2, host2, processes2, "get-fail-1", 1).await,
        Err(microcrab_session::Error::Json(_))
    ));
    assert!(
        manager2
            .resolution_cleanup
            .lock()
            .unwrap()
            .contains_key(&("owner".into(), record2.id.clone())),
        "generation != 0 must retain live cleanup owner when reading durable CLEANUP fails"
    );
}

#[tokio::test]
async fn project_session_opens_against_project_host_without_session_executor_binding() {
    let root = tempfile::tempdir().unwrap();
    let configuration = fixture::configured_guest(root.path(), "restricted", false, false);
    let manager = Manager::new(configuration).await.unwrap();
    let owner = Principal::for_test("owner");
    manager.binding_scope("owner", "a").await.unwrap();
    let (_generation, responder) =
        attach_fixture(&manager, &owner, "socket", descriptor("host")).await;
    let record = fixture::admit(&manager, "restricted").await;
    let open = command(commands::SESSION_OPEN, &record.id, json!({}));

    manager.routes.lock().await.get_mut("a").unwrap().ready = false;
    let detached = Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap_err();
    assert_eq!(detached.code, "host_detached");

    manager.routes.lock().await.get_mut("a").unwrap().ready = true;
    // Project sessions must activate in the background using the Project Host
    // even when no per-session WS client_tools executor is bound.
    let opened = Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .expect("project session opens without client_tools binding");
    assert_eq!(opened["session"]["id"], record.id);
    assert_eq!(opened["session"]["agent_initialization_deferred"], false);
    let live = fixture::live(&manager, &record.id).await;
    assert!(live.session.agent_initialization_complete());
    responder.abort();
    let _ = responder.await;
    manager.close().await.unwrap();
}

#[tokio::test]
async fn aborted_open_does_not_poison_hub_revision_or_leak_read_hub() {
    let root = tempfile::tempdir().unwrap();
    let configuration = fixture::resolve_fixture(root.path());
    let host = fixture::host(root.path());
    let manager = Manager::with_host(configuration, host.clone())
        .await
        .unwrap();
    let record = fixture::admit(&manager, "restricted").await;
    let id = record.id.clone();
    let initial_revision = record.revision;
    let owner = Principal::for_test("owner");

    // Subscribe while deferred so read_hubs retains a live Weak<Hub> across abort.
    let sub = manager.subscribe(&owner, &id).await.unwrap();
    assert_eq!(sub.snapshot["session"]["revision"], initial_revision);

    let speaker = manager.speaker_gate("owner").lock_owned().await;
    let manager_bg = manager.clone();
    let owner_bg = owner.clone();
    let id_bg = id.clone();
    fixture::bind_id(&manager, &id).await;
    let handle = tokio::spawn(async move {
        let open = command(commands::SESSION_OPEN, &id_bg, json!({}));
        Box::pin(commands::execute(&manager_bg, &owner_bg, &open)).await
    });
    // Wait until assembly has built ManagedSession (which upgrades read_hubs and
    // registers the client_tools observer) and parked on speaker_gate before prepare's
    // post-assembly route validation.
    for _ in 0..200 {
        let strong = manager
            .read_hubs
            .lock()
            .unwrap()
            .get(&id)
            .and_then(std::sync::Weak::upgrade)
            .map(|h| Arc::strong_count(&h))
            .unwrap_or(0);
        if strong >= 4 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    manager
        .client_tools(&id)
        .await
        .unwrap()
        .detach("executor")
        .await
        .unwrap();
    drop(speaker);
    let err = handle.await.unwrap().unwrap_err();
    assert_eq!(err.code, "executor_required");

    // Resubscribing must report the true persisted revision instead of an
    // uncommitted revision + 1 from abort_activation.
    let after = manager.subscribe(&owner, &id).await.unwrap();
    assert_eq!(after.snapshot["session"]["revision"], initial_revision);

    // Dropping all subscriptions must drop the Hub cleanly (no client_tools observer leak).
    drop(sub);
    drop(after);
    assert!(
        manager
            .read_hubs
            .lock()
            .unwrap()
            .get(&id)
            .and_then(std::sync::Weak::upgrade)
            .is_none(),
        "client_tools observer must hold Weak<Hub>, not keep aborted Hub alive"
    );

    // Ordinary revision-checked deletion succeeds using the true directory revision.
    let deleted = Box::pin(commands::execute(
        &manager,
        &owner,
        &command(
            commands::SESSION_DELETE,
            &id,
            json!({"expected_revision": initial_revision}),
        ),
    ))
    .await
    .unwrap();
    assert_eq!(deleted["deleted"], true);
    manager.close().await.unwrap();
}
