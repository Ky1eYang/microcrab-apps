//! Opt-in real-component acceptance; no staged runtime or live services are used.
//!
//! Pass absolute paths to maintained Zig Coding (`MICROCRAB_TEST_ZIG_CODING_COMPONENT`)
//! and Rust Universal (`MICROCRAB_TEST_UNIVERSAL_COMPONENT`). The restore fixture
//! derives a byte-distinct predecessor from Zig Coding in a temporary directory.
//! Run these ignored tests by name with `--ignored --test-threads=1`. NativeHost
//! needs Bash on Unix or PowerShell on Windows. File tools require Linux NativeHost
//! with file version authority.

use super::*;
use crate::config::Agent;
use microcrab_host_native::NativeHost;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, time::Duration};

const DEADLINE: Duration = Duration::from_secs(30);
const OWNER: &str = "owner";
const SOCKET: &str = "coding-acceptance-socket";
const FILE: &str = "acceptance.txt";
const ORIGINAL: &str = "original fixture text\n";
const UPDATED: &str = "updated fixture text\n";
const PATCHED: &str = "patched fixture text\n";
const PATCH_FILE: &str = "patch-added.txt";
const PATCH_ADDED: &str = "added by patch\n";
const SHELL_MARKER: &str = "plan-shell.txt";
const SHELL_TEXT: &str = "approved shell fixture";

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn component(env: &str) -> (Agent, String) {
    let path = PathBuf::from(std::env::var_os(env).unwrap_or_else(|| panic!("set {env}")));
    assert!(path.is_absolute(), "{env} must be an absolute path");
    let bytes = fs::read(&path).unwrap_or_else(|err| panic!("read {env}: {err}"));
    (
        Agent {
            path,
            name: None,
            mode: None,
            restore_only: false,
        },
        digest(&bytes),
    )
}

fn tool_reply(id: &str, tool: &str, arguments: &Value) -> Value {
    json!({
        "choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":id,"type":"function","function":{"name":tool,"arguments":arguments.to_string()}}
        ]},"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}
    })
}

