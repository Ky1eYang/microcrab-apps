//! Every root or delegate attempt has exactly one durable owner. A live
//! group accepts only new committed rows and cold reads fold the same facts.
use super::{
    AppDirectory, AppStorage, CAP, ContentDomain, Directory, SessionScope, StoreResult, StreamKey,
    StreamKind, StreamPort, WriteCounts, sample_session,
};
use microcrab_auditor::{AuditBody, AuditOutcome, Auditor, Moment, NoopAuditor};
use microcrab_creator::{UsageAuditor, UsageLedger};
use microcrab_protocol::Usage;
use microcrab_storage::usage::UsageStreamHandle;
use std::sync::Arc;

const OWNER: &str = "usage-owner";
const ROOT: &str = "usage-root";
const CHILD: &str = "usage-child";
const LEAF: &str = "usage-grandchild";
const NAME: &str = "usage.jsonl";

fn source(storage: &AppStorage, sid: &str) -> UsageStreamHandle {
    UsageStreamHandle::new(storage.runtime_port(), OWNER, sid, NAME)
}

fn key(sid: &str) -> StreamKey {
    StreamKey {
        owner: OWNER.into(),
        session_id: sid.into(),
        kind: StreamKind::Usage,
        ledger: NAME.into(),
    }
}

fn attempt(input: u64, cached: Option<u64>) -> Usage {
    Usage {
        samples: 1,
        input_tokens: Some(input),
        cache_read_tokens: cached,
        provider_details: vec![serde_json::json!({"raw":"x".repeat(4096)})],
        ..Default::default()
    }
}

fn publish(auditor: &UsageAuditor, id: &str, usage: Usage) {
    auditor.publish(
        Moment::RoundCompleted,
        AuditBody {
            call_id: Some(id.into()),
            outcome: Some(AuditOutcome::Accepted),
            usage: Some(usage),
            ..Default::default()
        },
    );
}

