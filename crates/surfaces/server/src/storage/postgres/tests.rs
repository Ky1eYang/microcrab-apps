//! Live PostgreSQL parity and catalog introspection tests.
//!
//! Reads connection string strictly from `MICROCRAB_TEST_POSTGRES_URL` (no credentials in Git).
//! Each test creates a unique isolated schema and drops it upon completion.

use super::*;
use crate::storage::domain::operations::{OperationPhase, RequestBinding, TargetKind};

mod pool;

struct TempSchema {
    url: String,
    name: String,
}

impl TempSchema {
    async fn create(url: &str) -> Option<Self> {
        let name = format!("mc_test_{}", uuid::Uuid::new_v4().simple());
        let (client, conn) = tokio_postgres::connect(url, NoTls).await.ok()?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        client
            .batch_execute(&format!("CREATE SCHEMA \"{name}\""))
            .await
            .expect("create isolated test schema");
        Some(Self {
            url: url.to_owned(),
            name,
        })
    }

    async fn drop_schema(self) {
        if let Ok((client, conn)) = tokio_postgres::connect(&self.url, NoTls).await {
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let _ = client
                .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", self.name))
                .await;
        }
    }
}

async fn admit_ready(store: &PostgresStorageInstance, owner: &str, sid: &str, op_id: &str) {
    let scope = SessionScope {
        owner: owner.into(),
        root_session: sid.into(),
        session_id: sid.into(),
        parent_session: None,
        project_id: None,
    };
    let binding = RequestBinding {
        op_id: op_id.into(),
        owner: owner.into(),
        target_kind: TargetKind::Session,
        session_id: Some(sid.into()),
        subject: None,
        method: "session.create".into(),
        input_hash: canonical_hash("admit", &(owner, sid)).expect("h"),
    };
    let adm = store
        .admit_session(
            scope,
            Some("coding".into()),
            "t".into(),
            Some(br#"{"mode":"default"}"#.to_vec()),
            None,
            binding,
            10,
        )
        .await
        .expect("admit");
    store
        .settle_session_operation(
            &OwnerScope::new(owner).expect("o"),
            op_id,
            adm.value.1.rev,
            adm.value.0.rev,
            SessionStateKind::Ready,
            None,
            OperationPhase::Succeeded,
            Some(br#"{"ok":true}"#.to_vec().into()),
            None,
            None,
            None,
            11,
        )
        .await
        .expect("settle");
}

#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn postgres_introspects_30_64_13_2_and_passes_parity_suite() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL")
        .expect("MICROCRAB_TEST_POSTGRES_URL must be set for live postgres parity test");
    let schema = TempSchema::create(&url)
        .await
        .expect("connect test postgres");
    let pg = PostgresStorageInstance::open(&url, &schema.name, "ns-pg-test", 64, 8)
        .await
        .expect("bootstrap 30-table postgres schema");

    // 1. Introspect live PostgreSQL system catalogs.
    let client = pg.acquire().await.expect("client");
    let table_count: i64 = client
        .query_one(
            "SELECT count(*) FROM information_schema.tables WHERE table_schema = $1 AND table_type = 'BASE TABLE'",
            &[&schema.name],
        )
        .await
        .expect("count tables")
        .get(0);
    assert_eq!(table_count, 30);

    let fk_count: i64 = client
        .query_one(
            "SELECT count(*) FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace WHERE n.nspname = $1 AND c.contype = 'f'",
            &[&schema.name],
        )
        .await
        .expect("count fks")
        .get(0);
    assert_eq!(fk_count, 64);

    let uq_count: i64 = client
        .query_one(
            "SELECT count(*) FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace WHERE n.nspname = $1 AND c.contype = 'u'",
            &[&schema.name],
        )
        .await
        .expect("count uqs")
        .get(0);
    assert_eq!(uq_count, 13);

    let partial_uq_count: i64 = client
        .query_one(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = $1 AND indexdef LIKE 'CREATE UNIQUE INDEX%' AND indexdef LIKE '%WHERE%'",
            &[&schema.name],
        )
        .await
        .expect("count partial uqs")
        .get(0);
    assert_eq!(partial_uq_count, 2);
    drop(client);

    // 2. Concurrent duplicate admission -> 1 winner, 19 zero-write replays.
    let scope = SessionScope {
        owner: "alice".into(),
        root_session: "s-race".into(),
        session_id: "s-race".into(),
        parent_session: None,
        project_id: None,
    };
    let binding = RequestBinding {
        op_id: "op-race".into(),
        owner: "alice".into(),
        target_kind: TargetKind::Session,
        session_id: Some("s-race".into()),
        subject: None,
        method: "session.create".into(),
        input_hash: canonical_hash("race", &1).expect("h"),
    };
    let mut handles = Vec::new();
    for _ in 0..20 {
        let p = pg.clone();
        let sc = scope.clone();
        let b = binding.clone();
        handles.push(tokio::spawn(async move {
            p.admit_session(sc, None, "r".into(), None, None, b, 1)
                .await
                .expect("race admit")
        }));
    }
    let mut fresh = 0usize;
    let mut replayed = 0usize;
    for h in handles {
        let out = h.await.expect("join");
        if out.replayed {
            assert!(out.writes.is_zero_business_write());
            replayed += 1;
        } else {
            fresh += 1;
        }
    }
    assert_eq!(fresh, 1);
    assert_eq!(replayed, 19);

    // 3. Parity checks: ABA + persistent redo + O(1) inbox + multi-frame content + owner-only op.
    let owner = OwnerScope::new("alice").expect("owner");
    admit_ready(&pg, "alice", "s1", "op-s1").await;
    let n_a = Digest32::of_bytes(b"na");
    let n_b = Digest32::of_bytes(b"nb");
    let mk = |cid: &str,
              rev: u64,
              sel: Option<Digest32>,
              node: Digest32,
              data: &[u8],
              redo: RedoUpdate| HistoryCommit {
        segments: Vec::new(),
        owner: "alice".into(),
        session_id: "s1".into(),
        commit_id: cid.into(),
        op_id: None,
        step: 0,
        input_hash: canonical_hash("c", &cid).expect("h"),
        expected_rev: rev,
        expected_selected: sel,
        node: HistoryNodeEntry {
            owner: "alice".into(),
            session_id: "s1".into(),
            node,
            parent_node: sel,
            epoch: 1,
            request_head: None,
            kind: HistoryNodeKind::SessionPatch,
            payload: Digest32::of_bytes(data),
            header_bytes: b"h".to_vec(),
            replay_nodes: 1,
            replay_bytes: data.len() as u64,
        },
        payload_bytes: data.to_vec(),
        action: "append".into(),
        travel: None,
        redo_update: redo,
    };
    pg.commit_history(mk("c1", 0, None, n_a, b"a", RedoUpdate::Keep))
        .await
        .expect("c1");
    pg.commit_history(mk("c2", 1, Some(n_a), n_b, b"b", RedoUpdate::Push(n_a)))
        .await
        .expect("c2");
    let mut c3 = mk("c3", 2, Some(n_b), n_a, b"a", RedoUpdate::Push(n_b));
    c3.node.parent_node = None;
    pg.commit_history(c3).await.expect("c3");
    assert_eq!(
        pg.get_redo_stack(&owner, "s1", 10).await.expect("redo"),
        vec![n_b, n_a]
    );
    assert!(
        pg.commit_history(mk(
            "stale",
            1,
            Some(n_a),
            Digest32::of_bytes(b"x"),
            b"x",
            RedoUpdate::Keep
        ))
        .await
        .is_err()
    );

    // O(1) inbox
    pg.init_agent(&owner, "s1", "coding".into())
        .await
        .expect("init");
    let mut rev = 0;
    for i in 1..=50u64 {
        let out = pg
            .admit_message(
                &owner,
                "s1",
                "coding",
                format!("m-{i}"),
                Digest32::of_bytes(format!("i-{i}").as_bytes()),
                b"body",
                None,
            )
            .await
            .expect("msg");
        assert_eq!(out.writes.rows_updated, 1);
        assert_eq!(out.writes.rows_inserted, if i == 1 { 2 } else { 1 });
        rev = out.value.0.rev;
    }
    let c = pg
        .consume_message(&owner, "s1", "m-1", rev)
        .await
        .expect("consume");
    assert_eq!(c.writes.rows_updated, 2);
    assert_eq!(c.writes.rows_inserted, 0);

    // Multi-frame content > F=64
    let big = vec![0x99u8; 64 * 3 + 9];
    let dom = ContentDomain::Session {
        owner: "alice".into(),
        session_id: "s1".into(),
    };
    let cref = pg.put_bytes(&dom, &big).await.expect("put big");
    assert_eq!(
        pg.chunk_count(&dom, cref.value.digest).await.expect("cc"),
        Some(4)
    );
    assert_eq!(
        pg.get_bytes(&dom, cref.value.digest)
            .await
            .expect("get big"),
        Some(big)
    );

    // 4. Writer epoch takeover fences old authority.
    let pg2 = PostgresStorageInstance::open(&url, &schema.name, "ns-pg-test", 64, 4)
        .await
        .expect("takeover");
    assert_eq!(pg2.writer_epoch(), pg.writer_epoch() + 1);
    let fenced = pg
        .put_bytes(&dom, b"stale-writer")
        .await
        .expect_err("stale writer_epoch must fail");
    assert!(matches!(fenced, StoreError::Conflict(_)));

    // 5. Read-only handle refuses writes.
    let ro = PostgresStorageInstance::open_readonly(&url, &schema.name, "ns-pg-test", 64)
        .await
        .expect("ro");
    assert!(matches!(
        ro.put_bytes(&dom, b"nope").await.expect_err("ro write"),
        StoreError::DeniedScope(_)
    ));

    pg.drain().await.expect("drain 1");
    pg2.drain().await.expect("drain 2");
    ro.drain().await.expect("drain ro");
    schema.drop_schema().await;
}