fn stop_reply() -> Value {
    json!({"choices":[{"message":{"role":"assistant","content":"Fixture turn complete"},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_ZIG_CODING_COMPONENT"]
async fn coding_return_child_mounts_its_workspace_references() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(
        workspace.join("AGENTS.md"),
        "# Delegated workspace fixture\n",
    )
    .unwrap();
    let delegate = tool_reply(
        "coding-child",
        "delegate",
        &json!({
            "target": "coding", "mode": "build", "interaction": "return", "input": "child task"
        }),
    );
    let provider = scripted_provider(3, vec![delegate, stop_reply(), stop_reply()]).await;
    let mut config = config(root.path(), &provider, &provider);
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([
            {"id":"project","name":"Project","root":workspace,"owners":[OWNER]}
        ]),
    );
    config.session_defaults.review = Some(false);
    config.session_defaults.permissions = Some(
        serde_json::from_value(json!([
            {"tool":{"kind":"exact","value":"delegate"},"action":"allow"}
        ]))
        .unwrap(),
    );
    let (coding, digest) = component("MICROCRAB_TEST_ZIG_CODING_COMPONENT");
    config.agent = Some(coding);
    let host = Arc::new(NativeHost::new(&workspace, Default::default()).unwrap());
    let owner = Principal::for_test(OWNER);
    let manager = Manager::with_host(config, host).await.unwrap();
    let catalog = catalog(&manager, &owner).await;
    let (id, managed, _) = create_selected(
        &manager,
        &owner,
        catalog_entry(&catalog, "coding", &digest),
        "build",
    )
    .await;
    let mut changed = managed.session.executions().subscribe();
    let operation = submit_scripted_turn(&manager, &owner, &id, "start delegate").await;
    settle_turn(&manager, &managed, &operation).await;
    let row = tokio::time::timeout(DEADLINE, async {
        loop {
            if let Some(row) = managed
                .session
                .execution_snapshots()
                .into_iter()
                .find(|row| row.call_id == "coding-child" && !row.status.is_pending())
            {
                break row;
            }
            changed.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(
        row.status,
        microcrab_session::runtime::execution::ExecutionStatus::Succeeded,
        "{:?}",
        row.failure
    );
    assert!(row.delegate_child.is_some());
    assert!(
        row.output
            .is_some_and(|output| output.bytes > 0 && output.closed)
    );
    manager.close().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_ZIG_CODING_COMPONENT and Linux NativeHost file version authority"]
async fn trajectory_execution_ids_survive_dormant_history() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(workspace.join("a.txt"), "first\n").unwrap();
    fs::write(workspace.join("b.txt"), "second\n").unwrap();
    let calls = [
        ("glob-fixture", "glob", json!({"pattern":"*.txt"})),
        ("read-a", "read", json!({"path":"a.txt"})),
        ("read-b", "read", json!({"path":"b.txt"})),
        ("read-missing", "read", json!({"path":"absent.txt"})),
    ];
    let mut reply = tool_reply(calls[0].0, calls[0].1, &calls[0].2);
    reply["choices"][0]["message"]["tool_calls"] = json!(calls.iter().map(|(id, tool, args)| {
        json!({"id":id,"type":"function","function":{"name":tool,"arguments":args.to_string()}})
    }).collect::<Vec<_>>());
    let provider = scripted_provider(2, vec![reply, stop_reply()]).await;
    let mut config = config(root.path(), &provider, &provider);
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([
            {"id":"project","name":"Project","root":workspace,"owners":[OWNER]}
        ]),
    );
    config.session_defaults.review = Some(false);
    let (coding, digest) = component("MICROCRAB_TEST_ZIG_CODING_COMPONENT");
    config.agent = Some(coding);
    let host = Arc::new(NativeHost::new(&workspace, Default::default()).unwrap());
    let owner = Principal::for_test(OWNER);
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let catalog = catalog(&manager, &owner).await;
    let (id, managed, _) = create_selected(
        &manager,
        &owner,
        catalog_entry(&catalog, "coding", &digest),
        "plan",
    )
    .await;
    let mut events = managed.hub.subscribe();
    let operation = submit_scripted_turn(&manager, &owner, &id, "inspect fixtures").await;
    settle_turn(&manager, &managed, &operation).await;
    let mut live = std::collections::BTreeMap::new();
    while let Ok(envelope) = events.receiver.try_recv() {
        if let super::super::hub::SessionRuntimeEvent::Tool(event) = &envelope.event
            && matches!(event["phase"].as_str(), Some("completed" | "failed"))
        {
            let call = event["call_id"].as_str().unwrap();
            let execution_id = event["execution_id"].as_u64().unwrap();
            let row = managed
                .session
                .execution_snapshots()
                .into_iter()
                .find(|row| row.execution_id.0 == execution_id && row.call_id == call)
                .expect("same actual runtime invocation");
            let status = serde_json::to_value(row.status).unwrap();
            assert_eq!(
                event["phase"],
                if status == "succeeded" {
                    json!("completed")
                } else {
                    status
                },
                "{call}"
            );
            if call == "read-missing" {
                assert_eq!(event["phase"], "failed");
            }
            assert!(
                live.insert(call.to_owned(), event["execution_id"].as_u64().unwrap())
                    .is_none()
            );
        }
    }
    assert_eq!(live.len(), calls.len(), "actual terminal observations");
    assert_eq!(
        live.values()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        calls.len()
    );
    let record = manager.record(OWNER, &id).await.unwrap();
    let params: commands::Messages = serde_json::from_value(json!({"limit":64})).unwrap();
    let assert_page = |page: &Value| {
        let items = page["items"].as_array().unwrap();
        let actual = items
            .iter()
            .flat_map(|item| item["tool_calls"].as_array().into_iter().flatten())
            .map(|call| {
                (
                    call["id"].as_str().unwrap().to_owned(),
                    call["execution_id"].as_u64().unwrap(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(actual, live, "browser call certificates");
        for item in items.iter().filter(|item| item["role"] == "tool") {
            let call = item["call_id"].as_str().unwrap();
            assert_eq!(item["execution_id"], live[call]);
            assert_eq!(item["execution_session_id"], id);
        }
    };
    assert_page(
        &manager
            .inspect_message_page(&record, &params)
            .await
            .unwrap(),
    );
    assert!(
        !serde_json::to_string(&managed.session.messages())
            .unwrap()
            .contains("execution_call_source_id")
    );
    manager.close().await.unwrap();
    drop((managed, manager));
    let reopened = Manager::with_host(config, host).await.unwrap();
    let record = reopened.record(OWNER, &id).await.unwrap();
    assert_page(
        &reopened
            .inspect_message_page(&record, &params)
            .await
            .unwrap(),
    );
    assert!(!reopened.registry.lock().unwrap().contains_key(&id));
    reopened
        .command(&owner, &command("session.open", Some(&id), json!({})))
        .await
        .unwrap();
    assert_page(
        &reopened
            .inspect_message_page(&record, &params)
            .await
            .unwrap(),
    );
    reopened.close().await.unwrap();
}

async fn catalog(manager: &Manager, owner: &Principal) -> Vec<Value> {
    manager
        .command(
            owner,
            &command("agent.catalog", None, json!({"project_id":"project"})),
        )
        .await
        .expect("discover components on the actual NativeHost")["items"]
        .as_array()
        .expect("catalog items")
        .clone()
}

fn catalog_entry<'a>(items: &'a [Value], name: &str, digest: &str) -> &'a Value {
    items
        .iter()
        .find(|item| item["name"] == name && item["component"] == digest)
        .unwrap_or_else(|| panic!("missing catalog entry {name} at SHA-256 {digest}"))
}

fn create_command(agent: &str, mode: &str, digest: &str) -> Command {
    command(
        "session.create",
        None,
        json!({"project_id":"project","agent":agent,"mode":mode,"component":digest,
            "operation_id":uuid::Uuid::new_v4().to_string()}),
    )
}

async fn create_selected(
    manager: &Manager,
    owner: &Principal,
    entry: &Value,
    mode: &str,
) -> (String, Arc<Managed>, String) {
    let agent = entry["name"].as_str().expect("catalog agent name");
    let component = entry["component"].as_str().expect("catalog digest");
    let selected = manager
        .command(owner, &create_command(agent, mode, component))
        .await
        .expect("create Session pinned to exact selected component");
    assert_eq!(selected["component"], component);
    assert_eq!(selected["agent"], agent);
    assert_eq!(selected["configured_mode"], mode);
    assert_eq!(selected["agent_initialization_deferred"], true);
    assert_eq!(selected["agent_init_pending"], true);
    let id = selected["id"].as_str().expect("created Session ID");
    let open = command("session.open", Some(id), json!({}));
    let refused = manager.command(owner, &open).await.unwrap_err();
    assert_eq!(refused.code, "executor_required");
    let lease = bind_ask(manager, owner, id).await;
    let initialized = tokio::time::timeout(DEADLINE, manager.command(owner, &open))
        .await
        .expect("Agent initialization must settle after executor bind")
        .expect("owner opens Session and initializes the component");
    assert_eq!(initialized["session"]["mode"], mode);
    let managed = manager
        .active(manager.record(OWNER, id).await.unwrap(), true)
        .await
        .expect("initialized Session is active");
    assert!(managed.session.agent_initialization_complete());
    assert!(!managed.session.state().agent_initialization_pending);
    (id.to_owned(), managed, lease)
}

async fn submit_scripted_turn(
    manager: &Manager,
    owner: &Principal,
    id: &str,
    call: &str,
) -> String {
    let operation = uuid::Uuid::new_v4().to_string();
    manager
        .command(
            owner,
            &command(
                "turn.submit",
                Some(id),
                json!({"operation_id":operation,"input":microcrab_session::SessionInput::text(call)}),
            ),
        )
        .await
        .unwrap_or_else(|err| panic!("admit {call}: {err:?}"));
    operation
}

async fn query_coding_goal(
    manager: &Manager,
    managed: &Managed,
    owner: &Principal,
    id: &str,
) -> String {
    let status_op = uuid::Uuid::new_v4().to_string();
    let status_res = manager
        .command(
            owner,
            &command(
                "session.slash",
                Some(id),
                json!({
                    "operation_id": status_op,
                    "commands": [{"command": "goal", "raw_args": ""}]
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status_res["status"], "accepted", "{status_res}");
    settle_turn(manager, managed, &status_op).await;
    let receipt = manager
        .directory
        .get_operation(OWNER, &status_op)
        .await
        .unwrap()
        .unwrap();
    receipt.result.unwrap()["slash"]["output"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn settle_turn(manager: &Manager, managed: &Managed, operation: &str) {
    let worker = managed.worker.lock().await.take().expect("turn worker");
    tokio::time::timeout(DEADLINE, worker)
        .await
        .expect("turn must settle")
        .expect("turn worker must not panic");
    assert!(!managed.flags.faulted.load(Ordering::Acquire));
    let receipt = manager
        .directory
        .get_operation(OWNER, operation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        receipt.status, "completed",
        "turn receipt: {:?}",
        receipt.result
    );
}

async fn bind_ask(manager: &Manager, owner: &Principal, id: &str) -> String {
    let tools = manager
        .client_tools(id)
        .await
        .expect("registered Session tool catalog");
    let bound = manager
        .client_tool_command(owner, SOCKET, &command("client_tools.bind", Some(id), json!({
            "client_id":"coding-acceptance", "catalog_digest":tools.snapshot().await.catalog_digest
        })))
        .await
        .expect("bind interactive permission executor");
    bound["lease_id"].as_str().expect("lease ID").to_owned()
}

async fn pending_ask(
    events: &mut super::super::hub::Subscription,
    call: &str,
    tool: &str,
    mode: &str,
) -> Value {
    let request = tokio::time::timeout(DEADLINE, async {
        loop {
            let event = events
                .receiver
                .recv()
                .await
                .expect("live permission event stream");
            if event.event.name() == "permission.requested" {
                break event.event.payload()["request"].clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{mode} {tool} must request approval for {call}"));
    assert_eq!(request["call_id"], call);
    assert_eq!(request["tool"], tool);
    assert_eq!(request["agent"], "coding");
    assert_eq!(request["mode"], mode);
    request
}

async fn decide_ask(
    manager: &Manager,
    owner: &Principal,
    id: &str,
    lease: &str,
    request: &Value,
    decision: &str,
) {
    manager
        .permission_reply(
            owner,
            SOCKET,
            &command(
                "permission.reply",
                Some(id),
                json!({
                    "request_id":request["request_id"], "lease_id":lease, "decision":decision
                }),
            ),
        )
        .await
        .expect("the bound participant can settle the exact pending request");
}

/// The next request must replay the exact tool result to the loopback provider,
/// not merely advance to a scripted assistant message after an unrelated failure.
fn wire_result(provider: &ProviderMock, before: usize, call: &str, tool: &str) -> (Value, Value) {
    let requests = provider.wire.requests.lock().unwrap();
    assert_eq!(requests.len(), before + 2, "provider rounds for {call}");
    let tools = &requests[before].1["tools"];
    assert_eq!(
        requests[before + 1].1["tools"],
        *tools,
        "catalog must stay frozen during the turn"
    );
    assert!(
        tools
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["function"]["name"] == tool),
        "provider did not advertise {tool} for {call}"
    );
    let message = requests[before + 1].1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == call)
        .unwrap_or_else(|| panic!("no model-facing tool result for {call}"));
    let content = message["content"].as_str().expect("text tool result");
    let result = serde_json::from_str(content)
        .unwrap_or_else(|err| panic!("expected JSON result for {call}: {err}: {content}"));
    (tools.clone(), result)
}

#[cfg(target_os = "linux")]
// Config::read synchronously probes the loopback model service; keep that test
// peer runnable on another worker instead of blocking its only executor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_ZIG_CODING_COMPONENT with the negotiated file-version ABI"]
async fn short_file_hashes_round_trip_after_file_and_sqlite_reopen_without_changing_exact_cas() {
    use crate::config::Storage;
    let (coding, component_digest) = component("MICROCRAB_TEST_ZIG_CODING_COMPONENT");
    for storage in [
        Storage::File,
        #[cfg(feature = "storage-sqlite")]
        Storage::Sqlite,
    ] {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let file = workspace.join(FILE);
        fs::write(&file, ORIGINAL).unwrap();
        fs::write(workspace.join("other.txt"), UPDATED).unwrap();
        let receipt_ref = Arc::new(Mutex::new(String::new()));
        let read_ref = Arc::new(Mutex::new(String::new()));
        let provider = indexed_provider(10, {
            let receipt_ref = receipt_ref.clone();
            let read_ref = read_ref.clone();
            move |index| Some(match index {
                0 => tool_reply("short-read", "read", &json!({"path":FILE})),
                2 => tool_reply("short-edit", "edit", &json!({"path":FILE,"expected_hash":*read_ref.lock().unwrap(),"old_string":ORIGINAL,"new_string":UPDATED})),
                4 => tool_reply("wrong-path-ref", "patch", &json!({"path":"other.txt","expected_hash":*receipt_ref.lock().unwrap(),"replacements":[{"old_string":UPDATED,"new_string":"forbidden change"}]})),
                6 => tool_reply("stale-content-ref", "edit", &json!({"path":FILE,"expected_hash":*receipt_ref.lock().unwrap(),"old_string":UPDATED,"new_string":"stale change"})),
                8 => tool_reply("short-patch", "patch", &json!({"path":FILE,"expected_hash":*receipt_ref.lock().unwrap(),"replacements":[{"old_string":UPDATED,"new_string":PATCHED}]})),
                _ => stop_reply(),
            })
        }).await;
        let mut config = config(root.path(), &provider, &provider);
        config.storage = storage;
        config.session_defaults.review = Some(false);
        config.agent = Some(coding.clone());
        crate::project::seed_test_projects(
            &config.data_dir,
            json!([{"id":"project","name":"Project","root":workspace,"owners":[OWNER]}]),
        );
        let owner = Principal::for_test(OWNER);
        let host = || Arc::new(NativeHost::new(&workspace, Default::default()).unwrap());
        let manager = Manager::with_host(config.clone(), host()).await.unwrap();
        let items = catalog(&manager, &owner).await;
        let (id, session, _) = create_selected(
            &manager,
            &owner,
            catalog_entry(&items, "coding", &component_digest),
            "build",
        )
        .await;
        let operation =
            submit_scripted_turn(&manager, &owner, &id, "read the initial file version").await;
        settle_turn(&manager, &session, &operation).await;
        let (tools, result) = wire_result(&provider, 0, "short-read", "read");
        let alias = short_file_version(&result);
        assert_read(&result, alias);
        assert_eq!(alias, short_hash(ORIGINAL.as_bytes()));
        assert!(
            !provider.wire.requests.lock().unwrap()[1]
                .1
                .to_string()
                .contains(&digest(ORIGINAL.as_bytes()))
        );
        *read_ref.lock().unwrap() = alias.to_owned();
        let epoch = session.session.context_snapshot().unwrap().epoch;
        manager.close().await.unwrap();
        drop((manager, session));

        let manager = Manager::with_host(config, host()).await.unwrap();
        manager
            .command(&owner, &command("session.open", Some(&id), json!({})))
            .await
            .unwrap();
        let session = manager
            .active(manager.record(OWNER, &id).await.unwrap(), true)
            .await
            .unwrap();
        assert_eq!(session.session.context_snapshot().unwrap().epoch, epoch);
        let lease = bind_ask(&manager, &owner, &id).await;
        for (before, call, tool, needs_ask) in [
            (2, "short-edit", "edit", true),
            (4, "wrong-path-ref", "patch", false),
            (6, "stale-content-ref", "edit", true),
            (8, "short-patch", "patch", true),
        ] {
            let edited_externally = format!("{UPDATED}Manual edit outside the replacement.\n");
            let before_content = match before {
                2 => ORIGINAL,
                6 => {
                    fs::write(&file, &edited_externally).unwrap();
                    &edited_externally
                }
                _ => UPDATED,
            };
            let mut events = session.hub.subscribe();
            let operation = submit_scripted_turn(&manager, &owner, &id, call).await;
            if needs_ask {
                let request = pending_ask(&mut events, call, tool, "build").await;
                assert_eq!(fs::read_to_string(&file).unwrap(), before_content);
                decide_ask(&manager, &owner, &id, &lease, &request, "allow").await;
            }
            settle_turn(&manager, &session, &operation).await;
            let (round_tools, result) = wire_result(&provider, before, call, tool);
            assert_eq!(tools, round_tools);
            match before {
                2 => {
                    let hash = short_file_version(&result);
                    assert_eq!(hash, short_hash(UPDATED.as_bytes()));
                    *receipt_ref.lock().unwrap() = hash.to_owned();
                }
                4 => assert!(result.to_string().contains("reread"), "{result}"),
                6 => assert!(result.to_string().contains("conflict"), "{result}"),
                8 => assert_ne!(
                    short_file_version(&result),
                    receipt_ref.lock().unwrap().as_str()
                ),
                _ => unreachable!("fixed request program"),
            }
            let requests = provider.wire.requests.lock().unwrap();
            let continuation = &requests[before + 1].1;
            let replayed = continuation["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|row| row["tool_calls"].as_array().into_iter().flatten())
                .find(|row| row["id"] == call)
                .unwrap();
            let args: Value =
                serde_json::from_str(replayed["function"]["arguments"].as_str().unwrap()).unwrap();
            let expected = if before == 2 { &read_ref } else { &receipt_ref };
            assert_eq!(args["expected_hash"], expected.lock().unwrap().as_str());
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                match before {
                    6 => edited_externally.as_str(),
                    8 => PATCHED,
                    _ => UPDATED,
                }
            );
            if before == 6 {
                fs::write(&file, UPDATED).unwrap();
            }
            assert_eq!(
                fs::read_to_string(workspace.join("other.txt")).unwrap(),
                UPDATED
            );
        }
        manager.close().await.unwrap();
    }
}

fn short_hash(content: &[u8]) -> String {
    format!("fv_{}", &digest(content)[..16])
}

fn short_file_version(result: &Value) -> &str {
    let version = result["file_hash"]
        .as_str()
        .unwrap_or_else(|| panic!("missing file_hash: {result}"));
    let suffix = version.strip_prefix("fv_").expect("negotiated namespace");
    assert!(
        [16, 20, 24].contains(&suffix.len())
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "{version}"
    );
    version
}

fn assert_read(result: &Value, version: &str) {
    assert_eq!(
        result["content"],
        format!("1\t{ORIGINAL}"),
        "read result: {result}"
    );
    assert_eq!(result["start_line"], 1);
    assert_eq!(result["truncated"], false);
    assert_eq!(result["file_hash"], version);
}

fn assert_denied(result: &Value) {
    assert_eq!(
        result["diagnostic"]["code"], "permission_denied",
        "tool result: {result}"
    );
    assert_eq!(
        result["diagnostic"]["phase"], "authorization",
        "tool result: {result}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_ZIG_CODING_COMPONENT and MICROCRAB_TEST_UNIVERSAL_COMPONENT"]
async fn zig_coding_preserves_exact_pins_and_host_policy() {
    let (zig, zig_digest) = component("MICROCRAB_TEST_ZIG_CODING_COMPONENT");
    let (universal, universal_digest) = component("MICROCRAB_TEST_UNIVERSAL_COMPONENT");
    let root = tempfile::tempdir().unwrap();
    let mut predecessor = zig.clone();
    predecessor.path = root.path().join("predecessor-coding.wasm");
    let mut bytes = fs::read(&zig.path).unwrap();
    // The inert `old` custom section gives these bytes a distinct digest and identical WIT.
    bytes.extend([0, 4, 3, b'o', b'l', b'd']);
    fs::write(&predecessor.path, &bytes).unwrap();
    let predecessor_digest = digest(&bytes);
    assert_ne!(predecessor_digest, zig_digest);
    assert_ne!(predecessor_digest, universal_digest);
    assert_ne!(zig_digest, universal_digest);

    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let file = workspace.join(FILE);
    let shell_marker = workspace.join(SHELL_MARKER);
    fs::write(&file, ORIGINAL).unwrap();
    let host = Arc::new(
        NativeHost::new(&workspace, Default::default()).expect("real shell-capable NativeHost"),
    );
    let file_tools = cfg!(target_os = "linux");
    if file_tools {
        assert!(host.file_version_authority().is_some());
    }
    let info = host.info().unwrap();
    let shell = info.shell_tool_name().expect("Host advertises shell");
    let (plan_script, control_script) = match shell {
        "bash" => (
            "printf '%s' 'approved shell fixture' > plan-shell.txt && printf 'plan-ok'",
            "printf 'control-ok'",
        ),
        "pwsh" => (
            "Set-Content -LiteralPath plan-shell.txt -Value 'approved shell fixture' -Encoding ascii -NoNewline; Write-Output 'plan-ok'",
            "Write-Output 'control-ok'",
        ),
        _ => panic!("unsupported NativeHost shell in this fixture: {shell}"),
    };
    let shell_args = json!({"command":plan_script,"cwd":".","yield_ms":5000});
    let version = short_hash(ORIGINAL.as_bytes());
    let updated_version = short_hash(UPDATED.as_bytes());
    let write_args = |content| json!({"path":FILE,"content":content});
    let glob_args = json!({"root":".","pattern":"*.txt"});
    let mut calls = vec![
        ("predecessor-glob", "glob", glob_args.clone()),
        ("restored-shell-denied", shell, shell_args.clone()),
        ("zig-glob", "glob", glob_args),
        ("zig-shell-denied", shell, shell_args.clone()),
        ("zig-shell-approved", shell, shell_args.clone()),
        (
            "universal-shell",
            shell,
            json!({"command":control_script,"cwd":".","yield_ms":5000}),
        ),
    ];
    let stale_patch = patch_arguments(&version);
    let patch = patch_arguments(&updated_version);
    if file_tools {
        calls.extend([
            ("zig-plan-read", "read", json!({"path":FILE})),
            ("zig-plan-write", "write", write_args(UPDATED)),
            ("zig-build-read", "read", json!({"path":FILE})),
            ("zig-write", "write", write_args(UPDATED)),
            ("zig-stale-apply-patch", "apply_patch", stale_patch.clone()),
            ("zig-apply-patch", "apply_patch", patch.clone()),
        ]);
    }
    let replies: Vec<_> = calls
        .iter()
        .flat_map(|(id, tool, args)| [tool_reply(id, tool, args), stop_reply()])
        .collect();
    let request_count = replies.len();
    let provider = scripted_provider(request_count, replies).await;
    let mut config = config(root.path(), &provider, &provider);
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([{"id":"project","name":"Project","root":workspace,"owners":[OWNER]}]),
    );
    config.session_defaults.review = Some(false);
    config.agent = Some(predecessor.clone());
    config.agents = vec![universal.clone()];
    let owner = Principal::for_test(OWNER);

    let original = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let items = catalog(&original, &owner).await;
    let (old_id, old, _) = create_selected(
        &original,
        &owner,
        catalog_entry(&items, "coding", &predecessor_digest),
        "plan",
    )
    .await;
    let operation = submit_scripted_turn(&original, &owner, &old_id, "predecessor-glob").await;
    settle_turn(&original, &old, &operation).await;
    let (predecessor_tools, glob) = wire_result(&provider, 0, "predecessor-glob", "glob");
    assert_eq!(
        glob["groups"],
        json!([{"kind":"file","path":[FILE]}]),
        "glob result: {glob}"
    );
    assert_eq!(glob["truncated"], false);
    let pin = original
        .pins
        .component(&old_id)
        .await
        .unwrap()
        .expect("exact predecessor pin");
    assert_eq!(
        pin.component_digest.as_deref(),
        Some(predecessor_digest.as_str())
    );
    let frozen = old.session.context_snapshot().unwrap();
    original.close().await.unwrap();
    drop((old, original));

    predecessor.restore_only = true;
    let zig_path = zig.path.clone();
    config.agent = Some(zig);
    config.agents = vec![universal, predecessor];
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();
    let items = catalog(&manager, &owner).await;
    let coding = catalog_entry(&items, "coding", &zig_digest);
    let universal_entry = catalog_entry(&items, "universal", &universal_digest);
    assert!(
        items
            .iter()
            .all(|item| item["component"] != predecessor_digest)
    );
    let unselected = manager
        .command(
            &owner,
            &command(
                "session.create",
                None,
                json!({
                    "project_id":"project", "agent":"coding", "mode":"plan",
                    "operation_id":uuid::Uuid::new_v4().to_string()
                }),
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(unselected.code, "component_required");
    let rejected = manager
        .command(
            &owner,
            &create_command("coding", "plan", &predecessor_digest),
        )
        .await
        .unwrap_err();
    assert_eq!(rejected.code, "component_unavailable");
    let lease = bind_ask(&manager, &owner, &old_id).await;
    let open = command("session.open", Some(&old_id), json!({}));
    let reopened = manager.command(&owner, &open).await.unwrap();
    assert_eq!(reopened["session"]["mode"], "plan");
    let old = manager
        .active(manager.record(OWNER, &old_id).await.unwrap(), true)
        .await
        .unwrap();
    assert_eq!(
        manager.pins.component(&old_id).await.unwrap().as_ref(),
        Some(&pin)
    );
    let restored = old.session.context_snapshot().unwrap();
    assert_eq!(restored.epoch, frozen.epoch);
    assert_eq!(restored.tools, frozen.tools);
    let mut events = old.hub.subscribe();
    let operation = submit_scripted_turn(&manager, &owner, &old_id, "restored-shell-denied").await;
    let request = pending_ask(&mut events, "restored-shell-denied", shell, "plan").await;
    assert_eq!(request["arguments"], shell_args);
    assert!(!shell_marker.try_exists().unwrap());
    decide_ask(&manager, &owner, &old_id, &lease, &request, "deny").await;
    settle_turn(&manager, &old, &operation).await;
    let (restored_tools, denied) = wire_result(&provider, 2, "restored-shell-denied", shell);
    assert_eq!(restored_tools, predecessor_tools);
    assert_denied(&denied);
    assert!(!shell_marker.try_exists().unwrap());

    let (plan_id, plan, lease) = create_selected(&manager, &owner, coding, "plan").await;
    let operation = submit_scripted_turn(&manager, &owner, &plan_id, "zig-glob").await;
    settle_turn(&manager, &plan, &operation).await;
    let (zig_tools, zig_glob) = wire_result(&provider, 4, "zig-glob", "glob");
    assert_eq!(zig_glob, glob);
    assert_eq!(zig_tools, predecessor_tools);
    for (before, call, decision) in [
        (6, "zig-shell-denied", "deny"),
        (8, "zig-shell-approved", "allow"),
    ] {
        let mut events = plan.hub.subscribe();
        let operation = submit_scripted_turn(&manager, &owner, &plan_id, call).await;
        let request = pending_ask(&mut events, call, shell, "plan").await;
        assert_eq!(request["arguments"], shell_args);
        assert!(
            !shell_marker.try_exists().unwrap(),
            "shell reached NativeHost before approval"
        );
        assert_eq!(provider.wire.requests.lock().unwrap().len(), before + 1);
        decide_ask(&manager, &owner, &plan_id, &lease, &request, decision).await;
        settle_turn(&manager, &plan, &operation).await;
        let (_, result) = wire_result(&provider, before, call, shell);
        if decision == "allow" {
            assert_eq!(fs::read_to_string(&shell_marker).unwrap(), SHELL_TEXT);
            assert_shell(&result, "plan-ok");
        } else {
            assert_denied(&result);
            assert!(
                !shell_marker.try_exists().unwrap(),
                "denied shell touched the workspace"
            );
        }
    }

    assert!(
        universal_entry.get("tools").is_none(),
        "v0.6.8 catalog discovery omits pre-open Host tools: {universal_entry}"
    );
    let (control_id, control, lease) =
        create_selected(&manager, &owner, universal_entry, "execute").await;
    let unbound = manager
        .client_tool_command(
            &owner,
            SOCKET,
            &command(
                "client_tools.unbind",
                Some(&control_id),
                json!({"lease_id":lease}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(unbound["detached"], true);
    let operation = submit_scripted_turn(&manager, &owner, &control_id, "universal-shell").await;
    settle_turn(&manager, &control, &operation).await;
    let (control_tools, result) = wire_result(&provider, 10, "universal-shell", shell);
    assert!(
        control_tools
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["function"]["name"] != "read")
    );
    assert_shell(&result, "control-ok");

    if file_tools {
        let operation = submit_scripted_turn(&manager, &owner, &plan_id, "zig-plan-read").await;
        settle_turn(&manager, &plan, &operation).await;
        let (_, read) = wire_result(&provider, 12, "zig-plan-read", "read");
        assert_read(&read, short_file_version(&read));
        let operation = submit_scripted_turn(&manager, &owner, &plan_id, "zig-plan-write").await;
        settle_turn(&manager, &plan, &operation).await;
        assert_denied(&wire_result(&provider, 14, "zig-plan-write", "write").1);
        assert_eq!(fs::read_to_string(&file).unwrap(), ORIGINAL);

        let (build_id, build, lease) = create_selected(&manager, &owner, coding, "build").await;
        let operation = submit_scripted_turn(&manager, &owner, &build_id, "zig-build-read").await;
        settle_turn(&manager, &build, &operation).await;
        let (_, read) = wire_result(&provider, 16, "zig-build-read", "read");
        assert_read(&read, &version);
        {
            let call = "zig-write";
            let mut events = build.hub.subscribe();
            let operation = submit_scripted_turn(&manager, &owner, &build_id, call).await;
            let request = pending_ask(&mut events, call, "write", "build").await;
            assert_eq!(fs::read_to_string(&file).unwrap(), ORIGINAL);
            decide_ask(&manager, &owner, &build_id, &lease, &request, "allow").await;
            settle_turn(&manager, &build, &operation).await;
            let (_, result) = wire_result(&provider, 18, call, "write");
            assert_eq!(short_file_version(&result), updated_version);
            assert_eq!(result["bytes"], UPDATED.len());
            assert_eq!(fs::read_to_string(&file).unwrap(), UPDATED);
        }

        let added = workspace.join(PATCH_FILE);
        for (before, call, args, succeeds) in [
            (20, "zig-stale-apply-patch", &stale_patch, false),
            (22, "zig-apply-patch", &patch, true),
        ] {
            let mut events = build.hub.subscribe();
            let operation = submit_scripted_turn(&manager, &owner, &build_id, call).await;
            let request = pending_ask(&mut events, call, "apply_patch", "build").await;
            assert_eq!(&request["arguments"], args);
            assert!(!added.try_exists().unwrap());
            assert_eq!(fs::read_to_string(&file).unwrap(), UPDATED);
            decide_ask(&manager, &owner, &build_id, &lease, &request, "allow").await;
            settle_turn(&manager, &build, &operation).await;
            let (_, result) = wire_result(&provider, before, call, "apply_patch");
            if succeeds {
                assert_eq!(result["complete"], true, "apply_patch result: {result}");
                assert_eq!(result["replay_safe"], false);
                let receipts = result["receipts"]
                    .as_array()
                    .expect("ordered patch receipts");
                assert_eq!(receipts.len(), 2);
                for (index, path, contents) in [(0, PATCH_FILE, PATCH_ADDED), (1, FILE, PATCHED)] {
                    let receipt = &receipts[index];
                    assert_eq!(receipt["operation"], index + 1);
                    assert_eq!(receipt["paths"], json!([path]));
                    assert_eq!(receipt["status"], "committed");
                    assert_eq!(
                        short_file_version(&receipt["outcome"]),
                        short_hash(contents.as_bytes())
                    );
                    assert_eq!(fs::read_to_string(workspace.join(path)).unwrap(), contents);
                }
            } else {
                assert_eq!(
                    result["failure"]["code"], "conflict",
                    "stale patch: {result}"
                );
                assert!(
                    !added.try_exists().unwrap(),
                    "stale Update must prevent earlier Add"
                );
                assert_eq!(fs::read_to_string(&file).unwrap(), UPDATED);
            }
        }
    }
    manager.close().await.unwrap();
    drop((manager, old, plan, control));

    let missing_path = root.path().join("missing-predecessor-coding.wasm");
    assert!(!missing_path.try_exists().unwrap());
    for unavailable in [missing_path, zig_path] {
        config.agents[1].path = unavailable;
        let manager = Manager::with_host(config.clone(), host.clone())
            .await
            .unwrap();
        let _ = bind_ask(&manager, &owner, &old_id).await;
        let error = manager.command(&owner, &open).await.unwrap_err();
        let short_digest = &predecessor_digest[..16];
        assert_eq!(error.code, "invalid_request");
        assert!(
            error.message.contains("pinned agent component unavailable"),
            "{error:?}"
        );
        assert!(
            error.message.contains(&format!("SHA-256 {short_digest}…")),
            "{error:?}"
        );
        assert!(
            error.message.contains("Restore the exact Agent component"),
            "{error:?}"
        );
        assert_eq!(
            manager.pins.component(&old_id).await.unwrap().as_ref(),
            Some(&pin)
        );
        assert_eq!(
            provider.wire.requests.lock().unwrap().len(),
            request_count,
            "failed recovery must not call the model"
        );
        manager.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_ZIG_CODING_COMPONENT and MICROCRAB_TEST_UNIVERSAL_COMPONENT"]
async fn coding_goal_slash_flow() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(workspace.join(FILE), ORIGINAL).unwrap();
    fs::write(workspace.join("notes.md"), "# M5 Server acceptance\n").unwrap();

    let txt_glob = json!({"root": ".", "pattern": "*.txt"});
    let md_glob = json!({"root": ".", "pattern": "*.md"});
    let main_provider = scripted_provider(
        10,
        vec![
            tool_reply("goal-glob-txt", "glob", &txt_glob),
            stop_reply(),
            tool_reply("goal-glob-md", "glob", &md_glob),
            stop_reply(),
            stop_reply(),
            stop_reply(),
            stop_reply(),
        ],
    )
    .await;
    let decision_provider = scripted_provider(
        10,
        vec![
            json!({
                "choices": [{"message": {"role": "assistant", "content": json!({
                    "answers": {"goal_eval": {"type": "choice", "selected": "incomplete"}}
                }).to_string()}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
            json!({
                "choices": [{"message": {"role": "assistant", "content": json!({
                    "answers": {"goal_eval": {"type": "choice", "selected": "completed"}}
                }).to_string()}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
            json!({
                "choices": [{"message": {"role": "assistant", "content": json!({
                    "answers": {"goal_eval": {"type": "refused", "reason": "synthetic judge failure"}}
                }).to_string()}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
            json!({
                "choices": [{"message": {"role": "assistant", "content": json!({
                    "answers": {"goal_eval": {"type": "choice", "selected": "completed"}}
                }).to_string()}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
        ],
    )
    .await;

    let mut config = config(root.path(), &main_provider, &decision_provider);
    crate::project::seed_test_projects(
        &config.data_dir,
        json!([{"id": "project", "name": "Project", "root": workspace, "owners": [OWNER]}]),
    );
    config.session_defaults.review = Some(false);
    let (coding, coding_digest) = component("MICROCRAB_TEST_ZIG_CODING_COMPONENT");
    let (universal, universal_digest) = component("MICROCRAB_TEST_UNIVERSAL_COMPONENT");
    config.agent = Some(coding);
    config.agents = vec![universal];

    let host = Arc::new(NativeHost::new(&workspace, Default::default()).unwrap());
    let owner = Principal::for_test(OWNER);
    let manager = Manager::with_host(config.clone(), host.clone())
        .await
        .unwrap();

    super::super::settings::command(
        &manager,
        OWNER,
        &command(
            "project.settings.set",
            None,
            json!({
                "project_id": "project",
                "expected_revision": 0,
                "overrides": {
                    "functional_decision": selection("b", "model-b", Some("low"))
                }
            }),
        ),
    )
    .await
    .unwrap();

    let items = catalog(&manager, &owner).await;
    let coding_entry = catalog_entry(&items, "coding", &coding_digest);
    let universal_entry = catalog_entry(&items, "universal", &universal_digest);

    // Universal must expose only Server /compact and must not expose /goal.
    let (universal_id, _, _) = create_selected(&manager, &owner, universal_entry, "execute").await;
    let opened_universal = manager
        .command(
            &owner,
            &command("session.open", Some(&universal_id), json!({})),
        )
        .await
        .unwrap();
    let universal_catalog = opened_universal["slash_catalog"].as_array().unwrap();
    assert_eq!(universal_catalog.len(), 1);
    assert_eq!(universal_catalog[0]["name"], "compact");
    assert_eq!(universal_catalog[0]["owner"], "server");

    // Coding must expose both Server /compact and Coding /goal.
    let (id, managed, _) = create_selected(&manager, &owner, coding_entry, "plan").await;
    let opened_coding = manager
        .command(&owner, &command("session.open", Some(&id), json!({})))
        .await
        .unwrap();
    let coding_catalog = opened_coding["slash_catalog"].as_array().unwrap();
    assert!(
        coding_catalog
            .iter()
            .any(|item| item["name"] == "compact" && item["owner"] == "server"),
        "expected server /compact in Coding catalog: {coding_catalog:?}"
    );
    assert!(
        coding_catalog
            .iter()
            .any(|item| item["name"] == "goal" && item["owner"] == "agent"),
        "expected agent /goal in Coding catalog: {coding_catalog:?}"
    );

    // Ephemeral bare `/goal` runs locally with 0 model/judge calls.
    assert_eq!(
        query_coding_goal(&manager, &managed, &owner, &id).await,
        "No active Coding goal."
    );
    assert_eq!(main_provider.wire.requests.lock().unwrap().len(), 0);
    assert_eq!(decision_provider.wire.requests.lock().unwrap().len(), 0);

    // The last instruction in a batch starts directly and needs two evaluations.
    let mut completed_turns = managed.session.subscribe_turns();
    let run_op = uuid::Uuid::new_v4().to_string();
    let accepted = manager
        .command(
            &owner,
            &command(
                "session.slash",
                Some(&id),
                json!({
                    "operation_id": run_op,
                    "commands": [
                        {"command": "goal", "raw_args": "Superseded instruction"},
                        {"command": "goal", "raw_args": "Inspect *.txt and *.md fixtures"}
                    ]
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(accepted["status"], "accepted", "{accepted}");
    settle_turn(&manager, &managed, &run_op).await;
    for _ in 0..2 {
        tokio::time::timeout(DEADLINE, completed_turns.recv())
            .await
            .expect("expected Turn 1 and autonomous Wake Turn 2 to complete")
            .expect("turn broadcast channel closed");
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(200), completed_turns.recv())
            .await
            .is_err(),
        "expected 0 third turn after completed goal"
    );

    {
        let main_requests = main_provider.wire.requests.lock().unwrap();
        assert_eq!(main_requests.len(), 4, "expected 2 turns x 2 rounds");
        assert!(
            main_requests[2].1["messages"]
                .to_string()
                .contains("Continue work on persistent Coding goal"),
            "expected Coding wake prompt in Turn 2: {}",
            main_requests[2].1
        );
    }

    {
        let decision_requests = decision_provider.wire.requests.lock().unwrap();
        assert_eq!(
            decision_requests.len(),
            2,
            "expected one goal_eval per turn"
        );
        for (_, body) in decision_requests.iter() {
            assert!(body.get("tools").is_none());
            assert_eq!(body["model"], "model-b");
            assert_eq!(body["reasoning_effort"], "low");
            let messages = body["messages"].as_array().unwrap();
            assert!(
                messages[0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("microcrab-decision-generated/v1")
            );
        }
    }

    assert_eq!(
        query_coding_goal(&manager, &managed, &owner, &id).await,
        "No active Coding goal."
    );
    // Pause on provider refusal, restore across restart, then replace the objective.
    let persist_op = uuid::Uuid::new_v4().to_string();
    let accepted_persist = manager
        .command(
            &owner,
            &command(
                "session.slash",
                Some(&id),
                json!({
                    "operation_id": persist_op,
                    "commands": [{"command": "goal", "raw_args": "Persistence check across restart"}]
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(accepted_persist["status"], "accepted", "{accepted_persist}");
    settle_turn(&manager, &managed, &persist_op).await;
    let paused = query_coding_goal(&manager, &managed, &owner, &id).await;
    assert!(
        paused.contains("(paused)") && paused.contains("Persistence check across restart"),
        "{paused}"
    );
    drop(managed);
    manager.close().await.unwrap();
    drop(manager);

    let reopened = Manager::with_host(config, host).await.unwrap();
    bind_ask(&reopened, &owner, &id).await;
    let opened_after_restart = reopened
        .command(&owner, &command("session.open", Some(&id), json!({})))
        .await
        .unwrap();
    assert!(
        opened_after_restart["slash_catalog"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "goal" && item["owner"] == "agent")
    );

    let restored = reopened
        .active(reopened.record(OWNER, &id).await.unwrap(), true)
        .await
        .unwrap();
    assert_eq!(
        query_coding_goal(&reopened, &restored, &owner, &id).await,
        paused
    );
    let unrelated_op =
        submit_scripted_turn(&reopened, &owner, &id, "Just checking, what is 1+1?").await;
    settle_turn(&reopened, &restored, &unrelated_op).await;
    assert_eq!(
        query_coding_goal(&reopened, &restored, &owner, &id).await,
        paused
    );

    let replace_op = uuid::Uuid::new_v4().to_string();
    let replaced = reopened
        .command(
            &owner,
            &command(
                "session.slash",
                Some(&id),
                json!({
                    "operation_id": replace_op,
                    "commands": [{"command": "goal", "raw_args": "Reply once"}]
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(replaced["status"], "accepted", "{replaced}");
    settle_turn(&reopened, &restored, &replace_op).await;
    assert_eq!(
        query_coding_goal(&reopened, &restored, &owner, &id).await,
        "No active Coding goal."
    );
    assert_eq!(decision_provider.wire.requests.lock().unwrap().len(), 4);
    assert_eq!(main_provider.wire.requests.lock().unwrap().len(), 7);
    reopened.close().await.unwrap();
}

fn patch_arguments(expected_hash: &str) -> Value {
    json!({
        "patch":format!("*** Begin Patch\n*** Add File: {PATCH_FILE}\n+{PATCH_ADDED}*** Update File: {FILE}\n@@\n-{UPDATED}+{PATCHED}*** End Patch\n"),
        "preconditions":[
            {"path":PATCH_FILE,"expected":"missing"},
            {"path":FILE,"expected":expected_hash}
        ]
    })
}

fn assert_shell(result: &Value, expected: &str) {
    assert_eq!(result["exit_code"], 0, "shell result: {result}");
    assert_eq!(result["stdout"].as_str().unwrap().trim(), expected);
    assert_eq!(result["stderr"], "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_ZIG_CODING_COMPONENT and MICROCRAB_TEST_UNIVERSAL_COMPONENT"]
async fn coding_goal_judge_runs_through_native_systemone_decision() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(workspace.join(FILE), ORIGINAL).unwrap();
    fs::write(workspace.join("notes.md"), "# M8 Native Decision\n").unwrap();

    let txt_glob = json!({"root": ".", "pattern": "*.txt"});
    let main_provider = scripted_provider(
        10,
        vec![tool_reply("goal-glob-txt", "glob", &txt_glob), stop_reply()],
    )
    .await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let jev_endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
    let jev_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let reqs_clone = jev_requests.clone();
    let router = Router::new().route(
        "/v1/systemone",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let reqs = reqs_clone.clone();
            async move {
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some("Bearer test-jev")
                );
                reqs.lock().unwrap().push(body);
                let results = json!({ "goal_eval": { "type": "choice", "selected": "completed" } });
                Json(json!({ "model": "jev-1.14", "results": results }))
            }
        }),
    );
    let _jev_worker = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let mut cfg: Config = {
        let path = root.path().join("server.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "data_dir": root.path().join(".data"),
                "default_provider": "a",
                "providers": {
                    "a": { "protocol": "openai-compatible", "endpoint": main_provider.endpoint, "model": "model-a", "api_key": "test-a" },
                    "jev": { "protocol": "systemone", "endpoint": jev_endpoint, "model": "jev-1.14", "api_key": "test-jev" }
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
        Config::read(path).unwrap()
    };
    crate::project::seed_test_projects(
        &cfg.data_dir,
        json!([{"id": "project", "name": "Project", "root": workspace, "owners": [OWNER]}]),
    );
    cfg.session_defaults.review = Some(false);
    let (coding, coding_digest) = component("MICROCRAB_TEST_ZIG_CODING_COMPONENT");
    cfg.agent = Some(coding);

    let host = Arc::new(NativeHost::new(&workspace, Default::default()).unwrap());
    let owner = Principal::for_test(OWNER);
    let manager = Manager::with_host(cfg, host).await.unwrap();
    super::super::settings::command(
        &manager,
        OWNER,
        &command(
            "project.settings.set",
            None,
            json!({
                "project_id": "project",
                "expected_revision": 0,
                "overrides": { "functional_decision": selection("jev", "jev-1.14", None) }
            }),
        ),
    )
    .await
    .unwrap();

    let items = catalog(&manager, &owner).await;
    let coding_entry = catalog_entry(&items, "coding", &coding_digest);
    let (id, managed, _) = create_selected(&manager, &owner, coding_entry, "plan").await;
    let op = uuid::Uuid::new_v4().to_string();
    let res = manager
        .command(
            &owner,
            &command(
                "session.slash",
                Some(&id),
                json!({
                    "operation_id": op,
                    "commands": [{"command": "goal", "raw_args": "Inspect *.txt fixtures"}]
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(res["status"], "accepted", "{res}");
    settle_turn(&manager, &managed, &op).await;
    assert_eq!(main_provider.wire.requests.lock().unwrap().len(), 2);
    assert_eq!(
        jev_requests.lock().unwrap().len(),
        1,
        "expected only goal_eval to route via native SystemOne"
    );
    manager.close().await.unwrap();
}

#[cfg(target_os = "linux")]
#[path = "zig_plan_markdown_acceptance.rs"]
mod zig_plan_markdown_acceptance;
