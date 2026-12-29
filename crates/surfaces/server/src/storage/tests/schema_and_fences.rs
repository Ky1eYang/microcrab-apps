//! Schema format fences, writer epochs, integrity checks, and 261219-3 regressions.

pub(super) use super::harness::*;

async fn check_r9_fences(s: &AppStorage, label: &str) {
    use microcrab_session::state::communication::inbox::DeliveryStatus;
    let scope = OwnerScope::new("owner").unwrap();
    let dir = AppDirectory::new(s.clone());
    let _ = create(s, "r9-purge").await;
    let mut op = sample_op("owner", "r9-purge", "r9-uncertain");
    op.method = "history.travel".into();
    op.status = "recovery_pending".into();
    dir.create_operation(op.clone()).await.unwrap();
    s.backend()
        .retire_directory_session(&scope, "r9-purge", 1, 200)
        .await
        .unwrap();
    // Stage 1 preflight MUST reject while an uncertain op exists.
    assert!(matches!(
        s.backend().verify_purge_eligible(&scope, "r9-purge").await,
        Err(StoreError::Pending(_))
    ));
    // Resolve uncertain op, then preflight passes.
    let mut resolved = op;
    resolved.status = "applied".into();
    resolved.revision = 2;
    dir.replace_operation("owner", 1, resolved).await.unwrap();
    s.backend()
        .verify_purge_eligible(&scope, "r9-purge")
        .await
        .unwrap();

    // P0-2 + consume-only ordinal advance check.
    let j = create(s, "r9-ord").await;
    let id = agent();
    let add = single_add_delta("r9-m1", 1, "r9-body");
    j.commit_communication_delta(&id, add.clone())
        .await
        .unwrap();
    // Stale retry MUST map cleanly to Error::StateObservationConflict.
    assert!(matches!(
        j.commit_communication_delta(&id, add).await,
        Err(microcrab_session::Error::StateObservationConflict)
    ));
    // Consume-only batch trying to advance next_ordinal from 1 -> 2 MUST fail.
    let mut bad_consume = single_add_delta("r9-m1", 1, "r9-body");
    bad_consume.expected_revision = 1;
    bad_consume.next_revision = 2;
    bad_consume.next_ordinal = 2;
    bad_consume.changes[0].receipt.receipt.status = DeliveryStatus::Consumed;
    bad_consume.changes[0].carrier = None;
    assert!(
        j.commit_communication_delta(&id, bad_consume)
            .await
            .is_err()
    );
    assert_eq!(
        j.load_communication(&id)
            .await
            .unwrap()
            .unwrap()
            .next_ordinal,
        1
    );
    eprintln!("R9 fences passed on {label} (preflight, StateObservationConflict, consume-ordinal)");
}

#[tokio::test]
async fn r9_fences_file_and_memory() {
    use microcrab_session::state::communication::inbox::DeliveryStatus;
    let mj = microcrab_session::runtime::journal::MemoryJournal::new();
    let id = agent();
    mj.commit_communication_delta(&id, single_add_delta("m1", 1, "b"))
        .await
        .unwrap();
    let mut bad = single_add_delta("m1", 1, "b");
    bad.expected_revision = 1;
    bad.next_revision = 2;
    bad.next_ordinal = 2;
    bad.changes[0].receipt.receipt.status = DeliveryStatus::Consumed;
    bad.changes[0].carrier = None;
    assert!(mj.commit_communication_delta(&id, bad).await.is_err());
    assert_eq!(
        mj.load_communication(&id)
            .await
            .unwrap()
            .unwrap()
            .next_ordinal,
        1
    );
    #[cfg(feature = "storage-file")]
    {
        let dir = TempDir::new().unwrap();
        let s = AppStorage::open_file(dir.path(), "r9", CAP).unwrap();
        check_r9_fences(&s, "file").await;
        s.drain().await.unwrap();
    }
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r9_fences_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("r9.sqlite"), "r9", CAP).unwrap();
    check_r9_fences(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn r9_fences_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_r9_{}", uuid::Uuid::new_v4().simple());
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
        namespace: "r9".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res = tokio::spawn(async move { check_r9_fences(&runner, "postgres").await }).await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
}

