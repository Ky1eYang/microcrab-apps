//! Maintained native Component composition gate for explicit persistent child re-entry.
use super::*;
use microcrab_host_api::{FsApi, HostAPI, HostInfo, NetApi, ProcessApi, ShellApi, ToolError};
struct ChatHost;
impl ProcessApi for ChatHost {}
impl FsApi for ChatHost {}
impl NetApi for ChatHost {}
impl ShellApi for ChatHost {}
impl HostAPI for ChatHost {}
impl Host for ChatHost {
    fn info(&self) -> Result<HostInfo, ToolError> {
        let descriptor: Value = serde_json::from_str(include_str!(
            "../host_tests/fixtures/chat-only-host-descriptor.json"
        ))
        .unwrap();
        Ok(serde_json::from_value(descriptor["descriptor"]["info"].clone()).unwrap())
    }
}
struct DelegateOnce(std::sync::atomic::AtomicBool);
#[async_trait::async_trait]
impl microcrab_session::Client for DelegateOnce {
    async fn complete(
        &self,
        _: &Content,
        _: &dyn Auditor,
        _: &dyn VariableView,
        _: CancellationToken,
    ) -> Result<Response, microcrab_generate_transport::Error> {
        Ok(Response {
            content: "maintained Both child answer".into(),
            tool_calls: if self.0.swap(false, Ordering::AcqRel) {
                vec![microcrab_protocol::ToolCall {
                    id: "native-delegate".into(),
                    name: "delegate".into(),
                    arguments: serde_json::json!({"target":"universal","mode":"execute","input":"focused persistent work"}),
                    provider_metadata: None,
                }]
            } else {
                vec![]
            },
            provider_metadata: None,
            usage: Usage::default(),
        })
    }
}
#[cfg(feature = "storage-file")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires root-built Universal Component path in MICROCRAB_TEST_UNIVERSAL_COMPONENT"]
async fn maintained_native_both_child_restores_via_manager_entry_without_replaying_delegate() {
    tokio::time::timeout(std::time::Duration::from_secs(30),async {
        let component=std::env::var("MICROCRAB_TEST_UNIVERSAL_COMPONENT").expect("root-built Universal Component path");
        let (base,_root)=manager(Arc::new(DelegateOnce(std::sync::atomic::AtomicBool::new(false))),"file").await;
        let mut config=base.config.clone();base.close().await.unwrap();drop(base);
        config.agent=Some(serde_json::from_value(serde_json::json!({"path":component})).unwrap());
        config.session_defaults.permissions=Some(serde_json::from_value(serde_json::json!([{"tool":{"kind":"exact","value":"delegate"},"args":[],"action":"allow"}])).unwrap());
        let manager=Manager::initialize_test(config.clone(),Arc::new(ChatHost),Some(Arc::new(DelegateOnce(std::sync::atomic::AtomicBool::new(true)))),true).await.unwrap();
        let principal=Principal::for_test("owner");
        let created=manager.command(&principal,&command("session.create",None,serde_json::json!({"project_id":"project","agent":"universal","mode":"execute","operation_id":uuid::Uuid::new_v4().to_string()}))).await.unwrap();
        let id=created["id"].as_str().unwrap().to_owned();
        let record = manager.record("owner", &id).await.unwrap();
        let parent = crate::manager::agent_init::open_with_test_executor(&manager, &record).await;
        manager.command(&principal,&command("turn.submit",Some(&id),serde_json::json!({"operation_id":uuid::Uuid::new_v4().to_string(),"input":microcrab_session::SessionInput::text("delegate persistent work")}))).await.unwrap();
        if let Some(driver)=parent.worker.lock().await.take() {driver.await.unwrap();}
        let mut changes=parent.session.executions().subscribe();
        let (child_id,child)=loop {
            let row=parent.session.execution_snapshots().into_iter().find(|row|row.tool=="delegate").expect("real canonical delegate admitted");
            if let Some(binding)=&row.delegate_child && let Ok(child)=parent.session.inspect_child(&binding.session_id,"universal") {break (binding.session_id.clone(),child);}
            assert!(row.status.is_pending(),"delegate failed before child publication: {:?}",row.failure);
            changes.changed().await.unwrap();
        };
        let mut activity=child.subscribe_activity();while activity.borrow().outcome_sequence<1 {activity.changed().await.unwrap();}
        let identity=child.communication_identity().unwrap();
        assert!(parent.session.child_accepts_user_input(&child_id).unwrap());
        manager.close().await.unwrap();drop(child);drop(parent);drop(manager);
        let manager=Manager::initialize_test(config,Arc::new(ChatHost),Some(Arc::new(DelegateOnce(std::sync::atomic::AtomicBool::new(false)))),true).await.unwrap();
        let readonly=manager.command(&principal,&command(commands::SESSION_CHILD,Some(&id),serde_json::json!({"child_id":child_id}))).await.unwrap();
        assert_eq!(readonly["agent_id"],serde_json::to_value(&identity.agent_id).unwrap());assert_eq!(readonly["accepts_user_input"],false);
        assert!(!manager.registry.lock().unwrap().contains_key(&id),"inspection must not activate parent or child");
        let _reopened=crate::manager::agent_init::open_with_test_executor(&manager,&manager.record("owner",&id).await.unwrap()).await;
        let entered=manager.command(&principal,&command("child.enter",Some(&id),serde_json::json!({"child_id":child_id}))).await.unwrap();
        assert_eq!(entered["agent_id"],readonly["agent_id"]);assert_eq!(entered["interaction"],"persistent");assert_eq!(entered["current_role"],"both");assert_eq!(entered["accepts_user_input"],true);
        let again=manager.command(&principal,&command("child.enter",Some(&id),serde_json::json!({"child_id":child_id}))).await.unwrap();assert_eq!(entered,again,"duplicate entry uses the same endpoint without reopening Journal");
        let operation=uuid::Uuid::new_v4().to_string();
        let accepted=manager.command(&principal,&command("child.turn.submit",Some(&id),serde_json::json!({"child_id":child_id,"operation_id":operation,"input":microcrab_session::SessionInput::text("explicit fresh child turn")}))).await.unwrap();
        assert_eq!(accepted["status"],"accepted");
        let parent=manager.active(manager.record("owner",&id).await.unwrap(),true).await.unwrap();
        {let mut drivers=parent.child_drivers.lock().await;while let Some(result)=drivers.join_next().await {result.unwrap().unwrap();}}
        let observed=manager.command(&principal,&command("child.turn.get",Some(&id),serde_json::json!({"child_id":child_id,"operation_id":operation}))).await.unwrap();assert_eq!(observed["status"],"completed");
        assert_eq!(parent.session.inspect_child(&child_id,"universal").unwrap().communication_identity().unwrap(),identity);
        assert!(!parent.session.executions().has_pending(),"entry does not revive the old delegate Job");
        manager.close().await.unwrap();
    }).await.expect("native Manager child re-entry gate finishes");
}

