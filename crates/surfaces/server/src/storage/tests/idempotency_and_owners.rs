//! Idempotency, canonical request bindings, directory payloads, library & owner mutations.

mod directory_payloads;
mod library_collection;

pub(super) use super::harness::*;

async fn run_p3_invariants(store: &AppStorage, label: &str) {
    frames::boundaries(store, label).await;
    directory_payloads::verify(store).await;
    library_collection::verify(store, label).await;
    dashboard_purge::verify(store).await;
    let owner = OwnerScope::new("owner").unwrap();
    let dir = AppDirectory::new(store.clone());

    // --- B4: DB-driven retiring/unpurged recovery queue (no deleted-sessions/ dir) ---
    dir.create(sample_session("owner", "s-b4-ret", 1))
        .await
        .unwrap();
    let retiring = store.backend().list_retiring_sessions().await.unwrap();
    assert!(
        !retiring
            .iter()
            .any(|(o, s)| o == "owner" && s == "s-b4-ret")
    );
    store
        .backend()
        .retire_directory_session(&owner, "s-b4-ret", 1, 200)
        .await
        .unwrap();
    let retiring = store.backend().list_retiring_sessions().await.unwrap();
    assert!(
        retiring
            .iter()
            .any(|(o, s)| o == "owner" && s == "s-b4-ret"),
        "{label}: retired unpurged root must appear in DB recovery queue"
    );
    store
        .backend()
        .purge_retired_root(&owner, "s-b4-ret")
        .await
        .unwrap();
    let retiring = store.backend().list_retiring_sessions().await.unwrap();
    assert!(
        !retiring
            .iter()
            .any(|(o, s)| o == "owner" && s == "s-b4-ret"),
        "{label}: purged root must leave DB recovery queue"
    );

    // --- H3: atomic library object + blob + mounts + quota enforcement ---
    dir.create(sample_session("owner", "s-lib-m", 1))
        .await
        .unwrap();
    let lib_entry = LibraryObjectEntry {
        owner: "owner".into(),
        object_id: "lib-atom-1".into(),
        revision: "1_atom".into(),
        digest: None,
        title: "atom".into(),
        media_type: "text/plain".into(),
        logical_bytes: 5,
        metadata_bytes: b"{}".to_vec(),
        created_ms: 100,
        updated_ms: 100,
    };
    let saved = store
        .backend()
        .create_library_object_with_mounts(
            lib_entry.clone(),
            Some(b"hello"),
            2,
            10,
            Some("s-lib-m"),
            Some("p-lib-m"),
        )
        .await
        .unwrap();
    assert_eq!(saved.logical_bytes, 5);
    assert!(saved.digest.is_some());
    let mounts = store.backend().list_library_mounts(&owner).await.unwrap();
    assert!(mounts.iter().any(|m| m.target_kind == "session"
        && m.target_id == "s-lib-m"
        && m.object_id == "lib-atom-1"));
    assert!(mounts.iter().any(|m| m.target_kind == "project"
        && m.target_id == "p-lib-m"
        && m.object_id == "lib-atom-1"));
    // Duplicate ID rejected atomically.
    assert!(
        store
            .backend()
            .create_library_object_with_mounts(
                lib_entry.clone(),
                Some(b"hello"),
                10,
                100,
                Some("s-dup"),
                None
            )
            .await
            .is_err()
    );
    // Byte quota exceeded rejected atomically (no orphaned object or mount).
    let mut over_bytes = lib_entry.clone();
    over_bytes.object_id = "lib-over-bytes".into();
    assert!(
        store
            .backend()
            .create_library_object_with_mounts(
                over_bytes,
                Some(b"0123456"),
                10,
                10,
                Some("s-over"),
                None
            )
            .await
            .is_err()
    );
    // Entry quota exceeded rejected atomically.
    let mut ok2 = lib_entry.clone();
    ok2.object_id = "lib-atom-2".into();
    store
        .backend()
        .create_library_object_with_mounts(ok2, Some(b"abc"), 2, 10, None, None)
        .await
        .unwrap();
    let mut over_entries = lib_entry;
    over_entries.object_id = "lib-over-cnt".into();
    assert!(
        store
            .backend()
            .create_library_object_with_mounts(
                over_entries,
                Some(b"z"),
                2,
                100,
                Some("s-over-cnt"),
                None
            )
            .await
            .is_err()
    );
    let objs = store.backend().list_library_objects(&owner).await.unwrap();
    assert_eq!(
        objs.len(),
        2,
        "{label}: failed atomic creates must leave zero orphan objects"
    );
    let mounts_after = store.backend().list_library_mounts(&owner).await.unwrap();
    assert_eq!(
        mounts_after.len(),
        2,
        "{label}: failed atomic creates must leave zero orphan mounts"
    );

    // --- H4 Display: checkpoint + display_blocks + display_links restore + suffix ---
    dir.create(sample_session("owner", "s-disp", 1))
        .await
        .unwrap();
    let provider = DisplayArchive::new(store.runtime_port(),
        DisplayScope::new("owner", "s-disp", "s-disp"),
    );
    let rev = {
        let mut s = provider.open().await.unwrap();
        s.append(
            0,
            &ArchiveRecord {
                sequence: 1,
                attempt_id: "att-1".into(),
                event: json!({"phase": "started"}),
            },
        )
        .await
        .unwrap();
        s.append(
            1,
            &ArchiveRecord {
                sequence: 2,
                attempt_id: "att-1".into(),
                event: json!({"phase": "display_checkpoint", "checkpoint_id": "cp-1", "selected_head": null}),
            },
        )
        .await
        .unwrap();
        drop(s);
        let mut s = provider.open().await.unwrap();
        s.append(
            2,
            &ArchiveRecord {
                sequence: 3,
                attempt_id: "att-2".into(),
                event: json!({"phase": "started"}),
            },
        )
        .await
        .unwrap();
        s.revision().await.unwrap()
    };
    assert_eq!(
        rev, 3,
        "{label}: reopened display store must continue from checkpoint"
    );
    let links = store
        .backend()
        .list_display_links(&owner, "s-disp")
        .await
        .unwrap();
    assert!(
        links
            .iter()
            .any(|l| l.kind == DisplayLinkKind::Checkpoint && l.link_key == "cp-1")
    );

    // --- H4 Dashboard: monotonic dashboard_through SQL watermark ---
    dir.create(sample_session("owner", "s-dash", 1))
        .await
        .unwrap();
    let usage_key = StreamKey {
        owner: "owner".into(),
        session_id: "s-dash".into(),
        kind: StreamKind::Usage,
        ledger: "main".into(),
    };
    for seq in 0..3u64 {
        let body = format!("{{\"step\":{seq}}}");
        let h = Digest32::of_bytes(body.as_bytes());
        store
            .backend()
            .append_event(
                usage_key.clone(),
                seq,
                format!("u-{seq}"),
                h,
                body.as_bytes(),
                "usage".into(),
                None,
                Some(h),
                None,
                100 + seq,
                None,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await
            .unwrap();
    }
    let wrong_key = StreamKey {
        kind: StreamKind::Display,
        ledger: String::new(),
        ..usage_key.clone()
    };
    assert!(
        store
            .backend()
            .advance_dashboard_through(&wrong_key, None, 1)
            .await
            .is_err()
    );
    assert!(
        store
            .backend()
            .advance_dashboard_through(&usage_key, None, 4)
            .await
            .is_err()
    );
    assert_eq!(
        store
            .backend()
            .advance_dashboard_through(&usage_key, None, 2)
            .await
            .unwrap(),
        2
    );
    assert!(
        store
            .backend()
            .advance_dashboard_through(&usage_key, None, 3)
            .await
            .is_err()
    );
    assert!(
        store
            .backend()
            .advance_dashboard_through(&usage_key, Some(2), 1)
            .await
            .is_err()
    );
    assert_eq!(
        store
            .backend()
            .advance_dashboard_through(&usage_key, Some(2), 3)
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        store
            .backend()
            .advance_dashboard_through(&usage_key, Some(3), 3)
            .await
            .unwrap(),
        3
    );

    // --- Round 3 review boundary probes (batch receipt_seq, stale retry, empty head, strict travel replay) ---
    use microcrab_session::runtime::journal::Journal;
    use microcrab_session::state::communication::AgentId;
    use microcrab_session::state::communication::inbox::DurableInbox;
    use microcrab_storage::history::{CreatorJournal, Travel, TravelCommit};
    let agent = AgentId::try_from("agt_0123456789abcdef".to_owned()).unwrap();
    let mk_inbox = |entries: &[(&str, u64, bool)], revision: u64, next_ord: u64| -> DurableInbox {
        let mut pending = Vec::new();
        let mut receipts = Vec::new();
        for &(id, ord, done) in entries {
            if !done {
                pending.push(json!({
                    "operation_id": id,
                    "ordinal": ord,
                    "body": "accepted",
                    "source": {"external": {"identity": "speaker"}},
                    "speaker": {"identity": "speaker"}
                }));
            }
            receipts.push(json!({
                "receipt": {
                    "operation_id": id,
                    "ordinal": ord,
                    "status": if done { "consumed" } else { "queued" }
                },
                "digest": "87a88ec893341c98ccc947971e6a5d539e91ca79f1b9958da3688faf1813e047"
            }));
        }
        let inbox: DurableInbox = serde_json::from_value(json!({
            "revision": revision,
            "next_ordinal": next_ord,
            "pending": pending,
            "receipts": receipts
        }))
        .unwrap();
        inbox.validate().unwrap();
        inbox
    };

    // 1. Two new admissions in one batch (with ordinal gap 2 -> 5) get distinct receipt_seq values.
    dir.create(sample_session("owner", "r3-batch", 1))
        .await
        .unwrap();
    let jb = CreatorJournal::open(store.runtime_port(), "owner", "r3-batch", false,
    )
    .await
    .unwrap()
    .0;
    jb.commit_communication(
        &agent,
        mk_inbox(&[("b1", 2, false), ("b2", 5, false)], 1, 5),
    )
    .await
    .unwrap();
    let b_rows = store
        .backend()
        .list_inbox_messages(&owner, "r3-batch", agent.as_str(), None)
        .await
        .unwrap();
    assert_eq!(
        b_rows.len(),
        2,
        "{label}: two admissions in one batch must persist"
    );
    assert_ne!(
        b_rows[0].receipt_seq, b_rows[1].receipt_seq,
        "{label}: batch admissions must allocate distinct receipt_seq values"
    );
    assert_eq!(
        (b_rows[0].ordinal, b_rows[1].ordinal),
        (2, 5),
        "{label}: ordinal gap preserved"
    );
    // Mixed consume + admit in one batch.
    jb.commit_communication(
        &agent,
        mk_inbox(&[("b1", 2, true), ("b2", 5, false), ("b3", 9, false)], 2, 9),
    )
    .await
    .unwrap();
    let b_rows2 = store
        .backend()
        .list_inbox_messages(&owner, "r3-batch", agent.as_str(), None)
        .await
        .unwrap();
    assert_eq!(b_rows2.len(), 3);
    let seqs: std::collections::BTreeSet<u64> = b_rows2.iter().map(|r| r.receipt_seq).collect();
    assert_eq!(
        seqs.len(),
        3,
        "{label}: mixed batch must keep all receipt_seq values distinct"
    );

    // 2. Stale writer B (cached rev 1) submitting identical rev 2 committed by A succeeds by observing state.
    dir.create(sample_session("owner", "r3-retry", 1))
        .await
        .unwrap();
    let ja = CreatorJournal::open(store.runtime_port(), "owner", "r3-retry", false,
    )
    .await
    .unwrap()
    .0;
    let jw = CreatorJournal::open(store.runtime_port(), "owner", "r3-retry", false,
    )
    .await
    .unwrap()
    .0;
    let r1 = mk_inbox(&[("m1", 1, false)], 1, 1);
    let r2 = mk_inbox(&[("m1", 1, false), ("m2", 2, false)], 2, 2);
    ja.commit_communication(&agent, r1.clone()).await.unwrap();
    assert_eq!(jw.load_communication(&agent).await.unwrap(), Some(r1));
    ja.commit_communication(&agent, r2.clone()).await.unwrap();
    jw.commit_communication(&agent, r2.clone())
        .await
        .expect("stale handle submitting identical committed outcome must observe success");
    assert_eq!(jw.load_communication(&agent).await.unwrap(), Some(r2));

    // 3. Empty receipt set committed at rev 1 reloads rev 1 (not None).
    dir.create(sample_session("owner", "r3-empty", 1))
        .await
        .unwrap();
    let je = CreatorJournal::open(store.runtime_port(), "owner", "r3-empty", false,
    )
    .await
    .unwrap()
    .0;
    let empty_r1 = mk_inbox(&[], 1, 0);
    je.commit_communication(&agent, empty_r1.clone())
        .await
        .unwrap();
    let je_reopen = CreatorJournal::open(store.runtime_port(), "owner", "r3-empty", false,
    )
    .await
    .unwrap()
    .0;
    assert_eq!(
        je_reopen.load_communication(&agent).await.unwrap(),
        Some(empty_r1),
        "{label}: committed empty inbox head must reload rev 1"
    );

    // 4. Strict TravelCommit replay rejects changed action (Undo->To) and changed target.epoch.
    dir.create(sample_session("owner", "r3-trv", 1))
        .await
        .unwrap();
    let jt = RuntimeJournalBackend::new(store.runtime_port(), "owner", "r3-trv");
    let c1 = jt
        .commit(None, sample_envelope("r3-trv", "t1", 65536))
        .await
        .unwrap();
    let c2 = jt
        .commit(Some(c1.clone()), sample_envelope("r3-trv", "t2", 65536))
        .await
        .unwrap();
    let trv_op = uuid::Uuid::new_v4();
    dir.create_operation(OperationRecord {
        method: "history.travel".into(),
        ..sample_op("owner", "r3-trv", &trv_op.to_string())
    })
    .await
    .unwrap();
    let original_trv = TravelCommit {
        operation_id: trv_op,
        expected: c2.clone(),
        target: c1.clone(),
        travel: Travel::Undo,
    };
    jt.commit_travel(original_trv.clone()).await.unwrap();
    let changed_action = TravelCommit {
        travel: Travel::To {
            checkpoint_id: c1.checkpoint_id.clone(),
        },
        ..original_trv.clone()
    };
    assert!(
        jt.commit_travel(changed_action).await.is_err(),
        "{label}: retrying Undo as To with same operation_id must fail"
    );
    let mut changed_epoch_target = c1.clone();
    changed_epoch_target.epoch = changed_epoch_target.epoch.wrapping_add(1);
    let changed_epoch = TravelCommit {
        target: changed_epoch_target,
        ..original_trv.clone()
    };
    assert!(
        jt.commit_travel(changed_epoch).await.is_err(),
        "{label}: retrying travel with changed target.epoch must fail"
    );
    assert_eq!(
        jt.last_travel().await.unwrap(),
        Some(original_trv),
        "{label}: rejected travel retries must not overwrite last_travel"
    );
}

async fn run_p4_matrix(store: &AppStorage, label: &str, h_target: usize, q_target: usize) {
    let owner = OwnerScope::new("owner").unwrap();
    let dir = AppDirectory::new(store.clone());

    // 1. History depth H with a GROWING Context + warm/cold replay_bytes parity.
    dir.create(sample_session("owner", "p4-h", 1))
        .await
        .unwrap();
    let j = RuntimeJournalBackend::new(store.runtime_port(), "owner", "p4-h");
    let mut limits = Limits::default();
    limits.max_context_bytes = 4 * 1024 * 1024;
    let mut growing_ctx = Context::new("SYS".into(), vec![], limits.max_context_bytes).unwrap();
    let mut cursor = None;
    let h_start = Instant::now();
    let mut checkpoints = BTreeMap::new();
    for step in 1..=h_target {
        growing_ctx
            .admit_user(format!("h-{step}"), &json!({}))
            .unwrap();
        let env = CreatorEnvelope {
            session_id: "p4-h".into(),
            recover: Recover {
                prompt_config: None,
                state: SessionState::new(limits.clone()),
                context: growing_ctx.snapshot().unwrap(),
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
        cursor = Some(j.commit(cursor, env).await.unwrap());
        if matches!(step, 1 | 64 | 1024 | 10000) || step == h_target {
            let cid = Digest32::from_hex(&cursor.as_ref().unwrap().checkpoint_id).unwrap();
            let node = store
                .backend()
                .get_node(&owner, "p4-h", cid)
                .await
                .unwrap()
                .unwrap();
            checkpoints.insert(
                step,
                (cid, node.replay_bytes, h_start.elapsed().as_millis()),
            );
        }
    }
    let last_cid = Digest32::from_hex(&cursor.as_ref().unwrap().checkpoint_id).unwrap();
    let warm_bytes = store
        .backend()
        .get_node(&owner, "p4-h", last_cid)
        .await
        .unwrap()
        .unwrap()
        .replay_bytes;
    let cold_j = RuntimeJournalBackend::new(store.runtime_port(), "owner", "p4-h");
    cold_j.restore(RestoreTarget::Head).await.unwrap();
    growing_ctx.admit_user("h-cold-next", &json!({})).unwrap();
    let cold_env = CreatorEnvelope {
        session_id: "p4-h".into(),
        recover: Recover {
            prompt_config: None,
            state: SessionState::new(limits),
            context: growing_ctx.snapshot().unwrap(),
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
    let next_c = cold_j.commit(cursor, cold_env).await.unwrap();
    let cold_node = store
        .backend()
        .get_node(
            &owner,
            "p4-h",
            Digest32::from_hex(&next_c.checkpoint_id).unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
    eprintln!(
        "[P4-MATRIX] backend={label} H={h_target} elapsed_ms={} warm_replay_bytes={warm_bytes} next_cold_replay_bytes={} checkpoints={checkpoints:?}",
        h_start.elapsed().as_millis(),
        cold_node.replay_bytes
    );

    // 2. Incremental Inbox queue depth Q (strict O(1) per admit).
    dir.create(sample_session("owner", "p4-q", 1))
        .await
        .unwrap();
    let q_start = Instant::now();
    let shared_body = br#"{"source":{"external":{"identity":"s"}},"body":"p4-shared"}"#.to_vec();
    let shared_hash = Digest32::of_bytes(&shared_body);
    for i in 1..=q_target as u64 {
        let batch = InboxBatchCommit {
            owner: owner.clone(),
            session_id: "p4-q".into(),
            agent: "agt_0123456789abcdef".into(),
            expected_rev: Some(i - 1),
            next_rev: i,
            next_ordinal: i,
            complete: false,
            rows: vec![InboxBatchRow {
                message_op: format!("q-{i}"),
                ordinal: i,
                input_hash: shared_hash,
                status: InboxStatus::Queued,
                carrier_bytes: Some(shared_body.clone()),
                dialogue_bytes: Some(b"{}".to_vec()),
            }],
        };
        store.backend().apply_inbox_batch(batch).await.unwrap();
    }
    let q_ms = q_start.elapsed().as_millis();
    let head = InboxPort::get_head(&**store.backend(), &owner, "p4-q")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.rev, q_target as u64);
    assert_eq!(head.next_ordinal, q_target as u64 + 1);
    eprintln!("[P4-MATRIX] backend={label} Q={q_target} elapsed_ms={q_ms}");

    // 3. 100x identical replay (zero extra revision bumps or rows).
    dir.create(sample_session("owner", "p4-r100", 1))
        .await
        .unwrap();
    let r_batch = InboxBatchCommit {
        owner: owner.clone(),
        session_id: "p4-r100".into(),
        agent: "agt_0123456789abcdef".into(),
        expected_rev: None,
        next_rev: 1,
        next_ordinal: 1,
        complete: true,
        rows: vec![InboxBatchRow {
            message_op: "idem-1".into(),
            ordinal: 1,
            input_hash: shared_hash,
            status: InboxStatus::Queued,
            carrier_bytes: Some(shared_body.clone()),
            dialogue_bytes: Some(b"{}".to_vec()),
        }],
    };
    for _ in 0..100 {
        store
            .backend()
            .apply_inbox_batch(r_batch.clone())
            .await
            .unwrap();
    }
    let r_head = InboxPort::get_head(&**store.backend(), &owner, "p4-r100")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r_head.rev, 1, "{label}: 100x replay must keep rev == 1");
    let r_rows = store
        .backend()
        .list_inbox_messages(&owner, "p4-r100", "agt_0123456789abcdef", None)
        .await
        .unwrap();
    assert_eq!(r_rows.len(), 1);

    // 4. 100-contender first-admission barrier race.
    dir.create(sample_session("owner", "p4-race", 1))
        .await
        .unwrap();
    let barrier = Arc::new(Barrier::new(100));
    let mut handles = Vec::with_capacity(100);
    for _ in 0..100 {
        let s = store.clone();
        let b = barrier.clone();
        handles.push(tokio::spawn(async move {
            let d = AppDirectory::new(s);
            b.wait().await;
            d.create_operation(sample_op("owner", "p4-race", "race-op-1"))
                .await
        }));
    }
    let mut winners = 0usize;
    let mut conflicts = 0usize;
    let mut other_errs = 0usize;
    for h in handles {
        match h.await.unwrap() {
            Ok(_) => winners += 1,
            Err(e)
                if e.to_string().to_ascii_lowercase().contains("conflict")
                    || e.to_string().to_ascii_lowercase().contains("already")
                    || e.to_string().to_ascii_lowercase().contains("unique")
                    || e.to_string().to_ascii_lowercase().contains("constraint")
                    || e.to_string().to_ascii_lowercase().contains("db error") =>
            {
                conflicts += 1;
            }
            Err(_) => other_errs += 1,
        }
    }
    assert_eq!(
        winners, 1,
        "{label}: 100-contender first-admission must have exactly 1 winner"
    );
    assert_eq!(
        other_errs, 0,
        "{label}: losing contenders must fail only as conflict/duplicate"
    );
    assert_eq!(
        conflicts, 99,
        "{label}: all 99 losing contenders accounted for"
    );
    let ops = dir.list_operations("owner", "p4-race").await.unwrap();
    assert_eq!(ops.len(), 1);

    // 5. Concurrent clients: 32 independent sessions + 8 hot-session CAS contenders.
    let c32_start = Instant::now();
    let mut ind = Vec::with_capacity(32);
    for c in 0..32usize {
        let s = store.clone();
        ind.push(tokio::spawn(async move {
            let sid = format!("p4-c32-{c}");
            let d = AppDirectory::new(s.clone());
            d.create(sample_session("owner", &sid, 1)).await.unwrap();
            let jb = RuntimeJournalBackend::new(s.runtime_port(), "owner", &sid);
            jb.commit(None, sample_envelope(&sid, "hi", 65536))
                .await
                .unwrap();
        }));
    }
    for h in ind {
        h.await.unwrap();
    }
    let c32_ms = c32_start.elapsed().as_millis();

    dir.create(sample_session("owner", "p4-hot8", 1))
        .await
        .unwrap();
    let hot_start = Instant::now();
    let mut hot = Vec::with_capacity(8);
    for c in 0..8usize {
        let s = store.clone();
        let ow = owner.clone();
        let sb = shared_body.clone();
        hot.push(tokio::spawn(async move {
            let op = format!("hot-{c}");
            for _ in 0..64 {
                let cur = InboxPort::get_head(&**s.backend(), &ow, "p4-hot8")
                    .await
                    .unwrap();
                let (exp, ord) = match cur {
                    Some(h) => (h.rev, h.next_ordinal),
                    None => (0, 1),
                };
                let batch = InboxBatchCommit {
                    owner: ow.clone(),
                    session_id: "p4-hot8".into(),
                    agent: "agt_0123456789abcdef".into(),
                    expected_rev: Some(exp),
                    next_rev: exp + 1,
                    next_ordinal: ord,
                    complete: false,
                    rows: vec![InboxBatchRow {
                        message_op: op.clone(),
                        ordinal: ord,
                        input_hash: shared_hash,
                        status: InboxStatus::Queued,
                        carrier_bytes: Some(sb.clone()),
                        dialogue_bytes: Some(b"{}".to_vec()),
                    }],
                };
                match s.backend().apply_inbox_batch(batch).await {
                    Ok(()) => return,
                    Err(StoreError::Conflict(_)) => tokio::task::yield_now().await,
                    Err(other) => panic!("unexpected hot-session error: {other:?}"),
                }
            }
            panic!("hot-session contention exceeded bounded retry budget");
        }));
    }
    for h in hot {
        h.await.unwrap();
    }
    let hot_ms = hot_start.elapsed().as_millis();
    let hot_head = InboxPort::get_head(&**store.backend(), &owner, "p4-hot8")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        hot_head.rev, 8,
        "{label}: 8 hot-session CAS contenders must yield rev == 8"
    );
    let hot_rows = store
        .backend()
        .list_inbox_messages(&owner, "p4-hot8", "agt_0123456789abcdef", None)
        .await
        .unwrap();
    assert_eq!(hot_rows.len(), 8);
    eprintln!(
        "[P4-MATRIX] backend={label} replay100=ok race100_winners={winners} c32_ms={c32_ms} hot8_ms={hot_ms}"
    );
}

#[tokio::test]
async fn p3_p4_matrix_memory() {
    let store = AppStorage::open_memory("p4-mem", CAP);
    run_p3_invariants(&store, "memory").await;
    run_p4_matrix(&store, "memory", 1024, 1024).await;
    store.drain().await.unwrap();
}

#[tokio::test]
async fn p3_p4_matrix_file() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("store");
    let store = AppStorage::open_file(&root, "p4-file", CAP).unwrap();
    run_p3_invariants(&store, "file").await;
    run_p4_matrix(&store, "file", 1024, 1024).await;
    frames::corrupt_file(&store, &root).await;
    store.drain().await.unwrap();
    drop(store);

    // B3: WAL torn tail appended after clean close must not corrupt committed state.
    let wal_path = root.join("wal.log");
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&wal_path)
        .unwrap();
    use std::io::Write;
    f.write_all(b"MCF3WAL\0\x05\x00\x00\x00bad").unwrap();
    f.sync_all().unwrap();
    drop(f);
    let reopened = AppStorage::open_file(&root, "p4-file", CAP).unwrap();
    directory_payloads::verify_reopened(&reopened).await;
    let owner = OwnerScope::new("owner").unwrap();
    let head = InboxPort::get_head(&**reopened.backend(), &owner, "p4-q")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.rev, 1024);
    reopened.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn p3_p4_matrix_sqlite() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("p4.sqlite");
    let store = AppStorage::open_sqlite(&db, "p4-sqlite", CAP).unwrap();
    run_p3_invariants(&store, "sqlite").await;
    run_p4_matrix(&store, "sqlite", 1024, 1024).await;
    frames::corrupt_sqlite(&store, &db).await;
    store.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn p3_p4_matrix_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL")
        .expect("MICROCRAB_TEST_POSTGRES_URL must be set");
    let schema = format!("mc_p4_{}", uuid::Uuid::new_v4().simple());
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
        namespace: "p4-pg".into(),
        frame_cap: CAP,
        max_conns: 16,
        read_only: false,
    })
    .await
    .unwrap();
    run_p3_invariants(&store, "postgres").await;
    run_p4_matrix(&store, "postgres", 256, 256).await;
    frames::corrupt_postgres(&store, &admin, &schema).await;
    store.drain().await.unwrap();
    drop(store);
    let _ = admin
        .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await;
}


