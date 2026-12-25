//! A scripted model drives Universal through normal Session dispatch. Only
//! the socket carrier is replaced by a private pipe to an isolated browser.
use super::*;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};

struct Model(AtomicBool);

#[async_trait::async_trait]
impl microcrab_session::Client for Model {
    async fn complete(
        &self,
        _: &microcrab_generate_transport::Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        _: CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        let call = self
            .0
            .swap(false, Ordering::SeqCst)
            .then(|| microcrab_protocol::ToolCall {
                id: uuid::Uuid::new_v4().to_string(),
                name: "wasmsh".into(),
                arguments: json!({"command":"curl https://probe.invalid/policy", "yield_ms":10000}),
                provider_metadata: None,
            });
        Ok(microcrab_protocol::Response {
            content: "fixture".into(),
            tool_calls: call.into_iter().collect(),
            usage: Default::default(),
            provider_metadata: None,
        })
    }
}

#[derive(Clone)]
struct Browser(tokio::sync::mpsc::Sender<(Value, tokio::sync::oneshot::Sender<Value>)>);

impl Browser {
    fn start(engine: &'static str) -> (Self, tokio::task::JoinHandle<()>) {
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<(Value, tokio::sync::oneshot::Sender<Value>)>(8);
        let task = tokio::task::spawn_blocking(move || {
            use std::process::{Command, Stdio};
            let mut child = Command::new("node")
                .arg(
                    std::env::var_os("MICROCRAB_TEST_BROWSER_DRIVER")
                        .expect("browser policy fixture"),
                )
                .arg(
                    std::env::var_os("MICROCRAB_TEST_BROWSER_SPLIT")
                        .expect("staged schema 2 installation"),
                )
                .arg(engine)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut replies = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
            while let Some((request, reply)) = rx.blocking_recv() {
                writeln!(input, "{request}").unwrap();
                input.flush().unwrap();
                let line = replies
                    .next()
                    .expect("browser exited without a reply")
                    .unwrap();
                let _ = reply.send(serde_json::from_str(&line).unwrap());
            }
            drop(input);
            assert!(child.wait().unwrap().success());
        });
        (Browser(tx), task)
    }

    async fn send(&self, message: Value) -> Value {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.0.send((message, tx)).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(40), rx)
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires staged split browser fixture, Playwright and root-built Universal"]
async fn split_browser_network_policy() {
    for engine in ["chromium", "firefox"] {
        Box::pin(exercise(engine)).await;
    }
}

async fn exercise(engine: &'static str) {
    let root = tempfile::tempdir().unwrap();
    let mut configuration = config(root.path());
    configuration.agent = Some(
        serde_json::from_value(json!({
            "path":std::env::var("MICROCRAB_TEST_UNIVERSAL_COMPONENT").unwrap(),
            "name":"universal","mode":"execute"
        }))
        .unwrap(),
    );
    let model = Arc::new(Model(AtomicBool::new(false)));
    let manager = Manager::initialize_test(
        configuration,
        Arc::new(crate::noop::NoopHost),
        Some(model.clone()),
        false,
    )
    .await
    .unwrap();
    let owner = Principal::for_test("owner");
    let id = uuid::Uuid::new_v4().to_string();
    let browser_id = uuid::Uuid::new_v4().to_string();
    let workspace = uuid::Uuid::new_v4().to_string();
    let scope = manager
        .conversation_scope(&owner.owner, binding(&id, &browser_id, &workspace))
        .await
        .unwrap();
    let (browser, task) = Browser::start(engine);
    let opened=browser.send(json!({"open":{"owner":"owner","browserId":browser_id,"workspaceId":workspace,"conversationId":id,"scope":scope}})).await;
    let generation = manager.next_connection_generation();
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<HostFrame>(64);
    let relay = tokio::spawn({
        let browser = browser.clone();
        let manager = manager.clone();
        let owner = owner.clone();
        let id = id.clone();
        async move {
            while let Some(frame) = receiver.recv().await {
                let response = browser.send(json!({"frame":frame})).await;
                for reply in response["frames"].as_array().unwrap() {
                    if manager
                        .receive_conversation_host(
                            &owner,
                            "primary",
                            &id,
                            generation,
                            serde_json::from_value(reply.clone()).unwrap(),
                        )
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
    manager
        .attach_conversation(
            &owner,
            "primary",
            Attach {
                force_takeover: false,
                host_flavor: None,
                conversation_id: id.clone(),
                descriptor: serde_json::from_value(opened["descriptor"].clone()).unwrap(),
                lease_generation: opened["lease"].as_str().unwrap().into(),
            },
            sender,
            generation,
        )
        .await
        .unwrap();
    Box::pin(commands::create(&manager,&owner.owner,&command("session.create",json!({
        "conversation_id":id,"agent":"universal","mode":"execute","operation_id":uuid::Uuid::new_v4().to_string()
    })))).await.unwrap();
    let digest = manager
        .client_tools(&id)
        .await
        .unwrap()
        .snapshot()
        .await
        .catalog_digest;
    let mut bind = command(
        commands::CLIENT_TOOLS_BIND,
        json!({"client_id":"policy-test","catalog_digest":digest}),
    );
    bind.session_id = Some(id.clone());
    manager
        .client_tool_command(&owner, "executor", &bind)
        .await
        .unwrap();
    let mut open = command(commands::SESSION_OPEN, json!({}));
    open.session_id = Some(id.clone());
    Box::pin(commands::execute(&manager, &owner, &open))
        .await
        .unwrap();
    let managed = manager
        .active(manager.record(&owner.owner, &id).await.unwrap(), true)
        .await
        .unwrap();
    for action in ["default", "deny", "allow"] {
        if action != "default" {
            let mut get = command(commands::PERMISSION_GET, json!({}));
            get.session_id = Some(id.clone());
            let current = Box::pin(commands::execute(&manager, &owner, &get))
                .await
                .unwrap();
            let mut set = command(
                commands::PERMISSION_SET,
                json!({
                    "expected_revision":current["revision"],"review":false,
                    "overrides":[{"mode":"execute","tool":{"kind":"exact","value":"wasmsh"},"args":[],"action":action}]
                }),
            );
            set.session_id = Some(id.clone());
            Box::pin(commands::execute(&manager, &owner, &set))
                .await
                .unwrap();
        }
        for (index, selection) in ["direct", "1", "2"].into_iter().enumerate() {
            let before = browser.send(json!({"select":selection})).await;
            model.0.store(true, Ordering::SeqCst);
            tokio::time::timeout(
                std::time::Duration::from_secs(30),
                Box::pin(managed.session.submit("exercise network policy")),
            )
            .await
            .unwrap()
            .unwrap();
            let after = browser.send(json!({"observe":true})).await;
            let mut expected: Vec<u64> = serde_json::from_value(before["counts"].clone()).unwrap();
            if action != "deny" {
                expected[0] += 1;
                expected[index + 1] += 1;
            } else {
                let context =
                    serde_json::to_string(&managed.session.context_snapshot().unwrap()).unwrap();
                assert!(context.contains("permission_denied"));
            }
            assert_eq!(
                after["counts"],
                json!(expected),
                "{engine} {action} {selection}"
            );
        }
    }
    drop(managed);
    manager.close().await.unwrap();
    relay.abort();
    let _ = relay.await;
    browser.send(json!({"close":true})).await;
    drop(browser);
    task.await.unwrap();
}