async fn check_r10_integrity(s: &AppStorage, label: &str) -> Digest32 {
    let scope = OwnerScope::new("owner").unwrap();
    let dir = AppDirectory::new(s.clone());

    // 1. Library DB-level CAS prevents concurrent lost updates.
    let lib_entry = LibraryObjectEntry {
        owner: "owner".into(),
        object_id: "r10-lib".into(),
        revision: "1_init".into(),
        digest: None,
        title: "t".into(),
        media_type: "text/plain".into(),
        logical_bytes: 5,
        metadata_bytes: b"{}".to_vec(),
        created_ms: 100,
        updated_ms: 100,
    };
    s.backend()
        .create_library_object_with_mounts(lib_entry.clone(), Some(b"hello"), 10, 1024, None, None)
        .await
        .unwrap();
    let mut e1 = lib_entry.clone();
    e1.revision = "2_a".into();
    e1.title = "winner".into();
    let mut e2 = lib_entry;
    e2.revision = "2_b".into();
    e2.title = "loser".into();
    let bar = Arc::new(Barrier::new(2));
    let (b1, b2) = (bar.clone(), bar);
    let (s1, s2) = (s.clone(), s.clone());
    let t1 = tokio::spawn(async move {
        b1.wait().await;
        s1.backend()
            .cas_library_object(e1, Some(b"world"), 1024, "1_init")
            .await
    });
    let t2 = tokio::spawn(async move {
        b2.wait().await;
        s2.backend()
            .cas_library_object(e2, Some(b"other"), 1024, "1_init")
            .await
    });
    let (r1, r2) = (t1.await.unwrap(), t2.await.unwrap());
    let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    let conflict_count = usize::from(matches!(r1, Err(StoreError::Conflict(_))))
        + usize::from(matches!(r2, Err(StoreError::Conflict(_))));
    assert_eq!(
        (ok_count, conflict_count),
        (1, 1),
        "{label}: Library CAS must allow exactly 1 winner"
    );

    // 2. upsert_directory_operation retired-session fence seals purge window.
    let _ = create(s, "r10-ret").await;
    let mut existing = sample_op("owner", "r10-ret", "r10-existing");
    existing.method = "history.travel".into();
    existing.status = "running".into();
    dir.create_operation(existing.clone()).await.unwrap();
    s.backend()
        .retire_directory_session(&scope, "r10-ret", 1, 200)
        .await
        .unwrap();
    // New op on retired session MUST be rejected.
    let new_op = sample_op("owner", "r10-ret", "r10-new-on-ret");
    assert!(dir.create_operation(new_op).await.is_err());
    // Transitioning existing op to Uncertain on retired session MUST be rejected.
    let mut to_uncertain = existing.clone();
    to_uncertain.status = "recovery_pending".into();
    to_uncertain.revision = 2;
    assert!(
        dir.replace_operation("owner", 1, to_uncertain)
            .await
            .is_err()
    );
    // Settling existing op to terminal status MUST still succeed.
    let mut to_done = existing;
    to_done.status = "applied".into();
    to_done.revision = 2;
    dir.replace_operation("owner", 1, to_done).await.unwrap();

    // 3. Display cross-offset inner-text dedup + nested arbitrary-path dedup + zero-orphan rollback.
    let _ = create(s, "r10-disp").await;
    let provider = DisplayArchive::new(
        s.runtime_port(),
        DisplayScope::new("owner", "r10-disp", "r10-disp"),
    );
    let shared_text = "R10-INNER-TEXT-".repeat(280);
    let nested_shared = "R13-NESTED-BODY-".repeat(280);
    let page = {
        let mut store = provider.open().await.unwrap();
        for (seq, offset) in [(1u64, 0u64), (2u64, 100u64)] {
            let rec = ArchiveRecord {
                sequence: seq,
                attempt_id: "att-r10".into(),
                event: json!({"phase":"text_delta","stream_offset":offset,"text":shared_text}),
            };
            store.append(seq - 1, &rec).await.unwrap();
        }
        // Different envelopes, different nesting keys and depths sharing ONE nested body.
        let nested1 = ArchiveRecord {
            sequence: 3,
            attempt_id: "att-r10".into(),
            event: json!({"phase":"tool_chunk","offset":0,"delta":{"text":nested_shared}}),
        };
        let nested2 = ArchiveRecord {
            sequence: 4,
            attempt_id: "att-r10".into(),
            event: json!({"phase":"assistant_block","offset":250,"payload":{"items":[{"content":nested_shared}]}}),
        };
        store.append(2, &nested1).await.unwrap();
        store.append(3, &nested2).await.unwrap();
        provider.query(0, Some(10), 10).await.unwrap().unwrap()
    };
    assert_eq!(page.records.len(), 4);
    assert_eq!(page.records[0].event["stream_offset"], 0);
    assert_eq!(page.records[1].event["stream_offset"], 100);
    assert_eq!(
        page.records[0].event["text"].as_str(),
        Some(shared_text.as_str())
    );
    assert_eq!(
        page.records[1].event["text"].as_str(),
        Some(shared_text.as_str())
    );
    assert_eq!(
        page.records[2].event["delta"]["text"].as_str(),
        Some(nested_shared.as_str())
    );
    assert_eq!(
        page.records[3].event["payload"]["items"][0]["content"].as_str(),
        Some(nested_shared.as_str())
    );

    let orphan_blob = "ORPHAN-SHOULD-ROLLBACK-".repeat(230).into_bytes();
    let orphan_digest = Digest32::of_bytes(&orphan_blob);
    let disp_key = StreamKey {
        owner: "owner".into(),
        session_id: "r10-disp".into(),
        kind: StreamKind::Display,
        ledger: String::new(),
    };
    let err = s
        .backend()
        .append_segmented_event(SegmentedEvent {
            key: disp_key,
            expected_seq: 0, // stale expected_seq (head is already 2)
            origin: "orphan-origin".into(),
            input_hash: orphan_digest,
            envelope_bytes: b"{}",
            extra_blobs: vec![orphan_blob],
            occurred_ms: 300,
            details: EventDetails::Display {
                attempt: Some("att-r10".into()),
                blocks: vec![],
                links: vec![],
                checkpoint: None,
            },
        })
        .await;
    assert!(matches!(err, Err(StoreError::Conflict(_))));
    let domain = ContentDomain::Session {
        owner: "owner".into(),
        session_id: "r10-disp".into(),
    };
    assert!(
        s.backend()
            .get_bytes(&domain, orphan_digest)
            .await
            .unwrap()
            .is_none(),
        "{label}: failed append_segmented_event must leave zero orphan content"
    );
    eprintln!(
        "R10 integrity passed on {label} (Library CAS, retired op fence, offset dedup, zero orphan)"
    );
    orphan_digest
}

#[tokio::test]
async fn r10_integrity_memory() {
    let s = AppStorage::open_memory("r10m", CAP);
    check_r10_integrity(&s, "memory").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn r10_integrity_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "r10", CAP).unwrap();
    check_r10_integrity(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r10_integrity_sqlite() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("r10.sqlite");
    let s = AppStorage::open_sqlite(&db, "r10", CAP).unwrap();
    let orphan_digest = check_r10_integrity(&s, "sqlite").await;
    let conn = rusqlite::Connection::open(&db).unwrap();
    let large_text_objs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM contents WHERE scope='r10-disp' AND length >= 4000",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        large_text_objs, 2,
        "two distinct 4KB bodies (top-level + nested) across 4 envelopes must store exactly 2 contents rows"
    );
    let orphan_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM contents WHERE scope='r10-disp' AND digest = ?1",
            rusqlite::params![orphan_digest.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphan_exists, 0);
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn r10_integrity_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_r10_{}", uuid::Uuid::new_v4().simple());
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
        namespace: "r10".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res = tokio::spawn(async move { check_r10_integrity(&runner, "postgres").await }).await;
    let large_text_objs: i64 = admin
        .query_one(
            &format!("SELECT COUNT(*) FROM \"{schema}\".contents WHERE scope='r10-disp' AND length >= 4000"),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    let _orphan = res.unwrap();
    assert_eq!(
        large_text_objs, 2,
        "PG: two distinct 4KB bodies (top-level + nested) across 4 envelopes must store exactly 2 contents rows"
    );
}