pub(in crate::storage::tests) mod round4_review {
    use super::*;
    use microcrab_session::{
        runtime::journal::Journal,
        state::communication::{AgentId, inbox::DurableInbox},
    };
    use microcrab_storage::history::CreatorJournal;
    use sha2::{Digest, Sha256};

    fn agent() -> AgentId {
        AgentId::try_from("agt_0123456789abcdef".to_owned()).unwrap()
    }
    fn inbox(n: usize, revision: u64, body: &str) -> DurableInbox {
        let source = json!({"external":{"identity":"speaker"}});
        let speaker = json!({"identity":"speaker"});
        let input =
            serde_json::to_vec(&(&source, body, &serde_json::Value::Null, &speaker)).unwrap();
        let digest = format!("{:x}", Sha256::digest(input));
        let mut next = DurableInbox {
            revision,
            next_ordinal: n as u64,
            ..Default::default()
        };
        for i in 1..=n {
            let op = format!("arrival-{i:05}");
            next.pending.push(
                serde_json::from_value(json!({
                    "operation_id":op,"ordinal":i,"body":body,"source":source,"speaker":speaker
                }))
                .unwrap(),
            );
            next.receipts.push(
                serde_json::from_value(json!({
                    "receipt":{"operation_id":op,"ordinal":i,"status":"queued"},"digest":digest
                }))
                .unwrap(),
            );
        }
        next
    }
    pub(in crate::storage::tests) async fn open(s: &AppStorage, sid: &str) -> CreatorJournal {
        CreatorJournal::open(s.runtime_port(), "owner", sid, false,
        )
        .await
        .unwrap()
        .0
    }
    pub(in crate::storage::tests) async fn create(s: &AppStorage, sid: &str) -> CreatorJournal {
        AppDirectory::new(s.clone())
            .create(sample_session("owner", sid, 1))
            .await
            .unwrap();
        open(s, sid).await
    }
    async fn frame(s: &AppStorage, sid: &str) -> (Digest32, Vec<u8>) {
        let scope = OwnerScope::new("owner").unwrap();
        let head = JournalPort::get_head(&**s.backend(), &scope, sid)
            .await
            .unwrap()
            .unwrap();
        let node = s
            .backend()
            .get_node(&scope, sid, head.selected.unwrap())
            .await
            .unwrap()
            .unwrap();
        let domain = ContentDomain::Session {
            owner: "owner".into(),
            session_id: sid.into(),
        };
        (
            node.payload,
            s.backend()
                .get_bytes(&domain, node.payload)
                .await
                .unwrap()
                .unwrap(),
        )
    }