#[cfg(feature = "storage-file")]
use crate::manager::typed_agent_fixture;

#[cfg(feature = "storage-file")]
fn server_collab_component_bytes() -> Vec<u8> {
    fn hex_escape(s: &str) -> String {
        s.bytes().map(|b| format!("\\{b:02x}")).collect()
    }
    let catalog = serde_json::json!([{
        "name": "collab-agent",
        "modes": [{"name": "execute", "role": "both"}],
        "variables": {"rules": [], "hints": []},
        "tools": [],
        "collaboration_events": ["child-created", "child-turn-settled", "child-closed"],
    }])
    .to_string();
    let escaped_catalog = hex_escape(&catalog);
    let ok_str = hex_escape("ok");
    let script_src = r#"state::session_id() + ".log""#;
    let escaped_script = hex_escape(script_src);
    let p0 = hex_escape("child-created:");
    let p1 = hex_escape("child-turn-settled:");
    let p2 = hex_escape("child-closed:");
    let s_nl = hex_escape("\n");

    let wat = format!(
        r#"(component
      (import "microcrab:host/host-info@0.2.0" (instance $host
        (type $code (enum "absent" "unavailable" "rejected" "cancelled"))
        (export "communication-error-code" (type $code_public (eq $code)))
        (type $error (record (field "code" $code_public) (field "message" string)))
        (export "communication-error" (type $error_public (eq $error)))
        (export "host-info" (func (result (result string (error $error_public)))))))
      (alias export $host "host-info" (func $host_info))
      (import "microcrab:session/session@0.6.0" (instance $session
        (type $err_code_raw (enum "absent" "unavailable" "denied" "invalid-argument" "limit" "cancelled" "script-error"))
        (export "error-code" (type $err_code (eq $err_code_raw)))
        (type $err_raw (record (field "code" $err_code) (field "message" string)))
        (export "session-error" (type $serr (eq $err_raw)))
        (export "eval-rhai" (func (param "script" string) (param "args-json" (option string)) (result (result string (error $serr)))))))
      (alias export $session "eval-rhai" (func $eval))
      (import "microcrab:host/types@0.2.0" (instance $types
        (type $category (enum "not-found" "permission" "timeout" "cancelled" "conflict" "unsupported" "io"))
        (export "error-category" (type $category_public (eq $category)))
        (type $error (record (field "category" $category_public) (field "retryable" bool) (field "message" string)))
        (export "host-error" (type (eq $error)))))
      (alias export $types "host-error" (type $host_error))
      (import "microcrab:host/fs@0.2.0" (instance $fs
        (alias outer 1 $host_error (type $error))
        (export "host-error" (type $error_public (eq $error)))
        (export "atomic-write" (func (param "path" string) (param "data" (list u8))
          (result (result (error $error_public)))))))
      (alias export $fs "atomic-write" (func $atomic_write))

      (core module $storage
        (memory (export "memory") 4)
        (global $heap (mut i32) (i32.const 65536))
        (func (export "realloc") (param i32 i32 i32 i32) (result i32)
          (local $old i32)
          global.get $heap local.get 2 i32.const 1 i32.sub i32.add
          i32.const 0 local.get 2 i32.sub i32.and local.tee $old
          local.get 3 i32.add global.set $heap local.get $old))
      (core instance $memory (instantiate $storage))
      (core func $lower_info (canon lower (func $host_info)
        (memory (core memory $memory "memory")) (realloc (core func $memory "realloc"))))
      (core func $lower_eval (canon lower (func $eval)
        (memory (core memory $memory "memory")) (realloc (core func $memory "realloc"))))
      (core func $lower_write (canon lower (func $atomic_write)
        (memory (core memory $memory "memory")) (realloc (core func $memory "realloc"))))

      (core module $code
        (import "memory" "memory" (memory 4))
        (import "host" "info" (func $host_info (param i32)))
        (data (i32.const 1024) "{escaped_catalog}")
        (data (i32.const 2048) "{ok_str}")
        (func $ok (param $ptr i32) (param $len i32) (result i32)
          i32.const 0 i32.const 0 i32.store8
          i32.const 4 local.get $ptr i32.store
          i32.const 8 local.get $len i32.store
          i32.const 0)
        (func (export "describe") (param i32 i32) (result i32)
          i32.const 64 call $host_info
          i32.const 1024 i32.const {catalog_len} call $ok)
        (func (export "invoke") (param i32 i32 i32 i32 i32 i32) (result i32)
          i32.const 2048 i32.const 2 call $ok))

      (core instance $functions (export "info" (func $lower_info)))
      (core instance $instance (instantiate $code
        (with "memory" (instance $memory)) (with "host" (instance $functions))))
      (func (export "describe") (param "host-info" string) (result (result string (error string)))
        (canon lift (core func $instance "describe") (memory (core memory $memory "memory"))
          (realloc (core func $memory "realloc"))))
      (func (export "invoke") (param "host-info" string) (param "name" string) (param "arguments" string)
        (result (result string (error string)))
        (canon lift (core func $instance "invoke") (memory (core memory $memory "memory"))
          (realloc (core func $memory "realloc"))))

      (type $col_turn_outcome (enum "completed" "cancelled" "failed"))
      (type $col_opt_str (option string))
      (type $col_opt_u64 (option u64))
      (type $col_child_created (record
        (field "operation-id" string)
        (field "child-session-id" string)
        (field "child-agent-id" $col_opt_str)
        (field "target-agent" string)
        (field "mode" $col_opt_str)
        (field "interaction" string)))
      (type $col_child_turn_settled (record
        (field "operation-id" string)
        (field "child-session-id" string)
        (field "child-agent-id" $col_opt_str)
        (field "target-agent" string)
        (field "execution-id" u64)
        (field "turn-id" $col_opt_u64)
        (field "outcome" $col_turn_outcome)))
      (type $col_child_closed (record
        (field "operation-id" string)
        (field "child-session-id" string)
        (field "child-agent-id" $col_opt_str)
        (field "target-agent" string)
        (field "cleanup-ok" bool)))
      (type $col_peer_edge_changed (record
        (field "operation-id" string)
        (field "source-agent-id" string)
        (field "peer-agent-id" string)
        (field "connected" bool)
        (field "bidirectional" bool)))
      (type $col_message_received (record
        (field "operation-id" string)
        (field "sender-agent-id" $col_opt_str)
        (field "relation" $col_opt_str)
        (field "ordinal" u64)))
      (type $col_event (variant
        (case "child-created" $col_child_created)
        (case "child-turn-settled" $col_child_turn_settled)
        (case "child-closed" $col_child_closed)
        (case "peer-edge-changed" $col_peer_edge_changed)
        (case "message-received" $col_message_received)))
      (type $col_failure (record (field "code" string) (field "message" string)))
      (type $col_result (result (error $col_failure)))
      (core func $col_return (canon task.return (result $col_result)
        (memory (core memory $memory "memory")) string-encoding=utf8))
      (core module $col_module
        (import "env" "memory" (memory 4))
        (import "env" "eval" (func $eval (param i32 i32 i32 i32 i32 i32)))
        (import "env" "write" (func $write (param i32 i32 i32 i32 i32)))
        (import "env" "return" (func $return (param i32 i32 i32 i32 i32)))
        (global $log_len (mut i32) (i32.const 0))
        (data (i32.const 28000) "{escaped_script}")
        (data (i32.const 28500) "{p0}")
        (data (i32.const 28520) "{p1}")
        (data (i32.const 28540) "{p2}")
        (data (i32.const 28660) "{s_nl}")
        (func $append_bytes (param $dst i32) (param $src i32) (param $len i32) (result i32)
          (if (local.get $len)
            (then (memory.copy (local.get $dst) (local.get $src) (local.get $len))))
          (i32.add (local.get $dst) (local.get $len)))
        (func (export "on-collaboration")
          (param $tag i32)
          (param $op_ptr i32) (param $op_len i32)
          (param $p2 i32) (param $p3 i32) (param $p4 i32)
          (param $p5 i32) (param $p6 i32) (param $p7 i32)
          (param $p8 i64) (param $p9 i64)
          (param $p10 i32)
          (param $p11 i64)
          (param $p12 i32) (param $p13 i32)
          (local $cursor i32)
          (local.set $cursor (i32.add (i32.const 32768) (global.get $log_len)))
          (if (i32.eq (local.get $tag) (i32.const 0))
            (then
              (local.set $cursor (call $append_bytes (local.get $cursor) (i32.const 28500) (i32.const 14)))
              (local.set $cursor (call $append_bytes (local.get $cursor) (local.get $op_ptr) (local.get $op_len)))))
          (if (i32.eq (local.get $tag) (i32.const 1))
            (then
              (local.set $cursor (call $append_bytes (local.get $cursor) (i32.const 28520) (i32.const 19)))
              (local.set $cursor (call $append_bytes (local.get $cursor) (local.get $op_ptr) (local.get $op_len)))))
          (if (i32.eq (local.get $tag) (i32.const 2))
            (then
              (local.set $cursor (call $append_bytes (local.get $cursor) (i32.const 28540) (i32.const 13)))
              (local.set $cursor (call $append_bytes (local.get $cursor) (local.get $op_ptr) (local.get $op_len)))))
          (local.set $cursor (call $append_bytes (local.get $cursor) (i32.const 28660) (i32.const 1)))
          (global.set $log_len (i32.sub (local.get $cursor) (i32.const 32768)))
          (call $eval
            (i32.const 28000) (i32.const {script_len})
            (i32.const 0) (i32.const 0) (i32.const 0)
            (i32.const 27800))
          (if (i32.load8_u (i32.const 27800)) (then unreachable))
          (call $write
            (i32.add (i32.load (i32.const 27804)) (i32.const 1))
            (i32.sub (i32.load (i32.const 27808)) (i32.const 2))
            (i32.const 32768) (global.get $log_len)
            (i32.const 27900))
          (if (i32.load8_u (i32.const 27900)) (then unreachable))
          (call $return (i32.const 0) (i32.const 0) (i32.const 0) (i32.const 0) (i32.const 0))))
      (core instance $col_env
        (export "memory" (memory $memory "memory"))
        (export "eval" (func $lower_eval))
        (export "write" (func $lower_write))
        (export "return" (func $col_return)))
      (core instance $col_core (instantiate $col_module (with "env" (instance $col_env))))
      (type $col_func (func async (param "event" $col_event) (result $col_result)))
      (func $col_on (type $col_func)
        (canon lift (core func $col_core "on-collaboration")
          (memory (core memory $memory "memory"))
          (realloc (core func $memory "realloc"))
          string-encoding=utf8 async))
      (instance $col_inst
        (export "child-turn-outcome" (type $col_turn_outcome))
        (export "child-created-event" (type $col_child_created))
        (export "child-turn-settled-event" (type $col_child_turn_settled))
        (export "child-closed-event" (type $col_child_closed))
        (export "peer-edge-changed-event" (type $col_peer_edge_changed))
        (export "message-received-event" (type $col_message_received))
        (export "collaboration-event" (type $col_event))
        (export "failure" (type $col_failure))
        (export "on-collaboration" (func $col_on)))
      (export "microcrab:agent/collaboration@0.13.2" (instance $col_inst)))"#,
        catalog_len = catalog.len(),
        script_len = script_src.len(),
    );
    typed_agent_fixture::component(&wat, &catalog)
}

