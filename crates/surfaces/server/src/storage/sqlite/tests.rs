//! Durable SQLite 30-table adapter tests: reopen, schema refusal, O(1) inbox/redo,
//! content chunking/dedup/isolation, owner-only operations and ABA fencing.

mod pressure;

use super::*;
use crate::storage::domain::operations::{
    OperationPhase, OwnerOutcomePayload, OwnerReceipt, RequestBinding, TargetKind,
};
use tempfile::TempDir;

async fn admit_ready(store: &SqliteStorageInstance, owner: &str, sid: &str, op_id: &str) {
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
        input_hash: canonical_hash("admit", &(owner, sid)).expect("hash"),
    };
    let admitted = store
        .admit_session(
            scope,
            Some("coding".into()),
            "title".into(),
            Some(br#"{"mode":"default"}"#.to_vec()),
            None,
            binding,
            10,
        )
        .await
        .expect("admit");
    store
        .settle_session_operation(
            &OwnerScope::new(owner).expect("owner"),
            op_id,
            admitted.value.1.rev,
            admitted.value.0.rev,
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
async fn rejects_old_or_mixed_schema_without_modifying_bytes() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("legacy.sqlite");
    {
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch("CREATE TABLE microcrab_schema(component TEXT PRIMARY KEY, version INTEGER NOT NULL); INSERT INTO microcrab_schema VALUES ('old', 1);")
            .expect("seed legacy");
    }
    let before = std::fs::read(&db).expect("read before");
    let err = match SqliteStorageInstance::open(&db, "ns-1", 1024) {
        Ok(_) => panic!("must refuse legacy schema"),
        Err(e) => e,
    };
    assert!(matches!(err, StoreError::Unsupported(_)));
    let after = std::fs::read(&db).expect("read after");
    assert_eq!(before, after, "refused DB must remain byte-identical");
}

#[tokio::test]
async fn readonly_open_never_creates_missing_db_and_rejects_writes() {
    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("absent.sqlite");
    assert!(SqliteStorageInstance::open_readonly(&missing, "ns-1", 1024).is_err());
    assert!(!missing.exists(), "readonly open must never create files");

    let db = dir.path().join("store.sqlite");
    let writer = SqliteStorageInstance::open(&db, "ns-1", 1024).expect("open writer");
    admit_ready(&writer, "alice", "s1", "op-1").await;
    writer.drain().await.expect("drain");

    let ro = SqliteStorageInstance::open_readonly(&db, "ns-1", 1024).expect("open ro");
    let sess = ro
        .get_session(&OwnerScope::new("alice").expect("o"), "s1")
        .await
        .expect("read")
        .expect("exists");
    assert_eq!(sess.state, SessionStateKind::Ready);
    let write_err = ro
        .put_bytes(
            &ContentDomain::Session {
                owner: "alice".into(),
                session_id: "s1".into(),
            },
            b"nope",
        )
        .await
        .expect_err("must deny write on readonly");
    assert!(matches!(write_err, StoreError::DeniedScope(_)));
}

#[tokio::test]
async fn durable_reopen_aba_persistent_redo_and_o1_inbox() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("durable.sqlite");
    let owner = OwnerScope::new("alice").expect("owner");
    let payload_a = b"state-a".to_vec();
    let payload_b = b"state-b".to_vec();
    let node_a = Digest32::of_bytes(b"node-a");
    let node_b = Digest32::of_bytes(b"node-b");

    {
        let s = SqliteStorageInstance::open(&db, "ns-dur", 64).expect("open 1");
        assert!(s.is_durable().await);
        admit_ready(&s, "alice", "s1", "op-init").await;

        let commit = |cid: &str,
                      rev: u64,
                      sel: Option<Digest32>,
                      node: Digest32,
                      data: &[u8],
                      redo: RedoUpdate| {
            HistoryCommit {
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
            }
        };

        s.commit_history(commit("c1", 0, None, node_a, &payload_a, RedoUpdate::Keep))
            .await
            .expect("c1");
        s.commit_history(commit(
            "c2",
            1,
            Some(node_a),
            node_b,
            &payload_b,
            RedoUpdate::Push(node_a),
        ))
        .await
        .expect("c2");
        let mut c3 = commit(
            "c3",
            2,
            Some(node_b),
            node_a,
            &payload_a,
            RedoUpdate::Push(node_b),
        );
        c3.node.parent_node = None;
        s.commit_history(c3).await.expect("c3");

        // Stale ABA write must conflict.
        assert!(
            s.commit_history(commit(
                "cStale",
                1,
                Some(node_a),
                Digest32::of_bytes(b"x"),
                b"x",
                RedoUpdate::Keep
            ))
            .await
            .is_err()
        );

        // O(1) inbox across 200 items + single consume.
        s.init_agent(&owner, "s1", "coding".into())
            .await
            .expect("init inbox");
        let mut rev = 0;
        for i in 1..=200u64 {
            let out = s
                .admit_message(
                    &owner,
                    "s1",
                    "coding",
                    format!("m-{i}"),
                    Digest32::of_bytes(format!("i-{i}").as_bytes()),
                    b"shared-body",
                    None,
                )
                .await
                .expect("admit msg");
            assert_eq!(out.writes.rows_updated, 1);
            assert_eq!(out.writes.rows_inserted, if i == 1 { 2 } else { 1 });
            rev = out.value.0.rev;
        }
        let consumed = s
            .consume_message(&owner, "s1", "m-50", rev)
            .await
            .expect("consume");
        assert_eq!(consumed.writes.rows_updated, 2);
        assert_eq!(consumed.writes.rows_inserted, 0);
        assert_eq!(consumed.writes.rows_deleted, 0);

        // Owner-only operation without fictitious session.
        let owner_op = s
            .execute_owner_operation(
                RequestBinding {
                    op_id: "owner-op-1".into(),
                    owner: "alice".into(),
                    target_kind: TargetKind::Configuration,
                    session_id: None,
                    subject: Some("provider:x".into()),
                    method: "config.set".into(),
                    input_hash: Digest32::of_bytes(b"cfg"),
                },
                OwnerReceipt {
                    object_id: "provider:x".into(),
                    committed_rev: 1,
                    outcome: "ok".into(),
                    payload: OwnerOutcomePayload::None,
                },
                OperationPhase::Succeeded,
                None,
                50,
            )
            .await
            .expect("owner op");
        assert!(!owner_op.replayed);

        // Multi-frame content > F=64.
        let big = vec![0x7eu8; 64 * 3 + 11];
        let d = ContentDomain::Session {
            owner: "alice".into(),
            session_id: "s1".into(),
        };
        let cref = s.put_bytes(&d, &big).await.expect("big put");
        assert_eq!(
            s.chunk_count(&d, cref.value.digest).await.expect("cc"),
            Some(4)
        );
        let hit = s.put_bytes(&d, &big).await.expect("big hit");
        assert!(hit.replayed && hit.writes.is_zero_business_write());

        s.drain().await.expect("drain 1");
    }

    // Reopen across process-like lifecycle and verify every durable fact survived.
    let s2 = SqliteStorageInstance::open(&db, "ns-dur", 64).expect("reopen");
    assert_eq!(s2.meta().await.expect("meta").writer_epoch, 2);
    assert_eq!(
        s2.get_redo_stack(&owner, "s1", 10).await.expect("redo"),
        vec![node_b, node_a]
    );
    let queued = s2.list_queued(&owner, "s1").await.expect("queued");
    assert_eq!(queued.len(), 199);
    let m50 = s2
        .get_message(&owner, "s1", "m-50")
        .await
        .expect("m50")
        .expect("present");
    assert_eq!(m50.status, InboxStatus::Consumed);
    assert!(m50.carrier.is_none());
    let op = s2
        .get_operation(&owner, "owner-op-1")
        .await
        .expect("op")
        .expect("exists");
    assert!(op.binding.session_id.is_none());
    s2.drain().await.expect("drain 2");
}