    async fn boundaries(s: &AppStorage, label: &str) -> (bool, bool, bool, usize) {
        let id = agent();
        let j = create(s, "review-id").await;
        let other = open(s, "review-id").await;
        let first = inbox(1, 1, "ok");
        j.commit_communication(&id, first.clone()).await.unwrap();
        assert_eq!(
            other.load_communication(&id).await.unwrap(),
            Some(first.clone())
        );
        j.commit_communication(&id, inbox(2, 2, "ok"))
            .await
            .unwrap();
        let third = inbox(3, 3, "ok");
        j.commit_communication(&id, third.clone()).await.unwrap();
        let cached = other.commit_communication(&id, third.clone()).await.is_ok();
        let fresh = open(s, "review-id")
            .await
            .commit_communication(&id, third.clone())
            .await
            .is_ok();
        assert_eq!(j.load_communication(&id).await.unwrap(), Some(third));
        let old = open(s, "review-id").await;
        let _ = old.load_communication(&id).await.unwrap();
        j.commit_communication(&id, inbox(4, 4, "ok"))
            .await
            .unwrap();
        let cached_old = old
            .commit_communication(&id, inbox(3, 3, "ok"))
            .await
            .is_ok();
        let fresh_old = open(s, "review-id")
            .await
            .commit_communication(&id, inbox(3, 3, "ok"))
            .await
            .is_ok();
        assert_eq!(
            j.load_communication(&id).await.unwrap(),
            Some(inbox(4, 4, "ok"))
        );
        assert!(
            !cached_old && !fresh_old,
            "{label}: stale rev 3 must be rejected on both handles"
        );

        let body = "REVIEW-BODY-".repeat(340);
        let q = create(s, "review-copy").await;
        let mut copies = 0;
        let mut objects = std::collections::BTreeSet::new();
        for n in 1..=2 {
            let batch = inbox(n, n as u64, &body);
            q.commit_communication(&id, batch.clone()).await.unwrap();
            let mut rec = sample_envelope("review-copy", "", 4 * 1024 * 1024).recover;
            rec.state.session_kind = Some(microcrab_session::SessionKind::Interactive);
            rec.state.communication = Some(
                serde_json::from_value(json!({
                    "identity":{"agent_id":id,"depth":0,"interaction":"persistent","lineage":"review-line"},
                    "inbox":batch
                }))
                .unwrap(),
            );
            q.commit(rec).await.unwrap();
            let (digest, bytes) = frame(s, "review-copy").await;
            let snapshot: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(snapshot["frozen_inbox"]["admissions"], n);
            assert_eq!(snapshot["frozen_inbox"]["consumed"], 0);
            assert_eq!(snapshot["receipts"], json!([]));
            assert_eq!(snapshot["pending_upserts"], json!([]));
            objects.insert(digest.to_hex());
            copies += std::str::from_utf8(&bytes)
                .unwrap()
                .matches(body.as_str())
                .count();
        }
        let domain = ContentDomain::Session {
            owner: "owner".into(),
            session_id: "review-copy".into(),
        };
        let rows = s
            .backend()
            .list_inbox_messages(
                &OwnerScope::new("owner").unwrap(),
                "review-copy",
                id.as_str(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].carrier, rows[1].carrier);
        let d = rows[0].carrier.unwrap();
        assert_eq!(d, rows[0].input_hash);
        assert_eq!(d, rows[1].input_hash);
        objects.insert(d.to_hex());
        let payload = s.backend().get_bytes(&domain, d).await.unwrap().unwrap();
        copies += std::str::from_utf8(&payload)
            .unwrap()
            .matches(body.as_str())
            .count();
        // Verify consuming live inbox keeps history restore working from shared content digest.
        let mut consumed = inbox(2, 3, &body);
        consumed.pending.clear();
        for r in &mut consumed.receipts {
            r.receipt.status =
                microcrab_session::state::communication::inbox::DeliveryStatus::Consumed;
        }
        q.commit_communication(&id, consumed).await.unwrap();
        let restored = CreatorJournal::open(s.runtime_port(), "owner", "review-copy", true,
        )
        .await
        .unwrap()
        .1
        .unwrap();
        let comm = restored.state.communication.unwrap();
        assert_eq!(
            comm.inbox.pending.len(),
            2,
            "{label}: frozen history checkpoint must still restore pending carriers after live inbox consume"
        );
        assert_eq!(comm.inbox.pending[0].body, body);
        assert_eq!(comm.inbox.pending[1].body, body);
        super::frozen_replay::verify(s, &id, inbox(3, 1, "queued")).await;
        check_frozen_transitions(s, &id).await;
        eprintln!(
            "REVIEW {label} cached_v1_retry_v3={cached} fresh_retry_v3={fresh} cached_old={cached_old} fresh_old={fresh_old} unique_objects={} body_occurrences={copies}",
            objects.len()
        );
        (cached, fresh, cached_old == fresh_old, copies)
    }

    // A selected consumption can lead live ACK. Explicit non-FIFO or
    // independent snapshots must also survive switches in both directions.
    async fn check_frozen_transitions(s: &AppStorage, id: &AgentId) {
        use microcrab_session::state::communication::inbox::DeliveryStatus;
        let sid = "frozen-transitions";
        let journal = create(s, sid).await;
        let queued = inbox(3, 1, "original");
        journal.commit_communication(id, queued.clone()).await.unwrap();
        let mut staged = queued.clone();
        staged.pending.remove(0);
        staged.receipts[0].receipt.status = DeliveryStatus::Consumed;
        let mut non_fifo = queued.clone();
        non_fifo.pending.remove(1);
        non_fifo.receipts[1].receipt.status = DeliveryStatus::Consumed;
        let independent = inbox(3, 1, "independent");
        for (i, (expected, frozen)) in [
            (&queued, Some(0)), (&staged, Some(1)),
            (&non_fifo, None), (&queued, Some(0)),
            (&independent, None), (&staged, Some(1)),
        ].into_iter().enumerate() {
            let mut rec = sample_envelope(sid, "", 4 * 1024 * 1024).recover;
            rec.state.session_kind = Some(microcrab_session::SessionKind::Interactive);
            rec.state.communication = Some(serde_json::from_value(json!({
                "identity":{"agent_id":id,"depth":0,"interaction":"persistent","lineage":"frozen-test"},
                "inbox":expected
            })).unwrap());
            journal.commit(rec).await.unwrap();
            let (_, raw) = frame(s, sid).await;
            let encoded: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(encoded["frozen_inbox"]["consumed"].as_u64(), frozen, "step {i}");
            let (_, recovered) = CreatorJournal::open(s.runtime_port(), "owner", sid, true,
            ).await.unwrap();
            let restored = recovered.unwrap().state.communication.unwrap().inbox;
            assert_eq!(&restored, expected, "cold snapshot at step {i}");
            assert_eq!(journal.load_communication(id).await.unwrap().as_ref(), Some(&queued));
        }
    }

    #[tokio::test]
    async fn authority_file() {
        let dir = TempDir::new().unwrap();
        let s = AppStorage::open_file(dir.path().join("file"), "review", CAP).unwrap();
        let r = boundaries(&s, "file").await;
        s.drain().await.unwrap();
        assert_eq!(r, (true, true, true, 1));
    }
    #[cfg(feature = "storage-sqlite")]
    #[tokio::test]
    async fn authority_sqlite() {
        let dir = TempDir::new().unwrap();
        let s = AppStorage::open_sqlite(dir.path().join("store.sqlite"), "review", CAP).unwrap();
        let r = boundaries(&s, "sqlite").await;
        s.drain().await.unwrap();
        assert_eq!(r, (true, true, true, 1));
    }
    #[cfg(feature = "storage-postgres")]
    #[tokio::test]
    #[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
    async fn authority_postgres() {
        let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
        let schema = format!("mc_rr4_{}", uuid::Uuid::new_v4().simple());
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
        let s = AppStorage::open_postgres(PostgresOpenOptions {
            url,
            schema: schema.clone(),
            namespace: "review".into(),
            frame_cap: CAP,
            max_conns: 8,
            read_only: false,
        })
        .await
        .unwrap();
        let runner = s.clone();
        let r = tokio::spawn(async move { boundaries(&runner, "postgres").await }).await;
        s.drain().await.unwrap();
        drop(s);
        let _ = admin
            .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
            .await;
        assert_eq!(r.unwrap(), (true, true, true, 1));
    }