#[cfg(feature = "storage-file")]
#[test]
fn server_parent_child_flow_delivers_collaboration_lifecycle_events() {
    std::thread::Builder::new()
        .name("server-child-lifecycle-test".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(16 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap()
                .block_on(server_parent_child_flow_delivers_collaboration_lifecycle_events_inner())
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "storage-file")]
async fn server_parent_child_flow_delivers_collaboration_lifecycle_events_inner() {
    struct ServerCollabClient(std::sync::atomic::AtomicBool);
    #[async_trait::async_trait]
    impl microcrab_session::Client for ServerCollabClient {
        async fn complete(
            &self,
            _: &Content,
            _: &dyn Auditor,
            _: &dyn VariableView,
            _: CancellationToken,
        ) -> Result<Response, microcrab_generate_transport::Error> {
            Ok(Response {
                content: "server collab answer".into(),
                tool_calls: if self.0.swap(false, Ordering::AcqRel) {
                    vec![microcrab_protocol::ToolCall {
                        id: "server-delegate".into(),
                        name: "delegate".into(),
                        arguments: serde_json::json!({
                            "action": "start",
                            "target": "collab-agent",
                            "mode": "execute",
                            "input": "child work",
                            "interaction": "persistent"
                        }),
                        provider_metadata: None,
                    }]
                } else {
                    vec![]
                },
                provider_metadata: None,
                usage: Usage::default(),
            })
        }
    }

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let host_dir = tempfile::tempdir().unwrap();
        let wasm_path = host_dir.path().join("collab.wasm");
        std::fs::write(&wasm_path, server_collab_component_bytes()).unwrap();
        let fs_host = Arc::new(
            microcrab_host_native::NativeHost::new_filesystem(host_dir.path(), Default::default())
                .unwrap(),
        );
        let (base, _root) = manager(
            Arc::new(ServerCollabClient(std::sync::atomic::AtomicBool::new(
                false,
            ))),
            "file",
        )
        .await;
        let mut config = base.config.clone();
        base.close().await.unwrap();
        drop(base);
        config.agent =
            Some(serde_json::from_value(serde_json::json!({"path": wasm_path})).unwrap());
        config.session_defaults.permissions = Some(
            serde_json::from_value(serde_json::json!([{
                "tool": {"kind": "exact", "value": "delegate"},
                "args": [],
                "action": "allow"
            }]))
            .unwrap(),
        );
        let manager = Manager::initialize_test(
            config,
            fs_host,
            Some(Arc::new(ServerCollabClient(
                std::sync::atomic::AtomicBool::new(true),
            ))),
            true,
        )
        .await
        .unwrap();
        let principal = Principal::for_test("owner");
        let created = manager
            .command(
                &principal,
                &command(
                    "session.create",
                    None,
                    serde_json::json!({
                        "project_id": "project",
                        "agent": "collab-agent",
                        "mode": "execute",
                        "operation_id": uuid::Uuid::new_v4().to_string()
                    }),
                ),
            )
            .await
            .unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        let record = manager.record("owner", &id).await.unwrap();
        let parent = crate::manager::agent_init::open_with_test_executor(&manager, &record).await;
        manager
            .command(
                &principal,
                &command(
                    "turn.submit",
                    Some(&id),
                    serde_json::json!({
                        "operation_id": uuid::Uuid::new_v4().to_string(),
                        "input": microcrab_session::SessionInput::text("delegate server child")
                    }),
                ),
            )
            .await
            .unwrap();
        if let Some(driver) = parent.worker.lock().await.take() {
            driver.await.unwrap();
        }
        let mut changes = parent.session.executions().subscribe();
        let (child_id, child) = loop {
            let row = parent
                .session
                .execution_snapshots()
                .into_iter()
                .find(|row| row.tool == "delegate")
                .expect("delegate row admitted");
            if let Some(binding) = &row.delegate_child
                && let Ok(child) = parent
                    .session
                    .inspect_child(&binding.session_id, "collab-agent")
            {
                break (binding.session_id.clone(), child);
            }
            assert!(
                row.status.is_pending(),
                "delegate failed: {:?}",
                row.failure
            );
            changes.changed().await.unwrap();
        };
        let mut activity = child.subscribe_activity();
        while activity.borrow().outcome_sequence < 1 {
            activity.changed().await.unwrap();
        }
        let inspected = manager
            .command(
                &principal,
                &command(
                    commands::SESSION_CHILD,
                    Some(&id),
                    serde_json::json!({"child_id": child_id}),
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            inspected["agent_id"],
            serde_json::to_value(child.communication_identity().unwrap().agent_id).unwrap()
        );
        drop(child);
        drop(parent);
        manager.close().await.unwrap();

        let parent_log = std::fs::read_to_string(host_dir.path().join(format!("{id}.log")))
            .expect("parent server collaboration log written");
        assert!(
            parent_log.contains("child-created:")
                && parent_log.contains("child-turn-settled:")
                && parent_log.contains("child-closed:"),
            "expected all three child lifecycle facts in server log, got:\n{parent_log}"
        );
    })
    .await
    .expect("server collaboration lifecycle test finishes");
}
