//! Exercise the same committed inputs before and after the independent
//! SQL mutation guards or File byte and modification-time snapshot.
use super::*;
use crate::storage::orchestrator::receipts::OwnerMutation;
use microcrab_storage::display::DisplayGraph;

const LIBRARY_ID: &str = "replay-library-item";
const BODY: &[u8] = b"immutable library body";
const TEAM: &str = "replay-team";

pub(super) struct Receipts {
    owners: Vec<(RequestBinding, OwnerMutation, OperationEntry)>,
    records: Vec<ArchiveRecord>,
    head: StreamHeadEntry,
    blocks: Vec<DisplayBlockEntry>,
    links: Vec<DisplayLinkEntry>,
}

fn config(expected_rev: u64, value: &[u8]) -> OwnerMutation {
    OwnerMutation::ConfigurationCas {
        kind: "prefs".into(),
        target: "main".into(),
        expected_rev,
        deleted: false,
        value_bytes: Some(value.to_vec()),
    }
}

fn mutations() -> [(&'static str, OwnerMutation); 3] {
    let library = OwnerMutation::LibraryCreate {
        entry: LibraryObjectEntry {
            owner: OWNER.into(),
            object_id: LIBRARY_ID.into(),
            revision: "1_created".into(),
            digest: Some(Digest32::of_bytes(BODY)),
            title: LIBRARY_ID.into(),
            media_type: "text/plain".into(),
            logical_bytes: BODY.len() as u64,
            metadata_bytes: b"{}".to_vec(),
            created_ms: 20,
            updated_ms: 20,
        },
        bytes: Some(BODY.to_vec()),
        max_user_entries: 1,
        max_user_bytes: BODY.len() as u64,
        session_mount: Some(SID.into()),
        project_mount: None,
    };
    let team = OwnerMutation::TeamworkPut {
        entry: TeamworkEntry {
            owner: OWNER.into(),
            team_id: TEAM.into(),
            team_session_id: SID.into(),
            project_id: "replay-project".into(),
            rev: 1,
            name: TEAM.into(),
            description: "team receipt".into(),
            members_bytes: b"[]".to_vec(),
            created_ms: 20,
            updated_ms: 20,
        },
        expected_rev: 0,
        speakers: None,
        request_hash: None,
    };
    [
        ("owner-config", config(0, b"1")),
        ("owner-library", library),
        ("owner-team", team),
    ]
}

pub(super) async fn seed(s: &AppStorage) -> Receipts {
    let db = s.backend();
    let mut owners = Vec::new();
    for (op, mutation) in mutations() {
        let binding = mutation.canonical_binding(op, OWNER).unwrap();
        let out = db
            .execute_owner_mutation_with_op(binding.clone(), mutation.clone(), 20)
            .await
            .unwrap();
        assert!(!out.replayed && !out.writes.is_zero_business_write());
        let entry = db.get_operation(&owner(), op).await.unwrap().unwrap();
        assert_eq!(entry.binding, binding);
        assert_eq!(entry.owner_receipt, Some(out.value));
        owners.push((binding, mutation, entry));
    }
    // Replaying the old receipt must neither roll back a later CAS nor
    // recreate a mount which has since been explicitly released.
    let newer = config(1, b"2");
    let binding = newer
        .canonical_binding("owner-config-newer", OWNER)
        .unwrap();
    let out = db
        .execute_owner_mutation_with_op(binding, newer, 21)
        .await
        .unwrap();
    assert_eq!(out.value.committed_rev, 2);
    let release = db
        .unmount_library(&owner(), MountTargetKind::Session, SID, LIBRARY_ID)
        .await
        .unwrap();
    assert!(release.value && !release.replayed);

    let runner = s.clone();
    let records = {
        let scope = DisplayScope::new(OWNER, SID, SID);
        let provider = DisplayArchive::new(runner.runtime_port(), scope.clone());
        let mut graph = DisplayGraph::empty(scope);
        let mut writer = provider.open().await.unwrap();
        let mut follower = provider.open().await.unwrap();
        let mut records = Vec::new();
        for event in [
            json!({"phase": "started"}),
            json!({"phase": "text_delta", "text": "first", "payload": {"body": "x".repeat(4096)}}),
            json!({"phase": "text_delta", "text": "next"}),
        ] {
            let mut record = ArchiveRecord {
                sequence: graph.high_water + 1,
                attempt_id: "guarded-attempt".into(),
                event,
            };
            graph.decorate(&mut record, 22).unwrap();
            writer.append(graph.high_water, &record).await.unwrap();
            graph.apply(&record).unwrap();
            records.push(record);
            // This follower planned against the previous durable head.
            follower
                .append(graph.high_water - 1, records.last().unwrap())
                .await
                .unwrap();
            // A replay of the first event must never rewind the writer.
            writer.append(0, &records[0]).await.unwrap();
        }
        assert_eq!(graph.blocks.len(), 1);
        records
    };
    let key = StreamKey {
        owner: OWNER.into(),
        session_id: SID.into(),
        kind: StreamKind::Display,
        ledger: String::new(),
    };
    let head = StreamPort::get_head(db.as_ref(), &key)
        .await
        .unwrap()
        .unwrap();
    let blocks = db.list_display_blocks(&owner(), SID).await.unwrap();
    let links = db.list_display_links(&owner(), SID).await.unwrap();
    assert_eq!((head.seq, blocks.len(), links.len()), (3, 1, 1));
    assert_eq!(blocks[0].content_bytes, 9);
    Receipts {
        owners,
        records,
        head,
        blocks,
        links,
    }
}

pub(super) async fn verify(s: &AppStorage, label: &str, expected: Receipts) {
    let db = s.backend();
    for (binding, mutation, operation) in expected.owners {
        let original = operation.owner_receipt.as_ref().unwrap();
        for _ in 0..CONTENDERS {
            let replay = db
                .execute_owner_mutation_with_op(binding.clone(), mutation.clone(), 30)
                .await
                .unwrap();
            assert!(replay.replayed && replay.writes.is_zero_business_write());
            assert_eq!(&replay.value, original);
        }
        let mut tasks = JoinSet::new();
        let barrier = Arc::new(Barrier::new(CONTENDERS));
        for _ in 0..CONTENDERS {
            let (db, barrier) = (db.clone(), barrier.clone());
            let (binding, mutation) = (binding.clone(), mutation.clone());
            tasks.spawn(async move {
                barrier.wait().await;
                db.execute_owner_mutation_with_op(binding, mutation, 31)
                    .await
                    .unwrap()
            });
        }
        while let Some(task) = tasks.join_next().await {
            let replay = task.unwrap();
            assert!(replay.replayed && replay.writes.is_zero_business_write());
            assert_eq!(&replay.value, original);
        }
        let mut changed = mutation;
        match &mut changed {
            OwnerMutation::ConfigurationCas { value_bytes, .. } => {
                *value_bytes = Some(b"3".to_vec())
            }
            OwnerMutation::LibraryCreate { session_mount, .. } => *session_mount = None,
            OwnerMutation::TeamworkPut { entry, .. } => entry.project_id.push_str("-changed"),
            _ => unreachable!("only the three seeded owner requests are replayed"),
        }
        let other = changed.canonical_binding(&binding.op_id, OWNER).unwrap();
        assert_ne!(other.input_hash, binding.input_hash);
        assert!(matches!(
            db.execute_owner_mutation_with_op(other, changed, 32).await,
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(
            db.get_operation(&owner(), &binding.op_id)
                .await
                .unwrap()
                .unwrap(),
            operation
        );
    }
    let current = db
        .get_configuration(&owner(), "prefs", "main")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((current.rev, current.value_bytes), (2, Some(b"2".to_vec())));
    assert_eq!(
        db.owner_library_bytes(&owner()).await.unwrap(),
        BODY.len() as u64
    );
    assert_eq!(
        db.read_library_blob(&owner(), LIBRARY_ID)
            .await
            .unwrap()
            .as_deref(),
        Some(BODY)
    );
    assert!(db.list_library_mounts(&owner()).await.unwrap().is_empty());
    let team = db.get_teamwork(&owner(), TEAM).await.unwrap().unwrap();
    assert_eq!((team.rev, team.project_id.as_str()), (1, "replay-project"));

    // Also check the backend path taken by a writer that opened before
    // the winning commit. Supply the real envelope, segment and graph.
    let last = &expected.records[2];
    let event = db
        .read_events(&expected.head.key, last.sequence - 1, 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let digest = Digest32::of_bytes(&serde_json::to_vec(last).unwrap());
    let envelope = db
        .get_bytes(&domain(SID), event.body)
        .await
        .unwrap()
        .unwrap();
    let meta = db
        .get_bytes(&domain(SID), expected.head.checkpoint.unwrap())
        .await
        .unwrap()
        .unwrap();
    let out = db
        .append_segmented_event(SegmentedEvent {
            key: expected.head.key.clone(),
            expected_seq: last.sequence - 1,
            origin: format!("display:{}:{}", last.attempt_id, digest.to_hex()),
            input_hash: digest,
            envelope_bytes: &envelope,
            extra_blobs: vec![last.event["text"].as_str().unwrap().as_bytes().to_vec()],
            occurred_ms: event.occurred_ms,
            details: EventDetails::Display {
                attempt: Some(last.attempt_id.clone()),
                blocks: expected.blocks.clone(),
                links: Vec::new(),
                checkpoint: Some(meta),
            },
        })
        .await
        .unwrap();
    assert!(out.replayed && out.writes.is_zero_business_write());
    assert_eq!(out.value, (expected.head.clone(), event));

    let runner = s.clone();
    let records = expected.records;
    {
        let provider =
            DisplayArchive::new(runner.runtime_port(), DisplayScope::new(OWNER, SID, SID));
        let mut store = provider.open().await.unwrap();
        for record in records.iter().rev() {
            store.append(record.sequence - 1, record).await.unwrap();
        }
        let mut changed = records[1].clone();
        changed.event["text"] = json!("wrong");
        assert!(store.append(1, &changed).await.is_err());
        let page = provider.query(0, None, 2).await.unwrap().unwrap();
        assert_eq!((page.high_water, page.next_cursor), (3, Some(2)));
        assert_eq!(page.records, records[..2]);
        let tail = provider.query(2, Some(3), 2).await.unwrap().unwrap();
        assert_eq!(tail.next_cursor, None);
        assert_eq!(tail.records, records[2..]);
    }
    assert_eq!(
        StreamPort::get_head(db.as_ref(), &expected.head.key)
            .await
            .unwrap(),
        Some(expected.head)
    );
    assert_eq!(
        db.list_display_blocks(&owner(), SID).await.unwrap(),
        expected.blocks
    );
    assert_eq!(
        db.list_display_links(&owner(), SID).await.unwrap(),
        expected.links
    );
    eprintln!(
        "[S5] backend={label} owner_requests=3 sequential_each={CONTENDERS} concurrent_each={CONTENDERS} changed_conflicts=3 display_replays=3 graph_unchanged=true"
    );
}
