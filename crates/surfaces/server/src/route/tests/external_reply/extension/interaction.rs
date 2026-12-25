//! Coordinate real provider rounds explicitly. A fast machine cannot consume an
//! empty script between admission and delivery of the newly allocated alias.
use super::*;
use microcrab_protocol::ToolCall;
use tokio::sync::{Mutex, mpsc};

struct Script {
    steps: Mutex<mpsc::UnboundedReceiver<Vec<ToolCall>>>,
    observed: mpsc::UnboundedSender<Vec<String>>,
}

#[async_trait::async_trait]
impl microcrab_session::Client for Script {
    async fn complete(
        &self,
        content: &microcrab_generate_transport::Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        let tool = content
            .tools
            .iter()
            .find(|t| t.name == "reply_external_dialogue")
            .unwrap();
        assert!(tool.description.contains("one-shot") && tool.description.contains("Teamwork"));
        self.observed
            .send(
                content
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        microcrab_generate_transport::ContentItem::Tool { content, .. } => {
                            Some(content.clone())
                        }
                        _ => None,
                    })
                    .collect(),
            )
            .unwrap();
        let mut steps = self.steps.lock().await;
        let tool_calls = tokio::select! {
            _ = cancel.cancelled() => return Err(microcrab_generate_transport::Error::Cancelled),
            step = steps.recv() => step.unwrap(),
        };
        Ok(microcrab_protocol::Response {
            content: PRIVATE.into(),
            provider_metadata: None,
            tool_calls,
            usage: Default::default(),
        })
    }
}

struct Rounds {
    send: mpsc::UnboundedSender<Vec<ToolCall>>,
    observed: mpsc::UnboundedReceiver<Vec<String>>,
}

impl Rounds {
    fn new() -> (Arc<Script>, Self) {
        let (send, steps) = mpsc::unbounded_channel();
        let (tx, observed) = mpsc::unbounded_channel();
        (
            Arc::new(Script {
                steps: Mutex::new(steps),
                observed: tx,
            }),
            Self { send, observed },
        )
    }
    async fn round(&mut self) -> Vec<String> {
        tokio::time::timeout(Duration::from_secs(15), self.observed.recv())
            .await
            .unwrap()
            .unwrap()
    }
    fn reply(&self, alias: &str, text: &str, last: bool) {
        self.send
            .send(vec![ToolCall {
                provider_metadata: None,
                id: uuid::Uuid::new_v4().to_string(),
                name: "reply_external_dialogue".into(),
                arguments: json!({"dialogue_id":alias,"message":text,"is_final":last}),
            }])
            .unwrap();
    }
    async fn finish(&self, f: &Fixture, sid: &str) {
        self.send.send(vec![]).unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if f.inspect(sid).await.unwrap()["session"]["status"] == "idle" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
}

async fn follow_up(f: &Fixture, sid: &str) {
    owner_command(
        f,
        sid,
        "turn.submit",
        json!({
            "input":microcrab_session::SessionInput::text("follow up"),
            "operation_id":uuid::Uuid::new_v4().to_string(),
        }),
    )
    .await;
}

fn owner(f: &Fixture) -> crate::auth::Principal {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "cookie",
        format!("microcrab_session={}", f.token).parse().unwrap(),
    );
    f.state.auth.authenticate(&headers).unwrap()
}

fn command(sid: &str, method: &str, params: Value) -> microcrab_protocol::application::Command {
    serde_json::from_value(json!({
        "v":1,"type":"command","request_id":uuid::Uuid::new_v4().to_string(),
        "method":method,"session_id":sid,"params":params
    }))
    .unwrap()
}

async fn owner_command(f: &Fixture, sid: &str, method: &str, params: Value) -> Value {
    f.state
        .manager
        .command(&owner(f), &command(sid, method, params))
        .await
        .unwrap()
}

async fn partial(f: &Fixture, sid: &str, rounds: &mut Rounds, mid: &str) -> String {
    let ack = call(
        f,
        sid,
        KEY,
        None,
        "message/send",
        message(mid, &["new topic"], false),
    )
    .await;
    let alias = ack["result"]["id"].as_str().unwrap().to_owned();
    rounds.round().await;
    rounds.reply(&alias, "partial", false);
    rounds.round().await;
    rounds.finish(f, sid).await;
    let task = snapshot(f, sid, &alias).await;
    assert_eq!(task["status"]["state"], "working");
    assert_eq!(task["artifacts"][0]["parts"][0]["text"], "partial");
    alias
}

