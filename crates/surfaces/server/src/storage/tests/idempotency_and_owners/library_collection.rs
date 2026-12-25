//! Authorize reclamation only after the final library reference has gone.
use super::{
    AppDirectory, AppStorage, CAP, ContentDomain, Digest32, Directory, LibraryObjectEntry,
    OwnerScope, sample_session,
};
use crate::storage::orchestrator::receipts::OwnerMutation;

mod fork;

fn entry(owner: &OwnerScope, id: &str, body: &[u8]) -> LibraryObjectEntry {
    LibraryObjectEntry {
        owner: owner.owner.clone(),
        object_id: id.into(),
        revision: "1_created".into(),
        title: id.into(),
        media_type: "application/octet-stream".into(),
        logical_bytes: body.len() as u64,
        digest: Some(Digest32::of_bytes(body)),
        metadata_bytes: b"{}".to_vec(),
        created_ms: 100,
        updated_ms: 100,
    }
}

pub(super) async fn verify(store: &AppStorage, label: &str) {
    verify_mount_fences(store).await;
    fork::verify(store, label).await;
    let db = store.backend();
    let owner = OwnerScope::new("collect-a").unwrap();
    let other = OwnerScope::new("collect-b").unwrap();
    let domain = ContentDomain::OwnerLibrary {
        owner: owner.owner.clone(),
    };
    let session = ContentDomain::Session {
        owner: owner.owner.clone(),
        session_id: "collect-session".into(),
    };
    AppDirectory::new(store.clone())
        .create(sample_session(&owner.owner, "collect-session", 1))
        .await
        .unwrap();
    let body = vec![77; CAP + 1];
    let digest = Digest32::of_bytes(&body);
    let quota = 4 * CAP as u64;
    db.put_bytes(&session, &body).await.unwrap();
    db.put_library_object(entry(&other, "one", &body), Some(&body), quota)
        .await
        .unwrap();
    let create = OwnerMutation::LibraryCreate {
        entry: entry(&owner, "one", &body),
        bytes: Some(body.clone()),
        max_user_entries: 4,
        max_user_bytes: quota,
        session_mount: Some("collect-session".into()),
        project_mount: None,
    };
    let binding = create
        .canonical_binding("collect-create", &owner.owner)
        .unwrap();
    let first = db
        .execute_owner_mutation_with_op(binding.clone(), create.clone(), 100)
        .await
        .unwrap();
    let second = db
        .put_library_object(entry(&owner, "two", &body), Some(&body), quota)
        .await
        .unwrap();
    assert_eq!(second.writes.content_manifests_added, 0);
    assert_eq!(db.chunk_count(&domain, digest).await.unwrap(), Some(2));
    assert!(!db.collect_library_content(&owner, digest).await.unwrap());
    assert!(db.delete_library_object(&owner, "one").await.unwrap().value);
    assert!(!db.collect_library_content(&owner, digest).await.unwrap());
    assert_eq!(db.read_library_blob(&owner, "one").await.unwrap(), None);
    assert!(
        db.read_library_blob(&owner, "two")
            .await
            .unwrap()
            .as_deref()
            == Some(body.as_slice())
    );

    // An overlapping observer may see either committed revision. It must not
    // observe missing bytes or mix the previous digest with a new body.
    let mut next = entry(&owner, "two", &[]);
    next.revision = "2_updated".into();
    let (observed, collected) = tokio::join!(db.read_library_blob(&owner, "two"), async {
        db.cas_library_object(next, Some(&[]), quota, "1_created")
            .await
            .unwrap();
        db.collect_library_content(&owner, digest).await.unwrap()
    });
    let observed = observed.unwrap().expect("object remains published");
    assert!(
        observed == body || observed.is_empty(),
        "{label} mixed revisions"
    );
    assert!(collected);
    assert!(!db.collect_library_content(&owner, digest).await.unwrap());
    assert!(db.get_bytes(&domain, digest).await.unwrap().is_none());
    assert_eq!(db.chunk_count(&domain, digest).await.unwrap(), None);
    assert_eq!(
        db.read_library_blob(&owner, "two").await.unwrap(),
        Some(vec![])
    );
    assert_eq!(db.owner_library_bytes(&owner).await.unwrap(), 0);
    assert!(db.get_bytes(&session, digest).await.unwrap().as_deref() == Some(body.as_slice()));
    assert!(
        db.read_library_blob(&other, "one")
            .await
            .unwrap()
            .as_deref()
            == Some(body.as_slice())
    );
    assert!(!db.collect_library_content(&other, digest).await.unwrap());
    assert!(
        db.put_library_object(entry(&owner, "stale", &body), None, quota)
            .await
            .is_err()
    );
    let replay = db
        .execute_owner_mutation_with_op(binding, create, 101)
        .await
        .unwrap();
    assert!(replay.replayed && replay.writes.is_zero_business_write());
    assert_eq!(replay.value, first.value);
    assert!(db.get_bytes(&domain, digest).await.unwrap().is_none());
    assert_eq!(db.owner_library_bytes(&owner).await.unwrap(), 0);
    eprintln!(
        "[S5] backend={label} library_shared=2 collected_after_release=1 stale_replay_writes=0 other_owner_and_session_intact=true"
    );
}

