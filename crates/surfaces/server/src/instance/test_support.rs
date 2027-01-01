//! Shared test-only HTTP, cookie, fixture, and loopback provider helpers for managed instance suites.
use super::resources::DeploymentProfile;
use crate::{
    manager::Manager,
    storage::domain::execution::{ExecutionPinEntry, ExecutionPinKind},
};
use axum::{
    Json as AxumJson, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    routing::{get, post},
};
use microcrab_storage::ir::{JournalHeadEntry, OwnerScope};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Arc};
use tokio::{net::TcpListener, sync::oneshot};
use tower::ServiceExt;
use uuid::Uuid;

pub(super) fn web_only_profile(name: &str) -> DeploymentProfile {
    DeploymentProfile::Custom {
        name: name.into(),
        require_web: true,
        require_agent: false,
        require_sandbox_light: false,
        require_sandbox_python: false,
        required_plugins: Vec::new(),
    }
}

pub(super) fn seed_web_entry(public: &Path) {
    fs::create_dir_all(public).unwrap();
    fs::write(
        public.join("index.html"),
        b"<!doctype html><html><body>ok</body></html>",
    )
    .unwrap();
}

pub(super) async fn post_json(
    app: &Router,
    uri: &str,
    origin: &str,
    cookie: Option<&str>,
    body: Value,
) -> axum::response::Response {
    send_json(app, "POST", uri, origin, cookie, body).await
}

pub(super) async fn put_json(
    app: &Router,
    uri: &str,
    origin: &str,
    cookie: Option<&str>,
    body: Value,
) -> axum::response::Response {
    send_json(app, "PUT", uri, origin, cookie, body).await
}

pub(super) async fn delete_json(
    app: &Router,
    uri: &str,
    origin: &str,
    cookie: Option<&str>,
    body: Value,
) -> axum::response::Response {
    send_json(app, "DELETE", uri, origin, cookie, body).await
}

async fn send_json(
    app: &Router,
    method: &str,
    uri: &str,
    origin: &str,
    cookie: Option<&str>,
    body: Value,
) -> axum::response::Response {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::ORIGIN, origin)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    app.clone()
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

pub(super) async fn get_req(
    app: &Router,
    uri: &str,
    cookie: Option<&str>,
) -> axum::response::Response {
    let mut b = Request::builder().method("GET").uri(uri);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    app.clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

pub(super) async fn json_body(resp: axum::response::Response) -> Value {
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub(super) fn cookie_value(resp: &axum::response::Response, name: &str) -> Option<String> {
    resp.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|s| {
            let pair = s.split(';').next()?.trim();
            pair.strip_prefix(&format!("{name}="))
                .map(|_| pair.to_owned())
        })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SessionPersistenceSnapshot {
    pub(super) component_pin: Option<ExecutionPinEntry>,
    pub(super) session_pin: Option<ExecutionPinEntry>,
    pub(super) journal_head: Option<JournalHeadEntry>,
    pub(super) session_effective: Option<(u64, Option<Value>)>,
}

pub(super) async fn snapshot_session_persistence(
    manager: &Manager,
    owner: &str,
    session_id: &str,
) -> SessionPersistenceSnapshot {
    let sys_scope = OwnerScope::new("__system__").unwrap();
    let owner_scope = OwnerScope::new(owner).unwrap();
    let component_pin = manager
        .storage
        .backend()
        .get_pin(&sys_scope, ExecutionPinKind::Component, session_id)
        .await
        .unwrap();
    let session_pin = manager
        .storage
        .backend()
        .get_pin(&sys_scope, ExecutionPinKind::Session, session_id)
        .await
        .unwrap();
    let port = manager.storage.runtime_port();
    let journal_head =
        microcrab_storage::ir::JournalPort::get_head(port.as_ref(), &owner_scope, session_id)
            .await
            .unwrap();
    let session_effective = manager
        .configuration
        .get(owner, "session_effective", session_id)
        .await
        .unwrap()
        .map(|rec| (rec.revision, rec.value));
    SessionPersistenceSnapshot {
        component_pin,
        session_pin,
        journal_head,
        session_effective,
    }
}

pub(super) async fn setup_ready_local_sqlite(app: &Router, origin: &str) -> String {
    let claim = post_json(
        app,
        "/api/v1/setup/identity/local",
        origin,
        None,
        json!({
            "operation_id": Uuid::new_v4(),
            "username": "admin",
            "password": "StrongLocalPassword!123",
        }),
    )
    .await;
    assert_eq!(claim.status(), StatusCode::OK);
    let sc = cookie_value(&claim, "microcrab_session").unwrap();
    let st_t = post_json(
        app,
        "/api/v1/setup/storage/test",
        origin,
        Some(&sc),
        json!({"expected_draft_revision": 1, "backend": "sqlite"}),
    )
    .await;
    assert_eq!(st_t.status(), StatusCode::OK);
    let rev1 = json_body(st_t).await["draft_revision"].as_i64().unwrap();
    let p_skip = post_json(
        app,
        "/api/v1/setup/provider/test",
        origin,
        Some(&sc),
        json!({"expected_draft_revision": rev1, "mode": "skip"}),
    )
    .await;
    assert_eq!(p_skip.status(), StatusCode::OK);
    let rev2 = json_body(p_skip).await["draft_revision"].as_i64().unwrap();
    assert_eq!(
        post_json(
            app,
            "/api/v1/setup/apply",
            origin,
            Some(&sc),
            json!({"operation_id": Uuid::new_v4(), "expected_draft_revision": rev2}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    sc
}

type GatePair = (oneshot::Sender<()>, oneshot::Receiver<()>);

pub(super) struct MockOpenAiServer {
    pub(super) endpoint: String,
    gate: Arc<std::sync::Mutex<Option<GatePair>>>,
    release: std::sync::Mutex<Option<oneshot::Sender<()>>>,
    worker: tokio::task::JoinHandle<()>,
}

impl MockOpenAiServer {
    pub(super) fn arm_gate(&self) -> oneshot::Receiver<()> {
        let (arrived_tx, arrived_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        *self.gate.lock().unwrap() = Some((arrived_tx, release_rx));
        *self.release.lock().unwrap() = Some(release_tx);
        arrived_rx
    }

    pub(super) fn release_gate(&self) {
        if let Some(tx) = self.release.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for MockOpenAiServer {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

pub(super) async fn spawn_mock_openai_provider() -> MockOpenAiServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let gate: Arc<std::sync::Mutex<Option<GatePair>>> = Arc::new(std::sync::Mutex::new(None));
    let handler_gate = gate.clone();
    let router = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                AxumJson(json!({
                    "object": "list",
                    "data": [{ "id": "mock-model", "object": "model" }]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move || {
                let handler_gate = handler_gate.clone();
                async move {
                    let pair = handler_gate.lock().unwrap().take();
                    if let Some((arrived_tx, release_rx)) = pair {
                        let _ = arrived_tx.send(());
                        release_rx
                            .await
                            .expect("provider gate dropped before release");
                    }
                    AxumJson(json!({
                        "id": "chatcmpl-mock",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "mock reply" },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 5,
                            "completion_tokens": 3,
                            "total_tokens": 8
                        }
                    }))
                }
            }),
        );
    let worker = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    MockOpenAiServer {
        endpoint: format!("http://{addr}/v1/chat/completions"),
        gate,
        release: std::sync::Mutex::new(None),
        worker,
    }
}
