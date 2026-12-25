//! Crash points, torn WAL recovery, generation switches, and Host receipt observation.

mod file_generation;
mod host_recovery;

pub(super) use super::harness::*;

// Helper executed in a real OS subprocess to trigger an abrupt abort after commits.
#[cfg(feature = "storage-file")]
#[tokio::test]
#[ignore = "subprocess helper for b3_os_process_kill_file_wal"]
async fn b3_child_writer() {
    let Ok(dir) = std::env::var("MICROCRAB_B3_DIR") else {
        return;
    };
    let s = AppStorage::open_file(&dir, "b3", CAP).unwrap();
    let id = agent();
    for i in 1..=20u32 {
        let sid = format!("b3-sess-{i:02}");
        let j = create(&s, &sid).await;
        j.commit_communication_delta(&id, single_add_delta(&format!("op-{i}"), 1, "b3-body"))
            .await
            .unwrap();
        let env = sample_envelope(&sid, &format!("msg-{i}"), 4 * 1024 * 1024).recover;
        j.commit(env).await.unwrap();
    }
    s.drain().await.unwrap();
    // Abrupt OS termination (no drop / no graceful close).
    std::process::abort();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn b3_os_process_kill_file_wal() {
    let dir = TempDir::new().unwrap();
    let exe = std::env::current_exe().unwrap();
    let status = std::process::Command::new(exe)
        .args([
            "--exact",
            "storage::tests::crash_and_host_recovery::b3_child_writer",
            "--include-ignored",
        ])
        .env("MICROCRAB_B3_DIR", dir.path())
        .status()
        .unwrap();
    assert!(!status.success(), "child writer must terminate abnormally");
    let s = AppStorage::open_file(dir.path(), "b3", CAP).unwrap();
    let id = agent();
    for i in 1..=20u32 {
        let sid = format!("b3-sess-{i:02}");
        let (j, recovered) = CreatorJournal::open(s.runtime_port(), "owner", &sid, true)
            .await
            .unwrap();
        assert!(
            recovered.is_some(),
            "committed Recover must survive OS abort"
        );
        let op = j
            .load_communication_op(&id, &format!("op-{i}"))
            .await
            .unwrap()
            .expect("committed inbox op must survive OS abort");
        assert_eq!(op.receipt.ordinal, 1);
        assert!(j.cursor().await.unwrap().checkpoint_id.len() >= 1);
    }
    s.drain().await.unwrap();
    eprintln!("R8 B3 OS-abort recovery verified: 20/20 sessions intact");
}

async fn check_b2_pins(s: &AppStorage) -> (String, String) {
    let pins = AppExecutionPins::new(s.clone());
    let bid = pins.backend_id().await.unwrap();
    let grant = pins
        .pin_grant(ProjectGrant {
            project_id: "p-b2".into(),
            owner: "owner".into(),
            backend_id: bid.clone(),
            binding_id: "bind-b2".into(),
        })
        .await
        .unwrap();
    let proj = ProjectBinding {
        project_id: "p-b2".into(),
        owner: "owner".into(),
        host_id: "host-b2".into(),
        workspace_id: "ws-b2".into(),
        workspace_root: "/tmp/ws".into(),
        descriptor_digest: "d".repeat(64),
    };
    pins.pin_project(proj.clone()).await.unwrap();
    let _ = create(s, "s-b2").await;
    pins.pin_session(SessionBinding {
        session_id: "s-b2".into(),
        project: proj,
        component_digest: Some("c".repeat(64)),
        discovery_digest: "e".repeat(64),
    })
    .await
    .unwrap();
    pins.pin_component(SessionComponent {
        session_id: "s-b2".into(),
        component_digest: Some("c".repeat(64)),
        discovery_digest: "e".repeat(64),
    })
    .await
    .unwrap();
    (bid, grant.binding_id)
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn b2_execution_pins_recovery_file() {
    let dir = TempDir::new().unwrap();
    let s = AppStorage::open_file(dir.path(), "b2", CAP).unwrap();
    let (bid, binding_id) = check_b2_pins(&s).await;
    s.drain().await.unwrap();
    drop(s);
    let reopened = AppStorage::open_file(dir.path(), "b2", CAP).unwrap();
    let pins = AppExecutionPins::new(reopened.clone());
    assert_eq!(pins.backend_id().await.unwrap(), bid);
    assert_eq!(
        pins.grant("p-b2").await.unwrap().unwrap().binding_id,
        binding_id
    );
    assert_eq!(
        pins.project("p-b2").await.unwrap().unwrap().host_id,
        "host-b2"
    );
    assert_eq!(
        pins.session("s-b2")
            .await
            .unwrap()
            .unwrap()
            .discovery_digest,
        "e".repeat(64)
    );
    assert_eq!(
        pins.component("s-b2")
            .await
            .unwrap()
            .unwrap()
            .component_digest,
        Some("c".repeat(64))
    );
    reopened.drain().await.unwrap();
}

#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn b2_execution_pins_recovery_sqlite() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("b2.sqlite");
    let s = AppStorage::open_sqlite(&db, "b2", CAP).unwrap();
    let (bid, binding_id) = check_b2_pins(&s).await;
    s.drain().await.unwrap();
    drop(s);
    let reopened = AppStorage::open_sqlite(&db, "b2", CAP).unwrap();
    let pins = AppExecutionPins::new(reopened.clone());
    assert_eq!(pins.backend_id().await.unwrap(), bid);
    assert_eq!(
        pins.grant("p-b2").await.unwrap().unwrap().binding_id,
        binding_id
    );
    assert_eq!(
        pins.session("s-b2")
            .await
            .unwrap()
            .unwrap()
            .discovery_digest,
        "e".repeat(64)
    );
    assert_eq!(
        pins.component("s-b2")
            .await
            .unwrap()
            .unwrap()
            .component_digest,
        Some("c".repeat(64))
    );
    reopened.drain().await.unwrap();
}

// ---- B3: File WAL generation-switch crash points (a) pre-meta rename, (b) pre-WAL truncate, (c) torn WAL tail ----
#[cfg(feature = "storage-file")]
#[tokio::test]
async fn b3_file_wal_generation_switch_all_crash_points() {
    use std::io::Write;
    let dir = TempDir::new().unwrap();
    let store = dir.path().join("wal-gen-crash");
    let id = agent();
    let (owner_s, root_a, root_b) = ("owner", "gen-retire-1", "gen-retire-2");
    {
        let s = AppStorage::open_file(&store, "b3g", CAP).unwrap();
        for i in 1..=80u32 {
            let sid = format!("g-s-{i:02}");
            let j = create(&s, &sid).await;
            j.commit_communication_delta(
                &id,
                single_add_delta(&format!("gop-{i}"), 1, "gen-payload"),
            )
            .await
            .unwrap();
            j.commit(sample_envelope(&sid, &format!("gmsg-{i}"), 4 * 1024 * 1024).recover)
                .await
                .unwrap();
        }
        s.drain().await.unwrap();
        drop(s);
        let fs = crate::storage::file::FileStorageInstance::open(&store, "b3g", CAP).unwrap();
        fs.compact_generation().unwrap();
        drop(fs);
        let s = AppStorage::open_file(&store, "b3g", CAP).unwrap();
        for i in 81..=100u32 {
            let sid = format!("g-s-{i:03}");
            let j = create(&s, &sid).await;
            j.commit_communication_delta(
                &id,
                single_add_delta(&format!("gop-{i}"), 1, "gen-payload-2"),
            )
            .await
            .unwrap();
            j.commit(sample_envelope(&sid, &format!("gmsg-{i}"), 4 * 1024 * 1024).recover)
                .await
                .unwrap();
        }
        let scope = OwnerScope::new(owner_s).unwrap();
        for sid in [root_a, root_b] {
            let _ = create(&s, sid).await;
            let desc = s.backend().get_session(&scope, sid).await.unwrap().unwrap();
            s.backend()
                .retire_directory_session(&scope, sid, desc.rev, 2000)
                .await
                .unwrap();
        }
        s.drain().await.unwrap();
    }
    // Crash point (a): real fault injected inside compact_generation() BEFORE meta.json rename.
    {
        let fs = crate::storage::file::FileStorageInstance::open(&store, "b3g", CAP).unwrap();
        crate::storage::file::inject_compact_fault(Some(
            crate::storage::file::CompactFault::BeforeMetaRename,
        ));
        let err = fs.compact_generation().unwrap_err();
        assert!(
            err.to_string().contains("BeforeMetaRename"),
            "unexpected err: {err}"
        );
    }
    {
        let s = AppStorage::open_file(&store, "b3g", CAP).unwrap();
        let scope = OwnerScope::new(owner_s).unwrap();
        assert_eq!(
            s.backend()
                .get_session(&scope, root_a)
                .await
                .unwrap()
                .unwrap()
                .state,
            microcrab_storage::ir::SessionStateKind::Retired
        );
        assert_eq!(
            s.backend()
                .get_session(&scope, root_b)
                .await
                .unwrap()
                .unwrap()
                .state,
            microcrab_storage::ir::SessionStateKind::Retired
        );
        for i in 1..=100u32 {
            let sid = if i <= 80 {
                format!("g-s-{i:02}")
            } else {
                format!("g-s-{i:03}")
            };
            assert!(
                s.backend()
                    .get_session(&scope, &sid)
                    .await
                    .unwrap()
                    .is_some(),
                "crash (a) lost {sid}"
            );
        }
        s.drain().await.unwrap();
    }
    // Crash point (b): real fault injected inside compact_generation() AFTER meta.json rename, BEFORE wal.log truncate.
    {
        let fs = crate::storage::file::FileStorageInstance::open(&store, "b3g", CAP).unwrap();
        crate::storage::file::inject_compact_fault(Some(
            crate::storage::file::CompactFault::BeforeWalTruncate,
        ));
        let err = fs.compact_generation().unwrap_err();
        assert!(
            err.to_string().contains("BeforeWalTruncate"),
            "unexpected err: {err}"
        );
    }
    // Crash point (c): append a torn partial frame onto the non-truncated wal.log after gen switch.
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(store.join("wal.log"))
            .unwrap();
        f.write_all(&[0x4D, 0x43, 0x46, 0x33, 0x01, 0x00, 0xFF])
            .unwrap();
        f.sync_all().unwrap();
    }
    {
        let s = AppStorage::open_file(&store, "b3g", CAP).unwrap();
        let scope = OwnerScope::new(owner_s).unwrap();
        assert_eq!(
            s.backend()
                .get_session(&scope, root_a)
                .await
                .unwrap()
                .unwrap()
                .state,
            microcrab_storage::ir::SessionStateKind::Retired
        );
        assert_eq!(
            s.backend()
                .get_session(&scope, root_b)
                .await
                .unwrap()
                .unwrap()
                .state,
            microcrab_storage::ir::SessionStateKind::Retired
        );
        for i in 1..=100u32 {
            let sid = if i <= 80 {
                format!("g-s-{i:02}")
            } else {
                format!("g-s-{i:03}")
            };
            let (j, _) = CreatorJournal::open(s.runtime_port(), owner_s, &sid, true)
                .await
                .unwrap();
            let op = j
                .load_communication_op(&id, &format!("gop-{i}"))
                .await
                .unwrap()
                .expect("committed op must survive crash points (b) & (c)");
            assert_eq!(op.receipt.ordinal, 1);
        }
        s.drain().await.unwrap();
    }
    eprintln!(
        "B3 File WAL generation switch crash points (a)/(b)/(c) passed: 100 live + 2 retired intact"
    );
}

