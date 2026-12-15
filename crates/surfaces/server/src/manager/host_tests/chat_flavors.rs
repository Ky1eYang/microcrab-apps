//! Flavor admission, restoration and cross-language Host identity contract.
use super::super::super::conversation_flavors::HostFlavor;
use super::*;

fn golden() -> Value {
    serde_json::from_str(include_str!("fixtures/chat-only-host-descriptor.json")).unwrap()
}
#[test]
fn frontend_chat_descriptor_matches_rust_typed_canonical_bytes() {
    let fixture = golden();
    let descriptor: HostDescriptor = serde_json::from_value(fixture["descriptor"].clone()).unwrap();
    assert_eq!(
        microcrab_host_protocol::descriptor_fingerprint(&descriptor).unwrap(),
        fixture["digest"]
    );
    let mut canonical = descriptor.clone();
    canonical.bridge_instance_id.clear();
    canonical.descriptor_digest.clear();
    assert_eq!(
        serde_json::to_string(&canonical).unwrap(),
        fixture["canonical"]
    );
    assert!(
        microcrab_host_protocol::descriptor_matches_pin(
            &descriptor,
            descriptor.descriptor_digest.as_str()
        )
        .unwrap()
    );
}

#[tokio::test]
async fn immutable_chat_flavor_precedes_attach_and_survives_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut configuration = config(root.path());
    configuration.storage = crate::config::Storage::File;
    crate::project::seed_test_projects(&configuration.data_dir, json!([]));
    let manager = Manager::new(configuration.clone()).await.unwrap();
    let owner = Principal::for_test("owner");
    let id = uuid::Uuid::new_v4().to_string();
    let browser = uuid::Uuid::new_v4().to_string();
    let workspace = uuid::Uuid::new_v4().to_string();
    let mut params = binding(&id, &browser, &workspace);
    params.host_flavor = Some(HostFlavor::ChatOnly);
    let scope = manager
        .conversation_scope(&owner.owner, params)
        .await
        .unwrap();
    let wire = serde_json::to_value(&scope).unwrap();
    assert_eq!(wire["host_flavor"], "chat_only");
    assert_eq!(wire["scope_kind"], "conversation");
    assert_eq!(
        manager.conversation_flavors.get(&owner.owner, &id),
        Some(HostFlavor::ChatOnly)
    );
    assert!(
        manager
            .pins
            .conversation_grant(&id)
            .await
            .unwrap()
            .is_some()
    );
    let pin = manager.pins.conversation(&id).await.unwrap().unwrap();
    assert_eq!(pin.workspace_root, "/chat");
    assert_eq!(wire["server_owned"], true);
    let host = manager.conversation_host(&owner.owner, &id).await.unwrap();
    assert!(host.capabilities().supported_operations.is_empty());
    assert!(host.tool_capabilities().is_empty());
    assert!(host.info().unwrap().capabilities.is_empty());
    let again = manager.conversation_host(&owner.owner, &id).await.unwrap();
    assert!(Arc::ptr_eq(&host, &again));
    assert!(manager.conversation_routes.lock().await.get(&id).is_none());
    let mut switched = binding(&id, &browser, &workspace);
    switched.host_flavor = Some(HostFlavor::BrowserSandbox);
    assert_eq!(
        manager
            .conversation_scope(&owner.owner, switched)
            .await
            .unwrap_err()
            .code,
        "binding_mismatch"
    );
    let (sender, _receiver) = tokio::sync::mpsc::channel(1);
    let error = manager
        .attach_conversation(
            &owner,
            "execution",
            Attach {
                force_takeover: false,
                conversation_id: id.clone(),
                descriptor: browser_descriptor(&browser, &workspace),
                lease_generation: "lease".into(),
                host_flavor: Some(HostFlavor::ChatOnly),
            },
            sender,
            manager.next_connection_generation(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "binding_mismatch");
    let mut descriptor: HostDescriptor =
        serde_json::from_value(golden()["descriptor"].clone()).unwrap();
    descriptor.host_id = browser.clone();
    descriptor.workspace_id = workspace.clone();
    descriptor.descriptor_digest =
        microcrab_host_protocol::descriptor_fingerprint(&descriptor).unwrap();
    let (_, responder) = attach(&manager, &owner, &id, "chat", descriptor).await;
    let record: microcrab_storage::SessionRecord = serde_json::from_value(json!({
        "version":1,"id":id,"owner":owner.owner,"title":"Chat","project_id":null,"project_root":"/chat",
        "agent":null,"mode":null,"permissions":[],"review":false,"revision":0,"archived":false,"created_at_ms":1,"updated_at_ms":1
    })).unwrap();
    let projected = super::super::super::view::session(&manager, &record, "model", "idle");
    assert_eq!(projected["host_flavor"], "chat_only");
    let mut unrelated = record.clone();
    unrelated.id = uuid::Uuid::new_v4().to_string();
    assert!(
        super::super::super::view::session(&manager, &unrelated, "model", "idle")
            .get("host_flavor")
            .is_none()
    );
    manager.close().await.unwrap();
    responder.abort();
    let _ = responder.await;
    let reopened = Manager::new(configuration).await.unwrap();
    assert_eq!(
        reopened
            .conversation_scope(&owner.owner, binding(&id, &browser, &workspace))
            .await
            .unwrap(),
        scope
    );
    reopened.close().await.unwrap();
}