// A caller may validate a target before another task retires it. Recheck the
// persisted state at the write boundary, but still honor a prior receipt.
async fn verify_mount_fences(store: &AppStorage) {
    use super::{LibraryMountEntry, MountTargetKind, StoreError, WriteCounts};
    let db = store.backend();
    let owner = OwnerScope::new("mount-fence").unwrap();
    let own = owner.owner.as_str();
    let sid = "mount-target";
    let dir = AppDirectory::new(store.clone());
    dir.create(sample_session(own, sid, 1)).await.unwrap();
    dir.create(sample_session("mount-other", "foreign-target", 1))
        .await
        .unwrap();
    let direct = LibraryMountEntry {
        owner: own.into(),
        target_kind: MountTargetKind::Session,
        target_id: sid.into(),
        object_id: "obj".into(),
    };
    assert!(matches!(
        db.mount_library(direct.clone()).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(db.list_library_mounts(&owner).await.unwrap().is_empty());
    db.put_library_object(entry(&owner, "obj", b"keep"), Some(b"keep"), 128)
        .await
        .unwrap();
    assert!(matches!(
        db.mount_library(LibraryMountEntry {
            target_id: "foreign-target".into(),
            ..direct.clone()
        })
        .await,
        Err(StoreError::DeniedScope(_))
    ));
    let mount = OwnerMutation::LibraryMount {
        object_id: "obj".into(),
        target_kind: "session".into(),
        target_id: sid.into(),
        mount: true,
    };
    let old = mount.canonical_binding("fence-original", own).unwrap();
    let first = db
        .execute_owner_mutation_with_op(old.clone(), mount.clone(), 110)
        .await
        .unwrap();
    assert_eq!(db.list_library_mounts(&owner).await.unwrap().len(), 1);
    db.retire_directory_session(&owner, sid, 1, 120)
        .await
        .unwrap();
    db.purge_retired_root(&owner, sid).await.unwrap();
    let replay = db
        .execute_owner_mutation_with_op(old, mount.clone(), 121)
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.writes, WriteCounts::zero());
    assert_eq!(replay.value, first.value);
    assert!(matches!(
        db.mount_library(direct).await,
        Err(StoreError::SessionRetired(_))
    ));
    let create = entry(&owner, "new", b"reject");
    assert!(matches!(
        db.create_library_object_with_mounts(
            create.clone(),
            Some(b"reject"),
            8,
            128,
            Some(sid),
            Some("also-reject")
        )
        .await,
        Err(StoreError::SessionRetired(_))
    ));
    for (op_id, mutation) in [
        ("fence-new-mount", mount),
        (
            "fence-new-create",
            OwnerMutation::LibraryCreate {
                entry: create,
                bytes: Some(b"reject".to_vec()),
                max_user_entries: 8,
                max_user_bytes: 128,
                session_mount: Some(sid.into()),
                project_mount: Some("also-reject".into()),
            },
        ),
    ] {
        let binding = mutation.canonical_binding(op_id, own).unwrap();
        assert!(matches!(
            db.execute_owner_mutation_with_op(binding, mutation, 130)
                .await,
            Err(StoreError::SessionRetired(_))
        ));
        assert!(db.get_operation(&owner, op_id).await.unwrap().is_none());
    }
    assert!(db.list_library_mounts(&owner).await.unwrap().is_empty());
    assert!(
        db.get_library_object(&owner, "new")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(db.owner_library_bytes(&owner).await.unwrap(), 4);
    assert!(
        db.get_bytes(
            &ContentDomain::OwnerLibrary { owner: own.into() },
            Digest32::of_bytes(b"reject")
        )
        .await
        .unwrap()
        .is_none()
    );
}

#[cfg(feature = "storage-file")]
#[test]
fn incompatible_meta_does_not_create_lease_files() {
    use super::StoreError;
    use std::fs;
    let owned = tempfile::tempdir().unwrap();
    drop(AppStorage::open_file(owned.path(), "expected", CAP).unwrap());
    let foreign = tempfile::tempdir().unwrap();
    let meta = foreign.path().join("meta.json");
    fs::copy(owned.path().join("meta.json"), &meta).unwrap();
    let bytes = fs::read(&meta).unwrap();
    assert!(matches!(
        AppStorage::open_file(foreign.path(), "other", CAP),
        Err(StoreError::DeniedScope(_))
    ));
    assert_eq!(fs::read(&meta).unwrap(), bytes);
    assert_eq!(fs::read_dir(foreign.path()).unwrap().count(), 1);
    fs::write(&meta, b"{}").unwrap();
    assert!(matches!(
        AppStorage::open_file(foreign.path(), "expected", CAP),
        Err(StoreError::Unsupported(_))
    ));
    assert_eq!(fs::read(&meta).unwrap(), b"{}");
    assert_eq!(fs::read_dir(foreign.path()).unwrap().count(), 1);
}

#[cfg(feature = "storage-file")]
#[tokio::test]
async fn file_readonly_snapshot_prevents_reclamation_and_writer_lease_is_exclusive() {
    use super::StoreError;
    let dir = tempfile::tempdir().unwrap();
    let open = || AppStorage::open_file(dir.path(), "pinned-library", CAP);
    let owner = OwnerScope::new("pinned").unwrap();
    let body = b"pinned snapshot";
    let digest = Digest32::of_bytes(body);
    let writer = open().unwrap();
    assert!(matches!(open(), Err(StoreError::Unavailable(_))));
    writer
        .backend()
        .put_library_object(entry(&owner, "obj", body), Some(body), 1000)
        .await
        .unwrap();
    let reader = AppStorage::open_file_readonly(dir.path(), "pinned-library", CAP).unwrap();
    writer
        .backend()
        .delete_library_object(&owner, "obj")
        .await
        .unwrap();
    assert!(matches!(
        writer
            .backend()
            .collect_library_content(&owner, digest)
            .await,
        Err(StoreError::Pending(_))
    ));
    assert!(matches!(
        reader
            .backend()
            .collect_library_content(&owner, digest)
            .await,
        Err(StoreError::DeniedScope(_))
    ));
    assert_eq!(
        reader
            .backend()
            .read_library_blob(&owner, "obj")
            .await
            .unwrap(),
        Some(body.to_vec())
    );
    drop(reader);
    drop(writer);
    let writer = open().unwrap();
    assert!(
        writer
            .backend()
            .collect_library_content(&owner, digest)
            .await
            .unwrap()
    );
    drop(writer);
    let reopened = open().unwrap();
    assert!(
        !reopened
            .backend()
            .collect_library_content(&owner, digest)
            .await
            .unwrap()
    );
    assert!(
        reopened
            .backend()
            .read_library_blob(&owner, "obj")
            .await
            .unwrap()
            .is_none()
    );
}
