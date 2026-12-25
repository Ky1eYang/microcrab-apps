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
    assert!(scan_error().await.contains("conversation flavor grant differs"));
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
