//! Pause one real fork copy after selecting its source mounts. A second copy,
//! direct mount, overwrite, reader and quota claims run alongside target purge.
use super::{
    AppDirectory, AppStorage, CAP, ContentDomain, Digest32, Directory, OwnerMutation, OwnerScope,
    sample_session,
};
use crate::storage::domain::library::{
    CreateLibraryObject, LibraryLimits, LocalBlobOrigin, MountTargetKind, PersonalLibrary,
    UpdateLibraryObject,
};
use crate::storage::orchestrator::library::{
    AppPersonalLibrary, COPY_MOUNTS_AFTER_READ, build_summary, into_entry,
};
use microcrab_session::Error;
use microcrab_storage::ir::StoreError;
use std::sync::Arc;
use tokio::{sync::Barrier, task::JoinHandle};

const OWNER: &str = "copy-owner";
const SOURCE: &str = "copy-source";
const LIVE: &str = "copy-live";
const RETIRED: &str = "copy-retired";
const OBJECT: &str = "ref_copy_primary_blob";
const SHARED: &str = "ref_copy_sibling_blob";
const SIZE: usize = CAP + 1;
const CLAIM: usize = 64;
const LIMITS: LibraryLimits = LibraryLimits {
    max_object_bytes: SIZE,
    max_user_bytes: (2 * SIZE + CLAIM) as u64,
    max_user_entries: 4,
};

fn blob(id: &str, data: Vec<u8>) -> CreateLibraryObject {
    CreateLibraryObject::LocalBlob {
        id: Some(id.into()),
        title: id.into(),
        media_type: "application/octet-stream".into(),
        data,
        origin: LocalBlobOrigin::Upload,
        origin_execution_id: None,
    }
}

// The outer matrix uses a current-thread runtime. Give synchronous File
// contenders independent workers as well as the same start barrier as SQL.
fn start<T: Send + 'static>(
    ready: &Arc<Barrier>,
    work: impl Future<Output = T> + Send + 'static,
) -> JoinHandle<T> {
    let ready = ready.clone();
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        runtime.block_on(async move {
            ready.wait().await;
            work.await
        })
    })
}

async fn claim(store: AppStorage, id: &'static str, byte: u8) -> (&'static str, u8, bool) {
    let (summary, bytes) = build_summary(blob(id, vec![byte; CLAIM]), None).unwrap();
    let digest = bytes.as_deref().map(Digest32::of_bytes);
    let request = OwnerMutation::LibraryCreate {
        entry: into_entry(OWNER, &summary, digest).unwrap(),
        bytes,
        max_user_entries: LIMITS.max_user_entries,
        max_user_bytes: LIMITS.max_user_bytes,
        session_mount: Some(LIVE.into()),
        project_mount: None,
    };
    let binding = request.canonical_binding(id, OWNER).unwrap();
    let won = match store
        .backend()
        .execute_owner_mutation_with_op(binding, request, 112)
        .await
    {
        Ok(out) => {
            assert!(!out.replayed);
            assert_eq!(out.value.object_id, id);
            true
        }
        Err(StoreError::ExhaustedBudget(_)) => false,
        Err(err) => panic!("unexpected quota contender error: {err:?}"),
    };
    (id, byte, won)
}

