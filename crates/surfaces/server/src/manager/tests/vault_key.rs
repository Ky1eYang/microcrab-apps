//! End-to-end Manager tests for `VaultKekSource::CallerComposite` lifecycle:
//! staged create key promotion, RAM purge on hibernation eviction, rehydration
//! `awaiting_caller_key` -> `caller_key_mismatch` -> `unlocked`, and `ProcessIncarnation` fallback.
use super::*;

async fn create_session(manager: &Manager, staged_key: Option<[u8; 32]>) -> String {
    let create_cmd = command(
        commands::SESSION_CREATE,
        None,
        serde_json::json!({
            "project_id": "project",
            "operation_id": uuid::Uuid::new_v4().to_string()
        }),
    );
    let _guard =
        staged_key.map(|k| manager.stage_create_vault_key("owner", &create_cmd.request_id, k));
    let created = commands::create(manager, "owner", &create_cmd)
        .await
        .unwrap();
    created["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn caller_vault_key_hibernates_purges_ram_and_unlocks_or_falls_back() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, root) = manager(model.clone(), "file").await;
    let caller_key = [0x42u8; 32];
    let caller_hex = "42".repeat(32);
    let wrong_hex = "99".repeat(32);

    // 1. Stage CallerComposite key on session.create and verify promotion into caller_vault_keys.
    let id = create_session(&manager, Some(caller_key)).await;
    assert!(manager.lookup_caller_vault_key("owner", &id).is_some());

    // 2. Write a Client secret, run one turn so the durable checkpoint contains `sealed_vault`.
    let managed = manager
        .active(manager.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();
    let mut secret_values = std::collections::BTreeMap::new();
    secret_values.insert(
        "API_TOKEN".to_owned(),
        "ghp_ServerVaultTestCanary123456".to_owned(),
    );
    managed
        .session
        .state_handle()
        .prepare_secret_write(secret_values)
        .await
        .unwrap()
        .commit()
        .unwrap();
    commands::submit(
        &manager,
        managed.clone(),
        &command(
            "turn.submit",
            Some(&id),
            serde_json::json!({
                "operation_id": uuid::Uuid::new_v4().to_string(),
                "input": microcrab_session::SessionInput::text("persist sealed vault")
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
    drop(managed);

    // 3. Hibernate idle session -> RAM caller_vault_keys entry MUST be purged.
    let slot = manager.registry.lock().unwrap().get(&id).cloned().unwrap();
    slot.last_activity_ms
        .store(now().saturating_sub(10_000), Ordering::Release);
    drop(slot);
    assert_eq!(manager.evict_idle_sessions_once(5_000).await, 1);
    assert!(manager.lookup_caller_vault_key("owner", &id).is_none());

    // 4. Rehydrate WITHOUT caller key (simulating Server restart) -> awaiting_caller_key.
    let restored = manager
        .active(manager.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();
    assert_eq!(
        restored.session.vault_unlock_status(),
        microcrab_session::VaultUnlockStatus::AwaitingCallerKey
    );
    drop(restored);

    // 5. Wrong key via vault.unlock -> caller_key_mismatch and key purged from RAM.
    let mismatch = manager
        .command(
            &Principal::for_test("owner"),
            &command(
                commands::VAULT_UNLOCK,
                Some(&id),
                serde_json::json!({ "key_hex": wrong_hex }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(mismatch["vault_status"], "caller_key_mismatch");
    assert!(manager.lookup_caller_vault_key("owner", &id).is_none());

    // 6. Correct key via vault.unlock -> unlocked and stored in RAM for active residency.
    let unlocked = manager
        .command(
            &Principal::for_test("owner"),
            &command(
                commands::VAULT_UNLOCK,
                Some(&id),
                serde_json::json!({ "key_hex": caller_hex }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(unlocked["vault_status"], "unlocked");
    assert!(manager.lookup_caller_vault_key("owner", &id).is_some());

    // 6b. Refuses silent re-keying of an already-unlocked session under a different caller key.
    let rekey_attempt = manager
        .command(
            &Principal::for_test("owner"),
            &command(
                commands::VAULT_UNLOCK,
                Some(&id),
                serde_json::json!({ "key_hex": wrong_hex }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(rekey_attempt["vault_status"], "caller_key_mismatch");
    assert!(manager.lookup_caller_vault_key("owner", &id).is_some());

    let active = manager
        .active(manager.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();
    assert_eq!(
        active.session.vault_unlock_status(),
        microcrab_session::VaultUnlockStatus::Unlocked
    );
    drop(active);

    // 7. ProcessIncarnation fallback: session created without caller key stays unlocked with no RAM key.
    let fallback_id = create_session(&manager, None).await;
    assert!(
        manager
            .lookup_caller_vault_key("owner", &fallback_id)
            .is_none()
    );
    let fallback_managed = manager
        .active(manager.record("owner", &fallback_id).await.unwrap(), true)
        .await
        .unwrap();
    assert_eq!(
        fallback_managed.session.vault_unlock_status(),
        microcrab_session::VaultUnlockStatus::Unlocked
    );
    drop(fallback_managed);

    manager.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn caller_sealed_vault_delta_merges_normalizes_input_and_exposes_vault_projection() {
    let model = Arc::new(Model {
        calls: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Semaphore::new(0),
    });
    let (manager, root) = manager(model.clone(), "file").await;
    let caller_key = [0x55u8; 32];
    let other_key = [0x77u8; 32];
    let owner_digest = {
        use sha2::Digest as _;
        sha2::Sha256::digest(b"owner").to_vec()
    };
    let secret_value = "AIzaSySealedDeltaIntegrationCanary987654321";

    // Create an active session with CallerComposite key.
    let id = create_session(&manager, Some(caller_key)).await;

    // Helper closure producing a real MCV1 box sealed for `(owner_digest, target_session_id, key)`.
    let make_delta = |target_session_id: &str, key: [u8; 32]| {
        let model = model.clone();
        let owner_digest = owner_digest.clone();
        let target_session_id = target_session_id.to_owned();
        async move {
            let runtime = microcrab_session::runtime::Runtime::new(
                vec![],
                Arc::new(microcrab_session::runtime::tool::DenyAll),
            )
            .unwrap();
            let helper = microcrab_session::Session::builder_arc(model, runtime)
                .session_id(target_session_id)
                .owner_digest(owner_digest)
                .vault_kek(microcrab_session::VaultKekSource::CallerComposite(key))
                .build()
                .unwrap();
            let mut secrets = std::collections::BTreeMap::new();
            secrets.insert("GEMINI_API_KEY".to_owned(), secret_value.to_owned());
            helper
                .state_handle()
                .prepare_secret_write(secrets)
                .await
                .unwrap()
                .commit()
                .unwrap();
            let surrogates = helper.public_vault_surrogates();
            let sealed = helper
                .sealed_vault()
                .expect("helper session must emit sealed MCV1 box");
            (sealed, surrogates[0].surrogate.clone())
        }
    };

    let managed = manager
        .active(manager.record("owner", &id).await.unwrap(), true)
        .await
        .unwrap();

    // 1. Delta sealed for a different session_id fails closed before admitting input.
    let (wrong_session_delta, _) = make_delta("other-session", caller_key).await;
    let rejected = commands::submit(
        &manager,
        managed.clone(),
        &command(
            "turn.submit",
            Some(&id),
            serde_json::json!({
                "operation_id": uuid::Uuid::new_v4().to_string(),
                "input": microcrab_session::SessionInput::text("should fail"),
                "sealed_vault_delta": wrong_session_delta,
            }),
        ),
    )
    .await;
    assert!(rejected.is_err(), "cross-session delta must fail closed");

    // 2. Delta sealed under a different CallerComposite key fails closed before admitting input.
    let (wrong_key_delta, _) = make_delta(&id, other_key).await;
    let rejected_key = commands::submit(
        &manager,
        managed.clone(),
        &command(
            "turn.submit",
            Some(&id),
            serde_json::json!({
                "operation_id": uuid::Uuid::new_v4().to_string(),
                "input": microcrab_session::SessionInput::text("should fail wrong key"),
                "sealed_vault_delta": wrong_key_delta,
            }),
        ),
    )
    .await;
    assert!(rejected_key.is_err(), "wrong-key delta must fail closed");

    // 3. Valid delta merges cleanly, normalizes `secret:<surrogate>` to canonical placeholder,
    // keeps plaintext out of Context, and exposes `vault` on the session projection.
    let (valid_delta, surrogate) = make_delta(&id, caller_key).await;
    commands::submit(
        &manager,
        managed.clone(),
        &command(
            "turn.submit",
            Some(&id),
            serde_json::json!({
                "operation_id": uuid::Uuid::new_v4().to_string(),
                "input": microcrab_session::SessionInput::text(format!(
                    "Use [GEMINI_API_KEY](secret:{surrogate}) please"
                )),
                "sealed_vault_delta": valid_delta,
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

    let ctx_json = serde_json::to_string(&managed.session.context_snapshot().unwrap()).unwrap();
    assert!(
        !ctx_json.contains(secret_value),
        "raw secret plaintext must never enter durable Context"
    );
    assert!(
        ctx_json.contains("{{secret:"),
        "secret: surrogate link must normalize to canonical {{{{secret:...}}}} placeholder"
    );

    let snapshot = managed.hub.snapshot();
    assert_eq!(snapshot["session"]["vault"]["status"], "unlocked");
    assert!(snapshot["session"]["vault"]["sealed_vault"].is_string());
    let projected_surrogates = snapshot["session"]["vault"]["surrogates"]
        .as_array()
        .expect("vault.surrogates must be an array");
    assert!(
        projected_surrogates
            .iter()
            .any(|item| item["surrogate"] == surrogate),
        "vault.surrogates must contain merged surrogate"
    );

    drop(managed);
    manager.close().await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}
