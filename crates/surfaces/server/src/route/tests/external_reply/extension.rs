//! Independent JSON fixtures. Exercise the public router and inspect the durable IR separately.
use super::*;
use crate::{config::Storage, storage::app::AppStorage};
use microcrab_storage::ir::{
    InboxHeadEntry, InboxMessageEntry, InboxPort, InboxStatus, OwnerScope,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const URI: &str = "urn:microcrab:a2a:external-dialogue:v1";
const HEADER: &str = "x-a2a-extensions";
const OBSERVE: &str = "microcrab/operations/get";
const CLOSE: &str = "microcrab/dialogues/close";
const KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[derive(Default)]
struct Counter(AtomicUsize);

#[async_trait::async_trait]
impl microcrab_session::Client for Counter {
    async fn complete(
        &self,
        _: &microcrab_generate_transport::Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(microcrab_protocol::Response {
            content: PRIVATE.into(),
            provider_metadata: None,
            tool_calls: Vec::new(),
            usage: Default::default(),
        })
    }
}

#[derive(Default)]
struct Backend {
    engine: Option<Storage>,
    schema: Option<String>,
}

impl Backend {
    fn persistent(engine: Storage) -> Self {
        Self {
            engine: Some(engine),
            schema: (engine == Storage::Postgres)
                .then(|| format!("mc_test_{}", uuid::Uuid::new_v4().simple())),
        }
    }

    async fn open(
        &self,
        client: Arc<dyn microcrab_session::Client>,
        prior: Option<Fixture>,
    ) -> Fixture {
        let create = prior.is_none();
        let root = if let Some(fixture) = prior {
            fixture.state.manager.close().await.unwrap();
            let Fixture {
                _root,
                router,
                state,
                ..
            } = fixture;
            drop(router);
            drop(state);
            _root
        } else {
            tempfile::tempdir().unwrap()
        };
        self.start(client, root, create).await
    }

    async fn start(
        &self,
        client: Arc<dyn microcrab_session::Client>,
        root: tempfile::TempDir,
        create: bool,
    ) -> Fixture {
        let mut config = Fixture::config(root.path(), None);
        let storage = if let Some(engine) = self.engine {
            config.storage = engine;
            if let Some(schema) = &self.schema {
                config.postgres = Some(crate::config::PostgresConfig {
                    url: std::env::var("MICROCRAB_TEST_POSTGRES_URL")
                        .expect("isolated PostgreSQL test URL"),
                    schema: schema.clone(),
                    max_conns: 8,
                });
            }
            crate::manager::open_app_storage(&config).await.unwrap()
        } else {
            AppStorage::open_memory(config.data_dir.to_string_lossy(), config.max_frame_bytes)
        };
        let auth = crate::auth::Auth::new(config.auth.clone()).unwrap();
        let frontend = config.frontend_dir.clone();
        let manager = crate::manager::Manager::with_test_storage(config, client, storage)
            .await
            .unwrap();
        let state = Arc::new(Application { auth, manager });
        let router = crate::route::router(state.clone(), &frontend);
        Fixture::from_router(root, router, state, create).await
    }

    #[cfg(feature = "storage-postgres")]
    async fn postgres(&self) -> tokio_postgres::Client {
        let url =
            std::env::var("MICROCRAB_TEST_POSTGRES_URL").expect("isolated PostgreSQL test URL");
        let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client
    }
}

async fn set(f: &Fixture, revision: u64, enabled: bool, replace: bool) {
    let speakers = if replace {
        json!({
            "monitor":{"action":"set","key":{"kind":"custom","value":KEY}},
            "other":{"action":"set","key":{"kind":"custom","value":OTHER}}
        })
    } else {
        // PUT replaces the complete Project layer, even when toggling only the flag.
        let keep = json!({"action":"set","key":{"kind":"keep"}});
        json!({"monitor":keep,"other":keep})
    };
    let response = f
        .request(
            "PUT",
            SPEAKERS,
            Some(json!({
                "operation_id":uuid::Uuid::new_v4().to_string(),"expected_revision":revision,
                "enabled":enabled,"speakers":speakers,
            })),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}

async fn create(f: &Fixture) -> String {
    let response = f
        .request(
            "POST",
            "/api/v1/sessions",
            Some(json!({
                "project_id":"workspace","operation_id":uuid::Uuid::new_v4().to_string(),
            })),
        )
        .await;
    body(response).await["id"].as_str().unwrap().to_owned()
}

fn message(mid: &str, parts: &[&str], blocking: bool) -> Value {
    json!({"message":{"kind":"message","role":"user","messageId":mid,
           "parts":parts.iter().map(|text|json!({"kind":"text","text":text})).collect::<Vec<_>>()},
           "configuration":{"blocking":blocking,"acceptedOutputModes":["text/plain"]}})
}

fn request(sid: &str, bearer: &str, op: Option<&str>) -> axum::http::request::Builder {
    let builder = rpc_request(&format!("/api/v1/a2a/sessions/{sid}"), bearer)
        .header(HEADER, format!("urn:ignored, {URI}"));
    if let Some(operation) = op {
        builder.header("idempotency-key", operation)
    } else {
        builder
    }
}

async fn call(
    f: &Fixture,
    sid: &str,
    bearer: &str,
    op: Option<&str>,
    method: &str,
    params: Value,
) -> Value {
    let response = send(
        f,
        request(sid, bearer, op),
        rpc_body(json!(42), method, params),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "{method}");
    assert_eq!(response.headers()[HEADER], URI);
    let reply = body(response).await;
    assert_eq!(reply["id"], 42, "{reply}");
    assert!(!reply.to_string().contains(PRIVATE));
    assert!(!reply.to_string().contains(bearer));
    reply
}

async fn observe(f: &Fixture, sid: &str, selector: Value) -> Value {
    call(f, sid, KEY, None, OBSERVE, selector).await
}

async fn snapshot(f: &Fixture, sid: &str, alias: &str) -> Value {
    let response = call(f, sid, KEY, None, "tasks/get", json!({"id":alias})).await;
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

async fn settled(f: &Fixture, sid: &str, selector: Value) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let value = observe(f, sid, selector.clone()).await;
            assert!(value.get("error").is_none(), "{value}");
            if value["result"]["reason"].is_string() {
                return value["result"].clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

async fn durable(f: &Fixture, sid: &str) -> (InboxHeadEntry, Vec<InboxMessageEntry>) {
    let owner = OwnerScope::new(f.owner_of(&f.token)).unwrap();
    let store = f.state.manager.storage.backend().as_ref();
    let head = InboxPort::get_head(store, &owner, sid)
        .await
        .unwrap()
        .unwrap();
    let mut rows = store
        .list_inbox_messages(&owner, sid, &head.agent, None)
        .await
        .unwrap();
    rows.sort_by_key(|row| row.ordinal);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.owner, f.owner_of(&f.token));
        assert_eq!(row.session_id, sid);
        assert_eq!(row.agent, head.agent);
        assert_eq!(row.ordinal, i as u64 + 1);
        assert_eq!(row.status, InboxStatus::Consumed);
        assert!(row.carrier.is_none());
        let proof = row.dialogue_bytes.as_deref().unwrap();
        assert!(!String::from_utf8_lossy(proof).contains(KEY));
        assert!(!String::from_utf8_lossy(proof).contains("fixture-secret-text"));
    }
    assert_eq!(head.next_ordinal, rows.len() as u64 + 1);
    (head, rows)
}

fn check_receipt(receipt: &Value, sid: &str, alias: &str, op: &str) {
    assert_eq!(
        receipt,
        &json!({"operationId":op,"admission":"consumed","taskId":alias,
        "contextId":sid,"state":"completed","reason":"no_reply_invoked"})
    );
}

mod historical;
mod interaction;
mod matrix;
mod scope;
