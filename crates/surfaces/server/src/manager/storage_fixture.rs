//! Publish historical test checkpoints through the Server's configured store.
use super::{Config, open_app_storage};
use crate::storage::app::AppStorage;
use microcrab_session::{Journal, Recover};
use microcrab_storage::{
    CreatorJournal,
    ir::{ContentDomain, Digest32, HistoryNodeEntry, OwnerScope},
};

pub(super) async fn reopen_journal(
    config: &Config,
    owner: &str,
    id: &str,
) -> (AppStorage, CreatorJournal, Recover) {
    let storage = open_app_storage(config).await.unwrap();
    let (journal, recover) =
        CreatorJournal::open(storage.runtime_port(), owner, id.to_owned(), true)
            .await
            .unwrap();
    (storage, journal, recover.expect("restored Journal head"))
}

pub(super) async fn close_journal(storage: AppStorage, journal: CreatorJournal) {
    journal.close().await.unwrap();
    drop(journal);
    storage.drain().await.unwrap();
}

pub(super) async fn stored_node(
    storage: &AppStorage,
    owner: &str,
    id: &str,
    checkpoint_id: &str,
) -> (HistoryNodeEntry, Vec<u8>) {
    let scope = OwnerScope::new(owner).unwrap();
    let digest = Digest32::from_hex(checkpoint_id).unwrap();
    let node = storage
        .backend()
        .get_node(&scope, id, digest)
        .await
        .unwrap()
        .expect("stored history node");
    let domain = ContentDomain::Session {
        owner: owner.into(),
        session_id: id.into(),
    };
    let bytes = storage
        .backend()
        .get_bytes(&domain, node.payload)
        .await
        .unwrap()
        .expect("stored history payload");
    assert_eq!(Digest32::of_bytes(&bytes), node.payload);
    (node, bytes)
}

#[cfg(feature = "storage-file")]
pub(super) async fn reopened_node(
    config: &Config,
    owner: &str,
    id: &str,
    checkpoint_id: &str,
) -> (HistoryNodeEntry, Vec<u8>) {
    let storage = open_app_storage(config).await.unwrap();
    let node = stored_node(&storage, owner, id, checkpoint_id).await;
    storage.drain().await.unwrap();
    node
}

/// Seed a resolved root as it would have been persisted by an older creator.
/// The current Directory cannot author incompatible settings or unfreeze prompts.
#[cfg(feature = "storage-file")]
pub(super) async fn write_legacy_session(
    storage: &AppStorage,
    record: &crate::storage::domain::SessionRecord,
    expected_revision: Option<u64>,
    settings: Vec<u8>,
) {
    use microcrab_storage::ir::{SessionScope, SessionStateKind};

    assert!(record.pending_resolution.is_none());
    let scope = SessionScope {
        owner: record.owner.clone(),
        root_session: record.id.clone(),
        session_id: record.id.clone(),
        parent_session: None,
        project_id: record.project_id.clone(),
    };
    storage
        .backend()
        .upsert_directory_session(
            scope,
            record.agent.clone(),
            record.title.clone(),
            None,
            record.archived,
            SessionStateKind::Ready,
            expected_revision.is_none(),
            expected_revision.unwrap_or_default(),
            record.revision,
            settings.into(),
            record.created_at_ms,
            record.updated_at_ms,
        )
        .await
        .unwrap();
}
