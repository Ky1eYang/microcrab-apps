//! Direct admissions and journal batches share one immutable sequence.
use super::*;
use microcrab_session::state::communication::inbox::{DurableInbox, OperationReceipt};

const OWNER: &str = "owner";
const SID: &str = "mixed-inbox";
const AGENT: &str = "agt_0123456789abcdef";

fn admission(op: &str, ordinal: u64) -> InboxBatchRow {
    let payload = serde_json::to_vec(&json!([
        {"external":{"identity":"speaker"}}, "accepted", null, {"identity":"speaker"}
    ]))
    .unwrap();
    let input_hash = Digest32::of_bytes(&payload);
    let receipt: OperationReceipt = serde_json::from_value(json!({
        "receipt": {"operation_id":op, "ordinal":ordinal, "status":"queued"},
        "digest": input_hash.to_hex()
    }))
    .unwrap();
    InboxBatchRow {
        message_op: op.into(),
        ordinal,
        input_hash,
        status: InboxStatus::Queued,
        carrier_bytes: Some(payload),
        dialogue_bytes: Some(serde_json::to_vec(&receipt).unwrap()),
    }
}

async fn direct(store: &AppStorage, op: &str, ordinal: u64, sequence: u64) {
    let owner = OwnerScope::new(OWNER).unwrap();
    let row = admission(op, ordinal);
    for replay in [false, true] {
        let result = store
            .backend()
            .admit_message(
                &owner,
                SID,
                AGENT,
                op.into(),
                row.input_hash,
                row.carrier_bytes.as_deref().unwrap(),
                row.dialogue_bytes.clone(),
            )
            .await
            .unwrap();
        assert_eq!(result.replayed, replay);
        if replay {
            assert!(result.writes.is_zero_business_write());
        }
        let (_, message) = result.value;
        assert_eq!((message.ordinal, message.receipt_seq), (ordinal, sequence));
    }
}

async fn live(store: &AppStorage) -> DurableInbox {
    let journal = RuntimeJournalBackend::new(store.runtime_port(), OWNER, SID);
    let bytes = journal.read_inbox_bytes(AGENT).await.unwrap().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    serde_json::from_value(value["inbox"].clone()).unwrap()
}