    #[cfg(feature = "storage-sqlite")]
    #[tokio::test]
    async fn authority_mutations() {
        use microcrab_session::state::communication::inbox::DeliveryStatus;
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("counts.sqlite");
        let s = AppStorage::open_sqlite(&db, "counts", CAP).unwrap();
        let id = agent();
        let observe = rusqlite::Connection::open(&db).unwrap();
        let tables: Vec<String> = observe
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(tables.len(), 30);
        observe
            .execute_batch("CREATE TABLE review_log(t TEXT, event TEXT)")
            .unwrap();
        for t in tables {
            assert!(t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
            for event in ["INSERT", "UPDATE", "DELETE"] {
                observe
                    .execute_batch(&format!(
                        "CREATE TRIGGER observe_{event}_{t} AFTER {event} ON [{t}] BEGIN INSERT INTO review_log VALUES ('{t}','{event}'); END;"
                    ))
                    .unwrap();
            }
        }
        let take = || {
            let rows: Vec<String> = observe
                .prepare("SELECT t||'/'||event FROM review_log ORDER BY 1")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            observe.execute("DELETE FROM review_log", []).unwrap();
            rows
        };
        for q in [1, 100, 10000] {
            let sid = format!("writes-{q}");
            let j = create(&s, &sid).await;
            j.commit_communication(&id, inbox(q, 1, "fixed"))
                .await
                .unwrap();
            let _ = take();
            let add = inbox(q + 1, 2, "fixed");
            j.commit_communication(&id, add.clone()).await.unwrap();
            let added = take();
            j.commit_communication(&id, add.clone()).await.unwrap();
            let replay = take();
            let mut remove = add;
            remove.revision = 3;
            remove.pending.remove(0);
            remove.receipts[0].receipt.status = DeliveryStatus::Consumed;
            j.commit_communication(&id, remove.clone()).await.unwrap();
            let removed = take();
            j.commit_communication(&id, remove.clone()).await.unwrap();
            let retry = take();
            open(&s, &sid)
                .await
                .commit_communication(&id, remove)
                .await
                .unwrap();
            let cold = take();
            eprintln!(
                "REVIEW mutations q={q} add={added:?} remove={removed:?} add_retry={replay:?} remove_retry={retry:?} cold_retry={cold:?}"
            );
            assert_eq!(added, ["inbox_heads/UPDATE", "inbox_messages/INSERT"]);
            assert_eq!(removed, ["inbox_heads/UPDATE", "inbox_messages/UPDATE"]);
            assert!(retry.is_empty() && replay.is_empty() && cold.is_empty());
        }
        s.drain().await.unwrap();
    }

    #[tokio::test]
    async fn expired_result_bubbles_as_typed_error() {
        let mapped = crate::storage::orchestrator::map_store_error(StoreError::ExpiredResult(
            "window closed".into(),
        ));
        assert!(matches!(mapped, microcrab_session::Error::ExpiredResult(_)));
        let wire = crate::manager::safe(mapped);
        assert_eq!(wire.code, "result_expired");
    }

    #[cfg(feature = "storage-sqlite")]
    #[tokio::test]
    async fn incremental_delta_api_is_o1_at_q10000() {
        use microcrab_session::state::communication::inbox::{
            DeliveryStatus, InboxChange, InboxDelta,
        };
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("delta-q10000.sqlite");
        let s = AppStorage::open_sqlite(&db, "dq", CAP).unwrap();
        let id = agent();
        let j = create(&s, "dq-10000").await;
        assert!(j.supports_communication_delta());
        let body = "x".repeat(256);
        let source = json!({"external":{"identity":"speaker"}});
        let speaker = json!({"identity":"speaker"});
        let digest = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&(&source, &body, &serde_json::Value::Null, &speaker)).unwrap()
            )
        );
        // Seed Q = 10,000 messages in one initial commit.
        j.commit_communication(&id, inbox(10_000, 1, &body))
            .await
            .unwrap();
        // Now append 3 single messages via the incremental Journal API (zero full-queue scan/hash).
        let mut append_us = Vec::new();
        let mut op_lookup_us = Vec::new();
        for step in 1..=3u64 {
            let ord = 10_000 + step;
            let op = format!("delta-{ord}");
            let delta = InboxDelta {
                expected_revision: step,
                next_revision: step + 1,
                next_ordinal: ord,
                changes: vec![InboxChange {
                    receipt: serde_json::from_value(json!({
                        "receipt":{"operation_id":op,"ordinal":ord,"status":"queued"},
                        "digest":digest
                    }))
                    .unwrap(),
                    carrier: Some(
                        serde_json::from_value(json!({
                            "operation_id":op,"ordinal":ord,"body":body,"source":source,"speaker":speaker
                        }))
                        .unwrap(),
                    ),
                }],
            };
            let t = Instant::now();
            j.commit_communication_delta(&id, delta).await.unwrap();
            append_us.push(t.elapsed().as_micros());

            let t = Instant::now();
            let found = j.load_communication_op(&id, &op).await.unwrap().unwrap();
            op_lookup_us.push(t.elapsed().as_micros());
            assert_eq!(found.receipt.ordinal, ord);
            assert_eq!(found.receipt.status, DeliveryStatus::Queued);
        }
        // Consume one message via delta and observe it via O(1) point lookup.
        let consume_delta = InboxDelta {
            expected_revision: 4,
            next_revision: 5,
            next_ordinal: 10_003,
            changes: vec![InboxChange {
                receipt: serde_json::from_value(json!({
                    "receipt":{"operation_id":"delta-10001","ordinal":10001,"status":"consumed"},
                    "digest":digest
                }))
                .unwrap(),
                carrier: None,
            }],
        };
        j.commit_communication_delta(&id, consume_delta)
            .await
            .unwrap();
        let consumed = j
            .load_communication_op(&id, "delta-10001")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(consumed.receipt.status, DeliveryStatus::Consumed);
        assert!(
            j.load_communication_op(&id, "does-not-exist")
                .await
                .unwrap()
                .is_none()
        );
        eprintln!("REVIEW DELTA Q=10000 append_us={append_us:?} op_lookup_us={op_lookup_us:?}");
        s.drain().await.unwrap();
    }

    mod delta_review {
        use super::*;
        use microcrab_session::state::communication::inbox::{
            DeliveryStatus, InboxChange, InboxDelta,
        };
        fn change(n: usize, consumed: bool, body: &str) -> InboxChange {
            let mut b = inbox(n, 1, body);
            let mut receipt = b.receipts.pop().unwrap();
            if consumed {
                receipt.receipt.status = DeliveryStatus::Consumed;
            }
            InboxChange {
                receipt,
                carrier: if consumed { None } else { b.pending.pop() },
            }
        }
        fn delta(expected: u64, ord: u64, changes: Vec<InboxChange>) -> InboxDelta {
            InboxDelta {
                expected_revision: expected,
                next_revision: expected + 1,
                next_ordinal: ord,
                changes,
            }
        }
        #[tokio::test]
        async fn memory_atomic() {
            let j = microcrab_session::runtime::journal::MemoryJournal::new();
            let id = agent();
            let seed = inbox(2, 1, "ok");
            j.commit_communication(&id, seed.clone()).await.unwrap();
            let bad = delta(1, 2, vec![change(1, true, "ok"), change(2, true, "wrong")]);
            assert!(j.commit_communication_delta(&id, bad).await.is_err());
            let after = j.load_communication(&id).await.unwrap().unwrap();
            eprintln!(
                "DELTA memory rejected batch rev={} pending={} first={:?}",
                after.revision,
                after.pending.len(),
                after.receipts[0].receipt.status
            );
            assert_eq!(after, seed);
            // Ghost consume on empty agent must not create receipt or inbox entry.
            let empty_id = AgentId::try_from("agt_fedcba9876543210".to_owned()).unwrap();
            assert!(
                j.commit_communication_delta(&empty_id, delta(0, 1, vec![change(1, true, "ok")]))
                    .await
                    .is_err()
            );
            assert!(j.load_communication(&empty_id).await.unwrap().is_none());
        }
        #[tokio::test]
        async fn creator_memory_binding() {
            let j = CreatorJournal::open_memory(
                std::sync::Arc::new(microcrab_storage::ir::MemoryStorageInstance::new("review", 1024)),
                "review".into(),
                false,
            )
                .await
                .unwrap()
                .0;
            let id = agent();
            let seed = inbox(1, 1, "ok");
            j.commit_communication(&id, seed.clone()).await.unwrap();
            let bad = delta(1, 1, vec![change(1, true, "wrong")]);
            let accepted = j.commit_communication_delta(&id, bad).await.is_ok();
            let after = j.load_communication(&id).await.unwrap().unwrap();
            eprintln!(
                "DELTA creator memory wrong digest accepted={accepted} rev={} pending={}",
                after.revision,
                after.pending.len()
            );
            assert!(!accepted && after == seed);
            // Repeated admission at current revision preserves rev=1 with no mutation.
            let repeated = delta(1, 1, vec![change(1, false, "ok")]);
            j.commit_communication_delta(&id, repeated).await.unwrap();
            assert_eq!(j.load_communication(&id).await.unwrap().unwrap(), seed);
        }
        async fn run(s: &AppStorage, label: &str) -> (bool, bool, bool, u64, bool, bool) {
            let id = agent();
            let j = create(s, "retry-six").await;
            let add = delta(0, 1, vec![change(1, false, "ok")]);
            j.commit_communication_delta(&id, add.clone())
                .await
                .unwrap();
            let retry = j.commit_communication_delta(&id, add.clone()).await.is_ok();
            let fresh = open(s, "retry-six")
                .await
                .commit_communication_delta(&id, add)
                .await
                .is_ok();
            let observed = j
                .load_communication_op(&id, "arrival-00001")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(observed, change(1, false, "ok").receipt);
            let rebased = j
                .commit_communication_delta(&id, delta(1, 1, vec![change(1, false, "ok")]))
                .await
                .is_ok();
            let rev = j.load_communication(&id).await.unwrap().unwrap().revision;
            let q = create(s, "ghost-six").await;
            let ghost = q
                .commit_communication_delta(&id, delta(0, 1, vec![change(1, true, "ok")]))
                .await
                .is_ok();
            let evidence = q
                .load_communication_op(&id, "arrival-00001")
                .await
                .unwrap()
                .is_some();
            let k = create(s, "batch-six").await;
            let seed = inbox(2, 1, "ok");
            k.commit_communication(&id, seed.clone()).await.unwrap();
            let bad = delta(1, 2, vec![change(1, true, "ok"), change(2, true, "wrong")]);
            assert!(k.commit_communication_delta(&id, bad).await.is_err());
            assert_eq!(k.load_communication(&id).await.unwrap(), Some(seed));
            eprintln!(
                "DELTA {label} exact_retry={retry} fresh_retry={fresh} rebase={rebased} rev={rev} missing_consume={ghost} receipt_present={evidence} rollback=ok"
            );
            (retry, fresh, rebased, rev, ghost, evidence)
        }
        fn gate(v: (bool, bool, bool, u64, bool, bool)) {
            assert_eq!((v.3, v.4, v.5), (1, false, false));
        }
        #[tokio::test]
        async fn file() {
            let dir = TempDir::new().unwrap();
            let s = AppStorage::open_file(dir.path().join("file"), "review", CAP).unwrap();
            let r = run(&s, "file").await;
            s.drain().await.unwrap();
            gate(r);
        }
        #[cfg(feature = "storage-sqlite")]
        #[tokio::test]
        async fn sqlite() {
            let dir = TempDir::new().unwrap();
            let s = AppStorage::open_sqlite(dir.path().join("db.sqlite"), "review", CAP).unwrap();
            let r = run(&s, "sqlite").await;
            s.drain().await.unwrap();
            gate(r);
        }
        #[cfg(feature = "storage-sqlite")]
        #[tokio::test]
        async fn receipt_check() {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("fault.sqlite");
            let s = AppStorage::open_sqlite(&path, "review", CAP).unwrap();
            let j = create(&s, "fault-six").await;
            let id = agent();
            j.commit_communication(&id, inbox(2, 1, "ok"))
                .await
                .unwrap();
            let inspect = rusqlite::Connection::open(&path).unwrap();
            assert_eq!(
                inspect
                    .execute(
                        "UPDATE inbox_messages SET dialogue=(SELECT dialogue FROM inbox_messages WHERE ordinal=2) WHERE ordinal=1",
                        [],
                    )
                    .unwrap(),
                1
            );
            let v = j.load_communication_op(&id, "arrival-00001").await;
            eprintln!(
                "DELTA corrupted lookup requested=arrival-00001 got={:?}",
                v.as_ref()
                    .ok()
                    .and_then(|v| v.as_ref())
                    .map(|v| &v.receipt.operation_id)
            );
            s.drain().await.unwrap();
            assert!(v.is_err());
        }
        #[cfg(feature = "storage-postgres")]
        #[tokio::test]
        #[ignore = "requires isolated PostgreSQL"]
        async fn postgres() {
            let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
            let schema = format!("mc_rr6_{}", uuid::Uuid::new_v4().simple());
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
                namespace: "review".into(),
                frame_cap: CAP,
                max_conns: 8,
                read_only: false,
            })
            .await
            .unwrap();
            let runner = s.clone();
            let r = tokio::spawn(async move { run(&runner, "postgres").await }).await;
            s.drain().await.unwrap();
            drop(s);
            admin
                .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
                .await
                .unwrap();
            gate(r.unwrap());
        }
        #[cfg(feature = "storage-sqlite")]
        #[tokio::test]
        async fn expiration_path() {
            let dir = TempDir::new().unwrap();
            let s =
                AppStorage::open_sqlite(dir.path().join("expiry.sqlite"), "review", CAP).unwrap();
            let _j = create(&s, "expiry-six").await;
            let directory = AppDirectory::new(s.clone());
            let mut op = sample_op("owner", "expiry-six", "expiry-op");
            op.status = "completed".into();
            op.result = Some(json!({"result":"test"}));
            directory.create_operation(op).await.unwrap();
            assert!(
                directory
                    .get_operation("owner", "expiry-op")
                    .await
                    .unwrap()
                    .unwrap()
                    .result
                    .is_some()
            );
            let scope = OwnerScope::new("owner").unwrap();
            let expired = s
                .backend()
                .expire_operation_result(&scope, "expiry-op")
                .await
                .unwrap();
            assert!(expired.value.result_expired && expired.value.result.is_none());
            let loaded = directory.get_operation("owner", "expiry-op").await;
            let typed = matches!(&loaded, Err(microcrab_session::Error::ExpiredResult(_)));
            // Listing preserves terminal status with absent result bytes.
            let listed = directory
                .list_operations("owner", "expiry-six")
                .await
                .unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].status, "completed");
            assert!(listed[0].result.is_none());
            eprintln!(
                "DELTA expiry backend_expired=true typed_error={typed} list_status={}",
                listed[0].status
            );
            s.drain().await.unwrap();
            assert!(typed);
        }
        #[cfg(feature = "storage-sqlite")]
        #[tokio::test]
        async fn delta_counts() {
            let dir = TempDir::new().unwrap();
            let db = dir.path().join("counts.sqlite");
            let s = AppStorage::open_sqlite(&db, "review", CAP).unwrap();
            let id = agent();
            let conn = rusqlite::Connection::open(&db).unwrap();
            let tables: Vec<String> = conn
                .prepare(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                )
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(tables.len(), 30);
            conn.execute_batch("CREATE TABLE review_log(t TEXT, event TEXT)")
                .unwrap();
            for t in tables {
                assert!(t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
                for e in ["INSERT", "UPDATE", "DELETE"] {
                    conn.execute_batch(&format!("CREATE TRIGGER observe_{e}_{t} AFTER {e} ON [{t}] BEGIN INSERT INTO review_log VALUES ('{t}','{e}'); END;")).unwrap();
                }
            }
            let take = || {
                let rows: Vec<String> = conn
                    .prepare("SELECT t||'/'||event FROM review_log ORDER BY 1")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                conn.execute("DELETE FROM review_log", []).unwrap();
                rows
            };
            let mut ok = true;
            for q in [1, 100, 10000] {
                let sid = format!("counts-{q}");
                let j = create(&s, &sid).await;
                j.commit_communication(&id, inbox(q, 1, "fixed"))
                    .await
                    .unwrap();
                let _ = take();
                let ord = q as u64 + 1;
                let add = delta(1, ord, vec![change(q + 1, false, "fixed")]);
                j.commit_communication_delta(&id, add.clone())
                    .await
                    .unwrap();
                let a = take();
                let same = j.commit_communication_delta(&id, add.clone()).await.is_ok();
                let r = take();
                j.commit_communication_delta(&id, delta(2, ord, vec![change(1, true, "fixed")]))
                    .await
                    .unwrap();
                let c = take();
                let _ = j
                    .commit_communication_delta(&id, delta(3, ord, add.changes))
                    .await;
                let repeat = take();
                eprintln!(
                    "DELTA counts Q={q} add={a:?} replay_ok={same} replay={r:?} consume={c:?} repeated_admission={repeat:?}"
                );
                assert_eq!(a, ["inbox_heads/UPDATE", "inbox_messages/INSERT"]);
                assert_eq!(c, ["inbox_heads/UPDATE", "inbox_messages/UPDATE"]);
                assert!(r.is_empty());
                ok &= repeat.is_empty();
            }
            s.drain().await.unwrap();
            assert!(ok);
        }
    }
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn expiry_survives_restart_and_100_race_sqlite() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("exp-race.sqlite");
    let s = AppStorage::open_sqlite(&db, "er", CAP).unwrap();
    let _j = create(&s, "exp-s").await;
    let d = AppDirectory::new(s.clone());
    let mut op = sample_op("owner", "exp-s", "exp-op-1");
    op.status = "completed".into();
    op.result = Some(json!({"ok":true}));
    d.create_operation(op).await.unwrap();
    let scope = OwnerScope::new("owner").unwrap();
    let expired = s
        .backend()
        .expire_operation_result(&scope, "exp-op-1")
        .await
        .unwrap();
    assert!(expired.value.result_expired);
    // 100 concurrent delta contenders against one session inbox.
    let _r = create(&s, "race-s").await;
    let barrier = Arc::new(Barrier::new(100));
    let mut tasks = Vec::new();
    let delta = single_add_delta("race-op-1", 1, "race-body");
    let id = agent();
    for _ in 0..100 {
        let bar = barrier.clone();
        let store = s.clone();
        let delta = delta.clone();
        let id = id.clone();
        tasks.push(tokio::spawn(async move {
            let (j, _) = CreatorJournal::open(store.runtime_port(), "owner", "race-s", false)
                .await
                .unwrap();
            bar.wait().await;
            match j.commit_communication_delta(&id, delta).await {
                Ok(()) => Ok(true),
                Err(microcrab_session::Error::StateObservationConflict) => Ok(false),
                Err(other) => Err(other),
            }
        }));
    }
    let mut winners = 0usize;
    let mut conflicts = 0usize;
    for t in tasks {
        if t.await
            .unwrap()
            .expect("loser must report StateObservationConflict")
        {
            winners += 1;
        } else {
            conflicts += 1;
        }
    }
    assert_eq!((winners, conflicts), (1, 99));
    s.drain().await.unwrap();
    drop(s);

    // Reopen and verify expiry persists and race winner receipt is intact.
    let reopened = AppStorage::open_sqlite(&db, "er", CAP).unwrap();
    let d2 = AppDirectory::new(reopened.clone());
    let got = d2.get_operation("owner", "exp-op-1").await;
    assert!(matches!(
        got,
        Err(microcrab_session::Error::ExpiredResult(_))
    ));
    let listed = d2.list_operations("owner", "exp-s").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].status, "completed");
    assert!(listed[0].result.is_none());
    let j2 = open(&reopened, "race-s").await;
    let rec = j2
        .load_communication_op(&id, "race-op-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rec.receipt.ordinal, 1);
    assert_eq!(
        j2.load_communication(&id).await.unwrap().unwrap().revision,
        1
    );
    reopened.drain().await.unwrap();
    eprintln!(
        "R8 expiry+restart and 100-contender InboxDelta race passed (1 winner / 99 conflicts)"
    );
}