pub(super) async fn verify(store: &AppStorage, label: &str) {
    let dir = AppDirectory::new(store.clone());
    for sid in [SOURCE, LIVE, RETIRED] {
        dir.create(sample_session(OWNER, sid, 1)).await.unwrap();
    }
    let db = store.backend();
    let library = AppPersonalLibrary::new(store.clone());
    let owner = OwnerScope::new(OWNER).unwrap();
    let domain = ContentDomain::OwnerLibrary {
        owner: OWNER.into(),
    };
    let old = vec![41; SIZE];
    let new = vec![42; SIZE];
    let old_hash = Digest32::of_bytes(&old);
    let new_hash = Digest32::of_bytes(&new);
    // A project and a retiring Session intentionally share a target ID.
    let record = library
        .create(
            OWNER,
            LIMITS,
            blob(OBJECT, old.clone()),
            Some(SOURCE),
            Some(RETIRED),
        )
        .await
        .unwrap();
    library
        .create(OWNER, LIMITS, blob(SHARED, old.clone()), Some(SOURCE), None)
        .await
        .unwrap();
    let mount = OwnerMutation::LibraryMount {
        object_id: OBJECT.into(),
        target_kind: "session".into(),
        target_id: RETIRED.into(),
        mount: true,
    };
    let binding = mount
        .canonical_binding("copy-original-mount", OWNER)
        .unwrap();
    let first = db
        .execute_owner_mutation_with_op(binding.clone(), mount.clone(), 110)
        .await
        .unwrap();
    assert!(!first.replayed);
    assert_eq!(
        library
            .list_session_mounts(OWNER, RETIRED)
            .await
            .unwrap()
            .len(),
        1
    );

    let gate = Arc::new(Barrier::new(2));
    let stale = COPY_MOUNTS_AFTER_READ.scope(
        gate.clone(),
        library.copy_session_mounts(OWNER, SOURCE, RETIRED),
    );
    tokio::pin!(stale);
    tokio::select! {
        result = &mut stale => panic!("copy exited before source selection: {result:?}"),
        _ = gate.wait() => {}
    }
    let ready = Arc::new(Barrier::new(8));
    let copier = library.clone();
    let copy = start(&ready, async move {
        copier.copy_session_mounts(OWNER, SOURCE, LIVE).await
    });
    let direct = library.clone();
    let attach = start(&ready, async move {
        direct.mount_session(OWNER, OBJECT, LIVE).await
    });
    let competing = library.clone();
    let raced_mount = start(&ready, async move {
        competing.mount_session(OWNER, SHARED, RETIRED).await
    });
    let reader = library.clone();
    let read = start(&ready, async move { reader.read_blob(OWNER, OBJECT).await });
    let writer = library.clone();
    let update = UpdateLibraryObject {
        expected_revision: Some(record.summary.revision),
        data: Some(new.clone()),
        ..Default::default()
    };
    let overwrite = start(&ready, async move {
        writer.update(OWNER, LIMITS, OBJECT, update).await
    });
    let (backend, scope) = (db.clone(), owner.clone());
    let retire = start(&ready, async move {
        backend
            .retire_directory_session(&scope, RETIRED, 1, 120)
            .await
            .unwrap();
        backend.purge_retired_root(&scope, RETIRED).await.unwrap();
    });
    let a = start(&ready, claim(store.clone(), "ref_copy_quota_slot_a", 43));
    let b = start(&ready, claim(store.clone(), "ref_copy_quota_slot_b", 44));
    retire.await.unwrap();
    let (_, stale_result) = tokio::join!(gate.wait(), stale);
    let retired = |err: Error| matches!(err, Error::Protocol(reason) if reason.to_string().contains(" retired"));
    assert!(retired(stale_result.unwrap_err()));
    // A fresh edge either commits before retirement and is purged or fails
    // at the target fence. There was no prior SHARED mount on this target.
    match raced_mount.await.unwrap() {
        Ok(inserted) => assert!(inserted),
        Err(err) => assert!(retired(err)),
    }
    copy.await.unwrap().unwrap();
    attach.await.unwrap().unwrap();
    let updated = overwrite.await.unwrap().unwrap();
    let observed = read.await.unwrap().unwrap().unwrap();
    assert!(
        observed == old || observed == new,
        "{label} mixed library revisions"
    );
    let mut claims = [a.await.unwrap(), b.await.unwrap()];
    claims.sort_by_key(|(_, _, won)| *won);
    let [(loser, lost_byte, false), (winner, won_byte, true)] = claims else {
        panic!("{label} expected one winner for the last {CLAIM} bytes");
    };
    assert!(db.get_operation(&owner, loser).await.unwrap().is_none());
    assert!(db.get_operation(&owner, winner).await.unwrap().is_some());
    assert!(
        db.get_bytes(&domain, Digest32::of_bytes(&[lost_byte; CLAIM]))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        library.read_blob(OWNER, winner).await.unwrap(),
        Some(vec![won_byte; CLAIM])
    );
    let quota = library.quota(OWNER, LIMITS).await.unwrap();
    assert_eq!(
        (quota.object_count, quota.used_bytes),
        (3, LIMITS.max_user_bytes)
    );

    let replay = db
        .execute_owner_mutation_with_op(binding, mount, 121)
        .await
        .unwrap();
    assert!(replay.replayed && replay.writes.is_zero_business_write());
    assert_eq!(replay.value, first.value);
    library
        .copy_session_mounts(OWNER, SOURCE, LIVE)
        .await
        .unwrap();
    let rows = db.list_library_mounts(&owner).await.unwrap();
    let mut edges: Vec<_> = rows
        .iter()
        .map(|m| {
            (
                match m.target_kind {
                    MountTargetKind::Session => "session",
                    MountTargetKind::Project => "project",
                },
                m.target_id.as_str(),
                m.object_id.as_str(),
            )
        })
        .collect();
    edges.sort_unstable();
    let mut expected = [
        ("session", SOURCE, OBJECT),
        ("session", SOURCE, SHARED),
        ("session", LIVE, OBJECT),
        ("session", LIVE, SHARED),
        ("session", LIVE, winner),
        ("project", RETIRED, OBJECT),
    ];
    expected.sort_unstable();
    assert_eq!(edges, expected);
    assert!(
        library
            .list_session_mounts(OWNER, LIVE)
            .await
            .unwrap()
            .contains(&updated.summary)
    );
    assert_eq!(
        library.read_blob(OWNER, OBJECT).await.unwrap().as_deref(),
        Some(new.as_slice())
    );
    assert_eq!(
        library.read_blob(OWNER, SHARED).await.unwrap().as_deref(),
        Some(old.as_slice())
    );
    for digest in [old_hash, new_hash] {
        assert_eq!(db.chunk_count(&domain, digest).await.unwrap(), Some(2));
        assert!(!db.collect_library_content(&owner, digest).await.unwrap());
    }
    drop(observed);
    db.retire_directory_session(&owner, SOURCE, 1, 130)
        .await
        .unwrap();
    db.purge_retired_root(&owner, SOURCE).await.unwrap();
    assert_eq!(
        library
            .list_session_mounts(OWNER, LIVE)
            .await
            .unwrap()
            .len(),
        3
    );
    assert!(library.delete(OWNER, SHARED).await.unwrap());
    assert!(db.collect_library_content(&owner, old_hash).await.unwrap());
    assert_eq!(db.chunk_count(&domain, old_hash).await.unwrap(), None);
    assert_eq!(library.read_blob(OWNER, OBJECT).await.unwrap(), Some(new));
    assert!(library.delete(OWNER, OBJECT).await.unwrap());
    assert!(library.delete(OWNER, winner).await.unwrap());
    assert!(db.list_library_mounts(&owner).await.unwrap().is_empty());
    assert_eq!(db.owner_library_bytes(&owner).await.unwrap(), 0);
    for digest in [new_hash, Digest32::of_bytes(&[won_byte; CLAIM])] {
        assert!(db.collect_library_content(&owner, digest).await.unwrap());
        assert!(db.get_bytes(&domain, digest).await.unwrap().is_none());
    }
    eprintln!(
        "[S5] backend={label} fork_copy_live=1 stale_copy_rejected=1 retired_mount_replays=1 quota_winners=1 released_contents=3 dangling_mounts=0"
    );
}