async fn run_b1_b2_h2(storage: &AppStorage) {
    let owner = "owner";
    let owner_scope = OwnerScope::new(owner).unwrap();
    let sid = "s-b1-b2";
    let dir = AppDirectory::new(storage.clone());
    let created = dir
        .create(repair_sample_session(owner, sid, 0))
        .await
        .unwrap();

    // B2: recovery capabilities (evidence, file versions, mutation ledger, barriers)
    let journal = RuntimeJournalBackend::new(storage.runtime_port(), owner, sid);
    journal.reserve_evidence(64).await.unwrap();
    let ev = journal
        .put_evidence(b"before-bytes".to_vec())
        .await
        .unwrap();
    assert_eq!(
        journal.get_evidence(&ev.sha256).await.unwrap(),
        b"before-bytes"
    );
    journal
        .verify_evidence(std::slice::from_ref(&ev))
        .await
        .unwrap();
    let missing_sha = Digest32::of_bytes(b"missing-evidence").to_hex();
    assert!(journal.get_evidence(&missing_sha).await.is_err());

    let c1 = journal
        .commit(None, repair_sample_envelope(sid, "turn-1"))
        .await
        .unwrap();
    let m1 = AgentMutationRecord {
        version: 1,
        invocation: MutationInvocation {
            epoch_id: 0,
            turn_id: 1,
            round_id: 1,
            call_id: "call-1".into(),
            tool_name: "edit_file".into(),
        },
        component: Digest32::of_bytes(b"comp").to_hex(),
        host_authority: "local".into(),
        affected_paths: vec!["a.txt".into()],
        arguments_json: "{}".into(),
        result_json: "{}".into(),
        before_sha256: ev.sha256.clone(),
        after_sha256: Digest32::of_bytes(b"after-1").to_hex(),
        batch_before_root: None,
        batch_after_root: None,
        controlled_state_before: None,
        controlled_state_after: None,
        evidence: vec![ev.clone()],
        receipts: Vec::new(),
    };
    let c2 = journal
        .commit_with_mutations(
            Some(c1.clone()),
            repair_sample_envelope(sid, "turn-2"),
            vec![m1.clone()],
        )
        .await
        .unwrap();
    let mut m2 = m1.clone();
    m2.invocation.call_id = "call-2".into();
    m2.after_sha256 = Digest32::of_bytes(b"after-2").to_hex();
    let c3 = journal
        .commit_with_mutations(
            Some(c2.clone()),
            repair_sample_envelope(sid, "turn-3"),
            vec![m2.clone()],
        )
        .await
        .unwrap();

    // Reopen fresh handle and verify atomic mutations + barrier detection + file versions + ledger.
    let reopened = RuntimeJournalBackend::new(storage.runtime_port(), owner, sid);
    let (collected, crossed) = reopened
        .collect_mutations(&c3.checkpoint_id, &c1.checkpoint_id, sid, &BTreeSet::new())
        .await
        .unwrap();
    assert_eq!(collected.len(), 2);
    assert_eq!(collected[0].invocation.call_id, "call-1");
    assert_eq!(collected[1].invocation.call_id, "call-2");
    assert!(!crossed);
    let barriers = BTreeSet::from([c2.checkpoint_id.clone()]);
    assert!(
        reopened
            .crosses_barrier(&c3.checkpoint_id, &c1.checkpoint_id, sid, &barriers)
            .await
            .unwrap()
    );

    let salt = uuid::Uuid::new_v4();
    let v1 = FileVersions::from_parts(
        FileVersionHeader {
            session: sid.into(),
            revision: 1,
            generation: 1,
            salt,
            authority: Some(
                microcrab_session::runtime::journal::file_versions_types::Authority {
                    host: "local".into(),
                    epoch: 1,
                },
            ),
        },
        BTreeMap::new(),
    );
    reopened.store_file_versions(sid, v1.clone()).await.unwrap();
    assert_eq!(reopened.load_file_versions().await.unwrap().unwrap(), v1);

    let mut l1 = MutationLedger::new(sid);
    l1.revision = 1;
    l1.irreversible_barriers.push(c2.checkpoint_id.clone());
    reopened
        .store_mutation_ledger(sid, l1.clone())
        .await
        .unwrap();
    let loaded = RuntimeJournalBackend::new(storage.runtime_port(), owner, sid)
        .load_mutation_ledger()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded, l1);

    // B1: ordinary turn settlement uses cursor-only fence (no witness) and replays even after head moves.
    let op1 = dir
        .create_operation(repair_sample_op(
            owner,
            sid,
            "op-turn-1",
            "session.turn",
            "running",
            0,
        ))
        .await
        .unwrap();
    let mut sess_after_1 = created.clone();
    sess_after_1.revision = created.revision + 1;
    let mut settled_op1 = op1.clone();
    settled_op1.status = "completed".into();
    settled_op1.revision = op1.revision + 1;
    let (s1, o1) = dir
        .settle_operation(
            owner,
            OperationSettlement {
                expected_session_revision: created.revision,
                session: sess_after_1.clone(),
                expected_operation_revision: op1.revision,
                operation: settled_op1.clone(),
                journal_cursor: Some(c3.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(o1.status, "completed");

    // Advance journal head further; lost-ACK replay of op-turn-1 must still return the receipt.
    let c4 = reopened
        .commit(Some(c3.clone()), repair_sample_envelope(sid, "turn-4"))
        .await
        .unwrap();
    let (_, replayed_o1) = dir
        .settle_operation(
            owner,
            OperationSettlement {
                expected_session_revision: created.revision,
                session: sess_after_1.clone(),
                expected_operation_revision: op1.revision,
                operation: settled_op1.clone(),
                journal_cursor: Some(c3.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(replayed_o1.id, op1.id);
    assert_eq!(replayed_o1.status, "completed");

    // Replaying with changed result, changed phase, or wrong session MUST fail with conflict.
    let mut bad_result = settled_op1.clone();
    bad_result.result = Some(serde_json::json!({"ok": false}));
    assert!(
        dir.settle_operation(
            owner,
            OperationSettlement {
                expected_session_revision: created.revision,
                session: sess_after_1.clone(),
                expected_operation_revision: op1.revision,
                operation: bad_result,
                journal_cursor: Some(c3.clone()),
            },
        )
        .await
        .is_err(),
        "replay with changed result must be rejected"
    );
    let mut bad_phase = settled_op1.clone();
    bad_phase.status = "failed".into();
    assert!(
        dir.settle_operation(
            owner,
            OperationSettlement {
                expected_session_revision: created.revision,
                session: sess_after_1.clone(),
                expected_operation_revision: op1.revision,
                operation: bad_phase,
                journal_cursor: Some(c3.clone()),
            },
        )
        .await
        .is_err(),
        "replay with changed phase must be rejected"
    );
    let other_sid = "s-other-owner";
    let other_sess = dir
        .create(repair_sample_session(owner, other_sid, 0))
        .await
        .unwrap();
    let mut wrong_sess_op = settled_op1.clone();
    wrong_sess_op.session_id = other_sid.into();
    let mut wrong_sess = other_sess.clone();
    wrong_sess.revision += 1;
    assert!(
        dir.settle_operation(
            owner,
            OperationSettlement {
                expected_session_revision: other_sess.revision,
                session: wrong_sess,
                expected_operation_revision: op1.revision,
                operation: wrong_sess_op,
                journal_cursor: None,
            },
        )
        .await
        .is_err(),
        "cross-session settlement must be rejected"
    );

    // Stale cursor on a brand-new operation MUST be rejected.
    let op_stale = dir
        .create_operation(repair_sample_op(
            owner,
            sid,
            "op-stale",
            "session.turn",
            "running",
            0,
        ))
        .await
        .unwrap();
    let mut sess_stale = s1.clone();
    sess_stale.revision += 1;
    let mut op_stale_done = op_stale.clone();
    op_stale_done.status = "completed".into();
    op_stale_done.revision += 1;
    assert!(
        dir.settle_operation(
            owner,
            OperationSettlement {
                expected_session_revision: s1.revision,
                session: sess_stale,
                expected_operation_revision: op_stale.revision,
                operation: op_stale_done,
                journal_cursor: Some(c3.clone()),
            },
        )
        .await
        .is_err()
    );

    // H2: two independent travel moves to the same target across reopen must both succeed.
    // Admit the operation before publishing the travel witness (SQL FK journal_commits.op -> operations.op).
    let t1_id = uuid::Uuid::new_v4();
    let op_t1 = dir
        .create_operation(repair_sample_op(
            owner,
            sid,
            &t1_id.to_string(),
            "history.travel",
            "running",
            0,
        ))
        .await
        .unwrap();
    let t1_cursor = reopened
        .commit_travel(TravelCommit {
            operation_id: t1_id,
            expected: c4.clone(),
            target: c1.clone(),
            travel: Travel::To {
                checkpoint_id: c1.checkpoint_id.clone(),
            },
        })
        .await
        .unwrap();
    assert_eq!(t1_cursor.checkpoint_id, c1.checkpoint_id);
    let mut s_t1 = s1.clone();
    s_t1.revision += 1;
    let mut op_t1_done = op_t1.clone();
    op_t1_done.status = "applied".into();
    op_t1_done.revision += 1;
    let (s_after_t1, o_t1) = dir
        .settle_operation(
            owner,
            OperationSettlement {
                expected_session_revision: s1.revision,
                session: s_t1.clone(),
                expected_operation_revision: op_t1.revision,
                operation: op_t1_done.clone(),
                journal_cursor: Some(t1_cursor.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(o_t1.status, "applied");
    let head_after =
        microcrab_storage::ir::JournalPort::get_head(&**storage.backend(), &owner_scope, sid)
            .await
            .unwrap()
            .unwrap();
    assert!(
        head_after.witness.is_none(),
        "settlement must release travel witness"
    );

    // Exact replay of bound travel settlement immediately after witness release must succeed.
    let (_, replayed_t1) = dir
        .settle_operation(
            owner,
            OperationSettlement {
                expected_session_revision: s1.revision,
                session: s_t1,
                expected_operation_revision: op_t1.revision,
                operation: op_t1_done,
                journal_cursor: Some(t1_cursor.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(replayed_t1.id, op_t1.id);
    assert_eq!(replayed_t1.status, "applied");

    // Reopen fresh handle, move back to c4, then travel to c1 a second time with a new op ID.
    let reopened2 = RuntimeJournalBackend::new(storage.runtime_port(), owner, sid);
    let via = Travel::To {
        checkpoint_id: c4.checkpoint_id.clone(),
    };
    let t2 = reopened2
        .travel(t1_cursor.clone(), via.clone())
        .await
        .unwrap();
    assert_eq!(
        reopened2.restore(RestoreTarget::Head).await.unwrap().cursor,
        t1_cursor
    );
    reopened2
        .move_head(t1_cursor, t2.cursor.clone(), via)
        .await
        .unwrap();
    let t3_id = uuid::Uuid::new_v4();
    let _op_t3 = dir
        .create_operation(repair_sample_op(
            owner,
            sid,
            &t3_id.to_string(),
            "history.travel",
            "running",
            0,
        ))
        .await
        .unwrap();
    let t3_cursor = reopened2
        .commit_travel(TravelCommit {
            operation_id: t3_id,
            expected: t2.cursor,
            target: c1.clone(),
            travel: Travel::To {
                checkpoint_id: c1.checkpoint_id.clone(),
            },
        })
        .await
        .unwrap();
    assert_eq!(t3_cursor.checkpoint_id, c1.checkpoint_id);
    let _ = (
        s_after_t1,
        reopened2.restore(RestoreTarget::Head).await.unwrap(),
    );
}

async fn run_b4_and_h6(storage: &AppStorage) {
    let owner = "owner";
    let owner_scope = OwnerScope::new(owner).unwrap();
    let dir = AppDirectory::new(storage.clone());
    let del_sid = "s-purge-del";
    let keep_sid = "s-purge-keep";
    let del = dir
        .create(repair_sample_session(owner, del_sid, 0))
        .await
        .unwrap();
    let _keep = dir
        .create(repair_sample_session(owner, keep_sid, 0))
        .await
        .unwrap();

    // Shared identical bytes stored in both sessions' independent scopes.
    let shared_bytes = b"shared-payload-bytes-for-isolation-check".to_vec();
    let del_domain = ContentDomain::Session {
        owner: owner.into(),
        session_id: del_sid.into(),
    };
    let keep_domain = ContentDomain::Session {
        owner: owner.into(),
        session_id: keep_sid.into(),
    };
    let del_ref = storage
        .backend()
        .put_bytes(&del_domain, &shared_bytes)
        .await
        .unwrap()
        .value;
    let keep_ref = storage
        .backend()
        .put_bytes(&keep_domain, &shared_bytes)
        .await
        .unwrap()
        .value;
    assert_eq!(del_ref.digest, keep_ref.digest);

    // H6: client call + receipt atomic batch & conflict fence.
    let cat_digest = Digest32::of_bytes(b"cat");
    storage
        .backend()
        .put_client_catalog(ClientCatalogRow {
            owner: owner.into(),
            session_id: del_sid.into(),
            epoch: 0,
            digest: cat_digest,
            definitions_bytes: b"[]".to_vec(),
            configured: true,
            staged: false,
        })
        .await
        .unwrap();
    let call_v1 = ClientCallRow {
        owner: owner.into(),
        session_id: del_sid.into(),
        invocation: "inv-1".into(),
        epoch: 0,
        catalog: cat_digest,
        call_id: "c1".into(),
        attempt: "inv-1".into(),
        status: "pending".into(),
        rev: 1,
        request_bytes: br#"{"call_id":"c1","tool":"ask"}"#.to_vec(),
        outcome_bytes: None,
        created_ms: 100,
        deadline_ms: 0,
        settled_ms: None,
        flags_bytes: b"{}".to_vec(),
    };
    storage
        .backend()
        .commit_client_batch(vec![call_v1.clone()], Vec::new())
        .await
        .unwrap();

    // Mutating immutable request_bytes alongside a receipt must reject and roll back the receipt.
    let mut bad_call = call_v1.clone();
    bad_call.rev = 2;
    bad_call.request_bytes = br#"{"call_id":"c1","tool":"tampered"}"#.to_vec();
    let receipt = InteractionReceiptRow {
        owner: owner.into(),
        session_id: del_sid.into(),
        kind: "secret_operation".into(),
        decision_id: "op-sec-1:committing".into(),
        invocation: Some("inv-1".into()),
        input_hash: Digest32::of_bytes(b"sec-1"),
        status: "committing".into(),
        outcome_bytes: None,
    };
    assert!(matches!(
        storage
            .backend()
            .commit_client_batch(vec![bad_call], vec![receipt.clone()])
            .await,
        Err(StoreError::Conflict(_))
    ));
    assert!(
        storage
            .backend()
            .list_interaction_receipts(&owner_scope, del_sid, Some("secret_operation"))
            .await
            .unwrap()
            .is_empty(),
        "rolled-back batch must not leave orphan secret receipt"
    );
    // Stale revision rejected.
    assert!(matches!(
        storage
            .backend()
            .commit_client_batch(vec![call_v1.clone()], Vec::new())
            .await,
        Err(StoreError::Conflict(_))
    ));
    // Valid rev=2 + matching request_bytes + receipt commits atomically.
    let mut good_call = call_v1.clone();
    good_call.rev = 2;
    good_call.status = "completed".into();
    good_call.outcome_bytes = Some(br#"{"ok":true}"#.to_vec());
    good_call.settled_ms = Some(200);
    // Missing row cannot be inserted with rev > 1 (H6 stale-handle recreation fence).
    let mut stale_insert = call_v1.clone();
    stale_insert.invocation = "inv-missing".into();
    stale_insert.rev = 2;
    assert!(matches!(
        storage
            .backend()
            .commit_client_batch(vec![stale_insert], Vec::new())
            .await,
        Err(StoreError::Conflict(_))
    ));
    storage
        .backend()
        .commit_client_batch(vec![good_call], vec![receipt])
        .await
        .unwrap();

    // B4: purge refuses live root, refuses uncertain ops, purges retired root, keeps sibling intact.
    assert!(matches!(
        storage
            .backend()
            .purge_retired_root(&owner_scope, del_sid)
            .await,
        Err(StoreError::Conflict(_))
    ));
    let op_unc = dir
        .create_operation(repair_sample_op(
            owner,
            del_sid,
            "op-unc",
            "history.travel",
            "recovery_pending",
            0,
        ))
        .await
        .unwrap();
    dir.remove(owner, del_sid, del.revision).await.unwrap();
    assert!(matches!(
        storage
            .backend()
            .purge_retired_root(&owner_scope, del_sid)
            .await,
        Err(StoreError::Pending(_))
    ));
    let mut op_done = op_unc.clone();
    op_done.status = "failed".into();
    op_done.revision += 1;
    dir.replace_operation(owner, op_unc.revision, op_done)
        .await
        .unwrap();

    storage
        .backend()
        .purge_retired_root(&owner_scope, del_sid)
        .await
        .unwrap();
    assert!(
        storage
            .backend()
            .get_bytes(&del_domain, del_ref.digest)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        storage
            .backend()
            .list_client_calls(&owner_scope, del_sid)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        storage
            .backend()
            .get_session(&owner_scope, del_sid)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionStateKind::Retired
    );
    assert_eq!(
        storage
            .backend()
            .get_bytes(&keep_domain, keep_ref.digest)
            .await
            .unwrap()
            .as_deref(),
        Some(shared_bytes.as_slice())
    );
    // B4 / H6: delayed writes against a retired session must be rejected before allocating content.
    assert!(
        storage
            .backend()
            .put_client_catalog(ClientCatalogRow {
                owner: owner.into(),
                session_id: del_sid.into(),
                epoch: 0,
                digest: cat_digest,
                definitions_bytes: b"[]".to_vec(),
                configured: true,
                staged: false,
            })
            .await
            .is_err(),
        "retired session must reject catalog write"
    );
    assert!(
        storage
            .backend()
            .commit_client_batch(vec![call_v1], Vec::new())
            .await
            .is_err(),
        "retired session must reject client call write"
    );
    let keep_journal = RuntimeJournalBackend::new(storage.runtime_port(), owner, keep_sid);
    // Malformed opaque bytes must be rejected (no synthetic `__snapshot__` fallback).
    assert!(
        keep_journal
            .store_inbox_bytes("agt_0123456789abcdef", b"abc".to_vec())
            .await
            .is_err(),
        "malformed inbox bytes must be rejected without __snapshot__ fallback"
    );
    let valid_payload = serde_json::to_vec(&serde_json::json!({
        "session_id": keep_sid,
        "agent_id": "agt_0123456789abcdef",
        "inbox": {
            "revision": 1,
            "next_ordinal": 1,
            "pending": [{
                "operation_id": "op-keep",
                "ordinal": 1,
                "body": "accepted",
                "source": {"external": {"identity": "speaker"}},
                "speaker": {"identity": "speaker"}
            }],
            "receipts": [{
                "receipt": {"operation_id": "op-keep", "ordinal": 1, "status": "queued"},
                "digest": "87a88ec893341c98ccc947971e6a5d539e91ca79f1b9958da3688faf1813e047"
            }]
        }
    }))
    .unwrap();
    keep_journal
        .store_inbox_bytes("agt_0123456789abcdef", valid_payload.clone())
        .await
        .unwrap();
    let rev = InboxPort::get_head(&**storage.backend(), &owner_scope, keep_sid)
        .await
        .unwrap()
        .unwrap()
        .rev;
    keep_journal
        .store_inbox_bytes("agt_0123456789abcdef", valid_payload)
        .await
        .unwrap();
    let next_rev = InboxPort::get_head(&**storage.backend(), &owner_scope, keep_sid)
        .await
        .unwrap()
        .unwrap()
        .rev;
    assert_eq!(
        rev, next_rev,
        "identical inbox batch retry must not advance revision"
    );
    let dead_payload = serde_json::to_vec(&serde_json::json!({
        "session_id": del_sid,
        "agent_id": "agt_0123456789abcdef",
        "inbox": {
            "revision": 1,
            "next_ordinal": 1,
            "pending": [{
                "operation_id": "op-dead",
                "ordinal": 1,
                "body": "accepted",
                "source": {"external": {"identity": "speaker"}},
                "speaker": {"identity": "speaker"}
            }],
            "receipts": [{
                "receipt": {"operation_id": "op-dead", "ordinal": 1, "status": "queued"},
                "digest": "87a88ec893341c98ccc947971e6a5d539e91ca79f1b9958da3688faf1813e047"
            }]
        }
    }))
    .unwrap();
    assert!(
        RuntimeJournalBackend::new(storage.runtime_port(), owner, del_sid)
            .store_inbox_bytes("agt_0123456789abcdef", dead_payload)
            .await
            .is_err(),
        "retired session must reject inbox write"
    );
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn sqlite_lock_hold_blocks_second_open_then_fences_first() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("takeover.sqlite");
    let first = AppStorage::open_sqlite(&db_path, "tk-ns", CAP).unwrap();
    let mut blocker = rusqlite::Connection::open(&db_path).unwrap();
    blocker
        .busy_timeout(std::time::Duration::from_millis(200))
        .unwrap();
    let tx = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    // While another writer holds BEGIN IMMEDIATE beyond busy_timeout, takeover open must fail cleanly.
    let err = AppStorage::open_sqlite(&db_path, "tk-ns", CAP);
    assert!(
        err.is_err(),
        "second open must fail cleanly while IMMEDIATE lock is held"
    );
    drop(tx);
    drop(blocker);

    // Once lock is released, takeover succeeds and fences the superseded handle inside BEGIN IMMEDIATE.
    let second = AppStorage::open_sqlite(&db_path, "tk-ns", CAP).unwrap();
    let owner = OwnerScope::new("owner").unwrap();
    assert!(
        first
            .backend()
            .cas_configuration(
                &owner,
                "k".into(),
                "t".into(),
                0,
                false,
                Some(b"v".to_vec())
            )
            .await
            .is_err(),
        "superseded handle must reject writes after takeover"
    );
    second
        .backend()
        .cas_configuration(
            &owner,
            "k".into(),
            "t".into(),
            0,
            false,
            Some(b"v".to_vec()),
        )
        .await
        .unwrap();
    first.drain().await.unwrap();
    second.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn repair_regressions_file() {
    let dir = TempDir::new().unwrap();
    let store = AppStorage::open_file(dir.path().join("store"), "rep-file", CAP).unwrap();
    run_b1_b2_h2(&store).await;
    run_b4_and_h6(&store).await;
    probe_real_inbox(&store).await;
    probe_inbox_dedup_100(&store).await;
    probe_retired_child_and_travel(&store).await;
    store.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn repair_regressions_sqlite_and_negative_schema() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("rep.sqlite");
    let store = AppStorage::open_sqlite(&db_path, "rep-sqlite", CAP).unwrap();
    run_b1_b2_h2(&store).await;
    run_b4_and_h6(&store).await;
    probe_real_inbox(&store).await;
    probe_inbox_dedup_100(&store).await;
    probe_retired_child_and_travel(&store).await;
    store.drain().await.unwrap();
    drop(store);

    // Negative open-time schema check: drop a partial index on a same-name schema.
    let raw = rusqlite::Connection::open(&db_path).unwrap();
    raw.execute_batch("DROP INDEX uq_client_catalogs_configured;")
        .unwrap();
    drop(raw);
    let before = std::fs::read(&db_path).unwrap();
    assert!(
        crate::storage::sqlite::SqliteStorageInstance::open(&db_path, "rep-sqlite", CAP).is_err()
    );
    assert!(
        crate::storage::sqlite::SqliteStorageInstance::open_readonly(&db_path, "rep-sqlite", CAP)
            .is_err()
    );
    assert_eq!(
        std::fs::read(&db_path).unwrap(),
        before,
        "refused open must leave DB bytes untouched"
    );
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn repair_regressions_postgres_and_negative_schema() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL")
        .expect("MICROCRAB_TEST_POSTGRES_URL must be set");
    let schema = format!("mc_rep_{}", uuid::Uuid::new_v4().simple());
    let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    admin
        .batch_execute(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .unwrap();
    let store = AppStorage::open_postgres(PostgresOpenOptions {
        url: url.clone(),
        schema: schema.clone(),
        namespace: "rep-pg".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    run_b1_b2_h2(&store).await;
    run_b4_and_h6(&store).await;
    probe_real_inbox(&store).await;
    probe_inbox_dedup_100(&store).await;
    probe_retired_child_and_travel(&store).await;
    store.drain().await.unwrap();
    drop(store);

    // Negative open-time catalog validation: drop a required unique index on the same schema.
    admin
        .batch_execute(&format!(
            "DROP INDEX \"{schema}\".uq_client_catalogs_configured"
        ))
        .await
        .unwrap();
    assert!(
        crate::storage::postgres::PostgresStorageInstance::open(&url, &schema, "rep-pg", CAP, 4)
            .await
            .is_err(),
        "open must reject schema missing required partial unique index"
    );
    // Negative CHECK expression validation: literal case mutation AND weaker bound.
    let weak_schema = format!("mc_chk_{}", uuid::Uuid::new_v4().simple());
    admin
        .batch_execute(&format!("CREATE SCHEMA \"{weak_schema}\""))
        .await
        .unwrap();
    let weak_store = AppStorage::open_postgres(PostgresOpenOptions {
        url: url.clone(),
        schema: weak_schema.clone(),
        namespace: "rep-chk".into(),
        frame_cap: CAP,
        max_conns: 4,
        read_only: false,
    })
    .await
    .unwrap();
    weak_store.drain().await.unwrap();
    drop(weak_store);
    let kind_chk: String = admin
        .query_one(
            "SELECT c.conname::text FROM pg_constraint c JOIN pg_class t ON t.oid=c.conrelid JOIN pg_namespace n ON n.oid=t.relnamespace WHERE n.nspname=$1 AND t.relname='history_nodes' AND c.contype='c' AND pg_get_constraintdef(c.oid) LIKE '%session_patch%' LIMIT 1",
            &[&weak_schema],
        )
        .await
        .unwrap()
        .get(0);
    admin
        .batch_execute(&format!(
            "ALTER TABLE \"{weak_schema}\".history_nodes DROP CONSTRAINT \"{kind_chk}\"; ALTER TABLE \"{weak_schema}\".history_nodes ADD CONSTRAINT \"{kind_chk}\" CHECK (kind IN ('epoch_baseline','SESSION_PATCH','skip_baseline'));"
        ))
        .await
        .unwrap();
    assert!(
        crate::storage::postgres::PostgresStorageInstance::open(
            &url,
            &weak_schema,
            "rep-chk",
            CAP,
            4
        )
        .await
        .is_err(),
        "open must reject CHECK enum literal case change ('session_patch' -> 'SESSION_PATCH')"
    );
    admin
        .batch_execute(&format!(
            "ALTER TABLE \"{weak_schema}\".history_nodes DROP CONSTRAINT \"{kind_chk}\"; ALTER TABLE \"{weak_schema}\".history_nodes ADD CONSTRAINT \"{kind_chk}\" CHECK (kind IN ('epoch_baseline','session_patch','skip_baseline'));"
        ))
        .await
        .unwrap();
    let chk_name: String = admin
        .query_one(
            "SELECT c.conname::text FROM pg_constraint c JOIN pg_class t ON t.oid=c.conrelid JOIN pg_namespace n ON n.oid=t.relnamespace WHERE n.nspname=$1 AND t.relname='inbox_heads' AND c.contype='c' AND pg_get_constraintdef(c.oid) LIKE '%>= 1%' LIMIT 1",
            &[&weak_schema],
        )
        .await
        .unwrap()
        .get(0);
    admin
        .batch_execute(&format!(
            "ALTER TABLE \"{weak_schema}\".inbox_heads DROP CONSTRAINT \"{chk_name}\"; ALTER TABLE \"{weak_schema}\".inbox_heads ADD CONSTRAINT \"{chk_name}\" CHECK (next_ordinal >= 0);"
        ))
        .await
        .unwrap();
    assert!(
        crate::storage::postgres::PostgresStorageInstance::open(
            &url,
            &weak_schema,
            "rep-chk",
            CAP,
            4
        )
        .await
        .is_err(),
        "open must reject weaker CHECK expression of the same count"
    );
    let _ = admin
        .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{weak_schema}\" CASCADE"))
        .await;
    let _ = admin
        .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await;
}

async fn probe_real_inbox(store: &AppStorage) {
    use microcrab_session::state::communication::inbox::DurableInbox;
    use microcrab_session::{runtime::journal::Journal, state::communication::AgentId};
    use microcrab_storage::history::CreatorJournal;
    use serde_json::json;
    fn agent() -> AgentId {
        AgentId::try_from("agt_0123456789abcdef".to_owned()).unwrap()
    }
    async fn open(store: &AppStorage, sid: &str) -> CreatorJournal {
        CreatorJournal::open(store.runtime_port(), "owner", sid, false)
            .await
            .unwrap()
            .0
    }
    fn message(ids: &[&str], revision: u64, consumed: &[&str]) -> DurableInbox {
        let mut pending = Vec::new();
        let mut receipts = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let done = consumed.contains(id);
            if !done {
                pending.push(json!({
                    "operation_id": id,
                    "ordinal": index + 1,
                    "body": "accepted",
                    "source": {"external": {"identity": "speaker"}},
                    "speaker": {"identity": "speaker"}
                }));
            }
            receipts.push(json!({
                "receipt": {
                    "operation_id": id,
                    "ordinal": index + 1,
                    "status": if done { "consumed" } else { "queued" }
                },
                "digest": "87a88ec893341c98ccc947971e6a5d539e91ca79f1b9958da3688faf1813e047"
            }));
        }
        let inbox: DurableInbox = serde_json::from_value(json!({
            "revision": revision,
            "next_ordinal": ids.len(),
            "pending": pending,
            "receipts": receipts
        }))
        .unwrap();
        inbox.validate().unwrap();
        inbox
    }
    async fn read(j: &CreatorJournal) -> Option<DurableInbox> {
        j.load_communication(&agent()).await.unwrap()
    }

    let dir = AppDirectory::new(store.clone());
    for id in ["probe1", "probe2", "probe3"] {
        dir.create(repair_sample_session("owner", id, 0))
            .await
            .unwrap();
    }
    let j = open(store, "probe1").await;
    j.commit_communication(&agent(), message(&["a"], 1, &[]))
        .await
        .unwrap();

    // Retired session rejects real Inbox write on every backend (File, SQLite, PG).
    let dead = open(store, "s-purge-del").await;
    assert!(
        dead.commit_communication(&agent(), message(&["late"], 1, &[]))
            .await
            .is_err(),
        "retired session must reject typed inbox write"
    );

    // Core high-water ordinal matches after reload (1 after first message, NOT SQL next_ordinal 2).
    let j_reopen = open(store, "probe1").await;
    assert_eq!(
        read(&j_reopen).await.unwrap().next_ordinal,
        1,
        "first message high-water ordinal must be 1"
    );

    // Identical source+body across distinct message IDs shares one content digest.
    j.commit_communication(&agent(), message(&["a", "b"], 2, &[]))
        .await
        .unwrap();
    let rows = store
        .backend()
        .list_inbox_messages(
            &OwnerScope::new("owner").unwrap(),
            "probe1",
            agent().as_str(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0].carrier, rows[1].carrier,
        "identical carrier bodies must share one content digest"
    );

    // Batch consumption of two messages advances revision ONCE (2 -> 3).
    j.commit_communication(&agent(), message(&["a", "b"], 3, &["a", "b"]))
        .await
        .unwrap();
    assert_eq!(
        read(&j_reopen).await.unwrap().revision,
        3,
        "batch consume must advance revision once"
    );

    // Stale revision write rejected even on a fresh handle.
    let stale_handle = open(store, "probe1").await;
    assert!(
        stale_handle
            .commit_communication(&agent(), message(&["c"], 1, &[]))
            .await
            .is_err(),
        "stale revision write must be rejected"
    );
    // Exact identical retry on fresh handle succeeds with unchanged revision.
    stale_handle
        .commit_communication(&agent(), message(&["a", "b"], 3, &["a", "b"]))
        .await
        .unwrap();
    assert_eq!(read(&stale_handle).await.unwrap().revision, 3);

    // Legal `__snapshot__` message ID round-trips cleanly.
    let k = open(store, "probe2").await;
    k.commit_communication(&agent(), message(&["__snapshot__"], 1, &[]))
        .await
        .unwrap();
    let k_fresh = open(store, "probe2").await;
    assert!(
        read(&k_fresh)
            .await
            .is_some_and(|i| i.receipt("__snapshot__").is_some()),
        "legal __snapshot__ operation_id must round-trip cleanly"
    );

    // Failed multi-receipt batch rolls back atomically (fresh handle forces DB tx check).
    let m = open(store, "probe3").await;
    m.commit_communication(&agent(), message(&["x"], 1, &[]))
        .await
        .unwrap();
    m.commit_communication(&agent(), message(&["x", "y"], 2, &[]))
        .await
        .unwrap();
    m.commit_communication(&agent(), message(&["x", "y"], 3, &["y"]))
        .await
        .unwrap();
    let before = read(&m).await.unwrap();
    let m_fresh = open(store, "probe3").await;
    assert!(
        m_fresh
            .commit_communication(&agent(), message(&["x", "y"], 4, &["x"]))
            .await
            .is_err(),
        "reverting consumed receipt y must fail"
    );
    let after = read(&open(store, "probe3").await).await.unwrap();
    assert_eq!(
        after, before,
        "failed multi-receipt batch must not partially commit"
    );
}

async fn probe_inbox_dedup_100(store: &AppStorage) {
    use microcrab_session::state::communication::inbox::DurableInbox;
    use microcrab_session::{runtime::journal::Journal, state::communication::AgentId};
    use microcrab_storage::history::CreatorJournal;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    let dir = AppDirectory::new(store.clone());
    dir.create(repair_sample_session("owner", "dedup100", 0))
        .await
        .unwrap();
    let agent = AgentId::try_from("agt_0123456789abcdef".to_owned()).unwrap();
    let (j, _) = CreatorJournal::open(store.runtime_port(), "owner", "dedup100", false)
        .await
        .unwrap();
    let big_body = "x".repeat(4096);
    let digest_input = serde_json::to_vec(&(
        &json!({"external": {"identity": "speaker"}}),
        &big_body,
        &Option::<serde_json::Value>::None,
        &Some(json!({"identity": "speaker"})),
    ))
    .unwrap();
    let digest = format!("{:x}", Sha256::digest(digest_input));

    let mut pending = Vec::new();
    let mut receipts = Vec::new();
    for i in 1..=100usize {
        let op = format!("dup-{i:03}");
        pending.push(json!({
            "operation_id": op,
            "ordinal": i,
            "body": big_body,
            "source": {"external": {"identity": "speaker"}},
            "speaker": {"identity": "speaker"}
        }));
        receipts.push(json!({
            "receipt": {"operation_id": op, "ordinal": i, "status": "queued"},
            "digest": digest
        }));
        let inbox: DurableInbox = serde_json::from_value(json!({
            "revision": i,
            "next_ordinal": i,
            "pending": pending,
            "receipts": receipts
        }))
        .unwrap();
        j.commit_communication(&agent, inbox).await.unwrap();
    }
    let rows = store
        .backend()
        .list_inbox_messages(
            &OwnerScope::new("owner").unwrap(),
            "dedup100",
            agent.as_str(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        rows.len(),
        100,
        "all 100 business message facts must be retained"
    );
    let first_carrier = rows[0].carrier.expect("queued carrier digest");
    assert!(
        rows.iter().all(|r| r.carrier == Some(first_carrier)),
        "all 100 identical large bodies must share one content digest"
    );
}

async fn probe_retired_child_and_travel(store: &AppStorage) {
    // 1. ensure_child_session must reject creating a child under a retired parent.
    let child_scope = SessionScope {
        owner: "owner".into(),
        root_session: "s-purge-del".into(),
        parent_session: Some("s-purge-del".into()),
        project_id: Some("p".into()),
        session_id: "child-under-dead".into(),
    };
    assert!(
        store
            .backend()
            .ensure_child_session(child_scope, 100)
            .await
            .is_err(),
        "ensure_child_session must reject retired parent"
    );

    // 2. commit_travel lost-ACK replay succeeds by operation_id even after head moved.
    let dir = AppDirectory::new(store.clone());
    dir.create(repair_sample_session("owner", "trv", 0))
        .await
        .unwrap();
    let j = RuntimeJournalBackend::new(store.runtime_port(), "owner", "trv");
    let c1 = j
        .commit(None, repair_sample_envelope("trv", "t1"))
        .await
        .unwrap();
    let c2 = j
        .commit(Some(c1.clone()), repair_sample_envelope("trv", "t2"))
        .await
        .unwrap();
    let travel_op = uuid::Uuid::new_v4();
    dir.create_operation(repair_sample_op(
        "owner",
        "trv",
        &travel_op.to_string(),
        "history.travel",
        "running",
        0,
    ))
    .await
    .unwrap();
    let witness = microcrab_storage::history::TravelCommit {
        operation_id: travel_op,
        expected: c2.clone(),
        target: c1.clone(),
        travel: microcrab_storage::history::Travel::Undo,
    };
    let moved = j.commit_travel(witness.clone()).await.unwrap();
    assert_eq!(moved, c1);
    // Advance head again to c3 so current_selected != c2.
    let _c3 = j
        .commit(Some(c1.clone()), repair_sample_envelope("trv", "t3"))
        .await
        .unwrap();
    // Replaying exact same travel witness must observe commitment by operation_id.
    let replayed = j.commit_travel(witness).await.unwrap();
    assert_eq!(
        replayed, c1,
        "lost-ACK travel replay must succeed by operation_id"
    );
}

#[cfg(feature = "storage-file")]
#[test]
fn format_v1_meta_is_refused_under_schema_format_v2() {
    let dir = TempDir::new().unwrap();
    let meta = serde_json::json!({
        "format": 1,
        "namespace": "legacy-v1",
        "writer_epoch": 1,
        "generation": 0,
        "dashboard_since_ms": null
    });
    std::fs::write(
        dir.path().join("meta.json"),
        serde_json::to_vec(&meta).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        AppStorage::open_file(dir.path(), "legacy-v1", CAP),
        Err(StoreError::Unsupported(_))
    ));
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn format_v2_sqlite_fails_closed_without_mutating_bytes() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("legacy-v2.sqlite");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        // Create v3 DDL first, swap store_meta.format to 2 and contents CHECK back to v2.
        let mut ddl = crate::storage::schema::render_ddl(crate::storage::schema::Engine::Sqlite);
        ddl = ddl.replace(
            "length(inline_bytes) >= 1 AND length(inline_bytes) <= length + 1",
            "length(inline_bytes) = length",
        );
        conn.execute_batch(&ddl).unwrap();
        conn.execute(
            "INSERT INTO store_meta(singleton, namespace, format, writer_epoch, dashboard_since) VALUES (1, 'ns-v2', 2, 1, NULL)",
            [],
        )
        .unwrap();
    }
    let before = std::fs::read(&db).unwrap();
    let err = match AppStorage::open_sqlite(&db, "ns-v2", CAP) {
        Ok(_) => panic!("v2 sqlite store must fail closed under format v3"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(matches!(err, StoreError::Unsupported(_)));
    assert!(
        msg.contains("format 2") && msg.contains("expected 3"),
        "expected actionable format 2->3 diagnostic, got: {msg}"
    );
    let ro_err =
        match crate::storage::sqlite::SqliteStorageInstance::open_readonly(&db, "ns-v2", CAP) {
            Ok(_) => panic!("v2 sqlite store must fail closed read-only under format v3"),
            Err(e) => e,
        };
    assert!(matches!(ro_err, StoreError::Unsupported(_)));
    assert_eq!(
        std::fs::read(&db).unwrap(),
        before,
        "refused v2 sqlite DB must stay byte-identical"
    );
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_storage_stays_decoupled_at_format_v2() {
    let dir = TempDir::new().unwrap();
    let store = AppStorage::open_file(dir.path(), "file-v2", CAP).unwrap();
    let scope = ContentDomain::OwnerLibrary {
        owner: "file-owner".into(),
    };
    let data = b"decoupled file backend payload";
    let cref = store.backend().put_bytes(&scope, data).await.unwrap().value;
    store.drain().await.unwrap();

    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("meta.json")).unwrap()).unwrap();
    assert_eq!(
        meta["format"], 2,
        "FileStorageInstance must remain decoupled at format 2"
    );

    let reopened = AppStorage::open_file(dir.path(), "file-v2", CAP).unwrap();
    assert_eq!(
        reopened
            .backend()
            .get_bytes(&scope, cref.digest)
            .await
            .unwrap()
            .as_deref(),
        Some(data.as_slice())
    );
    reopened.drain().await.unwrap();
}
