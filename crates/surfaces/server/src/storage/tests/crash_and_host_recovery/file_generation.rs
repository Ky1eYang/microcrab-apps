//! Stop the writer process inside generation publication, while both leases are held.
#![cfg(feature = "storage-file")]

use super::*;
use crate::storage::domain::directory::DirectoryPort;
use crate::storage::file::{CompactFault, FileStorageInstance, inject_compact_exit};
use std::path::Path;

const CHILD_ROOT: &str = "MICROCRAB_TEST_B3_GENERATION_ROOT";
const CHILD_CUT: &str = "MICROCRAB_TEST_B3_GENERATION_CUT";
const CUTS: [(CompactFault, u8); 3] = [
    (CompactFault::BeforeMetaRename, 81),
    (CompactFault::BeforeWalTruncate, 82),
    (CompactFault::AfterWalTruncate, 83),
];
const NS: &str = "generation";
const SID: &str = "root";
const OP: &str = "create";
const COMMIT: &str = "initial-commit";
const RESULT: &[u8] = b"committed result";

fn checkpoint() -> HistoryCommit {
    let payload = b"journal checkpoint";
    HistoryCommit {
        owner: "owner".into(),
        session_id: SID.into(),
        commit_id: COMMIT.into(),
        op_id: Some(OP.into()),
        step: 0,
        input_hash: Digest32::of_bytes(b"checkpoint request"),
        expected_rev: 0,
        expected_selected: None,
        node: HistoryNodeEntry {
            owner: "owner".into(),
            session_id: SID.into(),
            node: Digest32::of_bytes(b"checkpoint id"),
            parent_node: None,
            epoch: 1,
            request_head: None,
            kind: HistoryNodeKind::SessionPatch,
            payload: Digest32::of_bytes(payload),
            header_bytes: b"header".to_vec(),
            replay_nodes: 1,
            replay_bytes: payload.len() as u64,
        },
        segments: Vec::new(),
        payload_bytes: payload.to_vec(),
        action: "append".into(),
        travel: None,
        redo_update: RedoUpdate::Keep,
    }
}

async fn settle(store: &FileStorageInstance) -> CommitOutcome<(SessionDescriptor, OperationEntry)> {
    store
        .settle_session_operation(
            &OwnerScope::new("owner").unwrap(),
            OP,
            1,
            1,
            SessionStateKind::Ready,
            None,
            OperationPhase::Succeeded,
            Some(RESULT.to_vec().into()),
            None,
            Some(COMMIT.into()),
            Some(1),
            20,
        )
        .await
        .unwrap()
}

async fn publish(root: &Path, cut: CompactFault, code: u8) {
    std::fs::create_dir(root).expect("child must start with a new isolated directory");
    let store = FileStorageInstance::open(root, NS, CAP).unwrap();
    let owner = OwnerScope::new("owner").unwrap();
    store
        .admit_session(
            SessionScope {
                owner: owner.owner.clone(),
                root_session: SID.into(),
                session_id: SID.into(),
                parent_session: None,
                project_id: None,
            },
            Some("coding".into()),
            "session".into(),
            Some(b"{}".to_vec()),
            None,
            RequestBinding {
                op_id: OP.into(),
                owner: owner.owner.clone(),
                target_kind: TargetKind::Session,
                session_id: Some(SID.into()),
                subject: None,
                method: "session.create".into(),
                input_hash: Digest32::of_bytes(b"create request"),
            },
            10,
        )
        .await
        .unwrap();
    store
        .init_agent(&owner, SID, "coding".into())
        .await
        .unwrap();
    store
        .admit_message(
            &owner,
            SID,
            "coding",
            "msg".into(),
            Digest32::of_bytes(b"request"),
            b"body",
            None,
        )
        .await
        .unwrap();
    assert_eq!(store.compact_generation().unwrap(), 1);

    // Only the WAL can bring generation 1 from Creating/Queued to Ready/Consumed.
    assert!(!store.commit_history(checkpoint()).await.unwrap().replayed);
    assert!(!settle(&store).await.replayed);
    store.consume_message(&owner, SID, "msg", 1).await.unwrap();
    assert!(root.join("wal.log").metadata().unwrap().len() > 0);
    inject_compact_exit(cut, code);
    store.compact_generation().unwrap();
    panic!("child missed {cut:?}");
}

