//! Journal frames, frozen replay, O(1) inbox prefix ordering, write probes, and travel-then-delete.

pub(in crate::storage::tests) mod frames;
pub(in crate::storage::tests) mod frozen_replay;
mod inbox_prefix;
pub(in crate::storage::tests) mod write_probe;

pub(super) use super::harness::*;
use crate::storage::domain::directory::DirectoryPort;

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn repair_journal_delta_stays_bounded_with_depth() {
    let dir = TempDir::new().unwrap();
    let store = AppStorage::open_sqlite(dir.path().join("delta.sqlite"), "delta-ns", CAP).unwrap();
    let dir_port = AppDirectory::new(store.clone());
    let sid = "s-delta";
    dir_port
        .create(repair_sample_session("owner", sid, 0))
        .await
        .unwrap();
    let journal = RuntimeJournalBackend::new(store.runtime_port(), "owner", sid);
    let limits = Limits::default();
    let mut ctx = Context::new("SYSTEM".into(), vec![], limits.max_context_bytes).unwrap();
    let mut cursor = None;
    let mut node_sizes = Vec::new();
    let owner = OwnerScope::new("owner").unwrap();
    for step in 1..=64u64 {
        ctx.admit_user(
            format!("message-{step}-{}", "x".repeat(512)),
            &serde_json::json!({}),
        )
        .unwrap();
        let env = CreatorEnvelope {
            session_id: sid.into(),
            recover: Recover {
                prompt_config: None,
                state: SessionState::new(limits.clone()),
                context: ctx.snapshot().unwrap(),
                continuation: None,
                workspace: None,
                cache_report: None,
                agent: None,
            },
            request_head: None,
            model_selection: None,
            route_witness: None,
            navigation_boundary: None,
        };
        let next = journal.commit(cursor, env).await.unwrap();
        let d = Digest32::from_hex(&next.checkpoint_id).unwrap();
        let node = store
            .backend()
            .get_node(&owner, sid, d)
            .await
            .unwrap()
            .unwrap();
        let frame_bytes = store
            .backend()
            .get_bytes(
                &ContentDomain::Session {
                    owner: "owner".into(),
                    session_id: sid.into(),
                },
                node.payload,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(
            node.replay_nodes == step,
            "replay_nodes must track cumulative depth"
        );
        assert!(
            node.replay_bytes >= frame_bytes.len() as u64,
            "replay_bytes must cover frame+segments"
        );
        node_sizes.push(frame_bytes.len() as u64);
        cursor = Some(next);
    }
    // Frame payload at step 64 must stay small (constant in depth, NOT ~64*512 = 32 KiB).
    assert!(
        node_sizes[63] < 4096,
        "expected bounded suffix delta frame at H=64, got {} bytes (step 1 = {} bytes)",
        node_sizes[63],
        node_sizes[0]
    );
    let reopened = RuntimeJournalBackend::new(store.runtime_port(), "owner", sid);
    let restored = reopened.restore(RestoreTarget::Head).await.unwrap();
    assert_eq!(
        restored.checkpoint.recover.context.items.len(),
        ctx.items().len()
    );
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn repair_regressions_accounting_after_cold_restore() {
    async fn measure(cold: bool) -> (Digest32, u64) {
        let dir = TempDir::new().unwrap();
        let store = AppStorage::open_sqlite(dir.path().join("probe.sqlite"), "cold", CAP).unwrap();
        AppDirectory::new(store.clone())
            .create(repair_sample_session("owner", "cold", 0))
            .await
            .unwrap();
        let mut journal = RuntimeJournalBackend::new(store.runtime_port(), "owner", "cold");
        let mut cursor = None;
        for step in 1..=4 {
            if cold && step == 4 {
                journal = RuntimeJournalBackend::new(store.runtime_port(), "owner", "cold");
                journal.restore(RestoreTarget::Head).await.unwrap();
            }
            cursor = Some(
                journal
                    .commit(
                        cursor,
                        repair_sample_envelope("cold", &format!("step-{step}")),
                    )
                    .await
                    .unwrap(),
            );
        }
        let id = Digest32::from_hex(&cursor.unwrap().checkpoint_id).unwrap();
        let node = store
            .backend()
            .get_node(&OwnerScope::new("owner").unwrap(), "cold", id)
            .await
            .unwrap()
            .unwrap();
        (id, node.replay_bytes)
    }
    let warm = measure(false).await;
    let cold = measure(true).await;
    assert_eq!(warm.0, cold.0);
    assert_eq!(
        warm.1, cold.1,
        "warm and cold replay_bytes must match identically"
    );
}

// ---- R19 P0-1: create -> append -> travel -> settle -> retire -> purge -> reopen across File, SQLite, live PG ----
async fn check_r19_p0_1_travel_then_delete(s: &AppStorage, label: &str) {
    let owner = "r19-p01";
    let sid = "s-r19-travel-del";
    let scope = OwnerScope::new(owner).unwrap();
    let dir = AppDirectory::new(s.clone());
    let rec = dir.create(sample_session(owner, sid, 0)).await.unwrap();
    let jb = RuntimeJournalBackend::new(s.runtime_port(), owner, sid);
    let c1 = jb
        .commit(None, sample_envelope(sid, "turn-1", 65536))
        .await
        .unwrap();
    let c2 = jb
        .commit(Some(c1.clone()), sample_envelope(sid, "turn-2", 65536))
        .await
        .unwrap();

    // Execute history.travel with a real operation_id referenced by journal_commits.op (FK RESTRICT!)
    let op_id = uuid::Uuid::new_v4();
    let mut op = OperationRecord {
        version: 1,
        id: op_id.to_string(),
        session_id: sid.into(),
        owner: owner.into(),
        method: "history.travel".into(),
        payload_hash: Digest32::of_bytes(b"r19-travel").to_hex(),
        status: "running".into(),
        result: None,
        revision: 1,
        created_at_ms: 1000,
        updated_at_ms: 1000,
    };
    dir.create_operation(op.clone()).await.unwrap();
    let witness = microcrab_storage::history::TravelCommit {
        operation_id: op_id,
        expected: c2,
        target: c1,
        travel: microcrab_storage::history::Travel::Undo,
    };
    jb.commit_travel(witness).await.unwrap();
    // Settle the travel op to "applied" (Succeeded) — previously this triggered ON DELETE RESTRICT on retire!
    op.status = "applied".into();
    op.revision = 2;
    op.updated_at_ms = 2000;
    dir.replace_operation(owner, 1, op).await.unwrap();

    // Now retire + verify_purge_eligible + purge_retired_root MUST succeed with ZERO FK error!
    dir.remove(owner, sid, rec.revision).await.unwrap();
    s.backend()
        .verify_purge_eligible(&scope, sid)
        .await
        .unwrap();
    s.backend().purge_retired_root(&scope, sid).await.unwrap();

    // Retired session tombstone persists; history nodes & journal commits are purged.
    assert_eq!(
        s.backend()
            .get_session(&scope, sid)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionStateKind::Retired
    );
    assert!(dir.get(owner, sid).await.unwrap().is_none());
    eprintln!("R19 P0-1 travel->settle->retire->purge passed on {label}");
}

#[tokio::test]
async fn r19_p0_1_travel_then_delete_memory() {
    let s = AppStorage::open_memory("r19p01m", CAP);
    check_r19_p0_1_travel_then_delete(&s, "memory").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn r19_p0_1_travel_then_delete_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "r19p01f", CAP).unwrap();
    check_r19_p0_1_travel_then_delete(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r19_p0_1_travel_then_delete_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("r19p01.sqlite"), "r19p01s", CAP).unwrap();
    check_r19_p0_1_travel_then_delete(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn r19_p0_1_travel_then_delete_postgres() {
    let Ok(url) = std::env::var("MICROCRAB_TEST_POSTGRES_URL") else {
        return;
    };
    let schema = format!("mc_r19p01_{}", uuid::Uuid::new_v4().simple());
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
    let s = AppStorage::open_postgres(PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "r19p01p".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res =
        tokio::spawn(async move { check_r19_p0_1_travel_then_delete(&runner, "postgres").await })
            .await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
}

async fn check_evidence_contract(s: &AppStorage, alice: &OwnerScope, bob: &OwnerScope, sid: &str) {
    let b = s.backend().as_ref();
    let domain = ContentDomain::Session {
        owner: alice.owner.clone(),
        session_id: sid.into(),
    };
    let evidence = |slot: &str, bytes: &[u8]| EvidenceSlotRef {
        owner: alice.owner.clone(),
        session_id: sid.into(),
        source_kind: EvidenceSourceKind::Operation,
        source_id: "op-1".into(),
        slot: slot.into(),
        digest: Digest32::of_bytes(bytes),
        length: bytes.len() as u64,
    };
    let bytes = b"evidence-first";
    let other = b"evidence-other";
    let first = evidence("result", bytes);
    let mut malformed = first.clone();
    malformed.length += 1;
    assert!(matches!(
        b.put_evidence(malformed, bytes).await,
        Err(StoreError::Corrupt(_))
    ));
    assert!(matches!(
        b.put_evidence(first.clone(), other).await,
        Err(StoreError::Corrupt(_))
    ));
    assert!(b.get_bytes(&domain, first.digest).await.unwrap().is_none());
    let mut foreign = first.clone();
    foreign.owner = bob.owner.clone();
    assert!(matches!(
        b.put_evidence(foreign, bytes).await,
        Err(StoreError::DeniedScope(_))
    ));

    let (a, z) = tokio::join!(
        b.put_evidence(first.clone(), bytes),
        b.put_evidence(first.clone(), bytes)
    );
    let (a, z) = (a.unwrap(), z.unwrap());
    assert_ne!(a.replayed, z.replayed);
    let replay = if a.replayed { a } else { z };
    assert_eq!(replay.writes, WriteCounts::zero());
    assert_eq!(replay.value, first);
    assert!(matches!(
        b.put_evidence(first.clone(), other).await,
        Err(StoreError::Corrupt(_))
    ));
    assert!(matches!(
        b.put_evidence(evidence("result", other), other).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        b.get_evidence(alice, sid, first.source_kind, "op-1", "result")
            .await
            .unwrap(),
        Some(first)
    );
    assert!(
        b.get_evidence(bob, sid, EvidenceSourceKind::Operation, "op-1", "result")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        b.get_bytes(&domain, Digest32::of_bytes(other))
            .await
            .unwrap()
            .is_none()
    );

    let left = b"race-left";
    let right = b"race-right";
    let (a, z) = tokio::join!(
        b.put_evidence(evidence("race", left), left),
        b.put_evidence(evidence("race", right), right),
    );
    let (winner, loser) = match (a, z) {
        (Ok(w), Err(StoreError::Conflict(_))) => (w, Digest32::of_bytes(right)),
        (Err(StoreError::Conflict(_)), Ok(w)) => (w, Digest32::of_bytes(left)),
        result => panic!("expected one commit and one conflict, got {result:?}"),
    };
    assert!(!winner.replayed);
    assert_eq!(
        b.get_evidence(alice, sid, EvidenceSourceKind::Operation, "op-1", "race")
            .await
            .unwrap(),
        Some(winner.value)
    );
    assert!(b.get_bytes(&domain, loser).await.unwrap().is_none());
}

async fn check_display_scope(
    s: &AppStorage,
    key: &StreamKey,
    alice: &OwnerScope,
    domain: &ContentDomain,
) {
    let b = s.backend().as_ref();
    let block = b
        .read_display_block(alice, &key.session_id, "blk-1")
        .await
        .unwrap()
        .unwrap();
    let before = StreamPort::get_head(b, key).await.unwrap().unwrap();
    let extra = b"uncommitted-display-body";
    for (owner, sid) in [
        ("bob", key.session_id.as_str()),
        (key.owner.as_str(), "other-session"),
    ] {
        let mut wrong = block.clone();
        wrong.owner = owner.into();
        wrong.session_id = sid.into();
        let link = DisplayLinkEntry {
            owner: owner.into(),
            session_id: sid.into(),
            kind: DisplayLinkKind::SelectionIntent,
            link_key: "intent".into(),
            target: None,
            intent_bytes: None,
        };
        for (blocks, links) in [(vec![wrong], vec![]), (vec![], vec![link])] {
            // Test the segmented path on fresh appends and the raw path on an existing origin.
            let fresh = b
                .append_segmented_event(SegmentedEvent {
                    key: key.clone(),
                    expected_seq: before.seq,
                    origin: "ev-2".into(),
                    input_hash: Digest32::of_bytes(b"ev-in-2"),
                    envelope_bytes: b"display-2",
                    extra_blobs: vec![extra.to_vec()],
                    occurred_ms: 101,
                    details: EventDetails::Display {
                        attempt: Some("att-2".into()),
                        blocks: blocks.clone(),
                        links: links.clone(),
                        checkpoint: None,
                    },
                })
                .await;
            assert!(matches!(fresh, Err(StoreError::DeniedScope(_))));
            let replay = b
                .append_event(
                    key.clone(),
                    0,
                    "ev-1".into(),
                    Digest32::of_bytes(b"ev-in-1"),
                    b"display-event-secret",
                    "message".into(),
                    None,
                    None,
                    Some("att-1".into()),
                    100,
                    None,
                    blocks,
                    links,
                    None,
                )
                .await;
            assert!(matches!(replay, Err(StoreError::DeniedScope(_))));
        }
    }
    assert_eq!(StreamPort::get_head(b, key).await.unwrap(), Some(before));
    assert!(
        b.get_bytes(domain, Digest32::of_bytes(extra))
            .await
            .unwrap()
            .is_none()
    );
}

async fn check_four_backend_contract(s: &AppStorage, label: &str) {
    let alice = OwnerScope::new("alice").unwrap();
    let bob = OwnerScope::new("bob").unwrap();
    let sid = "contract-s1";
    let dir_adapter = AppDirectory::new(s.clone());
    dir_adapter
        .create(repair_sample_session("alice", sid, 1))
        .await
        .unwrap();
    dir_adapter
        .create_operation(repair_sample_op(
            "alice",
            sid,
            "op-1",
            "history.commit",
            "running",
            1,
        ))
        .await
        .unwrap();
    let b = s.backend().as_ref();
    let alice_dom = ContentDomain::Session {
        owner: "alice".into(),
        session_id: sid.into(),
    };
    let bob_spoof_dom = ContentDomain::Session {
        owner: "bob".into(),
        session_id: sid.into(),
    };

    let owned = b.get_session_scope(&alice, sid).await.unwrap().unwrap();
    assert_eq!(owned.0.owner, alice.owner);
    assert_eq!(owned.0.session_id, sid);
    assert!(
        b.get_session_scope(&alice, "absent")
            .await
            .unwrap()
            .is_none()
    );
    assert!(b.get_session_scope(&bob, sid).await.unwrap().is_none());
    assert!(
        b.list_session_descendants(&bob, sid)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        DirectoryPort::get_session(b, &bob, sid).await,
        Err(StoreError::DeniedScope(_))
    ));
    let ledger = || RecoveryWrite::Ledger {
        expected: 0,
        body: b"ledger-1".to_vec(),
        start: 0,
        barriers: Vec::new(),
    };
    b.write_recovery(&alice, sid, ledger()).await.unwrap();
    assert!(b.read_recovery(&alice, sid, false).await.unwrap().is_some());
    assert!(b.read_recovery(&bob, sid, false).await.unwrap().is_none());
    assert!(matches!(
        b.write_recovery(&bob, sid, ledger()).await,
        Err(StoreError::DeniedScope(_))
    ));
    check_evidence_contract(s, &alice, &bob, sid).await;

    // 1. Seed content, Journal commit (with op_id/step), Inbox admission, Display event + block.
    let blob = b"contract-secret-bytes";
    let blob_ref = b.put_bytes(&alice_dom, blob).await.unwrap().value;

    let p1 = b"node-1-payload".to_vec();
    let n1 = HistoryNodeEntry {
        owner: "alice".into(),
        session_id: sid.into(),
        node: Digest32::of_bytes(b"contract-node-1"),
        parent_node: None,
        epoch: 1,
        request_head: None,
        kind: HistoryNodeKind::EpochBaseline,
        payload: Digest32::of_bytes(&p1),
        header_bytes: b"{}".to_vec(),
        replay_nodes: 1,
        replay_bytes: p1.len() as u64,
    };
    let c1 = HistoryCommit {
        owner: "alice".into(),
        session_id: sid.into(),
        commit_id: "c-op1-s1".into(),
        op_id: Some("op-1".into()),
        step: 1,
        input_hash: Digest32::of_bytes(b"in-1"),
        expected_rev: 0,
        expected_selected: None,
        node: n1.clone(),
        segments: Vec::new(),
        payload_bytes: p1.clone(),
        action: "commit".into(),
        travel: None,
        redo_update: RedoUpdate::Keep,
    };
    let out1 = b.commit_history(c1.clone()).await.unwrap();
    assert!(!out1.replayed, "{label}");

    // 2. Journal replay contract:
    // (a) exact replay -> replayed=true, zero writes
    let replay = b.commit_history(c1.clone()).await.unwrap();
    assert!(replay.replayed, "{label}: exact replay");
    assert_eq!(replay.writes, WriteCounts::zero(), "{label}: zero writes");

    // (b) altered binding field under same commit_id -> Conflict
    let mut altered = c1.clone();
    altered.action = "different-action".into();
    assert!(
        matches!(
            b.commit_history(altered).await,
            Err(StoreError::Conflict(_))
        ),
        "{label}: altered action under same commit_id must conflict"
    );

    // (c) same (op_id, step) with DIFFERENT commit_id -> Conflict across ALL 4 backends
    let mut diff_cid = c1.clone();
    diff_cid.commit_id = "c-op1-s1-alt".into();
    // Satisfy the head fence so the op/step key is the only conflict.
    diff_cid.expected_rev = out1.value.0.rev;
    diff_cid.expected_selected = out1.value.0.selected;
    diff_cid.node.node = Digest32::of_bytes(b"contract-node-2");
    diff_cid.node.parent_node = Some(n1.node);
    diff_cid.node.kind = HistoryNodeKind::SessionPatch;
    diff_cid.payload_bytes = b"node-2-payload".to_vec();
    diff_cid.node.payload = Digest32::of_bytes(&diff_cid.payload_bytes);
    assert!(
        matches!(
            b.commit_history(diff_cid.clone()).await,
            Err(StoreError::Conflict(_))
        ),
        "{label}: same (op_id, step) with different commit_id must conflict"
    );

    assert_eq!(
        JournalPort::get_head(b, &alice, sid).await.unwrap(),
        Some(out1.value.0)
    );
    assert!(
        b.get_node(&alice, sid, diff_cid.node.node)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        b.get_commit_witness(&alice, sid, &diff_cid.commit_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        b.get_bytes(&alice_dom, diff_cid.node.payload)
            .await
            .unwrap()
            .is_none()
    );
    diff_cid.step = 2;
    let control = b.commit_history(diff_cid).await.unwrap();
    assert!(!control.replayed);
    assert_eq!(control.value.0.rev, 2);

    // (d) travel intent without op_id -> InvalidInput across ALL 4 backends
    let mut travel_no_op = c1.clone();
    travel_no_op.commit_id = "c-travel-no-op".into();
    travel_no_op.op_id = None;
    travel_no_op.expected_rev = control.value.0.rev;
    travel_no_op.expected_selected = control.value.0.selected;
    travel_no_op.travel = Some(TravelIntent {
        direction: "undo".into(),
        target_node: n1.node,
    });
    assert!(
        matches!(
            b.commit_history(travel_no_op).await,
            Err(StoreError::InvalidInput(_))
        ),
        "{label}: travel without op_id must return InvalidInput"
    );

    // Seed Inbox + Display stream
    b.init_agent(&alice, sid, "agt_1".to_string())
        .await
        .unwrap();
    b.admit_message(
        &alice,
        sid,
        "agt_1",
        "msg-1".into(),
        Digest32::of_bytes(b"msg-in-1"),
        b"carrier-secret",
        Some(b"dialogue-secret".to_vec()),
    )
    .await
    .unwrap();
    let alice_disp = StreamKey {
        owner: "alice".into(),
        session_id: sid.into(),
        kind: StreamKind::Display,
        ledger: String::new(),
    };
    let bob_disp = StreamKey {
        owner: "bob".into(),
        session_id: sid.into(),
        kind: StreamKind::Display,
        ledger: String::new(),
    };
    let blk_payload = b"block-secret".to_vec();
    b.append_event(
        alice_disp.clone(),
        0,
        "ev-1".into(),
        Digest32::of_bytes(b"ev-in-1"),
        b"display-event-secret",
        "message".into(),
        None,
        None,
        Some("att-1".into()),
        100,
        None,
        vec![DisplayBlockEntry {
            owner: "alice".into(),
            session_id: sid.into(),
            block_id: "blk-1".into(),
            parent_block: None,
            block_type: "text".into(),
            content_ref: Digest32::of_bytes(&blk_payload).to_hex(),
            content_bytes: blk_payload.len() as u64,
            seq: 1,
            occurred_ms: 100,
            attempt: "att-1".into(),
            stream_key: "display".into(),
            origin_scope: None,
        }],
        Vec::new(),
        None,
    )
    .await
    .unwrap();

    check_display_scope(s, &alice_disp, &alice, &alice_dom).await;

    // 3. Cross-owner READS must return Ok(None) / Ok(vec![]) uniformly (non-leaking).
    assert_eq!(
        b.get_bytes(&bob_spoof_dom, blob_ref.digest).await.unwrap(),
        None,
        "{label}: get_bytes"
    );
    assert_eq!(
        b.chunk_count(&bob_spoof_dom, blob_ref.digest)
            .await
            .unwrap(),
        None,
        "{label}: chunk_count"
    );
    assert_eq!(
        JournalPort::get_head(b, &bob, sid).await.unwrap(),
        None,
        "{label}: journal get_head"
    );
    assert_eq!(
        b.get_node(&bob, sid, n1.node).await.unwrap(),
        None,
        "{label}: get_node"
    );
    assert_eq!(
        b.get_commit_witness(&bob, sid, "c-op1-s1").await.unwrap(),
        None,
        "{label}: get_commit_witness"
    );
    assert_eq!(
        InboxPort::get_head(b, &bob, sid).await.unwrap(),
        None,
        "{label}: inbox get_head"
    );
    assert_eq!(
        b.get_message(&bob, sid, "msg-1").await.unwrap(),
        None,
        "{label}: get_message"
    );
    assert!(
        b.list_queued(&bob, sid).await.unwrap().is_empty(),
        "{label}: list_queued"
    );
    assert!(
        b.list_inbox_messages(&bob, sid, "agt_1", None)
            .await
            .unwrap()
            .is_empty(),
        "{label}: list_inbox_messages"
    );
    assert_eq!(
        StreamPort::get_head(b, &bob_disp).await.unwrap(),
        None,
        "{label}: stream get_head"
    );
    assert!(
        b.read_events(&bob_disp, 0, 10).await.unwrap().is_empty(),
        "{label}: read_events"
    );
    assert_eq!(
        b.read_display_block(&bob, sid, "blk-1").await.unwrap(),
        None,
        "{label}: read_display_block"
    );

    // 4. Cross-owner WRITES must return DeniedScope uniformly.
    assert!(
        matches!(
            b.put_bytes(&bob_spoof_dom, b"spoof").await,
            Err(StoreError::DeniedScope(_))
        ),
        "{label}: put_bytes write must be DeniedScope"
    );
    let mut bob_c = c1;
    bob_c.owner = "bob".into();
    bob_c.node.owner = "bob".into();
    bob_c.commit_id = "c-bob-spoof".into();
    assert!(
        matches!(
            b.commit_history(bob_c).await,
            Err(StoreError::DeniedScope(_))
        ),
        "{label}: commit_history write must be DeniedScope"
    );
    assert!(
        matches!(
            b.admit_message(
                &bob,
                sid,
                "agt_1",
                "msg-bob".into(),
                Digest32::of_bytes(b"mb"),
                b"x",
                None
            )
            .await,
            Err(StoreError::DeniedScope(_))
        ),
        "{label}: admit_message write must be DeniedScope"
    );
    assert!(
        matches!(
            b.append_event(
                bob_disp,
                0,
                "ev-bob".into(),
                Digest32::of_bytes(b"eb"),
                b"x",
                "message".into(),
                None,
                None,
                None,
                101,
                None,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await,
            Err(StoreError::DeniedScope(_))
        ),
        "{label}: append_event write must be DeniedScope"
    );
}

#[tokio::test]
async fn four_backend_journal_replay_and_cross_owner_contract_memory() {
    let s = AppStorage::open_memory("c4-mem", CAP);
    check_four_backend_contract(&s, "memory").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn four_backend_journal_replay_and_cross_owner_contract_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "c4-file", CAP).unwrap();
    check_four_backend_contract(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn four_backend_journal_replay_and_cross_owner_contract_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("c4.sqlite"), "c4-sqlite", CAP).unwrap();
    check_four_backend_contract(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn four_backend_journal_replay_and_cross_owner_contract_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").expect("MICROCRAB_TEST_POSTGRES_URL");
    let schema = format!("mc_c4_{}", uuid::Uuid::new_v4().simple());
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
    let s = AppStorage::open_postgres(PostgresOpenOptions {
        url,
        schema: schema.clone(),
        namespace: "c4-pg".into(),
        frame_cap: CAP,
        max_conns: 4,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res =
        tokio::spawn(async move { check_four_backend_contract(&runner, "postgres").await }).await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
}
