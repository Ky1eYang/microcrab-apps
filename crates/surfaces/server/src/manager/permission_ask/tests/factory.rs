//! Native dependency assembly executes through the real parent-owned lifecycle.
use super::*;
use microcrab_agent_types::{AgentInfo, AgentMode, AgentRole, Variable};
use microcrab_creator::delegate::{
    NativeChildFactory, NativeDelegateConfig, OwnedDelegateExecutor,
};
use microcrab_session::runtime::BuiltinTool;

/// The parent delegates once; the native child's Model remains responsible for
/// its own effect call. Buffered updates cannot replay the parent assignment.
struct DelegateModel;
#[async_trait]
impl Client for DelegateModel {
    async fn complete(
        &self,
        content: &Content,
        _: &dyn Auditor,
        _: &dyn VariableView,
        _: CancellationToken,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        let delegated = content.items.iter().any(|item| {
            matches!(item, ContentItem::Assistant { tool_calls, .. }
                if tool_calls.iter().any(|call| call.name == "delegate"))
        });
        Ok(Response {
            provider_metadata: None,
            content: "parent turn settled".into(),
            tool_calls: if delegated {
                vec![]
            } else {
                vec![ToolCall {
                    provider_metadata: None,
                    id: "native-child-delegation".into(),
                    name: "delegate".into(),
                    arguments: json!({"target":"child-agent","mode":"execute","input":"run"}),
                }]
            },
            usage: Usage::default(),
        })
    }
}