async fn verify(store: &FileStorageInstance) {
    let owner = OwnerScope::new("owner").unwrap();
    let domain = ContentDomain::Session {
        owner: owner.owner.clone(),
        session_id: SID.into(),
    };
    let session = store.get_session(&owner, SID).await.unwrap().unwrap();
    assert_eq!(
        (session.state, session.rev, session.pending_op),
        (SessionStateKind::Ready, 2, None)
    );
    let op = store.get_operation(&owner, OP).await.unwrap().unwrap();
    assert_eq!((op.phase, op.rev), (OperationPhase::Succeeded, 2));
    assert_eq!(op.settled_commit.as_deref(), Some(COMMIT));
    assert_eq!(
        store
            .get_bytes(&domain, op.result.unwrap())
            .await
            .unwrap()
            .unwrap(),
        RESULT
    );

    let commit = checkpoint();
    let head = JournalPort::get_head(store, &owner, SID)
        .await
        .unwrap()
        .unwrap();
    let witness = store
        .get_commit_witness(&owner, SID, COMMIT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((head.rev, head.selected), (1, Some(commit.node.node)));
    assert_eq!(witness.op_id.as_deref(), Some(OP));
    assert_eq!((witness.target, witness.after_rev), (commit.node.node, 1));
    let node = store
        .get_node(&owner, SID, witness.target)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(node, commit.node);
    assert_eq!(
        store
            .get_bytes(&domain, node.payload)
            .await
            .unwrap()
            .unwrap(),
        commit.payload_bytes
    );
    let inbox = InboxPort::get_head(store, &owner, SID)
        .await
        .unwrap()
        .unwrap();
    let msg = store
        .get_message(&owner, SID, "msg")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((inbox.rev, inbox.next_ordinal), (2, 2));
    assert_eq!(
        (msg.ordinal, msg.receipt_seq, msg.status, msg.carrier),
        (1, 1, InboxStatus::Consumed, None)
    );
}

#[tokio::test]
async fn b3_process_exit_during_file_generation_publication() {
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let requested = std::env::var(CHILD_CUT).unwrap();
        let (cut, code) = CUTS
            .into_iter()
            .find(|(cut, _)| format!("{cut:?}") == requested)
            .unwrap();
        publish(Path::new(&root), cut, code).await;
        panic!("child should exit inside compact_generation");
    }

    for (cut, code) in CUTS {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("store");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--test-threads=1", "--exact",
                "storage::tests::crash_and_host_recovery::file_generation::b3_process_exit_during_file_generation_publication"])
            .env(CHILD_ROOT, &root)
            .env(CHILD_CUT, format!("{cut:?}"))
            .env_remove("MICROCRAB_TEST_POSTGRES_URL")
            .status().unwrap();
        assert_eq!(status.code(), Some(i32::from(code)), "exit at {cut:?}");

        let meta = std::fs::read(root.join("meta.json")).unwrap();
        let generation = serde_json::from_slice::<serde_json::Value>(&meta).unwrap()["generation"]
            .as_u64()
            .unwrap();
        assert_eq!(
            generation,
            if cut == CompactFault::BeforeMetaRename {
                1
            } else {
                2
            }
        );
        for number in [1, 2] {
            assert!(
                root.join(format!("generations/gen-{number}.json"))
                    .is_file()
            );
        }
        let wal = std::fs::read(root.join("wal.log")).unwrap();
        assert_eq!(wal.is_empty(), cut == CompactFault::AfterWalTruncate);
        let reader = FileStorageInstance::open_readonly(&root, NS, CAP).unwrap();
        verify(&reader).await;
        drop(reader);
        assert_eq!(std::fs::read(root.join("meta.json")).unwrap(), meta);
        assert_eq!(std::fs::read(root.join("wal.log")).unwrap(), wal);

        let writer = FileStorageInstance::open(&root, NS, CAP).unwrap();
        verify(&writer).await;
        let replay = writer.commit_history(checkpoint()).await.unwrap();
        assert!(replay.replayed && replay.writes.is_zero_business_write());
        let receipt = settle(&writer).await;
        assert!(receipt.replayed && receipt.writes.is_zero_business_write());
        assert_eq!(writer.wal_bytes_written(), 0);
        assert_eq!(std::fs::read(root.join("wal.log")).unwrap(), wal);
        assert_eq!(writer.compact_generation().unwrap(), generation + 1);
        drop(writer);
        assert_eq!(root.join("wal.log").metadata().unwrap().len(), 0);
        let reader = FileStorageInstance::open_readonly(&root, NS, CAP).unwrap();
        verify(&reader).await;
        eprintln!(
            "B3 exit={code} cut={cut:?} selected={generation} wal_bytes={} replay_wal_bytes=0",
            wal.len()
        );
    }
}