async fn verify<F: std::future::Future<Output = StoreResult<AppStorage>>>(open: impl Fn() -> F) {
    {
        let storage = open().await.unwrap();
        let directory = AppDirectory::new(storage.clone());
        for (owner, sid) in [
            (OWNER, ROOT),
            (OWNER, "other-root"),
            ("second-owner", "foreign"),
        ] {
            directory
                .create(sample_session(owner, sid, 1))
                .await
                .unwrap();
        }
        for (parent, sid) in [(ROOT, CHILD), (CHILD, LEAF)] {
            storage
                .backend()
                .ensure_child_session(
                    SessionScope {
                        owner: OWNER.into(),
                        session_id: sid.into(),
                        root_session: ROOT.into(),
                        parent_session: Some(parent.into()),
                        project_id: None,
                    },
                    10,
                )
                .await
                .unwrap();
        }
        for (owner, sid) in [(OWNER, "other-root"), ("second-owner", "foreign")] {
            UsageStreamHandle::new(storage.runtime_port(), owner, sid, NAME)
                .append_with_metrics(
                    "unrelated",
                    &serde_json::to_vec(&attempt(999, None)).unwrap(),
                    None,
                )
                .await
                .unwrap();
        }
        let (main, group) = UsageLedger::open_group(source(&storage, ROOT))
            .await
            .unwrap();
        let child = UsageLedger::open(source(&storage, CHILD)).await.unwrap();
        let first = UsageAuditor::new(main.clone(), group.clone(), Arc::new(NoopAuditor));
        let second = UsageAuditor::new(child.clone(), group.clone(), Arc::new(NoopAuditor));
        // Same coordinates in two ledgers are two independent facts.
        publish(&first, "a", attempt(100, Some(20)));
        publish(&second, "a", attempt(10, None));
        publish(&first, "b", attempt(20, Some(10)));
        publish(&first, "a", attempt(100, Some(20)));
        publish(&second, "a", attempt(10, None));
        main.close().await.unwrap();
        child.close().await.unwrap();
        group.close().await.unwrap();
        assert_eq!(main.total().input_tokens, Some(120));
        assert_eq!(group.total().input_tokens, Some(130));
        assert_eq!(group.total().samples, 3);
        assert_eq!(group.total().cache_read_tokens, None);
        assert_eq!(group.snapshot().cache.paired_samples, 2);
        assert_eq!(group.snapshot().cache.cache_read_tokens, Some(30));
        assert_eq!(
            UsageLedger::read_group(&mut source(&storage, ROOT))
                .await
                .unwrap(),
            (main.snapshot(), group.snapshot())
        );

        let db = storage.backend();
        let root_key = key(ROOT);
        let head = StreamPort::get_head(&**db, &root_key)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((head.seq, head.checkpoint_seq), (2, Some(2)));
        let domain = ContentDomain::Session {
            owner: OWNER.into(),
            session_id: ROOT.into(),
        };
        let summary = db
            .get_bytes(&domain, head.checkpoint.unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(summary.len() < 1024);
        let first_row = db.read_events(&root_key, 0, 1).await.unwrap().remove(0);
        let body = db
            .get_bytes(&domain, first_row.body)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Usage>(&body).unwrap(),
            attempt(100, Some(20))
        );
        let replay = db
            .advance_usage_checkpoint(&root_key, 0, 2, &summary)
            .await
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.writes, WriteCounts::zero());
        for (before, next, bytes) in [
            (2, 2, b"bad".as_slice()),
            (2, 1, &summary),
            (2, 3, &summary),
        ] {
            assert!(
                db.advance_usage_checkpoint(&root_key, before, next, bytes)
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            StreamPort::get_head(&**db, &root_key)
                .await
                .unwrap()
                .unwrap(),
            head
        );
        // Interrupt the path after the fact, before a later summary or volatile update.
        for (sid, tokens) in [(CHILD, 11), (LEAF, 19)] {
            let mut writer = source(&storage, sid);
            writer.recover_entries().await.unwrap();
            writer
                .append_with_metrics(
                    "suffix",
                    &serde_json::to_vec(&attempt(tokens, Some(2))).unwrap(),
                    None,
                )
                .await
                .unwrap();
        }
        storage.drain().await.unwrap();
    }

    let storage = open().await.unwrap();
    let detached = UsageLedger::read_group(&mut source(&storage, ROOT))
        .await
        .unwrap();
    assert_eq!(detached.0.total.samples, 2);
    assert_eq!(detached.1.total.samples, 5);
    assert_eq!(detached.1.total.input_tokens, Some(160));
    assert_eq!(detached.1.cache.attempted_samples, 5);
    assert_eq!(detached.1.cache.paired_samples, 4);
    assert_eq!(detached.1.cache.input_tokens, Some(150));
    assert_eq!(detached.1.cache.cache_read_tokens, Some(34));
    let (main, group) = UsageLedger::open_group(source(&storage, ROOT))
        .await
        .unwrap();
    assert_eq!((main.snapshot(), group.snapshot()), detached);
    let auditor = UsageAuditor::new(main.clone(), group.clone(), Arc::new(NoopAuditor));
    publish(&auditor, "a", attempt(100, Some(20)));
    publish(&auditor, "c", attempt(40, Some(8)));
    main.close().await.unwrap();
    group.close().await.unwrap();
    assert_eq!(group.total().input_tokens, Some(200));
    assert_eq!(group.total().samples, 6);
    assert_eq!(
        UsageLedger::read_group(&mut source(&storage, ROOT))
            .await
            .unwrap(),
        (main.snapshot(), group.snapshot())
    );
    for sid in [ROOT, CHILD, LEAF] {
        let aggregate = StreamKey {
            ledger: "aggregate_usage.jsonl".into(),
            ..key(sid)
        };
        assert!(
            StreamPort::get_head(&**storage.backend(), &aggregate)
                .await
                .unwrap()
                .is_none()
        );
    }
    storage.drain().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn derived_usage_memory() {
    let mem = AppStorage::open_memory("group-mem", CAP);
    verify(|| std::future::ready(Ok(mem.clone()))).await;
}

#[cfg(feature = "storage-file")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn derived_usage_file() {
    let dir = tempfile::tempdir().unwrap();
    verify(|| std::future::ready(AppStorage::open_file(dir.path(), "group-file", CAP))).await;
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn derived_usage_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    verify(|| {
        std::future::ready(AppStorage::open_sqlite(
            dir.path().join("group.db"),
            "group-sqlite",
            CAP,
        ))
    })
    .await;
}

#[cfg(feature = "storage-postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn derived_usage_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_group_{}", uuid::Uuid::new_v4().simple());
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
    let options = super::PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "group-pg".into(),
        frame_cap: CAP,
        max_conns: 4,
        read_only: false,
    };
    let result = tokio::spawn(async move {
        verify(|| AppStorage::open_postgres(options.clone())).await;
    })
    .await;
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    result.unwrap();
}
