//! Deterministic tests for idle Session hibernation, subscriber liveness resets,
//! all key safety fences, and prompt background sweeper cancellation.
use super::*;
use std::time::Duration;

#[cfg(feature = "storage-file")]
fn backdate_slot(manager: &Manager, session_id: &str, age_ms: u64) {
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned()
        .expect("session slot must be resident");
    slot.last_activity_ms
        .store(now().saturating_sub(age_ms), Ordering::Release);
}

#[cfg(feature = "storage-file")]
fn slot_idle_ms(manager: &Manager, session_id: &str) -> u64 {
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned()
        .expect("session slot must be resident");
    slot.idle_ms(now())
}

#[cfg(feature = "storage-file")]
async fn create_and_activate(manager: &Arc<Manager>) -> (String, Arc<Managed>) {
    let created = commands::create(
        manager,
        "owner",
        &command(
            "session.create",
            None,
            serde_json::json!({
                "project_id": "project",
                "operation_id": uuid::Uuid::new_v4().to_string()
            }),
        ),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let managed = manager
        .active(manager.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();
    (id, managed)
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn idle_session_hibernates_after_timeout_and_rehydrates_cleanly() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _root) = manager(model.clone(), "file").await;
    let (id, managed) = create_and_activate(&manager).await;

    let operation = uuid::Uuid::new_v4().to_string();
    commands::submit(
        &manager,
        managed.clone(),
        &command(
            "turn.submit",
            Some(&id),
            serde_json::json!({
                "operation_id": operation,
                "input": microcrab_session::SessionInput::text("hello hibernate")
            }),
        ),
    )
    .await
    .unwrap();
    model.entered.notified().await;
    model.release.add_permits(1);
    if let Some(driver) = managed.worker.lock().await.take() {
        driver.await.unwrap();
    }
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    drop(managed);

    // Not yet idle past timeout.
    assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
    assert!(manager.registry.lock().unwrap().contains_key(&id));

    // Backdate past timeout -> evicts cleanly and drops client_tool_owners entry if sole ref.
    {
        let slot = manager.registry.lock().unwrap().get(&id).cloned().unwrap();
        let active = slot.active.try_lock().unwrap();
        let blocker = crate::manager::hibernation::eviction_blocker(
            &manager,
            &id,
            &slot,
            active.as_ref().unwrap(),
        );
        assert_eq!(
            blocker, None,
            "unexpected hibernation blocker before eviction"
        );
    }
    backdate_slot(&manager, &id, 10_000);
    assert_eq!(manager.evict_idle_sessions_once(5_000).await, 1);
    assert!(!manager.registry.lock().unwrap().contains_key(&id));
    assert!(!manager.client_tool_owners.lock().unwrap().contains_key(&id));

    // Rehydrate transparently without replaying the turn.
    let restored = manager
        .active(manager.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    let messages = restored.hub.snapshot()["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(messages.len(), 2);
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "canonical answer")
    );
    drop(restored);
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn attached_subscriber_fences_eviction_and_resets_idle_clock() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _root) = manager(model, "file").await;
    let (id, managed) = create_and_activate(&manager).await;

    let sub = managed.hub.subscribe();
    backdate_slot(&manager, &id, 10_000);
    assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
    assert!(manager.registry.lock().unwrap().contains_key(&id));
    assert!(
        slot_idle_ms(&manager, &id) < 5_000,
        "attached subscriber must refresh idle clock via touch()"
    );

    // Dropping the subscriber must NOT cause immediate eviction on the next sweep.
    drop(sub);
    assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
    assert!(manager.registry.lock().unwrap().contains_key(&id));

    // Once the post-disconnect grace period elapses, eviction proceeds.
    drop(managed);
    backdate_slot(&manager, &id, 10_000);
    assert_eq!(manager.evict_idle_sessions_once(5_000).await, 1);
    assert!(!manager.registry.lock().unwrap().contains_key(&id));
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn safety_fences_prevent_idle_hibernation() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, _root) = manager(model.clone(), "file").await;
    let (id, managed) = create_and_activate(&manager).await;
    let record = manager.record("owner", &id).await.unwrap();

    // Disabled timeout (0) never evicts.
    backdate_slot(&manager, &id, 10_000);
    assert_eq!(manager.evict_idle_sessions_once(0).await, 0);
    assert!(manager.registry.lock().unwrap().contains_key(&id));

    // Fence: pending attach in progress.
    {
        let slot = manager.registry.lock().unwrap().get(&id).cloned().unwrap();
        slot.pending_attaches.fetch_add(1, Ordering::AcqRel);
        backdate_slot(&manager, &id, 10_000);
        assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
        slot.pending_attaches.fetch_sub(1, Ordering::Release);
    }

    // Fence: active read_hubs entry.
    {
        let hub_ref = managed.hub.clone();
        manager
            .read_hubs
            .lock()
            .unwrap()
            .insert(id.clone(), Arc::downgrade(&hub_ref));
        backdate_slot(&manager, &id, 10_000);
        assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
        manager.read_hubs.lock().unwrap().remove(&id);
    }

    // Fence: active journal_open_gates entry.
    {
        let gate = Arc::new(AsyncMutex::new(()));
        manager
            .journal_open_gates
            .lock()
            .unwrap()
            .insert(id.clone(), Arc::downgrade(&gate));
        backdate_slot(&manager, &id, 10_000);
        assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
        drop(gate);
        manager.journal_open_gates.lock().unwrap().remove(&id);
    }

    // Fence: pending resolution_cleanup entry.
    {
        let host = manager.session_host(&record).await.unwrap();
        let processes = microcrab_session::runtime::execution::process::ProcessRegistry::new(
            id.clone(),
            Some(host.clone()),
            Default::default(),
        );
        assembly::resolution::PendingCleanup::retain(
            &manager,
            &record,
            host,
            processes,
            "op-cleanup-fence",
            0,
        )
        .await
        .unwrap();
        backdate_slot(&manager, &id, 10_000);
        assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
        manager
            .resolution_cleanup
            .lock()
            .unwrap()
            .remove(&("owner".to_owned(), id.clone()));
    }

    // Fence: external messaging dialogue_liveness (closed: false) and speaker_gates.
    {
        let liveness_key = (id.clone(), "dlg-1".to_owned());
        manager
            .external_messaging
            .dialogue_liveness
            .lock()
            .unwrap()
            .insert(
                liveness_key.clone(),
                DialogueLiveness {
                    closed: false,
                    ..Default::default()
                },
            );
        backdate_slot(&manager, &id, 10_000);
        assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
        manager
            .external_messaging
            .dialogue_liveness
            .lock()
            .unwrap()
            .remove(&liveness_key);

        let speaker_gate = Arc::new(AsyncMutex::new(()));
        manager
            .external_messaging
            .speaker_gates
            .lock()
            .unwrap()
            .insert(id.clone(), Arc::downgrade(&speaker_gate));
        backdate_slot(&manager, &id, 10_000);
        assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
        drop(speaker_gate);
        manager
            .external_messaging
            .speaker_gates
            .lock()
            .unwrap()
            .remove(&id);
    }

    // Fence: Teamwork broker active dialogue on both target AND coordinator sessions.
    for (target, coordinator) in [
        (id.clone(), "other-coord".to_owned()),
        ("other-target".to_owned(), id.clone()),
    ] {
        let entry = teamwork::broker::ActiveDialogueEntry {
            teamwork_id: "tw-1".into(),
            coordinator_session_id: coordinator,
            alias: "member".into(),
            target_session_id: target,
            dialogue_id: "dlg-tw".into(),
            admitted_turn: Some(1),
            chunks_received: 0,
            forwarding_error: None,
            closed: false,
            cancel: CancellationToken::new(),
        };
        manager.teamwork_broker.insert(entry);
        backdate_slot(&manager, &id, 10_000);
        assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
        manager.teamwork_broker.take_dialogue("tw-1", "dlg-tw");
    }

    // Fence: running turn worker / active operation.
    {
        let operation = uuid::Uuid::new_v4().to_string();
        commands::submit(
            &manager,
            managed.clone(),
            &command(
                "turn.submit",
                Some(&id),
                serde_json::json!({
                    "operation_id": operation,
                    "input": microcrab_session::SessionInput::text("in-flight")
                }),
            ),
        )
        .await
        .unwrap();
        model.entered.notified().await;
        backdate_slot(&manager, &id, 10_000);
        assert_eq!(manager.evict_idle_sessions_once(5_000).await, 0);
        model.release.add_permits(1);
        if let Some(driver) = managed.worker.lock().await.take() {
            driver.await.unwrap();
        }
    }

    // Once every fence clears and idle timeout elapses, eviction succeeds.
    drop(managed);
    backdate_slot(&manager, &id, 10_000);
    assert_eq!(manager.evict_idle_sessions_once(5_000).await, 1);
    assert!(!manager.registry.lock().unwrap().contains_key(&id));
    manager.close().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn background_sweeper_stops_promptly_on_manager_close() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let root = std::env::temp_dir().join(format!("microcrab-hiber-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let mut config: Config = serde_json::from_value(serde_json::json!({
        "data_dir": root.join(".data"),
        "storage": "file",
        "idle_session_timeout_secs": 1,
        "provider": {"endpoint": "http://127.0.0.1:1/v1/chat/completions", "model": "test", "timeout_ms": 100},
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
    .unwrap();
    config.resolve(&root).unwrap();
    let manager = Manager::with_client(config, model).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), manager.close())
        .await
        .expect("hibernation sweeper must cancel promptly on manager close")
        .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}