async fn check_library_reuse(s: &AppStorage, mut entry: LibraryObjectEntry) {
    use crate::storage::orchestrator::receipts::OwnerMutation;

    let b = s.backend();
    let owner = OwnerScope::new(&entry.owner).unwrap();
    let used = b.owner_library_bytes(&owner).await.unwrap();
    let limit = used + entry.logical_bytes;
    entry.object_id = "reuse-object".into();
    entry.digest = Some(Digest32::of_bytes(b"payload"));
    let create = |entry| OwnerMutation::LibraryCreate {
        entry,
        bytes: None,
        max_user_entries: 10,
        max_user_bytes: limit,
        session_mount: None,
        project_mount: None,
    };
    let mut short = entry.clone();
    short.logical_bytes -= 1;
    let bad = create(short.clone());
    let binding = bad.canonical_binding("reuse-op", &entry.owner).unwrap();
    assert!(matches!(
        b.execute_owner_mutation_with_op(binding, bad, 104).await,
        Err(StoreError::InvalidInput(_))
    ));
    assert!(b.get_operation(&owner, "reuse-op").await.unwrap().is_none());
    assert!(matches!(
        b.put_library_object(short.clone(), None, limit).await,
        Err(StoreError::InvalidInput(_))
    ));
    let mut foreign = entry.clone();
    foreign.owner = "reuse-other".into();
    assert!(matches!(
        b.create_library_object_with_mounts(foreign, None, 10, limit, None, None)
            .await,
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(b.owner_library_bytes(&owner).await.unwrap(), used);
    assert!(
        b.get_library_object(&owner, &entry.object_id)
            .await
            .unwrap()
            .is_none()
    );

    // Reuse the body without a second content write, charge each object exactly once.
    let good = create(entry.clone());
    let binding = good.canonical_binding("reuse-op", &entry.owner).unwrap();
    let created = b
        .execute_owner_mutation_with_op(binding.clone(), good.clone(), 105)
        .await
        .unwrap();
    assert!(!created.replayed);
    assert_eq!(created.writes.content_manifests_added, 0);
    assert_eq!(created.writes.content_bytes_added, 0);
    let retry = b
        .execute_owner_mutation_with_op(binding, good, 106)
        .await
        .unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.value, created.value);
    assert_eq!(retry.writes, WriteCounts::zero());
    short.revision = "2_wrong".into();
    assert!(matches!(
        b.cas_library_object(short, None, limit, &entry.revision)
            .await,
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(
        b.get_library_object(&owner, &entry.object_id)
            .await
            .unwrap(),
        Some(entry.clone())
    );
    assert_eq!(b.owner_library_bytes(&owner).await.unwrap(), limit);
    let mut replacement = entry.clone();
    replacement.revision = "2_valid".into();
    b.cas_library_object(replacement, None, limit, &entry.revision)
        .await
        .unwrap();
    assert_eq!(b.owner_library_bytes(&owner).await.unwrap(), limit);
}

async fn check_r11_owner_and_dashboard(s: &AppStorage, label: &str) {
    use crate::manager::dashboard::{
        Counters, Event as DashEvent, Outcome as DashOutcome, Source as DashSource,
    };
    use crate::storage::orchestrator::configuration::AppConfiguration;
    use crate::storage::orchestrator::dashboard::AppDashboardStore;
    use crate::storage::orchestrator::library::AppPersonalLibrary;
    use crate::storage::orchestrator::teamwork::AppTeamworkStore;
    use crate::storage::orchestrator::receipts::OwnerMutation;
    use crate::storage::domain::library::LibraryLimits;

    let _ = create(s, "r11-dash").await;

    // 1. Configuration op_id atomic receipt + replay + mismatch + binding-checked observe.
    let cfg = AppConfiguration::new(s.clone());
    let cfg_mut = OwnerMutation::ConfigurationCas {
        kind: "prefs".into(),
        target: "main".into(),
        expected_rev: 0,
        deleted: false,
        value_bytes: Some(serde_json::to_vec(&json!({"theme":"dark"})).unwrap()),
    };
    let cfg_binding = cfg_mut.canonical_binding("r11-cfg-op1", "owner").unwrap();
    let cfg_wrong_binding = OwnerMutation::ConfigurationCas {
        kind: "prefs".into(),
        target: "main".into(),
        expected_rev: 0,
        deleted: false,
        value_bytes: Some(serde_json::to_vec(&json!({"theme":"light"})).unwrap()),
    }
    .canonical_binding("r11-cfg-op1", "owner")
    .unwrap();
    let (r1, rep1) = cfg
        .compare_exchange_with_op(
            "r11-cfg-op1",
            "owner",
            "prefs",
            "main",
            0,
            Some(json!({"theme":"dark"})),
            100,
        )
        .await
        .unwrap();
    assert!(!rep1 && r1.committed_rev == 1);
    let (r2, rep2) = cfg
        .compare_exchange_with_op(
            "r11-cfg-op1",
            "owner",
            "prefs",
            "main",
            0,
            Some(json!({"theme":"dark"})),
            101,
        )
        .await
        .unwrap();
    assert!(
        rep2 && r2 == r1,
        "{label}: exact config replay must return original receipt"
    );
    assert!(
        cfg.compare_exchange_with_op(
            "r11-cfg-op1",
            "owner",
            "prefs",
            "main",
            0,
            Some(json!({"theme":"light"})),
            102
        )
        .await
        .is_err()
    );
    assert_eq!(
        cfg.observe_operation("owner", "r11-cfg-op1", &cfg_binding)
            .await
            .unwrap(),
        Some(r1)
    );
    assert!(
        cfg.observe_operation("owner", "r11-cfg-op1", &cfg_wrong_binding)
            .await
            .is_err(),
        "{label}: observe with mismatched binding must fail"
    );
    // Fresh op_id with stale revision must fail AND leave zero operation row.
    assert!(
        cfg.compare_exchange_with_op(
            "r11-cfg-stale",
            "owner",
            "prefs",
            "main",
            0,
            Some(json!({"theme":"light"})),
            103
        )
        .await
        .is_err()
    );
    let stale_binding = OwnerMutation::ConfigurationCas {
        kind: "prefs".into(),
        target: "main".into(),
        expected_rev: 0,
        deleted: false,
        value_bytes: Some(serde_json::to_vec(&json!({"theme":"light"})).unwrap()),
    }
    .canonical_binding("r11-cfg-stale", "owner")
    .unwrap();
    assert!(
        cfg.observe_operation("owner", "r11-cfg-stale", &stale_binding)
            .await
            .unwrap()
            .is_none()
    );

    // 2. Teamwork op_id atomic receipt + replay + session/project/owner binding checks.
    let tw = AppTeamworkStore::new(s.clone());
    let tw_id = "tw_0123456789abcdef";
    let rec = crate::storage::domain::TeamworkRecord {
        version: crate::storage::domain::teamwork::TEAMWORK_RECORD_VERSION,
        id: tw_id.into(),
        owner: "owner".into(),
        name: "alpha".into(),
        description: "d".into(),
        host_project_id: "proj-1".into(),
        teamwork_session_id: "r11-dash".into(),
        members: Vec::new(),
        revision: 1,
        created_at_ms: 100,
        updated_at_ms: 100,
    };
    let tw_entry = TeamworkEntry {
        owner: rec.owner.clone(),
        team_id: rec.id.clone(),
        team_session_id: rec.teamwork_session_id.clone(),
        project_id: rec.host_project_id.clone(),
        rev: 1,
        name: rec.name.clone(),
        description: rec.description.clone(),
        members_bytes: serde_json::to_vec(&rec.members).unwrap(),
        created_ms: rec.created_at_ms,
        updated_ms: rec.updated_at_ms,
    };
    let tw_binding = OwnerMutation::TeamworkPut {
        speakers: None,
        entry: tw_entry.clone(),
        expected_rev: 0,
        request_hash: None,
    }
    .canonical_binding("r11-tw-op1", "owner")
    .unwrap();
    let (tr1, trep1) = tw
        .put_with_op("r11-tw-op1", "owner", 0, rec.clone(), 100)
        .await
        .unwrap();
    assert!(!trep1 && tr1.generated_id() == Some(tw_id));
    let (tr2, trep2) = tw
        .put_with_op("r11-tw-op1", "owner", 0, rec.clone(), 101)
        .await
        .unwrap();
    assert!(trep2 && tr2 == tr1);
    assert_eq!(
        tw.observe_operation("owner", "r11-tw-op1", &tw_binding)
            .await
            .unwrap(),
        Some(tr1.clone())
    );
    // Changing team_session_id or host_project_id under same op_id MUST fail.
    let mut rec_bad_sid = rec.clone();
    rec_bad_sid.teamwork_session_id = "other-sid".into();
    assert!(
        tw.put_with_op("r11-tw-op1", "owner", 0, rec_bad_sid, 102)
            .await
            .is_err(),
        "{label}: changed team_session_id must conflict"
    );
    let mut rec_bad_proj = rec;
    rec_bad_proj.host_project_id = "proj-2".into();
    assert!(
        tw.put_with_op("r11-tw-op1", "owner", 0, rec_bad_proj, 103)
            .await
            .is_err(),
        "{label}: changed project_id must conflict"
    );
    // entry.owner != binding.owner MUST be rejected even with a forged binding.
    let mut bad_owner_entry = tw_entry;
    bad_owner_entry.owner = "other".into();
    assert!(
        s.backend()
            .execute_owner_mutation_with_op(
                tw_binding,
                OwnerMutation::TeamworkPut {
                    speakers: None,
                    entry: bad_owner_entry,
                    expected_rev: 0,
                    request_hash: None
                },
                104,
            )
            .await
            .is_err(),
        "{label}: entry.owner mismatch must be rejected"
    );

    // 3. Library create_with_op / update_with_op / forged-binding rejection / concurrent race convergence.
    let lib = AppPersonalLibrary::new(s.clone());
    let limits = LibraryLimits {
        max_object_bytes: 1024,
        max_user_bytes: 4096,
        max_user_entries: 10,
    };
    let lib_entry = LibraryObjectEntry {
        owner: "owner".into(),
        object_id: "r11-obj".into(),
        revision: "1_init".into(),
        digest: None,
        title: "asset".into(),
        media_type: "text/plain".into(),
        logical_bytes: 7,
        metadata_bytes: b"{}".to_vec(),
        created_ms: 100,
        updated_ms: 100,
    };
    let lib_mut = OwnerMutation::LibraryCreate {
        entry: lib_entry.clone(),
        bytes: Some(b"payload".to_vec()),
        max_user_entries: limits.max_user_entries,
        max_user_bytes: limits.max_user_bytes,
        session_mount: Some("r11-dash".into()),
        project_mount: None,
    };
    let lib_binding = lib_mut.canonical_binding("r11-lib-op1", "owner").unwrap();
    // Forged/unrelated input_hash MUST be rejected.
    let mut forged = lib_binding.clone();
    forged.input_hash = Digest32::of_bytes(b"forged-input");
    assert!(
        s.backend()
            .execute_owner_mutation_with_op(forged, lib_mut, 99)
            .await
            .is_err(),
        "{label}: forged binding must be rejected"
    );
    let (l1, lrep1) = lib
        .create_with_op(
            "r11-lib-op1",
            "owner",
            limits,
            lib_entry.clone(),
            Some(b"payload".to_vec()),
            Some("r11-dash"),
            None,
            100,
        )
        .await
        .unwrap();
    assert!(!lrep1 && l1.generated_id() == Some("r11-obj"));
    let (l2, lrep2) = lib
        .create_with_op(
            "r11-lib-op1",
            "owner",
            limits,
            lib_entry.clone(),
            Some(b"payload".to_vec()),
            Some("r11-dash"),
            None,
            101,
        )
        .await
        .unwrap();
    assert!(lrep2 && l2 == l1);
    assert_eq!(
        lib.observe_operation("owner", "r11-lib-op1", &lib_binding)
            .await
            .unwrap(),
        Some(l1)
    );
    // Changed session_mount under same op_id MUST be rejected.
    assert!(
        lib.create_with_op(
            "r11-lib-op1",
            "owner",
            limits,
            lib_entry.clone(),
            Some(b"payload".to_vec()),
            None,
            None,
            102
        )
        .await
        .is_err(),
        "{label}: changed session_mount must conflict"
    );
    // Concurrent first-submission race at the EXACT LAST quota slot (entry limit = 2, 1 already exists):
    // all 100 exact contenders must converge to 1 winner + 99 replays with ZERO ExhaustedBudget errors.
    let race_limits = LibraryLimits {
        max_object_bytes: 1024,
        max_user_bytes: 4096,
        max_user_entries: 2,
    };
    let mut handles = Vec::new();
    for i in 0..100usize {
        let lib_c = lib.clone();
        let entry_c = LibraryObjectEntry {
            object_id: "r12-race-obj".into(),
            ..lib_entry.clone()
        };
        handles.push(tokio::spawn(async move {
            lib_c
                .create_with_op(
                    "r12-race-op",
                    "owner",
                    race_limits,
                    entry_c,
                    Some(b"race".to_vec()),
                    None,
                    None,
                    200 + i as u64,
                )
                .await
        }));
    }
    let mut winners = 0usize;
    let mut replays = 0usize;
    let mut first_rcpt = None;
    for h in handles {
        let (rcpt, rep) = h
            .await
            .unwrap()
            .expect("exact concurrent contender must converge");
        if rep {
            replays += 1;
        } else {
            winners += 1;
        }
        if let Some(prev) = &first_rcpt {
            assert_eq!(
                &rcpt, prev,
                "{label}: all contenders must observe identical receipt"
            );
        } else {
            first_rcpt = Some(rcpt);
        }
    }
    assert_eq!(
        winners, 1,
        "{label}: exactly one concurrent winner expected"
    );
    assert_eq!(
        replays, 99,
        "{label}: remaining contenders must replay winner receipt"
    );
    for i in 0..100u64 {
        let (receipt, replayed) = lib
            .create_with_op(
                "r12-race-op",
                "owner",
                race_limits,
                LibraryObjectEntry {
                    object_id: "r12-race-obj".into(),
                    ..lib_entry.clone()
                },
                Some(b"race".to_vec()),
                None,
                None,
                400 + i,
            )
            .await
            .unwrap();
        assert!(replayed);
        assert_eq!(Some(&receipt), first_rcpt.as_ref());
    }

    check_library_reuse(s, lib_entry).await;

    // 4. Atomic Dashboard projection from real persisted Usage stream + Event decode.
    let ev1 = DashEvent {
        event_id: uuid::Uuid::new_v4(),
        ts_ms: 1000,
        request_id: Some("req-1".into()),
        source: DashSource::Session,
        source_id: "r11-dash".into(),
        source_label: Some("demo".into()),
        provider_id: Some("openai".into()),
        model: Some("gpt-x".into()),
        protocol: None,
        outcome: DashOutcome::Accepted,
        status_code: Some(200),
        latency_ms: Some(42),
        ttft_ms: Some(10),
        usage: Some(Counters {
            input_tokens: Some(12),
            output_tokens: Some(8),
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            uncached_input_tokens: None,
            non_reasoning_output_tokens: None,
            total_tokens: Some(20),
            samples: 1,
        }),
    };
    let ev1_bytes = serde_json::to_vec(&ev1).unwrap();
    let ev2 = DashEvent {
        event_id: uuid::Uuid::new_v4(),
        ts_ms: 200,
        request_id: Some("req-2".into()),
        ..ev1.clone()
    };
    let ev2_bytes = serde_json::to_vec(&ev2).unwrap();

    {
        let mut usage = crate::storage::usage_bridge::usage_handle(&s, "owner", "r11-dash", "usage.jsonl");
        assert_eq!(
            usage
                .append_with_metrics("req-1", b"{}", Some(ev1_bytes.clone()))
                .await
                .unwrap(),
            (1, false)
        );
        // Same origin with different metrics_bytes MUST conflict (metrics_bytes included in input_hash).
        assert!(
            usage
                .append_with_metrics("req-1", b"{}", Some(ev2_bytes.clone()))
                .await
                .is_err()
        );
        assert_eq!(
            usage
                .append_with_metrics("req-2", b"{}", Some(ev2_bytes))
                .await
                .unwrap(),
            (2, false)
        );
        // Replay returns the matched event's sequence, even behind the head.
        assert_eq!(
            usage
                .append_with_metrics("req-1", b"{}", Some(ev1_bytes.clone()))
                .await
                .unwrap(),
            (1, true)
        );
        // Populate a REAL aggregate_usage.jsonl stream to prove rejection is not just missing-stream.
        let mut agg = crate::storage::usage_bridge::usage_handle(&s, "owner", "r11-dash", "aggregate_usage.jsonl");
        assert_eq!(
            agg.append_with_metrics("req-1", b"{}", Some(ev1_bytes))
                .await
                .unwrap(),
            (1, false)
        );
    }

    let usage_key = StreamKey {
        owner: "owner".into(),
        session_id: "r11-dash".into(),
        kind: StreamKind::Usage,
        ledger: "usage.jsonl".into(),
    };
    let agg_key = StreamKey {
        owner: "owner".into(),
        session_id: "r11-dash".into(),
        kind: StreamKind::Usage,
        ledger: "aggregate_usage.jsonl".into(),
    };
    // Read back persisted stream_events and project from persisted bytes.
    let persisted = s.backend().read_events(&usage_key, 0, 10).await.unwrap();
    assert_eq!(persisted.len(), 2);
    let row1 = AppDashboardStore::build_row(
        "owner",
        "session",
        &persisted[0].origin,
        1000,
        Some("r11-dash".into()),
        "r11-dash".into(),
        persisted[0].metrics_bytes.clone().unwrap(),
        86_400_000,
    );
    let row2 = AppDashboardStore::build_row(
        "owner",
        "session",
        &persisted[1].origin,
        200,
        Some("r11-dash".into()),
        "r11-dash".into(),
        persisted[1].metrics_bytes.clone().unwrap(),
        300, // expires at 500ms
    );
    let dash = AppDashboardStore::new(s.clone());
    // Aggregate usage.jsonl stream MUST be rejected.
    assert!(
        dash.project_usage_batch(&agg_key, None, 1, vec![row1.clone()], 0, 100)
            .await
            .is_err(),
        "{label}: aggregate_usage.jsonl must be rejected"
    );
    // Cross-owner row MUST be rejected.
    let mut bad_owner_row = row1.clone();
    bad_owner_row.owner = "other".into();
    assert!(
        dash.project_usage_batch(&usage_key, None, 1, vec![bad_owner_row], 0, 100)
            .await
            .is_err(),
        "{label}: cross-owner row must be rejected"
    );
    // Empty batch skipping eligible persisted event MUST be rejected.
    assert!(
        dash.project_usage_batch(&usage_key, None, 1, vec![], 0, 100)
            .await
            .is_err(),
        "{label}: empty batch skipping eligible event must be rejected"
    );
    // Phantom origin MUST be rejected.
    let mut phantom = row1.clone();
    phantom.origin = "req-phantom".into();
    assert!(
        dash.project_usage_batch(&usage_key, None, 1, vec![row1.clone(), phantom], 0, 100)
            .await
            .is_err(),
        "{label}: phantom origin must be rejected"
    );
    // Same-batch conflicting duplicate MUST be rejected.
    let mut conflict_dup = row1.clone();
    conflict_dup.input_hash = Digest32::of_bytes(b"different");
    assert!(
        dash.project_usage_batch(
            &usage_key,
            None,
            1,
            vec![row1.clone(), conflict_dup],
            0,
            100
        )
        .await
        .is_err(),
        "{label}: conflicting same-batch dup must be rejected"
    );
    // Same origin reused under two different sources MUST be rejected.
    let mut dup_source = row1.clone();
    dup_source.source = "relay".into();
    assert!(
        dash.project_usage_batch(&usage_key, None, 1, vec![row1.clone(), dup_source], 0, 100)
            .await
            .is_err(),
        "{label}: same origin under multiple sources must be rejected"
    );
    // Lagging usage stream discovery MUST find usage_key (and NOT agg_key) before projection.
    let lagging = s.backend().list_lagging_usage_streams(32).await.unwrap();
    assert!(
        lagging.iter().any(|k| k == &usage_key),
        "{label}: lagging scan must discover usage_key"
    );
    assert!(
        !lagging.iter().any(|k| k == &agg_key),
        "{label}: lagging scan must exclude aggregate_usage.jsonl"
    );
    // Stale watermark MUST roll back without inserting.
    assert!(
        dash.project_usage_batch(&usage_key, Some(99), 1, vec![row1.clone()], 0, 100)
            .await
            .is_err()
    );
    assert!(dash.read("owner", 0, 10).await.unwrap().is_empty());
    // Same-batch exact duplicate inserts 1 (not 2) and advances watermark to 1.
    assert_eq!(
        dash.project_usage_batch(
            &usage_key,
            None,
            1,
            vec![row1.clone(), row1.clone()],
            0,
            100
        )
        .await
        .unwrap(),
        1
    );
    // Replay at unchanged watermark inserts 0; tampered input_hash conflicts.
    assert_eq!(
        dash.project_usage_batch(&usage_key, Some(1), 1, vec![row1.clone()], 0, 100)
            .await
            .unwrap(),
        0
    );
    let mut tampered_replay = row1.clone();
    tampered_replay.input_hash = Digest32::of_bytes(b"tampered");
    assert!(
        dash.project_usage_batch(&usage_key, Some(1), 1, vec![tampered_replay], 0, 100)
            .await
            .is_err(),
        "{label}: tampered replay must conflict"
    );
    // Project second (short-lived) event at cutoff=0 -> 2 rows; decode ev1 via real Event type.
    assert_eq!(
        dash.project_usage_batch(&usage_key, Some(1), 2, vec![row2.clone()], 0, 100)
            .await
            .unwrap(),
        1
    );
    let rows_now = dash.read("owner", 0, 10).await.unwrap();
    assert_eq!(rows_now.len(), 2);
    let decoded: DashEvent = serde_json::from_slice(&rows_now[0].metrics_bytes)
        .expect("real manager::dashboard::Event decode");
    assert_eq!(decoded.event_id, ev1.event_id);
    assert_eq!(decoded.provider_id.as_deref(), Some("openai"));
    assert_eq!(
        decoded.usage.as_ref().and_then(|u| u.total_tokens),
        Some(20)
    );
    // Advance with cutoff_ms=600 (> ev2.expires_ms=500) -> expired row MUST be physically removed.
    assert_eq!(
        dash.project_usage_batch(&usage_key, Some(2), 2, vec![], 600, 100)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        dash.read("owner", 0, 10).await.unwrap().len(),
        1,
        "{label}: expired row must be deleted during projection"
    );
    // Unchanged-watermark replay after eviction MUST insert 0 rows (never reinsert evicted row).
    assert_eq!(
        dash.project_usage_batch(&usage_key, Some(2), 2, vec![row2], 0, 100)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        dash.read("owner", 0, 10).await.unwrap().len(),
        1,
        "{label}: replay at unchanged watermark must not reinsert evicted row"
    );
    // An empty projection must cap the union. Equal event keys keep the smaller owner.
    let hashed = microcrab_host_protocol::sha256(usage_key.owner.as_bytes());
    let mut hashed_row = row1.clone();
    hashed_row.owner = hashed.clone();
    dash.record_batch(&hashed, vec![hashed_row.clone()], 0, 1)
        .await
        .unwrap();
    let mut unrelated = row1.clone();
    unrelated.owner = "outside".into();
    dash.record_batch("outside", vec![unrelated.clone()], 0, usize::MAX)
        .await
        .unwrap();
    dash.project_usage_batch(&usage_key, Some(2), 2, vec![], 0, usize::MAX)
        .await
        .unwrap();
    assert_eq!(dash.read("owner", 0, 10).await.unwrap().len(), 1);
    assert_eq!(dash.read(&hashed, 0, 10).await.unwrap().len(), 1);
    dash.project_usage_batch(&usage_key, Some(2), 2, vec![], 0, 1)
        .await
        .unwrap();
    assert!(dash.read("owner", 0, 10).await.unwrap().is_empty());
    assert_eq!(dash.read(&hashed, 0, 10).await.unwrap(), vec![hashed_row]);
    let mut newer = row1.clone();
    newer.occurred_ms += 1;
    newer.origin.push_str("-new");
    dash.record_batch("owner", vec![row1, newer.clone()], 0, 1)
        .await
        .unwrap();
    assert_eq!(
        dash.read("owner", 0, 10).await.unwrap(),
        vec![newer.clone()]
    );
    dash.project_usage_batch(&usage_key, Some(2), 2, vec![], 0, 1)
        .await
        .unwrap();
    assert_eq!(dash.read("owner", 0, 10).await.unwrap(), vec![newer]);
    assert!(dash.read(&hashed, 0, 10).await.unwrap().is_empty());
    dash.project_usage_batch(&usage_key, Some(2), 2, vec![], 0, 0)
        .await
        .unwrap();
    assert!(dash.read("owner", 0, 10).await.unwrap().is_empty());
    assert_eq!(dash.read("outside", 0, 10).await.unwrap(), vec![unrelated]);
    // Fully projected stream MUST no longer appear in lagging scan.
    let lagging_after = s.backend().list_lagging_usage_streams(32).await.unwrap();
    assert!(
        !lagging_after.iter().any(|k| k == &usage_key),
        "{label}: caught-up stream must leave lagging scan"
    );
    eprintln!("R12 owner binding/race + dashboard projection integrity passed on {label}");
}

#[tokio::test]
async fn r11_owner_and_dashboard_memory() {
    let s = AppStorage::open_memory("r11-mem", CAP);
    check_r11_owner_and_dashboard(&s, "memory").await;
    s.drain().await.unwrap();
}

#[tokio::test]
async fn r11_owner_and_dashboard_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "r11", CAP).unwrap();
    check_r11_owner_and_dashboard(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r11_owner_and_dashboard_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("r11.sqlite"), "r11", CAP).unwrap();
    check_r11_owner_and_dashboard(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn r11_owner_and_dashboard_postgres() {
    let url = std::env::var("MICROCRAB_TEST_POSTGRES_URL").unwrap();
    let schema = format!("mc_r11_{}", uuid::Uuid::new_v4().simple());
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
        namespace: "r11".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res =
        tokio::spawn(async move { check_r11_owner_and_dashboard(&runner, "postgres").await })
            .await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
}

// ---- P0-1: library update op-A -> op-B -> replay op-A with body-C MUST conflict ----
#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn p0_1_library_update_exact_request_hash_after_supersede_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("p01.sqlite"), "p01", CAP).unwrap();
    let lib = crate::storage::orchestrator::library::AppPersonalLibrary::new(s.clone());
    let limits = crate::storage::domain::library::LibraryLimits {
        max_object_bytes: 1024 * 1024,
        max_user_bytes: 10 * 1024 * 1024,
        max_user_entries: 100,
    };
    let obj_id = "ref_p01testobject";
    let mk_entry = |rev: &str, data: &[u8]| {
        let d = Digest32::of_bytes(data);
        LibraryObjectEntry {
            owner: "owner".into(),
            object_id: obj_id.into(),
            revision: rev.into(),
            digest: Some(d),
            title: "doc".into(),
            media_type: "text/plain".into(),
            logical_bytes: data.len() as u64,
            metadata_bytes: b"{}".to_vec(),
            created_ms: 100,
            updated_ms: 100,
        }
    };
    let req_hash = |expected: &str, data: &[u8]| {
        Digest32::of_bytes(
            &serde_json::to_vec(&(
                "library.update.req",
                "owner",
                obj_id,
                expected,
                Some("doc"),
                Some(Digest32::of_bytes(data)),
                Some("text/plain"),
                Option::<()>::None,
            ))
            .unwrap(),
        )
    };
    let _ = lib
        .create_with_op(
            "op-create",
            "owner",
            limits,
            mk_entry("1_a", b"v0"),
            Some(b"v0".to_vec()),
            None,
            None,
            100,
        )
        .await
        .unwrap();
    let (r_a, rep_a) = lib
        .update_with_op_hash(
            "op-A",
            "owner",
            limits,
            "1_a",
            mk_entry("2_a", b"body-A"),
            Some(b"body-A".to_vec()),
            Some(req_hash("1_a", b"body-A")),
            200,
        )
        .await
        .unwrap();
    assert!(!rep_a);
    assert_eq!(r_a.committed_rev, 2);
    let (r_b, rep_b) = lib
        .update_with_op_hash(
            "op-B",
            "owner",
            limits,
            "2_a",
            mk_entry("3_b", b"body-B"),
            Some(b"body-B".to_vec()),
            Some(req_hash("2_a", b"body-B")),
            300,
        )
        .await
        .unwrap();
    assert!(!rep_b);
    assert_eq!(r_b.committed_rev, 3);
    // Replay op-A with DIFFERENT body-C MUST conflict!
    let conflict = lib
        .update_with_op_hash(
            "op-A",
            "owner",
            limits,
            "1_a",
            mk_entry("2_c", b"body-C"),
            Some(b"body-C".to_vec()),
            Some(req_hash("1_a", b"body-C")),
            400,
        )
        .await;
    assert!(
        conflict.is_err(),
        "replaying op-A with body-C after op-B MUST conflict"
    );
    // Replay op-A with EXACT original body-A MUST return original receipt (committed_rev=2)!
    let (r_a2, rep_a2) = lib
        .update_with_op_hash(
            "op-A",
            "owner",
            limits,
            "1_a",
            mk_entry("2_a", b"body-A"),
            Some(b"body-A".to_vec()),
            Some(req_hash("1_a", b"body-A")),
            500,
        )
        .await
        .unwrap();
    assert!(rep_a2);
    assert_eq!(r_a2.committed_rev, 2);
    s.drain().await.unwrap();
    eprintln!("P0-1 exact request_hash replay/conflict after supersede passed on sqlite");
}

// ---- R17: Extended OwnerMutation op_id idempotency across File, SQLite, and live PostgreSQL ----
async fn check_r17_owner_mutations_extended(s: &AppStorage, label: &str) {
    use crate::storage::orchestrator::receipts::OwnerMutation;
    use crate::storage::domain::teamwork::TeamworkStore;
    let owner = "r17-owner";
    let scope = OwnerScope::new(owner).unwrap();
    AppDirectory::new(s.clone())
        .create(sample_session(owner, "sess-r17", 1))
        .await
        .unwrap();
    let limits = crate::storage::domain::library::LibraryLimits {
        max_object_bytes: 1024 * 1024,
        max_user_bytes: 10 * 1024 * 1024,
        max_user_entries: 100,
    };
    let lib = crate::storage::orchestrator::library::AppPersonalLibrary::new(s.clone());
    let obj_id = "ref_r17mountdel";
    let entry = LibraryObjectEntry {
        owner: owner.into(),
        object_id: obj_id.into(),
        revision: "1_init".into(),
        digest: Some(Digest32::of_bytes(b"r17-payload")),
        title: "R17 Doc".into(),
        media_type: "text/plain".into(),
        logical_bytes: 11,
        metadata_bytes: b"{}".to_vec(),
        created_ms: 100,
        updated_ms: 100,
    };
    lib.create_with_op(
        "op-r17-create",
        owner,
        limits,
        entry,
        Some(b"r17-payload".to_vec()),
        None,
        None,
        100,
    )
    .await
    .unwrap();

    // 1. LibraryMount: mount -> unmount -> delayed replay of mount op MUST return original receipt WITHOUT recreating unmounted mount!
    let m_mount = OwnerMutation::LibraryMount {
        object_id: obj_id.into(),
        target_kind: "session".into(),
        target_id: "sess-r17".into(),
        mount: true,
    };
    let b_mount = m_mount.canonical_binding("op-r17-mount", owner).unwrap();
    let r1 = s
        .backend()
        .execute_owner_mutation_with_op(b_mount.clone(), m_mount.clone(), 200)
        .await
        .unwrap();
    assert!(!r1.replayed);
    assert!(
        s.backend()
            .list_library_mounts(&scope)
            .await
            .unwrap()
            .iter()
            .any(|m| m.object_id == obj_id
                && m.target_kind == "session"
                && m.target_id == "sess-r17")
    );

    let m_unmount = OwnerMutation::LibraryMount {
        object_id: obj_id.into(),
        target_kind: "session".into(),
        target_id: "sess-r17".into(),
        mount: false,
    };
    let b_unmount = m_unmount
        .canonical_binding("op-r17-unmount", owner)
        .unwrap();
    let r2 = s
        .backend()
        .execute_owner_mutation_with_op(b_unmount.clone(), m_unmount.clone(), 300)
        .await
        .unwrap();
    assert!(!r2.replayed);
    assert!(
        !s.backend()
            .list_library_mounts(&scope)
            .await
            .unwrap()
            .iter()
            .any(|m| m.object_id == obj_id)
    );

    // Delayed replay of original mount op: replayed=true, mount stays unmounted!
    let r1_replay = s
        .backend()
        .execute_owner_mutation_with_op(b_mount, m_mount, 400)
        .await
        .unwrap();
    assert!(
        r1_replay.replayed,
        "{label}: delayed mount replay must return existing receipt"
    );
    assert!(
        !s.backend()
            .list_library_mounts(&scope)
            .await
            .unwrap()
            .iter()
            .any(|m| m.object_id == obj_id),
        "{label}: delayed mount replay must NOT recreate unmounted mount"
    );
    // Changed binding on same op-r17-mount MUST conflict!
    let bad_mount = OwnerMutation::LibraryMount {
        object_id: obj_id.into(),
        target_kind: "session".into(),
        target_id: "sess-OTHER".into(),
        mount: true,
    };
    let b_bad = bad_mount.canonical_binding("op-r17-mount", owner).unwrap();
    assert!(
        s.backend()
            .execute_owner_mutation_with_op(b_bad, bad_mount, 450)
            .await
            .is_err(),
        "{label}: changed binding on mount op must conflict"
    );

    // 2. LibraryDelete: delete -> replay -> changed-binding conflict
    let m_del = OwnerMutation::LibraryDelete {
        object_id: obj_id.into(),
    };
    let b_del = m_del.canonical_binding("op-r17-libdel", owner).unwrap();
    let d1 = s
        .backend()
        .execute_owner_mutation_with_op(b_del.clone(), m_del.clone(), 500)
        .await
        .unwrap();
    assert!(!d1.replayed);
    assert!(
        s.backend()
            .get_library_object(&scope, obj_id)
            .await
            .unwrap()
            .is_none()
    );
    let d2 = s
        .backend()
        .execute_owner_mutation_with_op(b_del, m_del, 550)
        .await
        .unwrap();
    assert!(
        d2.replayed,
        "{label}: library delete replay must succeed idempotently"
    );
    let m_del_bad = OwnerMutation::LibraryDelete {
        object_id: "ref_other".into(),
    };
    let b_del_bad = m_del_bad.canonical_binding("op-r17-libdel", owner).unwrap();
    assert!(
        s.backend()
            .execute_owner_mutation_with_op(b_del_bad, m_del_bad, 560)
            .await
            .is_err()
    );

    // 3. TeamworkDelete: create teamwork -> delete with op_id -> replay -> changed-binding conflict
    AppDirectory::new(s.clone())
        .create(sample_session(owner, "sess-tw-r17", 0))
        .await
        .unwrap();
    let tw = crate::storage::orchestrator::teamwork::AppTeamworkStore::new(s.clone());
    let tw_id = "tw_0000000000000017";
    let tw_rec = crate::storage::domain::teamwork::TeamworkRecord {
        version: 1,
        id: tw_id.into(),
        owner: owner.into(),
        name: "R17 Team".into(),
        description: "desc".into(),
        host_project_id: "proj-r17".into(),
        teamwork_session_id: "sess-tw-r17".into(),
        members: vec![],
        revision: 1,
        created_at_ms: 100,
        updated_at_ms: 100,
    };
    tw.create(tw_rec).await.unwrap();
    let m_tw_del = OwnerMutation::TeamworkDelete {
        team_id: tw_id.into(),
        delete_session: false,
        expected_rev: 1,
        speakers: None,
    };
    let b_tw_del = m_tw_del.canonical_binding("op-r17-twdel", owner).unwrap();
    let t1 = s
        .backend()
        .execute_owner_mutation_with_op(b_tw_del.clone(), m_tw_del.clone(), 600)
        .await
        .unwrap();
    assert!(!t1.replayed);
    assert_eq!(t1.value.teamwork_cleanup_session(), Some("sess-tw-r17"));
    assert!(tw.get(owner, tw_id).await.unwrap().is_none());
    let t2 = s
        .backend()
        .execute_owner_mutation_with_op(b_tw_del, m_tw_del, 650)
        .await
        .unwrap();
    assert!(t2.replayed);
    assert_eq!(t2.value.teamwork_cleanup_session(), Some("sess-tw-r17"));
    // Changing delete_session on same op_id MUST conflict!
    let m_tw_flip = OwnerMutation::TeamworkDelete {
        team_id: tw_id.into(),
        delete_session: true,
        expected_rev: 1,
        speakers: None,
    };
    let b_tw_flip = m_tw_flip.canonical_binding("op-r17-twdel", owner).unwrap();
    assert!(
        s.backend()
            .execute_owner_mutation_with_op(b_tw_flip, m_tw_flip, 655)
            .await
            .is_err()
    );
    let m_tw_bad = OwnerMutation::TeamworkDelete {
        team_id: "tw_0000000000000099".into(),
        delete_session: false,
        expected_rev: 1,
        speakers: None,
    };
    let b_tw_bad = m_tw_bad.canonical_binding("op-r17-twdel", owner).unwrap();
    assert!(
        s.backend()
            .execute_owner_mutation_with_op(b_tw_bad, m_tw_bad, 660)
            .await
            .is_err()
    );

    // 4. ProjectReferencesSet: seed ref_doc_a, set -> replay -> changed-binding conflict
    let ref_entry = LibraryObjectEntry {
        owner: owner.into(),
        object_id: "ref_doc_a".into(),
        revision: "1_init".into(),
        digest: Some(Digest32::of_bytes(b"doc-a")),
        title: "Doc A".into(),
        media_type: "text/plain".into(),
        logical_bytes: 5,
        metadata_bytes: b"{}".to_vec(),
        created_ms: 100,
        updated_ms: 100,
    };
    lib.create_with_op(
        "op-r17-refdoc",
        owner,
        limits,
        ref_entry,
        Some(b"doc-a".to_vec()),
        None,
        None,
        100,
    )
    .await
    .unwrap();
    let m_refs = OwnerMutation::ProjectReferencesSet {
        project_id: "proj-r17".into(),
        ref_ids: vec!["ref_doc_a".into()],
    };
    let b_refs = m_refs.canonical_binding("op-r17-refs", owner).unwrap();
    let p1 = s
        .backend()
        .execute_owner_mutation_with_op(b_refs.clone(), m_refs.clone(), 700)
        .await
        .unwrap();
    assert!(!p1.replayed);
    assert_eq!(p1.value.outcome, "updated");
    let p2 = s
        .backend()
        .execute_owner_mutation_with_op(b_refs, m_refs, 750)
        .await
        .unwrap();
    assert!(p2.replayed);
    assert_eq!(p2.value.outcome, "updated");
    let m_refs_bad = OwnerMutation::ProjectReferencesSet {
        project_id: "proj-r17".into(),
        ref_ids: vec!["ref_doc_b".into()],
    };
    let b_refs_bad = m_refs_bad.canonical_binding("op-r17-refs", owner).unwrap();
    assert!(
        s.backend()
            .execute_owner_mutation_with_op(b_refs_bad, m_refs_bad, 760)
            .await
            .is_err()
    );

    eprintln!("R17 extended OwnerMutation op_id checks passed on {label}");
}

#[tokio::test]
async fn r17_owner_mutations_extended_op_id_memory() {
    let s = AppStorage::open_memory("r17m", CAP);
    check_r17_owner_mutations_extended(&s, "memory").await;
    s.drain().await.unwrap();
}

#[tokio::test]
async fn r17_owner_mutations_extended_op_id_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "r17f", CAP).unwrap();
    check_r17_owner_mutations_extended(&s, "file").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r17_owner_mutations_extended_op_id_sqlite() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_sqlite(dir.path().join("r17.sqlite"), "r17s", CAP).unwrap();
    check_r17_owner_mutations_extended(&s, "sqlite").await;
    s.drain().await.unwrap();
}