#[tokio::test]
async fn native_child_factory_injects_callback_and_preserves_child_identity() {
    let (_root, bridge, lease) = setup().await;
    let count = Arc::new(AtomicUsize::new(0));
    let children = microcrab_creator::Children::default();
    let host: Arc<dyn microcrab_host_api::Host> = Arc::new(crate::noop::NoopHost);
    let effect = Arc::new(Effect(count.clone()));
    let catalog = vec![AgentInfo {
        name: "child-agent".into(),
        modes: vec![AgentMode {
            name: "execute".into(),
            description: "Execute one permission-gated fixture effect.".into(),
            prompt: "Run the assigned effect once and report its outcome.".into(),
            role: AgentRole::SubAgent,
            permissions: vec![],
        }],
        tools: vec![],
        variables: Variable::default(),
        prompt_overrides: None,
        lifecycle_events: vec![],
        round_hooks: vec![],
        collaboration_events: vec![],
    }];
    // The issuing parent advertises the child's effect so its independent live
    // ceiling asks rather than denying an unknown tool. Factory and parent share
    // this exact controller, Host and catalog; a copied allowlist is insufficient.
    let runtime = Runtime::new(
        vec![
            ToolRegistration::Builtin(BuiltinTool::Delegate),
            ToolRegistration::Wasm(effect.clone()),
        ],
        bridge.clone(),
    )
    .unwrap();
    let factory = NativeChildFactory::new(NativeDelegateConfig {
        children: children.clone(),
        aggregate: microcrab_creator::UsageLedger::memory().unwrap(),
        client: Arc::new(Model),
        host: host.clone(),
        agent_binding: None,
        wasm: vec![effect],
        external: vec![],
        catalog: catalog.clone(),
        permissions: runtime.permission_controller(),
        limits: Limits::default(),
        lineage: microcrab_creator::delegate::ParentLineageScope::ephemeral("parent"),
        system: None,
        auditors: None,
        journals: None,
    })
    .with_permission_adapter(bridge.clone());
    let parent = Session::builder(
        DelegateModel,
        runtime.with_delegate_executor(Arc::new(OwnedDelegateExecutor::new(
            children.clone(),
            Arc::new(factory),
        ))),
    )
    .session_id("parent")
    .host(host)
    .catalog(catalog)
    .permissions(PermissionConfig {
        overrides: vec![
            serde_json::from_value(json!({
                "tool":{"kind":"exact","value":"delegate"},"action":"allow"
            }))
            .unwrap(),
            serde_json::from_value(json!({
                "tool":{"kind":"exact","value":"effect"},"action":"ask"
            }))
            .unwrap(),
        ],
        review: false,
        ..Default::default()
    })
    .build()
    .unwrap();
    let mut subscription = bridge.hub.subscribe();
    let submitting = parent.clone();
    let task = tokio::spawn(async move {
        submitting
            .submit(SessionInput::text("delegate the effect"))
            .await
            .unwrap();
        let executions = submitting.executions();
        let mut changed = executions.subscribe();
        // A parent Turn result is distinct from the child Turn and its lifetime.
        // Read the committed reply from the actual bounded Buffered execution.
        let (execution_id, child_id) = loop {
            let row = executions
                .snapshot()
                .into_iter()
                .find(|row| row.tool == "delegate");
            if let Some(row) = row {
                if let Some(binding) = row.delegate_child {
                    assert_eq!(binding.target, "child-agent");
                    let page = submitting
                        .read_execution_output(row.execution_id, 0, 16 * 1024)
                        .unwrap();
                    if page.chunks.iter().any(|chunk| {
                        chunk.channel.as_deref() == Some("reply")
                            && chunk.content.lines().any(|line| {
                                serde_json::from_str::<Value>(line).is_ok_and(|reply| {
                                    reply["child_id"] == binding.session_id
                                        && reply["outcome"]["content"] == "done"
                                })
                            })
                    }) {
                        break (row.execution_id, binding.session_id);
                    }
                }
                assert!(
                    row.status.is_pending(),
                    "delegate ended before a committed child reply"
                );
            }
            changed.changed().await.unwrap();
        };
        let child = submitting.inspect_child(&child_id, "child-agent").unwrap();
        assert_eq!(child.kind(), microcrab_session::SessionKind::Delegated);
        assert_eq!(child.state().selected_mode.as_deref(), Some("execute"));
        let relationship = child.parent_relationship().unwrap();
        assert_eq!(relationship.parent_session_id, "parent");
        assert_eq!(relationship.parent_execution_id, execution_id);
        assert_eq!(relationship.target, "child-agent");
        assert_eq!(relationship.mode, "execute");
        assert!(
            executions.get(execution_id).unwrap().status.is_pending(),
            "a completed child Turn remains available until its parent closes it"
        );
        submitting
            .close_child(&child_id, "child-agent")
            .await
            .unwrap();
        while executions.get(execution_id).unwrap().status.is_pending() {
            changed.changed().await.unwrap();
        }
        assert!(
            !child.executions().has_pending(),
            "close acknowledgement includes child effects"
        );
        child_id
    });
    tokio::pin!(task);
    let mut approvals = 0;
    let mut observed_child = None;
    let child_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                result = &mut task => break result.unwrap(),
                notification = subscription.receiver.recv() => {
                    let notification = notification.unwrap();
                    if !matches!(&notification.event, crate::manager::SessionRuntimeEvent::PermissionRequested(_)) {
                        continue;
                    }
                    let row = &notification.event.payload()["request"];
                    assert_eq!(row["parent_session_id"], "parent");
                    let child = row["session_id"].as_str().unwrap();
                    assert_ne!(child, "parent", "the callback identifies the actual delegated Session");
                    if let Some(expected) = &observed_child {
                        assert_eq!(child, expected);
                    } else {
                        observed_child = Some(child.to_owned());
                    }
                    assert_eq!(row["tool"], "effect");
                    assert_eq!(count.load(Ordering::SeqCst), 0, "the effect waits for both independent permission owners");
                    bridge.reply("socket_a", answer(row["request_id"].as_str().unwrap(), &lease, ReplyDecision::Allow)).await.unwrap();
                    approvals += 1;
                }
            }
        }
    })
    .await
    .expect("native delegation, shared permission replies and acknowledged child close must settle");
    assert!(
        approvals >= 1,
        "child uses the installed shared interaction adapter"
    );
    assert_eq!(observed_child.as_deref(), Some(child_id.as_str()));
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "the admitted child effect executes exactly once"
    );
    assert_eq!(bridge.snapshot().await["requests"], json!([]));
    parent.close().await.unwrap();
    children.close().await.unwrap();
}