struct AnswerClient;
#[async_trait::async_trait]
impl microcrab_session::Client for AnswerClient {
    async fn complete(
        &self,
        _content: &microcrab_generate_transport::Content,
        _auditor: &dyn microcrab_auditor::Auditor,
        _variables: &dyn microcrab_auditor::VariableView,
        _cancellation: CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        Ok(microcrab_protocol::Response {
            content: "A complete host-independent answer.".into(),
            tool_calls: vec![],
            usage: Default::default(),
            provider_metadata: None,
        })
    }
}

async fn assert_chat_recovery(
    manager: &Arc<Manager>, owner: &Principal, browser: &str, id: &str,
    create: &microcrab_protocol::application::Command, first: &Value, evidence: Value,
) {
    // A crash after recording intent but before publishing the Session cannot
    // turn a replacement operation into another execution of the same Guest.
    let interrupted = uuid::Uuid::new_v4().to_string();
    let mut scope = binding(&interrupted, &browser, &uuid::Uuid::new_v4().to_string());
    scope.host_flavor = Some(HostFlavor::ChatOnly);
    manager.conversation_scope(&owner.owner, scope).await.unwrap();
    let mut intent = evidence.clone();
    intent["status"] = json!("intent");
    intent["session_id"] = json!(interrupted);
    let initial_op = uuid::Uuid::new_v4().to_string();
    intent["operation_id"] = json!(initial_op);
    intent["call_id"] = json!(format!("resolve:{initial_op}"));
    manager.configuration.compare_exchange(&owner.owner, "session_initial_resolve", &interrupted,
        0, Some(intent.clone())).await.unwrap();
    for operation in [initial_op.clone(), uuid::Uuid::new_v4().to_string()] {
        let retry = command("session.create", json!({
            "conversation_id":interrupted, "agent":"universal", "mode":"execute", "operation_id":operation
        }));
        let err = commands::create(&manager, &owner.owner, &retry).await.unwrap_err();
        assert!(err.message.contains("resolution outcome is unknown"), "{}: {}", err.code, err.message);
    }
    let retained = manager.configuration.get(&owner.owner, "session_initial_resolve", &interrupted)
        .await.unwrap().unwrap();
    assert_eq!(retained.revision, 1);
    assert_eq!(retained.value, Some(intent));
    assert!(manager.directory.get(&owner.owner, &interrupted).await.unwrap().is_none());
    // Reproduce the durable pre-publication state of a Chat Only creation.
    // Looking up its interrupted receipt must preserve the exact component.
    let mut pending = manager.record(&owner.owner, &id).await.unwrap();
    pending.id = interrupted.clone();
    pending.pending_resolution = Some(initial_op.clone());
    pending.prompt_config = None;
    pending.revision = 0;
    let saved = manager.configuration.get(&owner.owner, "session_effective", &id).await.unwrap().unwrap();
    manager.configuration.compare_exchange(&owner.owner, "session_effective", &interrupted, 0, saved.value).await.unwrap();
    let pending = manager.directory.create(pending).await.unwrap();
    let mut receipt = manager.directory.get_operation(&owner.owner, create.params["operation_id"].as_str().unwrap()).await.unwrap().unwrap();
    receipt.session_id = interrupted.clone();
    receipt.id = initial_op.clone();
    receipt.status = "accepted".into();
    receipt.revision = 0;
    receipt.result = Some(json!({"server_instance":"previous","component":first["component"]}));
    let receipt = manager.directory.create_operation(receipt).await.unwrap();
    let observed = commands::reconcile(&manager, receipt).await.unwrap();
    assert_eq!(observed.status, "interrupted");
    assert_eq!(observed.result.unwrap()["component"], first["component"]);
    let snapshot = manager.subscribe(&owner, &interrupted).await.unwrap().snapshot;
    assert_eq!(snapshot["session"]["agent_init_retry_required"], true);
    assert_eq!(snapshot["session"]["accepts_user_input"], false);
    let mut rebuild = command("session.retry_agent_init", json!({
        "operation_id":uuid::Uuid::new_v4().to_string(), "expected_revision":pending.revision
    }));
    rebuild.session_id = Some(interrupted.clone());
    let rebuilt = Box::pin(commands::execute(&manager, &owner, &rebuild)).await.unwrap();
    assert_eq!(rebuilt["session"]["agent_init_retry_required"], false);
    assert_eq!(manager.configuration.get(&owner.owner, "session_initial_resolve", &interrupted).await.unwrap().unwrap().revision, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires root-built Universal component path in MICROCRAB_TEST_UNIVERSAL_COMPONENT"]
async fn maintained_chat_only_server_host_survives_catalog_init_turn_compaction_and_restart_without_browser()
 {
    let root = tempfile::tempdir().unwrap();
    let mut configuration = config(root.path());
    configuration.storage = crate::config::Storage::File;
    configuration.agent = Some(serde_json::from_value(json!({
        "path":std::env::var("MICROCRAB_TEST_UNIVERSAL_COMPONENT").expect("root-built Universal component path"),
        "name":"universal","mode":"execute"
    })).unwrap());
    crate::project::seed_test_projects(&configuration.data_dir, json!([]));
    let manager = Manager::initialize_test(
        configuration.clone(),
        Arc::new(crate::noop::NoopHost),
        Some(Arc::new(AnswerClient)),
        false,
    )
    .await
    .unwrap();
    let owner = Principal::for_test("owner");
    let id = uuid::Uuid::new_v4().to_string();
    let browser = uuid::Uuid::new_v4().to_string();
    let workspace = uuid::Uuid::new_v4().to_string();
    let mut scope = binding(&id, &browser, &workspace);
    scope.host_flavor = Some(HostFlavor::ChatOnly);
    manager
        .conversation_scope(&owner.owner, scope)
        .await
        .unwrap();
    let catalog = Box::pin(commands::execute(
        &manager,
        &owner,
        &command("agent.catalog", json!({"conversation_id":id})),
    ))
    .await
    .unwrap();
    assert_eq!(catalog["items"][0]["name"], "universal");
    assert_eq!(catalog["items"][0]["modes"][0]["role"], "both");
    assert!(catalog["items"][0].get("tools").is_none());
    let create = command(
            "session.create",
            json!({
                "conversation_id":id,"agent":"universal","mode":"execute",
                "operation_id":uuid::Uuid::new_v4().to_string()
            }),
        );
    let first = Box::pin(commands::create(&manager, &owner.owner, &create)).await.unwrap();
    let replay = Box::pin(commands::create(&manager, &owner.owner, &create)).await.unwrap();
    assert_eq!(first, replay);
    let receipt = manager.configuration.get(&owner.owner, "session_initial_resolve", &id)
        .await.unwrap().unwrap();
    assert_eq!(receipt.revision, 2);
    let evidence = receipt.value.unwrap();
    assert_eq!(evidence["status"], "resolved");
    assert_eq!(evidence["operation_id"], create.params["operation_id"]);
    assert_eq!(evidence["subject"]["event"], "resolve");
    assert_eq!(evidence["subject"]["component"], first["component"]);
    assert!(manager.configuration.get("other", "session_initial_resolve", &id).await.unwrap().is_none());
    Box::pin(assert_chat_recovery(&manager, &owner, &browser, &id, &create, &first, evidence)).await;
    let managed = manager
        .active(manager.record(&owner.owner, &id).await.unwrap(), true)
        .await
        .unwrap();
    assert!(managed.session.agent_initialization_complete());
    let record = managed.record.lock().await.clone();
    assert!(Arc::ptr_eq(
        &managed.host,
        &manager.record_host(&record).await.unwrap()
    ));
    let answer = managed.session.submit("hello").await.unwrap();
    assert_eq!(answer.content, "A complete host-independent answer.");
    manager.refresh(&managed).await.unwrap();
    let destination = uuid::Uuid::new_v4().to_string();
    let mut scope = binding(&destination, &browser, &uuid::Uuid::new_v4().to_string());
    scope.host_flavor = Some(HostFlavor::ChatOnly);
    manager.conversation_scope(&owner.owner, scope).await.unwrap();
    let mut fork = command(commands::SESSION_FORK, json!({
        "conversation_id": destination, "operation_id": uuid::Uuid::new_v4().to_string(),
    }));
    fork.session_id = Some(id.clone());
    let created = Box::pin(commands::execute(&manager, &owner, &fork)).await.unwrap();
    assert_eq!(created["id"], destination);
    assert_eq!(created["agent_initialization_deferred"], true);
    assert_eq!(created["agent_init_retry_required"], false);
    let point = manager.inspect_detached_head(&destination).await.unwrap().unwrap();
    assert!(point.checkpoint.recover.state.unstarted_agent_fork());
    assert!(!manager.registry.lock().unwrap().contains_key(&destination));
    let mut open = command(commands::SESSION_OPEN, json!({}));
    open.session_id = Some(destination.clone());
    Box::pin(commands::execute(&manager, &owner, &open)).await.unwrap();
    let forked = manager.active(manager.record(&owner.owner, &destination).await.unwrap(), true).await.unwrap();
    assert!(forked.session.agent_initialization_complete());
    assert_eq!(forked.session.state().agent_init[0].attempt, 1);
    assert!(manager.conversation_routes.lock().await.is_empty());
    managed
        .session
        .compact_with_model("Summarize the conversation.", json!({}))
        .await
        .unwrap();
    assert!(managed.session.compaction().is_some());
    assert!(manager.conversation_routes.lock().await.is_empty());
    manager.close().await.unwrap();
    let restarted = Manager::initialize_test(
        configuration,
        Arc::new(crate::noop::NoopHost),
        Some(Arc::new(AnswerClient)),
        false,
    )
    .await
    .unwrap();
    open.session_id = Some(id.clone());
    Box::pin(commands::execute(&restarted, &owner, &open)).await.unwrap();
    let restored = restarted.active(restarted.record(&owner.owner, &id).await.unwrap(), true).await.unwrap();
    let answer = restored.session.submit("continue").await.unwrap();
    assert_eq!(answer.content, "A complete host-independent answer.");
    assert!(restarted.conversation_routes.lock().await.is_empty());
    restarted.close().await.unwrap();
}