#[tokio::test]
async fn a2a_cross_turn_and_peer_disconnect_returns_stale() {
    let (client, mut rounds) = Rounds::new();
    let f = Backend::default().open(client, None).await;
    set(&f, 0, true, true).await;
    let sid = create(&f).await;
    let first = partial(&f, &sid, &mut rounds, "first").await;
    let params = json!({"id":first});
    let mut slow = Vec::new();
    for _ in 0..32 {
        let stream = send(
            &f,
            request(&sid, KEY, None),
            rpc_body(json!(5), "tasks/resubscribe", params.clone()),
        )
        .await;
        assert_eq!(stream.headers()["content-type"], "text/event-stream");
        slow.push(stream);
    }
    assert!(f.state.manager.reserve_external_reader().is_err());
    let result = call(&f, &sid, KEY, None, CLOSE, params.clone()).await;
    assert_eq!(result["result"]["reason"], "turn_settled");
    drop(slow);
    assert!(f.state.manager.reserve_external_reader().is_ok());
    assert_eq!(call(&f, &sid, KEY, None, CLOSE, params).await, result);
    follow_up(&f, &sid).await;
    rounds.round().await;
    rounds.reply(&first, "late", true);
    let observed = rounds.round().await;
    assert!(
        observed.iter().any(|v| v.contains("dialogue_finalized")),
        "{observed:?}"
    );
    rounds.finish(&f, &sid).await;
    let second = partial(&f, &sid, &mut rounds, "second").await;
    let stream = send(
        &f,
        request(&sid, KEY, None),
        rpc_body(json!(5), "tasks/resubscribe", json!({"id":second})),
    )
    .await;
    assert_eq!(stream.headers()["content-type"], "text/event-stream");
    drop(stream);
    f.state
        .manager
        .mark_dialogue_disconnected_for_test(&sid, &second, Duration::from_secs(31));
    follow_up(&f, &sid).await;
    rounds.round().await;
    rounds.reply(&second, "stale", true);
    let observed = rounds.round().await;
    assert!(
        observed.iter().any(|v| v.contains("dialogue_stale")),
        "{observed:?}"
    );
    rounds.finish(&f, &sid).await;
    let third = partial(&f, &sid, &mut rounds, "third").await;
    follow_up(&f, &sid).await;
    rounds.round().await;
    rounds.reply(&third, "final", true);
    rounds.round().await;
    assert!(matches!(
        snapshot(&f, &sid, &third).await["status"]["state"].as_str(),
        Some("working") | Some("completed")
    ));
    rounds.finish(&f, &sid).await;
    let terminal = snapshot(&f, &sid, &third).await;
    assert_eq!(
        terminal["status"]["metadata"]["microcrab_reason"],
        "turn_settled"
    );
    assert_eq!(terminal["artifacts"][1]["parts"][0]["text"], "final");
    f.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn a2a_queued_close_preserves_input_and_duplicate_close_does_not_cancel_turn() {
    let (client, mut rounds) = Rounds::new();
    let f = Backend::default().open(client, None).await;
    set(&f, 0, true, true).await;
    let sid = create(&f).await;
    follow_up(&f, &sid).await;
    rounds.round().await;
    let mut tasks = Vec::new();
    for mid in ["a", "b"] {
        let ack = call(
            &f,
            &sid,
            KEY,
            None,
            "message/send",
            message(mid, &["topic"], false),
        )
        .await;
        let alias = ack["result"]["id"].as_str().unwrap().to_owned();
        let before = observe(&f, &sid, json!({"messageId":mid})).await;
        assert_eq!(before["result"]["admission"], "queued");
        assert_eq!(
            call(&f, &sid, KEY, None, CLOSE, json!({"id":alias})).await["error"]["code"],
            -32043
        );
        assert_eq!(observe(&f, &sid, json!({"messageId":mid})).await, before);
        tasks.push(alias);
    }
    rounds.send.send(vec![]).unwrap();
    rounds.round().await;
    rounds.reply(&tasks[0], "reply for A", false);
    rounds.round().await;
    let params = json!({"id":tasks[0]});
    let (a, b) = tokio::join!(
        call(&f, &sid, KEY, None, CLOSE, params.clone()),
        call(&f, &sid, KEY, None, CLOSE, params)
    );
    assert_eq!(a, b);
    assert_eq!(a["result"]["reason"], "turn_settled");
    assert_eq!(
        snapshot(&f, &sid, &tasks[1]).await["status"]["state"],
        "working"
    );
    rounds.finish(&f, &sid).await;
    let silent = snapshot(&f, &sid, &tasks[1]).await;
    assert_eq!(
        silent["status"]["metadata"]["microcrab_reason"],
        "no_reply_invoked"
    );
    assert_eq!(silent["artifacts"], json!([]));
    assert_eq!(durable(&f, &sid).await.1.len(), 2);
    f.state.manager.close().await.unwrap();
}

pub(super) async fn dormant_close(backend: &Backend, f: Fixture) -> Fixture {
    let (client, mut rounds) = Rounds::new();
    let f = backend.open(client.clone(), Some(f)).await;
    let sid = create(&f).await;
    let id = partial(&f, &sid, &mut rounds, "before-restart").await;
    let f = backend.open(client.clone(), Some(f)).await;
    let params = json!({"id":id});
    let closed = call(&f, &sid, KEY, None, CLOSE, params.clone()).await;
    assert_eq!(closed["result"]["reason"], "turn_settled");
    let task = snapshot(&f, &sid, &id).await;
    assert_eq!(task["status"]["state"], "completed");
    assert_eq!(task["artifacts"][0]["parts"][0]["text"], "partial");
    let f = backend.open(client, Some(f)).await;
    assert_eq!(call(&f, &sid, KEY, None, CLOSE, params).await, closed);
    assert_eq!(snapshot(&f, &sid, &id).await, task);
    f
}

mod approval;
#[cfg(feature = "storage-file")]
mod file_faults;
mod polling;
mod readers;
mod restart;

#[tokio::test]
async fn a2a_expired_blocking_wait_releases_reader_and_preserves_follow_up() {
    let (client, mut rounds) = Rounds::new();
    let f = Backend::default().open(client, None).await;
    set(&f, 0, true, true).await;
    let sid = create(&f).await;
    let pending = call(
        &f,
        &sid,
        KEY,
        None,
        "message/send",
        message("blocked", &["topic"], true),
    );
    tokio::pin!(pending);
    tokio::select! {
        _ = rounds.round() => {}
        early = &mut pending => panic!("early response {early}"),
    }
    // Establish a blocked reader before advancing only Tokio's monotonic clock.
    assert!(
        tokio::time::timeout(Duration::from_millis(250), &mut pending)
            .await
            .is_err()
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    let response = tokio::time::timeout(Duration::from_secs(5), &mut pending)
        .await
        .unwrap();
    let task = &response["result"];
    assert_eq!(task["status"]["state"], "working", "{response}");
    assert!(task["status"]["metadata"]["microcrab_reason"].is_null());
    let slots = (0..32)
        .map(|_| f.state.manager.reserve_external_reader().unwrap())
        .collect::<Vec<_>>();
    drop(slots);
    let id = task["id"].as_str().unwrap();
    rounds.reply(id, "first", false);
    rounds.round().await;
    rounds.finish(&f, &sid).await;
    assert_eq!(snapshot(&f, &sid, id).await["status"]["state"], "working");
    follow_up(&f, &sid).await;
    rounds.round().await;
    rounds.reply(id, "last", true);
    rounds.round().await;
    rounds.finish(&f, &sid).await;
    let completed = snapshot(&f, &sid, id).await;
    assert_eq!(
        completed["status"]["metadata"]["microcrab_reason"],
        "turn_settled"
    );
    assert_eq!(completed["artifacts"][0]["parts"][0]["text"], "first");
    assert_eq!(completed["artifacts"][1]["parts"][0]["text"], "last");
    f.state.manager.close().await.unwrap();
}

#[tokio::test]
async fn a2a_user_interrupt_preserves_committed_artifacts_and_terminal_reason() {
    for partial in [false, true] {
        let (client, mut rounds) = Rounds::new();
        let f = Backend::default().open(client, None).await;
        set(&f, 0, true, true).await;
        let sid = create(&f).await;
        let ack = call(
            &f,
            &sid,
            KEY,
            None,
            "message/send",
            message("cancel", &["topic"], false),
        )
        .await;
        let id = ack["result"]["id"].as_str().unwrap();
        rounds.round().await;
        if partial {
            rounds.reply(id, "keep me", false);
            rounds.round().await;
        }
        owner_command(&f, &sid, "session.interrupt", json!({})).await;
        let receipt = settled(&f, &sid, json!({"messageId":"cancel"})).await;
        assert_eq!(receipt["state"], "canceled");
        assert_eq!(receipt["reason"], "cancelled");
        let task = snapshot(&f, &sid, id).await;
        assert_eq!(task["status"]["state"], receipt["state"]);
        assert_eq!(
            task["status"]["metadata"]["microcrab_reason"],
            receipt["reason"]
        );
        assert_eq!(
            task["artifacts"].as_array().unwrap().len(),
            usize::from(partial)
        );
        if partial {
            assert_eq!(task["artifacts"][0]["parts"][0]["text"], "keep me");
        }
        let close = call(&f, &sid, KEY, None, CLOSE, json!({"id":id})).await;
        assert_eq!(close["result"]["reason"], receipt["reason"]);
        let response = send(
            &f,
            request(&sid, KEY, None),
            rpc_body(json!(7), "tasks/resubscribe", json!({"id":id})),
        )
        .await;
        let mut stream = response.into_body().into_data_stream();
        for _ in 0..2 + usize::from(partial) {
            assert!(!sse_frame(&mut stream).await.contains("no_reply_invoked"));
        }
        let (_, terminal) = parse_a2a_sse(&sse_frame(&mut stream).await, &json!(7), None);
        assert_eq!(
            terminal["status"]["metadata"]["microcrab_reason"],
            receipt["reason"]
        );
        assert_eq!(terminal["final"], true);
        assert!(stream.next().await.is_none());
        f.state.manager.close().await.unwrap();
    }
}