#[tokio::test]
async fn delegated_auto_allow_ask_and_duplicate_reply_returns_child_identity() {
    struct AutoAllowModel(std::sync::atomic::AtomicBool);
    #[async_trait::async_trait]
    impl Client for AutoAllowModel {
        async fn complete(
            &self,
            _: &Content,
            _: &dyn Auditor,
            _: &dyn VariableView,
            _: CancellationToken,
        ) -> Result<Response, microcrab_generate_transport::Error> {
            Ok(Response {
                provider_metadata: None,
                content: "settled".into(),
                tool_calls: if self.0.swap(false, Ordering::AcqRel) {
                    vec![ToolCall {
                        provider_metadata: None,
                        id: "dlg-call-1".into(),
                        name: "delegate".into(),
                        arguments: json!({
                            "action": "start",
                            "target": "child-agent",
                            "mode": "execute",
                            "input": "hello",
                            "auto_allow": [{"tool": "read"}]
                        }),
                    }]
                } else {
                    vec![]
                },
                usage: Usage::default(),
            })
        }
    }

    let (_root, bridge, lease) = setup().await;
    let children = microcrab_creator::Children::default();
    let host: Arc<dyn microcrab_host_api::Host> = Arc::new(crate::noop::NoopHost);
    let catalog = vec![AgentInfo {
        name: "child-agent".into(),
        modes: vec![AgentMode {
            name: "execute".into(),
            description: "Exec".into(),
            prompt: "Work".into(),
            role: AgentRole::SubAgent,
            permissions: vec![],
        }],
        tools: vec![],
        variables: Variable::default(),
        prompt_overrides: None,
        lifecycle_events: vec![],
        round_hooks: vec![],
        collaboration_events: vec![],
    }];
    let runtime = Runtime::new(
        vec![ToolRegistration::Builtin(BuiltinTool::Delegate)],
        bridge.clone(),
    )
    .unwrap();
    let aggregate = microcrab_creator::UsageLedger::memory().unwrap();
    let factory = NativeChildFactory::new(NativeDelegateConfig {
        children: children.clone(),
        aggregate,
        client: Arc::new(AutoAllowModel(std::sync::atomic::AtomicBool::new(false))),
        host: host.clone(),
        agent_binding: None,
        wasm: vec![],
        external: vec![],
        catalog: catalog.clone(),
        permissions: runtime.permission_controller(),
        limits: Limits::default(),
        lineage: microcrab_creator::delegate::ParentLineageScope::ephemeral("parent"),
        system: None,
        auditors: None,
        journals: None,
    })
    .with_permission_adapter(bridge.clone());
    let parent = Session::builder(
        AutoAllowModel(std::sync::atomic::AtomicBool::new(true)),
        runtime.with_delegate_executor(Arc::new(OwnedDelegateExecutor::new(
            children.clone(),
            Arc::new(factory),
        ))),
    )
    .host(host)
    .catalog(catalog)
    .permissions(PermissionConfig {
        overrides: vec![serde_json::from_value(json!({
            "tool": {"kind": "exact", "value": "delegate"},
            "action": "allow"
        }))
        .unwrap()],
        review: false,
        ..Default::default()
    })
    .session_id("parent")
    .build()
    .unwrap();
    let mut subscription = bridge.hub.subscribe();
    let submitting = parent.clone();
    let mut turn = tokio::spawn(async move {
        submitting.submit(SessionInput::text("go")).await
    });
    let row = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            tokio::select! {
                res = &mut turn => {
                    let ctx = parent.context_snapshot();
                    panic!("turn finished early before permission.requested: {res:?}; context={ctx:?}");
                }
                evt = subscription.receiver.recv() => {
                    let n = evt.unwrap();
                    if matches!(&n.event, crate::manager::SessionRuntimeEvent::PermissionRequested(_)) {
                        break n.event.payload().clone();
                    }
                }
            }
        }
    })
    .await
    .expect("expected permission.requested event");
    assert_eq!(row["request"]["tool"], "delegate");
    assert_eq!(row["request"]["phase"], "waiting_user");
    let req_id = row["request"]["request_id"].as_str().unwrap().to_owned();
    let ok = bridge
        .reply("socket_a", answer(&req_id, &lease, ReplyDecision::Allow))
        .await
        .unwrap();
    assert_eq!(ok["decision"], "allow");
    assert_eq!(ok["duplicate"], false);
    assert!(turn.await.unwrap().is_ok());

    let child_id = parent
        .executions()
        .snapshot()
        .into_iter()
        .find(|r| r.call_id == "dlg-call-1")
        .and_then(|r| r.delegate_child.map(|c| c.session_id))
        .unwrap();
    assert!(!child_id.is_empty());
    let dup = bridge
        .reply(
            "socket_a",
            Reply {
                request_id: req_id,
                lease_id: lease,
                decision: ReplyDecision::Deny,
                user_reason: Some("late deny".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(dup["duplicate"], true);
    assert_eq!(dup["decision"], "allow");
    assert_eq!(dup["tool"], "delegate");
    assert_eq!(dup["call_id"], "dlg-call-1");
    parent.close().await.unwrap();
    children.close().await.unwrap();
}
