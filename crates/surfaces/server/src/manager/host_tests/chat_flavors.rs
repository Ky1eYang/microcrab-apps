//! F5 retired Chat Only inertness, Browser Sandbox immutability and mixed restart checks.
use super::super::super::conversation_flavors::HostFlavor;
use super::*;

fn golden_retired() -> Value {
    serde_json::from_str(include_str!("fixtures/chat-only-host-descriptor.json")).unwrap()
}

#[tokio::test]
async fn retired_chat_only_creation_and_attach_are_rejected_while_sandbox_survives_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut configuration = config(root.path());
    configuration.storage = crate::config::Storage::File;
    crate::project::seed_test_projects(&configuration.data_dir, json!([]));
    let manager = Manager::new(configuration.clone()).await.unwrap();
    let owner = Principal::for_test("owner");
    let browser = uuid::Uuid::new_v4().to_string();

    // New Chat Only creation is rejected.
    let retired_req_id = uuid::Uuid::new_v4().to_string();
    let mut retired_params = binding(&retired_req_id, &browser, &uuid::Uuid::new_v4().to_string());
    retired_params.host_flavor = Some(HostFlavor::RetiredChatOnly);
    assert_eq!(
        manager
            .conversation_scope(&owner.owner, retired_params)
            .await
            .unwrap_err()
            .code,
        "unsupported_flavor"
    );

    // New projectless conversation uses Browser Sandbox.
    let id = uuid::Uuid::new_v4().to_string();
    let workspace = uuid::Uuid::new_v4().to_string();
    let scope = manager
        .conversation_scope(&owner.owner, binding(&id, &browser, &workspace))
        .await
        .unwrap();
    let wire = serde_json::to_value(&scope).unwrap();
    assert_eq!(wire["host_flavor"], "browser_sandbox");
    assert_eq!(wire["server_owned"], false);
    assert_eq!(
        manager.conversation_flavors.get(&owner.owner, &id),
        Some(HostFlavor::BrowserSandbox)
    );

    // Retired /chat descriptor is rejected even for a valid Sandbox grant.
    let mut retired_desc: HostDescriptor =
        serde_json::from_value(golden_retired()["descriptor"].clone()).unwrap();
    retired_desc.host_id = browser.clone();
    retired_desc.workspace_id = workspace.clone();
    retired_desc.descriptor_digest =
        microcrab_host_protocol::descriptor_fingerprint(&retired_desc).unwrap();
    let (sender, _rx) = tokio::sync::mpsc::channel(1);
    assert_eq!(
        manager
            .attach_conversation(
                &owner,
                "bad",
                Attach {
                    force_takeover: false,
                    conversation_id: id.clone(),
                    descriptor: retired_desc,
                    lease_generation: "lease".into(),
                    host_flavor: None,
                },
                sender,
                manager.next_connection_generation(),
            )
            .await
            .unwrap_err()
            .code,
        "unsupported_flavor"
    );

    // Valid Browser Sandbox attaches cleanly.
    let descriptor = browser_descriptor(&browser, &workspace);
    let (_, responder) = attach(&manager, &owner, &id, "primary", descriptor.clone()).await;
    assert!(manager.conversation_host(&owner.owner, &id).await.is_ok());

    // Seed a pre-existing retired Chat Only sidecar + grant on disk before restart.
    let retired_id = uuid::Uuid::new_v4().to_string();
    let retired_ws = uuid::Uuid::new_v4().to_string();
    let retired_grant = crate::storage::domain::execution::ConversationGrant {
        conversation_id: retired_id.clone(),
        browser_id: browser.clone(),
        workspace_id: retired_ws.clone(),
        owner: owner.owner.clone(),
        backend_id: manager.pins.backend_id().await.unwrap(),
        binding_id: uuid::Uuid::new_v4().to_string(),
    };
    let sidecar_path = configuration
        .data_dir
        .join("conversation-flavors")
        .join(format!("{retired_id}.json"));
    std::fs::write(
        &sidecar_path,
        serde_json::to_vec(&json!({
            "grant": retired_grant,
            "host_flavor": "chat_only",
        }))
        .unwrap(),
    )
    .unwrap();
    let before_bytes = std::fs::read(&sidecar_path).unwrap();
    manager
        .pins
        .pin_conversation_grant(retired_grant)
        .await
        .unwrap();

    // Seed an orphaned sidecar-less grant with no positive browser execution evidence.
    let orphan_id = uuid::Uuid::new_v4().to_string();
    let orphan_ws = uuid::Uuid::new_v4().to_string();
    manager
        .pins
        .pin_conversation_grant(crate::storage::domain::execution::ConversationGrant {
            conversation_id: orphan_id.clone(),
            browser_id: browser.clone(),
            workspace_id: orphan_ws.clone(),
            owner: owner.owner.clone(),
            backend_id: manager.pins.backend_id().await.unwrap(),
            binding_id: uuid::Uuid::new_v4().to_string(),
        })
        .await
        .unwrap();

    manager.close().await.unwrap();
    responder.abort();
    let _ = responder.await;

    // Unpublished writes must never be interpreted as grants. A damaged
    // published pin must stop the scan with its cause, without fallback.
    let sidecars = configuration.data_dir.join("conversation-flavors");
    let pending = sidecars.join(format!("pending-{}", uuid::Uuid::new_v4()));
    std::fs::write(&pending, b"{").unwrap();
    let app_storage = super::super::super::open_app_storage(&configuration)
        .await
        .unwrap();
    let app_pins = crate::storage::orchestrator::execution::AppExecutionPins::new(app_storage);
    let scan_error = || async {
        super::super::super::conversation_flavors::Flavors::open_with_pins(
            &configuration.data_dir,
            &app_pins,
        )
        .await
        .err()
        .expect("corrupt published identity must block discovery")
        .to_string()
    };
    std::fs::write(&sidecar_path, b"{").unwrap();
    assert!(scan_error().await.contains("EOF"));
    assert_eq!(std::fs::read(&sidecar_path).unwrap(), b"{");
    let mut mismatched: Value = serde_json::from_slice(&before_bytes).unwrap();
    mismatched["grant"]["owner"] = json!("different-owner");
    std::fs::write(&sidecar_path, serde_json::to_vec(&mismatched).unwrap()).unwrap();
    assert!(
        scan_error()
            .await
            .contains("conversation flavor grant differs")
    );
    std::fs::write(&sidecar_path, &before_bytes).unwrap();
    let _ = scan_error;
    drop(app_pins);

    // Mixed restart succeeds: valid Sandbox survives, retired Chat Only stays inert,
    // and orphaned sidecar-less grant is never inferred as Sandbox.
    let reopened = Manager::new(configuration).await.unwrap();
    assert_eq!(
        reopened
            .conversation_scope(&owner.owner, binding(&id, &browser, &workspace))
            .await
            .unwrap(),
        scope
    );
    assert_eq!(
        reopened
            .conversation_scope(&owner.owner, binding(&retired_id, &browser, &retired_ws))
            .await
            .unwrap_err()
            .code,
        "unsupported_flavor"
    );
    assert_eq!(
        reopened
            .conversation_host(&owner.owner, &retired_id)
            .await
            .err()
            .unwrap()
            .code,
        "unsupported_flavor"
    );
    assert_eq!(std::fs::read(&sidecar_path).unwrap(), before_bytes);
    assert_eq!(std::fs::read(pending).unwrap(), b"{");
    assert_eq!(
        reopened
            .conversation_scope(&owner.owner, binding(&orphan_id, &browser, &orphan_ws))
            .await
            .unwrap_err()
            .code,
        "binding_mismatch"
    );
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn android_sandbox_binding_attach_metadata_and_restart_immutability() {
    let root = tempfile::tempdir().unwrap();
    let mut configuration = config(root.path());
    configuration.storage = crate::config::Storage::File;
    crate::project::seed_test_projects(&configuration.data_dir, json!([]));
    let manager = Manager::new(configuration.clone()).await.unwrap();
    let owner = Principal::for_test("owner");
    let device = uuid::Uuid::new_v4().to_string();
    let workspace = uuid::Uuid::new_v4().to_string();
    let android_id = uuid::Uuid::new_v4().to_string();

    // Create Android Sandbox scope.
    let mut android_binding = binding(&android_id, &device, &workspace);
    android_binding.host_flavor = Some(HostFlavor::AndroidSandbox);
    let scope = manager
        .conversation_scope(&owner.owner, android_binding)
        .await
        .unwrap();
    let wire = serde_json::to_value(&scope).unwrap();
    assert_eq!(wire["host_flavor"], "android_sandbox");
    assert_eq!(wire["server_owned"], false);
    assert_eq!(
        manager.conversation_flavors.get(&owner.owner, &android_id),
        Some(HostFlavor::AndroidSandbox)
    );

    // Cross-flavor and retired binding requests are rejected.
    let mut as_browser = binding(&android_id, &device, &workspace);
    as_browser.host_flavor = Some(HostFlavor::BrowserSandbox);
    assert_eq!(
        manager
            .conversation_scope(&owner.owner, as_browser)
            .await
            .unwrap_err()
            .code,
        "binding_mismatch"
    );
    let mut as_retired = binding(&android_id, &device, &workspace);
    as_retired.host_flavor = Some(HostFlavor::RetiredChatOnly);
    assert_eq!(
        manager
            .conversation_scope(&owner.owner, as_retired)
            .await
            .unwrap_err()
            .code,
        "unsupported_flavor"
    );

    // Attach rejects cross-flavor and retired overrides.
    let mut android_desc = descriptor(&device);
    android_desc.workspace_id = workspace.clone();
    android_desc.platform = "android".into();
    android_desc.workspace_root = "/workspace".into();
    android_desc.descriptor_digest =
        microcrab_host_protocol::descriptor_fingerprint(&android_desc).unwrap();
    for (bad_flavor, expected_code) in [
        (Some(HostFlavor::BrowserSandbox), "binding_mismatch"),
        (Some(HostFlavor::RetiredChatOnly), "unsupported_flavor"),
    ] {
        let (sender, _rx) = tokio::sync::mpsc::channel(1);
        assert_eq!(
            manager
                .attach_conversation(
                    &owner,
                    "bad",
                    Attach {
                        force_takeover: false,
                        conversation_id: android_id.clone(),
                        descriptor: android_desc.clone(),
                        lease_generation: "lease-bad".into(),
                        host_flavor: bad_flavor,
                    },
                    sender,
                    manager.next_connection_generation(),
                )
                .await
                .unwrap_err()
                .code,
            expected_code
        );
    }

    // Valid Android Sandbox attaches cleanly and reports host_flavor: "android_sandbox".
    let generation = manager.next_connection_generation();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(64);
    let responder_manager = manager.clone();
    let responder_owner = owner.clone();
    let responder_id = android_id.clone();
    let responder = tokio::spawn(async move {
        while let Some(frame) = receiver.recv().await {
            let reply = match frame {
                HostFrame::Request {
                    request_id,
                    operation_id,
                    method: HostRequest::Recovery,
                    ..
                } => HostFrame::Response {
                    request_id,
                    operation_id,
                    result: Ok(json!([])),
                },
                HostFrame::Ping { lease_generation } => HostFrame::Pong { lease_generation },
                _ => panic!("unexpected frame during android_sandbox attach"),
            };
            if responder_manager
                .receive_conversation_host(
                    &responder_owner,
                    "android-primary",
                    &responder_id,
                    generation,
                    reply,
                )
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let attached = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        manager.attach_conversation(
            &owner,
            "android-primary",
            Attach {
                force_takeover: false,
                conversation_id: android_id.clone(),
                descriptor: android_desc.clone(),
                lease_generation: format!("lease-{generation}"),
                host_flavor: Some(HostFlavor::AndroidSandbox),
            },
            sender,
            generation,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(attached["ready"], true);
    assert_eq!(attached["attached"], true);
    assert_eq!(attached["host_flavor"], "android_sandbox");
    assert_eq!(attached["readiness"]["host_flavor"], "android_sandbox");
    assert!(
        manager
            .conversation_host(&owner.owner, &android_id)
            .await
            .is_ok()
    );

    // Reverse cross-flavor rejection: browser_sandbox cannot be rebound as android_sandbox.
    let browser_id = uuid::Uuid::new_v4().to_string();
    let browser_ws = uuid::Uuid::new_v4().to_string();
    manager
        .conversation_scope(&owner.owner, binding(&browser_id, &device, &browser_ws))
        .await
        .unwrap();
    let mut browser_as_android = binding(&browser_id, &device, &browser_ws);
    browser_as_android.host_flavor = Some(HostFlavor::AndroidSandbox);
    assert_eq!(
        manager
            .conversation_scope(&owner.owner, browser_as_android)
            .await
            .unwrap_err()
            .code,
        "binding_mismatch"
    );

    // Projected session metadata exposes host_flavor: "android_sandbox".
    let record = crate::storage::domain::SessionRecord {
        version: 1,
        id: android_id.clone(),
        owner: owner.owner.clone(),
        title: "Android session".into(),
        project_id: None,
        project_root: "/workspace".into(),
        agent: None,
        mode: None,
        model_selection: None,
        auto_compaction: None,
        prompt_config: None,
        pending_resolution: None,
        permissions: vec![],
        review: false,
        revision: 1,
        archived: false,
        created_at_ms: 1,
        updated_at_ms: 2,
    };
    let meta = super::super::super::view::session(&manager, &record, Some("test"), "idle");
    assert_eq!(meta["host_flavor"], "android_sandbox");

    manager.close().await.unwrap();
    responder.abort();
    let _ = responder.await;

    // Restart preserves Android Sandbox pin and immutability.
    let reopened = Manager::new(configuration).await.unwrap();
    let reopened_scope = reopened
        .conversation_scope(&owner.owner, binding(&android_id, &device, &workspace))
        .await
        .unwrap();
    assert_eq!(reopened_scope, scope);
    let mut reopen_as_browser = binding(&android_id, &device, &workspace);
    reopen_as_browser.host_flavor = Some(HostFlavor::BrowserSandbox);
    assert_eq!(
        reopened
            .conversation_scope(&owner.owner, reopen_as_browser)
            .await
            .unwrap_err()
            .code,
        "binding_mismatch"
    );
    let meta_after = super::super::super::view::session(&reopened, &record, Some("test"), "idle");
    assert_eq!(meta_after["host_flavor"], "android_sandbox");
    reopened.close().await.unwrap();
}
