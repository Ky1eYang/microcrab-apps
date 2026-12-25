//! PostgreSQL owner locking for project set replacement and direct quota debits.
use super::*;
use crate::storage::orchestrator::receipts::OwnerMutation;
use tokio::time::{Duration, sleep, timeout};
use tokio_postgres::Client;

const LIBRARY: &str = "quota-race-owner";
const TARGET: &str = "remove-me";
const SIBLING: &str = "retain-me";
const PROJECT: &str = "quota-race-project";

async fn release_when_blocked(admin: &Client, schema: &str, scenario: &str) {
    let waits = format!(
        "SELECT count(DISTINCT holder.pid) FROM pg_catalog.pg_locks holder
         JOIN pg_catalog.pg_locks waiter ON waiter.pid=holder.pid
         WHERE holder.relation='{schema}.store_meta'::regclass
           AND holder.granted AND NOT waiter.granted"
    );
    let overlap = timeout(Duration::from_secs(10), async {
        while admin.query_one(&waits, &[]).await?.get::<_, i64>(0) < 2 {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, tokio_postgres::Error>(())
    })
    .await;
    admin.batch_execute("ROLLBACK").await.unwrap();
    overlap.expect(scenario).unwrap();
}

async fn simultaneous_replacements(
    s: &AppStorage,
    admin: &Client,
    schema: &str,
    scope: &OwnerScope,
) {
    assert!(
        s.backend()
            .list_library_mounts(scope)
            .await
            .unwrap()
            .is_empty()
    );
    // SHARE permits both stale reads in the unfenced implementation, but
    // blocks INSERT. With the fix only one request can observe the empty set.
    admin
        .batch_execute(&format!(
            "BEGIN; LOCK TABLE {schema}.library_mounts IN SHARE MODE"
        ))
        .await
        .unwrap();
    let start = Arc::new(Barrier::new(2));
    let mut tasks = JoinSet::new();
    for id in [TARGET, SIBLING] {
        let mutation = OwnerMutation::ProjectReferencesSet {
            project_id: PROJECT.into(),
            ref_ids: vec![id.into()],
        };
        let binding = mutation
            .canonical_binding(&format!("replace-{id}"), LIBRARY)
            .unwrap();
        let (s, start) = (s.clone(), start.clone());
        tasks.spawn(async move {
            start.wait().await;
            let outcome = s
                .backend()
                .execute_owner_mutation_with_op(binding.clone(), mutation.clone(), 11)
                .await
                .unwrap();
            (id, binding, mutation, outcome)
        });
    }
    release_when_blocked(admin, schema, "two overlapping project replacements").await;
    let mut receipts = Vec::new();
    while let Some(task) = tasks.join_next().await {
        let (id, binding, mutation, outcome) = task.unwrap();
        assert!(!outcome.replayed);
        assert_eq!(outcome.value.object_id, PROJECT);
        receipts.push((id, binding, mutation, outcome));
    }
    // The second committed request removes the first request's single mount.
    // Task completion order and lock acquisition order need not coincide.
    receipts.sort_by_key(|(_, _, _, out)| out.writes.rows_deleted);
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[0].3.writes.rows_deleted, 0);
    assert_eq!(receipts[1].3.writes.rows_deleted, 1);
    let mounts = s.backend().list_library_mounts(scope).await.unwrap();
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].target_kind, MountTargetKind::Project);
    assert_eq!(mounts[0].target_id, PROJECT);
    assert_eq!(mounts[0].object_id, receipts[1].0);
    for (_, binding, mutation, original) in receipts {
        let replay = s
            .backend()
            .execute_owner_mutation_with_op(binding, mutation, 12)
            .await
            .unwrap();
        assert!(replay.replayed && replay.writes.is_zero_business_write());
        assert_eq!(replay.value, original.value);
        assert_eq!(
            s.backend().list_library_mounts(scope).await.unwrap(),
            mounts
        );
    }
    let cleared = s
        .backend()
        .unmount_library(
            scope,
            MountTargetKind::Project,
            PROJECT,
            &mounts[0].object_id,
        )
        .await
        .unwrap();
    assert!(cleared.value && !cleared.replayed);
    eprintln!("[S5] backend=postgres project_replacements=2 final_mounts=1 write_free_replays=2");
}

pub(super) async fn simultaneous_deletes(s: &AppStorage, admin: &Client, schema: &str) {
    let scope = OwnerScope::new(LIBRARY).unwrap();
    let missing = s
        .backend()
        .delete_library_object(&scope, TARGET)
        .await
        .unwrap();
    assert!(!missing.value && missing.replayed && missing.writes.is_zero_business_write());

    let target = b"remove".as_slice();
    let sibling = b"untouched sibling".as_slice();
    let total = (target.len() + sibling.len()) as u64;
    for (id, bytes) in [(TARGET, target), (SIBLING, sibling)] {
        let entry = LibraryObjectEntry {
            owner: LIBRARY.into(),
            object_id: id.into(),
            revision: "1".into(),
            digest: None,
            title: id.into(),
            media_type: "text/plain".into(),
            logical_bytes: bytes.len() as u64,
            metadata_bytes: b"{}".to_vec(),
            created_ms: 10,
            updated_ms: 10,
        };
        s.backend()
            .put_library_object(entry, Some(bytes), total)
            .await
            .unwrap();
    }
    assert_eq!(
        s.backend().owner_library_bytes(&scope).await.unwrap(),
        total
    );
    let keep = s
        .backend()
        .get_library_object(&scope, SIBLING)
        .await
        .unwrap()
        .unwrap();
    simultaneous_replacements(s, admin, schema, &scope).await;

    // Hold the target until both transactions have entered the writer fence.
    // With the owner lock the second waits on the owner. Without it, both
    // could have read the same charge before either DELETE returned.
    admin
        .batch_execute(&format!(
            "BEGIN; SELECT 1 FROM {schema}.library_objects
         WHERE owner='{LIBRARY}' AND object_id='{TARGET}' FOR UPDATE"
        ))
        .await
        .unwrap();
    let mut tasks = JoinSet::new();
    let start = Arc::new(Barrier::new(2));
    for _ in 0..2 {
        let (s, scope, start) = (s.clone(), scope.clone(), start.clone());
        tasks.spawn(async move {
            start.wait().await;
            s.backend().delete_library_object(&scope, TARGET).await
        });
    }
    release_when_blocked(admin, schema, "two overlapping library deletes").await;

    let mut winners = 0;
    while let Some(task) = tasks.join_next().await {
        let outcome = task.unwrap().unwrap();
        if outcome.value {
            assert!(!outcome.replayed);
            assert_eq!(
                (outcome.writes.rows_deleted, outcome.writes.rows_updated),
                (1, 1)
            );
            winners += 1;
        } else {
            assert!(outcome.replayed && outcome.writes.is_zero_business_write());
        }
    }
    assert_eq!(winners, 1);
    assert!(
        s.backend()
            .get_library_object(&scope, TARGET)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        s.backend()
            .get_library_object(&scope, SIBLING)
            .await
            .unwrap(),
        Some(keep)
    );
    let domain = ContentDomain::OwnerLibrary {
        owner: LIBRARY.into(),
    };
    assert_eq!(
        s.backend()
            .get_bytes(&domain, Digest32::of_bytes(sibling))
            .await
            .unwrap()
            .as_deref(),
        Some(sibling)
    );
    assert_eq!(
        s.backend().owner_library_bytes(&scope).await.unwrap(),
        sibling.len() as u64
    );
    eprintln!(
        "[S5] backend=postgres direct_delete_concurrency=2 winners=1 sibling_bytes={}",
        sibling.len()
    );
}