#[cfg(feature = "storage-postgres")]
#[tokio::test]
#[ignore = "requires MICROCRAB_TEST_POSTGRES_URL"]
async fn r17_owner_mutations_extended_op_id_postgres() {
    let Ok(url) = std::env::var("MICROCRAB_TEST_POSTGRES_URL") else {
        return;
    };
    let schema = format!("mc_r17op_{}", uuid::Uuid::new_v4().simple());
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
        namespace: "r17p".into(),
        frame_cap: CAP,
        max_conns: 8,
        read_only: false,
    })
    .await
    .unwrap();
    let runner = s.clone();
    let res =
        tokio::spawn(
            async move { check_r17_owner_mutations_extended(&runner, "postgres").await },
        )
        .await;
    s.drain().await.unwrap();
    drop(s);
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    res.unwrap();
}

// ---- R18 P0-2: Session settings op_id replay MUST NOT overwrite newer live runtime config ----
#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r18_p0_2_session_settings_replay_never_overwrites_newer_runtime_sqlite() {
    struct NoopClient;
    #[async_trait::async_trait]
    impl microcrab_session::Client for NoopClient {
        async fn complete(
            &self,
            _: &microcrab_generate_transport::Content,
            _: &dyn microcrab_auditor::Auditor,
            _: &dyn microcrab_auditor::VariableView,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error>
        {
            Ok(microcrab_protocol::Response {
                provider_metadata: None,
                content: "ok".into(),
                tool_calls: vec![],
                usage: microcrab_protocol::Usage::default(),
            })
        }
    }
    let dir = TempDir::new().unwrap();
    let mut cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
        "data_dir": dir.path().join(".data"),
        "storage": "sqlite",
        "provider": { "endpoint": "http://127.0.0.1:1/v1/chat/completions", "model": "test", "timeout_ms": 100 },
        "auto_rename": false,
        "auth": {
            "issuer": "http://127.0.0.1:9900",
            "authorization_endpoint": "http://127.0.0.1:9900/authorize",
            "token_endpoint": "http://127.0.0.1:9900/token",
            "jwks_uri": "http://127.0.0.1:9900/jwks",
            "client_id": "test",
            "redirect_uri": "http://127.0.0.1:4096/api/auth/callback",
            "allowed_origins": ["http://127.0.0.1:4096"],
            "jwt_secret": "test-key-at-least-thirty-two-characters"
        }
    }))
    .unwrap();
    cfg.resolve(dir.path()).unwrap();
    crate::project::seed_test_projects(
        &cfg.data_dir,
        serde_json::json!([
            {"id": "proj_p02", "name": "P02 Proj", "root": dir.path(), "owners": ["owner"]}
        ]),
    );
    let mgr = crate::manager::Manager::with_client(cfg, Arc::new(NoopClient))
        .await
        .unwrap();
    let owner = crate::auth::Principal::for_test("owner");
    let created = mgr
        .command(
            &owner,
            &microcrab_protocol::application::Command {
                v: microcrab_protocol::application::VERSION,
                kind: microcrab_protocol::application::CommandKind::Command,
                request_id: uuid::Uuid::new_v4().to_string(),
                method: "session.create".into(),
                session_id: None,
                params: serde_json::json!({
                    "project_id": "proj_p02",
                    "operation_id": uuid::Uuid::new_v4().to_string()
                }),
            },
        )
        .await
        .unwrap();
    let sid = created["id"].as_str().unwrap().to_owned();
    // Open active session runtime.
    let _ = mgr
        .command(
            &owner,
            &microcrab_protocol::application::Command {
                v: microcrab_protocol::application::VERSION,
                kind: microcrab_protocol::application::CommandKind::Command,
                request_id: uuid::Uuid::new_v4().to_string(),
                method: "session.open".into(),
                session_id: Some(sid.clone()),
                params: serde_json::json!({}),
            },
        )
        .await
        .unwrap();
    let op_a = uuid::Uuid::new_v4().to_string();
    let op_b = uuid::Uuid::new_v4().to_string();
    let set_rounds = |op_id: String, expected_rev: u64, rounds: u64| {
        microcrab_protocol::application::Command {
            v: microcrab_protocol::application::VERSION,
            kind: microcrab_protocol::application::CommandKind::Command,
            request_id: uuid::Uuid::new_v4().to_string(),
            method: "session.settings.set".into(),
            session_id: Some(sid.clone()),
            params: serde_json::json!({
                "expected_revision": expected_rev,
                "operation_id": op_id,
                "overrides": { "limits": { "max_rounds": rounds } }
            }),
        }
    };
    // 1. op-A saves max_rounds = 12 (r1)
    let r1 = mgr
        .command(&owner, &set_rounds(op_a.clone(), 0, 12))
        .await
        .unwrap();
    assert_eq!(r1["effective"]["limits"]["max_rounds"], 12);
    // 2. op-B saves max_rounds = 24 (r2)
    let r2 = mgr.command(&owner, &set_rounds(op_b, 1, 24)).await.unwrap();
    assert_eq!(r2["effective"]["limits"]["max_rounds"], 24);
    // 3. Replay op-A (max_rounds = 12) MUST NOT overwrite live runtime (must stay 24)
    // and MUST report "superseded" (not falsely "applied")!
    let r_replay = mgr.command(&owner, &set_rounds(op_a, 0, 12)).await.unwrap();
    assert_eq!(r_replay["effective"]["limits"]["max_rounds"], 24);
    assert_eq!(r_replay["application"], "superseded");
    // Verify live session state still has max_rounds == 24 (not regressed to 12!).
    let read_back = mgr
        .command(
            &owner,
            &microcrab_protocol::application::Command {
                v: microcrab_protocol::application::VERSION,
                kind: microcrab_protocol::application::CommandKind::Command,
                request_id: uuid::Uuid::new_v4().to_string(),
                method: "session.settings.get".into(),
                session_id: Some(sid.clone()),
                params: serde_json::json!({}),
            },
        )
        .await
        .unwrap();
    assert_eq!(read_back["effective"]["limits"]["max_rounds"], 24);
    assert_eq!(read_back["revision"], 2);
    mgr.close().await.unwrap();
    eprintln!("R18 P0-2 session settings replay never overwrites newer runtime passed");
}