// ---- R17 B2: Real Manager::commands::history::observe automatic recovery after restart ----
#[cfg(feature = "storage-sqlite")]
#[tokio::test]
async fn r17_b2_auto_recovery_observe_sqlite() {
    struct NoopClient;
    #[async_trait::async_trait]
    impl microcrab_session::Client for NoopClient {
        async fn complete(
            &self,
            _: &microcrab_generate_transport::Content,
            _: &dyn microcrab_auditor::Auditor,
            _: &dyn microcrab_auditor::VariableView,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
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
    let mgr = crate::manager::Manager::with_client(cfg, Arc::new(NoopClient))
        .await
        .unwrap();
    let sid = "s-b2-auto";
    let owner = "owner";
    let dir_adapter = AppDirectory::new(mgr.storage.clone());
    dir_adapter
        .create(sample_session(owner, sid, 0))
        .await
        .unwrap();

    // Case 1: recovery_pending with NO durable travel witness from a previous server instance
    // -> production `observe()` automatically settles it to "interrupted" ("process_restarted").
    let op_interrupted = OperationRecord {
        version: 1,
        id: uuid::Uuid::new_v4().to_string(),
        session_id: sid.into(),
        owner: owner.into(),
        method: "history.travel".into(),
        payload_hash: Digest32::of_bytes(b"b2-interrupted").to_hex(),
        status: "recovery_pending".into(),
        result: Some(serde_json::json!({ "server_instance": "crashed-prev-instance" })),
        revision: 1,
        created_at_ms: 1000,
        updated_at_ms: 1000,
    };
    dir_adapter
        .create_operation(op_interrupted.clone())
        .await
        .unwrap();
    let observed = crate::manager::commands::history::observe(&mgr, op_interrupted.clone())
        .await
        .unwrap();
    assert_eq!(observed.status, "interrupted");
    let reloaded = dir_adapter
        .get_operation(owner, &op_interrupted.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.status, "interrupted");
    assert_eq!(
        reloaded.result.as_ref().unwrap()["error"]["code"],
        "process_restarted"
    );

    // Case 2: durable travel witness EXISTS with matching operation_id via real commit_travel,
    // but tampered proof -> production `observe()` fails closed with `history_witness_mismatch`.
    let jb = RuntimeJournalBackend::new(mgr.storage.runtime_port(), owner, sid);
    let c1 = jb
        .commit(None, sample_envelope(sid, "turn-1", 65536))
        .await
        .unwrap();
    let c2 = jb
        .commit(Some(c1.clone()), sample_envelope(sid, "turn-2", 65536))
        .await
        .unwrap();
    let op_id2 = uuid::Uuid::new_v4();
    let witness = microcrab_storage::history::TravelCommit {
        operation_id: op_id2,
        expected: c2,
        target: c1,
        travel: microcrab_storage::history::Travel::Undo,
    };
    let op_tampered = OperationRecord {
        version: 1,
        id: op_id2.to_string(),
        session_id: sid.into(),
        owner: owner.into(),
        method: "history.travel".into(),
        payload_hash: Digest32::of_bytes(b"b2-tampered").to_hex(),
        status: "recovery_pending".into(),
        result: Some(
            serde_json::json!({ "server_instance": "crashed-prev-instance", "travel": { "tampered": true } }),
        ),
        revision: 1,
        created_at_ms: 2000,
        updated_at_ms: 2000,
    };
    dir_adapter
        .create_operation(op_tampered.clone())
        .await
        .unwrap();
    jb.commit_travel(witness.clone()).await.unwrap();
    let err = crate::manager::commands::history::observe(&mgr, op_tampered)
        .await
        .expect_err("tampered travel proof must fail closed");
    assert_eq!(err.code, "history_witness_mismatch");

    // Case 3: durable travel witness EXISTS with EXACT matching proof -> observe() keeps
    // recovery_pending when no active runtime is loaded (never silently drops/corrupts).
    let op_id3 = uuid::Uuid::new_v4();
    let c3 = jb
        .commit(
            Some(witness.target.clone()),
            sample_envelope(sid, "turn-3", 65536),
        )
        .await
        .unwrap();
    let witness3 = microcrab_storage::history::TravelCommit {
        operation_id: op_id3,
        expected: c3,
        target: witness.target.clone(),
        travel: microcrab_storage::history::Travel::Undo,
    };
    let op_valid = OperationRecord {
        version: 1,
        id: op_id3.to_string(),
        session_id: sid.into(),
        owner: owner.into(),
        method: "history.travel".into(),
        payload_hash: Digest32::of_bytes(b"b2-valid").to_hex(),
        status: "recovery_pending".into(),
        result: Some(
            serde_json::json!({ "server_instance": "crashed-prev-instance", "travel": witness3 }),
        ),
        revision: 1,
        created_at_ms: 3000,
        updated_at_ms: 3000,
    };
    dir_adapter
        .create_operation(op_valid.clone())
        .await
        .unwrap();
    jb.commit_travel(witness3.clone()).await.unwrap();
    let observed3 = crate::manager::commands::history::observe(&mgr, op_valid)
        .await
        .unwrap();
    assert_eq!(observed3.status, "recovery_pending");

    mgr.close().await.unwrap();
    eprintln!(
        "R17 B2 real production Manager::commands::history::observe auto-recovery passed on sqlite"
    );
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_generation_snapshot_omits_duplicate_runtime_sessions() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("snap");
    let s = AppStorage::open_file(&root, "snap-ns", CAP).unwrap();
    let owner = OwnerScope::new("owner").unwrap();
    let sid = "snap-sess-1";
    let j = create(&s, sid).await;
    j.commit(sample_envelope(sid, "hello", 65536).recover)
        .await
        .unwrap();
    s.drain().await.unwrap();
    drop(s);

    let fs = crate::storage::file::FileStorageInstance::open(&root, "snap-ns", CAP).unwrap();
    let generation = fs.compact_generation().unwrap();
    assert!(generation >= 1);
    drop(fs);
    let raw = std::fs::read(
        root.join("generations")
            .join(format!("gen-{generation}.json")),
    )
    .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert!(
        json["runtime"].get("sessions").is_none(),
        "generation snapshot must not duplicate runtime.sessions: {:?}",
        json["runtime"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>()
    );
    assert!(
        json["server"]["sessions"].get(sid).is_some(),
        "authoritative server.sessions must persist {sid}"
    );

    // Cold reopen reconstructs runtime.sessions mirror from server.sessions.
    let reopened = AppStorage::open_file(&root, "snap-ns", CAP).unwrap();
    let head = JournalPort::get_head(reopened.backend().as_ref(), &owner, sid)
        .await
        .unwrap();
    assert!(head.is_some());
    // Subsequent write proves runtime.sessions owner/state mirror was restored.
    let (j2, _) = CreatorJournal::open(reopened.runtime_port(), "owner", sid, true)
        .await
        .unwrap();
    j2.commit(sample_envelope(sid, "after-reopen", 65536).recover)
        .await
        .unwrap();
    reopened.drain().await.unwrap();
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_wal_write_failure_observes_torn_or_durable_owner_transaction() {
    use crate::storage::file::{WalFault, inject_wal_fault};
    use crate::storage::orchestrator::library::AppPersonalLibrary;
    use crate::storage::orchestrator::receipts::OwnerMutation;

    for cut in [WalFault::PartialFrame, WalFault::AfterSyncBeforeAck] {
        let dir = TempDir::new().unwrap();
        let open = || AppStorage::open_file(dir.path(), "wal-owner", CAP).unwrap();
        let wal = dir.path().join("wal.log");
        let wal_len = || wal.metadata().unwrap().len();
        let s = open();
        let owner = OwnerScope::new("alice").unwrap();
        let mut entry = LibraryObjectEntry {
            owner: "alice".into(),
            object_id: "base".into(),
            revision: "1_initial".into(),
            digest: None,
            title: "item".into(),
            media_type: "text/plain".into(),
            logical_bytes: 4,
            metadata_bytes: b"{}".to_vec(),
            created_ms: 1,
            updated_ms: 1,
        };
        s.backend()
            .put_library_object(entry.clone(), Some(b"base"), 8)
            .await
            .unwrap();
        let prefix = wal_len();
        entry.object_id = "next".into();
        let mutation = OwnerMutation::LibraryCreate {
            entry,
            bytes: Some(b"next".to_vec()),
            max_user_entries: 2,
            max_user_bytes: 8,
            session_mount: None,
            project_mount: None,
        };
        let binding = mutation.canonical_binding("wal-op", "alice").unwrap();
        inject_wal_fault(cut);
        let error = s
            .backend()
            .execute_owner_mutation_with_op(binding.clone(), mutation.clone(), 2)
            .await
            .unwrap_err();
        assert!(matches!(error, StoreError::Unknown(msg) if msg.contains(&format!("{cut:?}"))));
        let frame = std::fs::read(&wal).unwrap();
        let tail = &frame[prefix as usize..];
        let declared = u64::from_le_bytes(tail[8..16].try_into().unwrap());
        let durable = cut == WalFault::AfterSyncBeforeAck;
        assert_eq!(
            tail.len() as u64,
            48 + if durable { declared } else { declared / 2 }
        );
        assert_eq!(s.backend().owner_library_bytes(&owner).await.unwrap(), 4);
        assert!(
            s.backend()
                .get_operation(&owner, "wal-op")
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            s.backend()
                .execute_owner_mutation_with_op(binding.clone(), mutation.clone(), 3)
                .await,
            Err(StoreError::Unknown(_))
        ));
        assert_eq!(wal_len(), frame.len() as u64);
        drop(s);

        // Observe the original operation before explicitly resubmitting. A complete
        // frame must recover the object, quota and receipt together, or none of them.
        let s = open();
        let observed = AppPersonalLibrary::new(s.clone())
            .observe_operation("alice", "wal-op", &binding)
            .await
            .unwrap();
        assert_eq!(observed.is_some(), durable);
        assert_eq!(
            s.backend()
                .get_library_object(&owner, "next")
                .await
                .unwrap()
                .is_some(),
            durable
        );
        assert_eq!(
            s.backend().owner_library_bytes(&owner).await.unwrap(),
            if durable { 8 } else { 4 }
        );
        assert_eq!(wal_len(), if durable { frame.len() as u64 } else { prefix });
        let retry = s
            .backend()
            .execute_owner_mutation_with_op(binding.clone(), mutation, 4)
            .await
            .unwrap();
        assert_eq!(retry.replayed, durable);
        if let Some(receipt) = observed {
            assert_eq!(retry.writes, WriteCounts::zero());
            assert_eq!(retry.value, receipt);
            assert_eq!(wal_len(), frame.len() as u64);
        }
        let settled = wal_len();
        drop(s);
        let s = open();
        assert_eq!(s.backend().owner_library_bytes(&owner).await.unwrap(), 8);
        assert_eq!(
            AppPersonalLibrary::new(s.clone())
                .observe_operation("alice", "wal-op", &binding)
                .await
                .unwrap(),
            Some(retry.value)
        );
        assert_eq!(wal_len(), settled);
        s.drain().await.unwrap();
    }
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_wal_write_failure_fences_memory_and_recovers_on_reopen() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("wal-fail");
    let s = AppStorage::open_file(&root, "wal-ns", CAP).unwrap();
    let owner = OwnerScope::new("alice").unwrap();
    let sid = "wal-sess-1";
    let dir_adapter = AppDirectory::new(s.clone());
    dir_adapter
        .create(repair_sample_session("alice", sid, 1))
        .await
        .unwrap();
    let domain = ContentDomain::Session {
        owner: "alice".into(),
        session_id: sid.into(),
    };

    let p1 = b"baseline-payload".to_vec();
    let n1 = HistoryNodeEntry {
        owner: "alice".into(),
        session_id: sid.into(),
        node: Digest32::of_bytes(b"node-1"),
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
        commit_id: "commit-1".into(),
        op_id: None,
        step: 1,
        input_hash: Digest32::of_bytes(b"in-1"),
        expected_rev: 0,
        expected_selected: None,
        node: n1.clone(),
        segments: Vec::new(),
        payload_bytes: p1,
        action: "append".into(),
        travel: None,
        redo_update: RedoUpdate::Keep,
    };
    let first = s.backend().commit_history(c1).await.unwrap();
    assert_eq!(first.value.0.rev, 1);

    // Stage a brand-new payload blob and inject a real WAL append failure.
    let p2 = b"failed-wal-payload-unique-bytes".to_vec();
    let p2_digest = Digest32::of_bytes(&p2);
    let n2 = HistoryNodeEntry {
        owner: "alice".into(),
        session_id: sid.into(),
        node: Digest32::of_bytes(b"node-2"),
        parent_node: Some(n1.node),
        epoch: 1,
        request_head: None,
        kind: HistoryNodeKind::SessionPatch,
        payload: p2_digest,
        header_bytes: b"{}".to_vec(),
        replay_nodes: 2,
        replay_bytes: (n1.replay_bytes + p2.len() as u64),
    };
    let c2 = HistoryCommit {
        owner: "alice".into(),
        session_id: sid.into(),
        commit_id: "commit-2".into(),
        op_id: None,
        step: 2,
        input_hash: Digest32::of_bytes(b"in-2"),
        expected_rev: 1,
        expected_selected: Some(n1.node),
        node: n2.clone(),
        segments: Vec::new(),
        payload_bytes: p2.clone(),
        action: "append".into(),
        travel: None,
        redo_update: RedoUpdate::Keep,
    };
    crate::storage::file::inject_wal_fault(crate::storage::file::WalFault::BeforeOpen);
    let err = s
        .backend()
        .commit_history(c2.clone())
        .await
        .expect_err("WAL failure must fail commit");
    assert!(
        matches!(err, StoreError::Unknown(_)),
        "expected Unknown uncertainty error, got {err:?}"
    );

    // 1. In-memory state must remain untouched at rev=1 with node-2 absent.
    let head_after_fail = JournalPort::get_head(s.backend().as_ref(), &owner, sid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head_after_fail.rev, 1);
    assert_eq!(head_after_fail.selected, Some(n1.node));
    assert!(
        s.backend()
            .get_node(&owner, sid, n2.node)
            .await
            .unwrap()
            .is_none()
    );

    // 2. Subsequent write on the same handle must be refused by needs_recovery fence.
    let fenced = s
        .backend()
        .commit_history(c2.clone())
        .await
        .expect_err("needs_recovery must fence subsequent writes");
    assert!(
        matches!(fenced, StoreError::Unknown(_)),
        "expected fenced Unknown error, got {fenced:?}"
    );

    // 3. Observe staged content blob on disk (may exist unreferenced; no index corruption).
    let staged_blob = s.backend().get_bytes(&domain, p2_digest).await.unwrap();
    assert_eq!(
        staged_blob.as_deref(),
        Some(p2.as_slice()),
        "staged content blob written before WAL fence remains readable/observable as unreferenced blob"
    );

    // Drop all handles without drain (simulating unclean exit after failed WAL), then cold reopen.
    drop(dir_adapter);
    drop(s);
    let reopened = AppStorage::open_file(&root, "wal-ns", CAP).unwrap();
    let head_reopened = JournalPort::get_head(reopened.backend().as_ref(), &owner, sid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head_reopened.rev, 1);
    assert_eq!(head_reopened.selected, Some(n1.node));
    assert!(
        reopened
            .backend()
            .get_node(&owner, sid, n2.node)
            .await
            .unwrap()
            .is_none()
    );
    // Retrying the commit after clean reopen succeeds cleanly.
    let retried = reopened.backend().commit_history(c2).await.unwrap();
    assert!(!retried.replayed);
    assert_eq!(retried.value.0.rev, 2);
    assert_eq!(retried.value.0.selected, Some(n2.node));
    reopened.drain().await.unwrap();
}