async fn populate(store: &AppStorage) {
    let owner = OwnerScope::new(OWNER).unwrap();
    AppDirectory::new(store.clone())
        .create(sample_session(OWNER, SID, 1))
        .await
        .unwrap();
    let db = store.backend();
    db.init_agent(&owner, SID, AGENT.into()).await.unwrap();
    // Lexical operation order deliberately differs from arrival order.
    direct(store, "z", 1, 1).await;
    let mut checkpoint = sample_envelope(SID, "", 1024 * 1024);
    checkpoint.recover.state.session_kind = Some(microcrab_session::SessionKind::Interactive);
    checkpoint.recover.state.communication = Some(
        serde_json::from_value(json!({
            "identity":{"agent_id":AGENT,"depth":0,"interaction":"persistent","lineage":"mixed-line"},
            "inbox":live(store).await
        }))
        .unwrap(),
    );
    let cursor = RuntimeJournalBackend::new(store.runtime_port(), OWNER, SID)
        .commit(None, checkpoint)
        .await
        .unwrap();
    let node = db
        .get_node(
            &owner,
            SID,
            Digest32::from_hex(&cursor.checkpoint_id).unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
    let domain = ContentDomain::Session {
        owner: OWNER.into(),
        session_id: SID.into(),
    };
    let frame = db.get_bytes(&domain, node.payload).await.unwrap().unwrap();
    let frame: serde_json::Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(frame["frozen_inbox"]["admissions"], 1);

    db.consume_message(&owner, SID, "z", 1).await.unwrap();
    direct(store, "e", 2, 2).await; // rev 3, receipt 2
    db.apply_inbox_batch(InboxBatchCommit {
        owner,
        session_id: SID.into(),
        agent: AGENT.into(),
        expected_rev: Some(3),
        next_rev: 4,
        next_ordinal: 13,
        complete: false,
        rows: vec![admission("b", 13), admission("d", 5), admission("c", 9)],
    })
    .await
    .unwrap();
    direct(store, "a", 14, 6).await; // rev 5 is already a receipt sequence
}

async fn verify_frozen(store: &AppStorage) {
    let point = RuntimeJournalBackend::new(store.runtime_port(), OWNER, SID)
        .restore(RestoreTarget::Head)
        .await
        .unwrap();
    let inbox = point.checkpoint.recover.state.communication.unwrap().inbox;
    assert_eq!(inbox.receipts.len(), 1);
    assert_eq!(inbox.pending.len(), 1);
    assert_eq!(inbox.pending[0].operation_id, "z");
    assert_eq!(inbox.pending[0].body, "accepted");
}

async fn verify(store: &AppStorage) {
    let owner = OwnerScope::new(OWNER).unwrap();
    let db = store.backend();
    let all = db
        .list_inbox_messages(&owner, SID, AGENT, None)
        .await
        .unwrap();
    assert_eq!(
        all.iter()
            .map(|m| (m.ordinal, m.receipt_seq))
            .collect::<Vec<_>>(),
        [(1, 1), (2, 2), (5, 3), (9, 4), (13, 5), (14, 6)]
    );
    assert_eq!(all[0].status, InboxStatus::Consumed);
    assert!(all[0].carrier.is_none());
    for n in [0, 1, 3, 6, usize::MAX] {
        let prefix = db
            .list_inbox_messages(&owner, SID, AGENT, Some(n))
            .await
            .unwrap();
        assert_eq!(prefix, all[..n.min(all.len())]);
    }
    let other = OwnerScope::new("other").unwrap();
    for (scope, sid, agent) in [
        (&other, SID, AGENT),
        (&owner, "other", AGENT),
        (&owner, SID, "other"),
    ] {
        assert!(
            db.list_inbox_messages(scope, sid, agent, Some(1))
                .await
                .unwrap()
                .is_empty()
        );
    }
    let inbox = live(store).await;
    assert_eq!((inbox.revision, inbox.next_ordinal), (5, 14));
    assert_eq!((inbox.receipts.len(), inbox.pending.len()), (6, 5));
    verify_frozen(store).await;
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn mixed_admission_prefix_file() {
    let dir = TempDir::new().unwrap();
    let store = AppStorage::open_file(dir.path(), "prefix", CAP).unwrap();
    populate(&store).await;
    verify(&store).await;
    store.drain().await.unwrap();
    drop(store);
    let reader = AppStorage::open_file_readonly(dir.path(), "prefix", CAP).unwrap();
    verify(&reader).await;
    drop(reader);
    let reopened = AppStorage::open_file(dir.path(), "prefix", CAP).unwrap();
    verify(&reopened).await;
    direct(&reopened, "next", 15, 7).await;
    reopened.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn mixed_admission_prefix_sqlite() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("prefix.sqlite");
    let store = AppStorage::open_sqlite(&db, "prefix", CAP).unwrap();
    populate(&store).await;
    verify(&store).await;
    // Damage only a later row in this disposable database. A full read must
    // catch the bad status. A prefix read must never decode that row.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "PRAGMA ignore_check_constraints=ON;
             UPDATE inbox_messages SET status='broken' WHERE message_op='a';",
        )
        .unwrap();
    let owner = OwnerScope::new(OWNER).unwrap();
    assert!(matches!(
        store
            .backend()
            .list_inbox_messages(&owner, SID, AGENT, None)
            .await,
        Err(StoreError::Corrupt(_))
    ));
    verify_frozen(&store).await;
    store.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn mixed_admission_prefix_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_prefix_{}", uuid::Uuid::new_v4().simple());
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
        namespace: "prefix".into(),
        frame_cap: CAP,
        max_conns: 4,
        read_only: false,
    };
    let result = tokio::spawn(async move {
        let store = AppStorage::open_postgres(options).await.unwrap();
        populate(&store).await;
        verify(&store).await;
        store.drain().await.unwrap();
    })
    .await;
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    result.unwrap();
}
