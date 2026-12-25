//! Cross-backend verification that `CreatorJournal` and `AuditHandle` share
//! content-addressed bodies within one session scope and isolate foreign scopes.

use crate::storage::app::AppStorage;
use crate::storage::domain::operations::{RequestBinding, TargetKind};
use microcrab_protocol::ToolDefinition;
use microcrab_session::context::system::PromptConfig;
use microcrab_session::{
    Journal, Limits, NavigationBoundary, Recover, SessionState, context::Context,
};
use microcrab_storage::CreatorJournal;
use microcrab_storage::audit::{AuditHandle, AuditScope};
use microcrab_storage::ir::{ContentDomain, Digest32, SessionScope, StreamKey, StreamKind};
use serde_json::json;

fn make_recover(ctx: &Context) -> Recover {
    Recover {
        prompt_config: Some(PromptConfig::default()),
        state: SessionState::new(Limits::default()),
        context: ctx.snapshot().unwrap(),
        continuation: None,
        workspace: None,
        cache_report: None,
        agent: None,
    }
}

async fn check_storage(storage: AppStorage) {
    for sid in ["frame-a", "frame-b"] {
        storage
            .backend()
            .admit_session(
                SessionScope {
                    owner: "owner".into(),
                    root_session: sid.into(),
                    session_id: sid.into(),
                    parent_session: None,
                    project_id: None,
                },
                None,
                sid.into(),
                None,
                None,
                RequestBinding {
                    op_id: format!("create-{sid}"),
                    owner: "owner".into(),
                    target_kind: TargetKind::Session,
                    session_id: Some(sid.into()),
                    subject: None,
                    method: "session.admit".into(),
                    input_hash: Digest32::of_bytes(sid.as_bytes()),
                },
                100,
            )
            .await
            .unwrap();
    }
    let body = "reusable text\n".repeat(330);
    let digest = Digest32::of_bytes(body.as_bytes());
    let mut live = Context::new(
        "immutable system text".repeat(256),
        vec![ToolDefinition {
            name: "current".into(),
            description: "stable tool description".repeat(256),
            parameters: json!({"type":"object"}),
            attachment_types: Vec::new(),
        }],
        Limits::default().max_context_bytes,
    )
    .unwrap();
    let inventory = json!([{"policy":"fixed".repeat(1024)}]);
    live.admit_user(body.clone(), &json!({"n":0,"permission":inventory}))
        .unwrap();
    let (journal, _) = CreatorJournal::open(storage.runtime_port(), "owner", "frame-a", false)
        .await
        .unwrap();
    let first = make_recover(&live);
    journal
        .commit_boundary(first.clone(), NavigationBoundary::InterTurn)
        .await
        .unwrap();
    let cursor = journal.cursor().await.unwrap();
    journal.commit(first).await.unwrap();
    assert_eq!(journal.cursor().await, Some(cursor.clone()));

    live.admit_user(body.clone(), &json!({"n":1,"permission":inventory}))
        .unwrap();
    let second = make_recover(&live);
    let expected = serde_json::to_vec(&second).unwrap();
    journal.commit(second).await.unwrap();
    let next = journal.cursor().await.unwrap();
    assert_ne!(next, cursor);

    let (_, restored) = CreatorJournal::open(storage.runtime_port(), "owner", "frame-a", true)
        .await
        .unwrap();
    assert_eq!(serde_json::to_vec(&restored.unwrap()).unwrap(), expected);

    let domain = ContentDomain::Session {
        owner: "owner".into(),
        session_id: "frame-a".into(),
    };
    assert_eq!(
        storage
            .backend()
            .get_bytes(&domain, digest)
            .await
            .unwrap()
            .unwrap(),
        body.as_bytes()
    );

    let audit = AuditHandle::new(
        storage.runtime_port(),
        AuditScope::new("owner", "frame-a", "frame-a"),
    );
    let mut ledger = Vec::new();
    let mut previous = None;
    for seq in 1..=3 {
        let mut raw =
            serde_json::to_vec(&json!({"id":seq,"envelope":{"payload":[{"text":body}]}})).unwrap();
        raw.push(b'\n');
        let hash = Digest32::of_bytes(&raw).to_hex();
        audit
            .append(seq - 1, previous.as_deref(), seq, &hash, &raw)
            .await
            .unwrap();
        audit
            .append(seq - 1, previous.as_deref(), seq, &hash, &raw)
            .await
            .unwrap();
        previous = Some(hash);
        ledger.extend_from_slice(&raw);
    }
    assert_eq!(audit.revision().await.unwrap(), Some(3));
    let events = storage
        .backend()
        .read_events(
            &StreamKey {
                owner: "owner".into(),
                session_id: "frame-a".into(),
                kind: StreamKind::Audit,
                ledger: String::new(),
            },
            0,
            3,
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    for event in events {
        assert_eq!(event.event_kind, microcrab_storage::ir::AUDIT_BODIES);
        let envelope = storage
            .backend()
            .get_bytes(&domain, event.body)
            .await
            .unwrap()
            .unwrap();
        assert!(envelope.len() < body.len());
    }
    let page = audit.read_events_page(0, 10).await.unwrap().unwrap();
    let actual: Vec<u8> = page.into_iter().flat_map(|(_, b)| b).collect();
    assert_eq!(actual, ledger);

    let orphan = "rejected".repeat(500);
    let rejected = serde_json::to_vec(&json!({"text":orphan})).unwrap();
    assert!(
        audit
            .append(0, None, 4, &"f".repeat(64), &rejected)
            .await
            .is_err()
    );
    assert!(
        storage
            .backend()
            .get_bytes(&domain, Digest32::of_bytes(orphan.as_bytes()))
            .await
            .unwrap()
            .is_none()
    );
    for other in [
        ContentDomain::Session {
            owner: "owner".into(),
            session_id: "frame-b".into(),
        },
        ContentDomain::OwnerLibrary {
            owner: "owner".into(),
        },
    ] {
        assert!(
            storage
                .backend()
                .get_bytes(&other, digest)
                .await
                .unwrap()
                .is_none()
        );
    }
    storage.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_reconstructs_scoped_journal_and_audit_bodies() {
    let dir = tempfile::tempdir().unwrap();
    check_storage(AppStorage::open_file(dir.path(), "frames", 65536).unwrap()).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_reconstructs_scoped_journal_and_audit_bodies() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("frames.db");
    check_storage(AppStorage::open_sqlite(&path, "frames", 65536).unwrap()).await;
    let conn = rusqlite::Connection::open(path).unwrap();
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM contents WHERE owner='owner' AND scope LIKE '%frame-a%' AND length=?1",
        ["reusable text\n".len() as i64 * 330], |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1, "one body across journal and audit records");
}

#[cfg(feature = "storage-postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn postgres_reconstructs_scoped_journal_and_audit_bodies() {
    use crate::storage::app::PostgresOpenOptions;
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_frame_{}", uuid::Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let options = PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "frames".into(),
        frame_cap: 65536,
        max_conns: 4,
        read_only: false,
    };
    let result = tokio::spawn(async move {
        check_storage(AppStorage::open_postgres(options).await.unwrap()).await;
    })
    .await;
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    result.unwrap();
}
