//! Server-owned aggregate storage ports (`OwnerStorePort`, `ServerExtensionPort`, `StorageInstance`).

use crate::storage::domain::client_tools::{
    ClientCallRow, ClientCatalogRow, InteractionReceiptRow,
};
use crate::storage::domain::configuration::ConfigurationEntry;
use crate::storage::domain::dialogue_reply::{DialogueReplyEntry, DialogueReplyPort};
use crate::storage::domain::directory::{DirectoryPayload, DirectoryPort, OperationEntry};
use crate::storage::domain::execution::{ExecutionPinEntry, ExecutionPinKind, ExecutionPinPort};
use crate::storage::domain::library::{LibraryMountEntry, LibraryObjectEntry, MountTargetKind};
use crate::storage::domain::operations::{OperationPhase, OwnerReceipt, RequestBinding};
use crate::storage::domain::server_rows::{
    AggregateDashboardEventRow, DashboardEventRow, RelayKeyRow, SessionAggregateCounts,
};
use crate::storage::domain::teamwork::TeamworkEntry;
use async_trait::async_trait;
use microcrab_storage::ir::{
    CommitOutcome, Digest32, OwnerScope, RuntimeStoragePort, SessionScope, SessionStateKind,
    StoreResult,
};

#[async_trait]
pub trait OwnerStorePort: Send + Sync {
    async fn cas_configuration(
        &self,
        owner: &OwnerScope,
        kind: String,
        target: String,
        expected_rev: u64,
        deleted: bool,
        value_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<ConfigurationEntry>>;

    async fn get_configuration(
        &self,
        owner: &OwnerScope,
        kind: &str,
        target: &str,
    ) -> StoreResult<Option<ConfigurationEntry>>;

    async fn put_teamwork(
        &self,
        entry: TeamworkEntry,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<TeamworkEntry>>;

    async fn get_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
    ) -> StoreResult<Option<TeamworkEntry>>;

    async fn put_library_object(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>>;

    async fn get_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<Option<LibraryObjectEntry>>;

    async fn delete_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>>;

    async fn mount_library(
        &self,
        mount: LibraryMountEntry,
    ) -> StoreResult<CommitOutcome<LibraryMountEntry>>;

    async fn unmount_library(
        &self,
        owner: &OwnerScope,
        target_kind: MountTargetKind,
        target_id: &str,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>>;

    async fn owner_library_bytes(&self, owner: &OwnerScope) -> StoreResult<u64>;
}

/// Server-only table operations folded into `StorageInstance`.
#[async_trait]
pub trait ServerExtensionPort: Send + Sync {
    async fn get_or_init_dashboard_since(&self, default_ms: u64) -> StoreResult<u64>;
    async fn record_dashboard_events(
        &self,
        owner: &OwnerScope,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<u64>;
    async fn read_dashboard_events(
        &self,
        owner: &OwnerScope,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<DashboardEventRow>>;
    /// Bounded cross-owner aggregate read for instance administration (never returns owner, session_ref, or source_id).
    async fn read_all_dashboard_events(
        &self,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<AggregateDashboardEventRow>>;
    /// Aggregate non-retired session counts across all owners (no owner or session identifiers).
    async fn count_sessions_aggregate(&self) -> StoreResult<SessionAggregateCounts>;
    async fn prune_dashboard_events(&self, cutoff_ms: u64) -> StoreResult<u64>;

    async fn lookup_relay_key(&self, digest: Digest32) -> StoreResult<Option<RelayKeyRow>>;
    async fn list_relay_keys(
        &self,
        owner: &OwnerScope,
        limit: usize,
    ) -> StoreResult<Vec<RelayKeyRow>>;
    async fn create_relay_key(&self, row: RelayKeyRow, max_per_owner: usize) -> StoreResult<()>;
    async fn update_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
        credential_bytes: Vec<u8>,
    ) -> StoreResult<RelayKeyRow>;
    async fn delete_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
    ) -> StoreResult<()>;
    async fn touch_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        updater: Box<dyn FnOnce(Vec<u8>) -> Option<Vec<u8>> + Send + 'static>,
    ) -> StoreResult<bool>;

    async fn put_client_catalog(&self, row: ClientCatalogRow) -> StoreResult<()>;
    async fn list_client_catalogs(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCatalogRow>>;
    async fn commit_client_batch(
        &self,
        calls: Vec<ClientCallRow>,
        receipts: Vec<InteractionReceiptRow>,
    ) -> StoreResult<()>;
    async fn list_client_calls(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCallRow>>;

    async fn record_interaction_receipt(&self, row: InteractionReceiptRow) -> StoreResult<bool>;
    async fn get_interaction_receipt(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: &str,
        decision_id: &str,
    ) -> StoreResult<Option<InteractionReceiptRow>>;
    async fn list_interaction_receipts(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: Option<&str>,
    ) -> StoreResult<Vec<InteractionReceiptRow>>;

    async fn session_owner_global(&self, session_id: &str) -> StoreResult<Option<String>>;
    async fn list_children_page(
        &self,
        owner: &OwnerScope,
        parent_session: &str,
        after_sid: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<String>>;
    async fn list_configurations(
        &self,
        owner: &OwnerScope,
        kind: &str,
    ) -> StoreResult<Vec<ConfigurationEntry>>;
    async fn list_teamworks(&self, owner: &OwnerScope) -> StoreResult<Vec<TeamworkEntry>>;
    async fn delete_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
        expected_rev: u64,
    ) -> StoreResult<bool>;
    async fn read_library_blob(&self, owner: &OwnerScope, id: &str)
    -> StoreResult<Option<Vec<u8>>>;
    async fn collect_library_content(
        &self,
        owner: &OwnerScope,
        digest: Digest32,
    ) -> StoreResult<bool>;
    async fn list_library_objects(
        &self,
        owner: &OwnerScope,
    ) -> StoreResult<Vec<LibraryObjectEntry>>;
    async fn list_library_mounts(&self, owner: &OwnerScope) -> StoreResult<Vec<LibraryMountEntry>>;
    async fn list_pins_by_kind(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
    ) -> StoreResult<Vec<ExecutionPinEntry>>;
    async fn list_session_operations(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<OperationEntry>>;
    #[allow(clippy::too_many_arguments)]
    async fn upsert_directory_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        pending_op: Option<String>,
        archived: bool,
        state: SessionStateKind,
        is_create: bool,
        expected_rev: u64,
        next_rev: u64,
        settings: DirectoryPayload,
        created_ms: u64,
        updated_ms: u64,
    ) -> StoreResult<()>;
    #[allow(clippy::too_many_arguments)]
    async fn upsert_directory_operation(
        &self,
        binding: RequestBinding,
        phase: OperationPhase,
        is_create: bool,
        expected_rev: u64,
        next_rev: u64,
        result: Option<DirectoryPayload>,
        error_code: Option<String>,
        created_ms: u64,
        updated_ms: u64,
    ) -> StoreResult<()>;
    async fn verify_purge_eligible(
        &self,
        owner: &OwnerScope,
        root: &str,
    ) -> StoreResult<Vec<microcrab_storage::ir::StreamKey>>;
    async fn purge_retired_root(&self, owner: &OwnerScope, root: &str) -> StoreResult<()>;
    async fn retire_directory_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        now_ms: u64,
    ) -> StoreResult<usize>;
    async fn get_dialogue_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: &str,
    ) -> StoreResult<Option<DialogueReplyEntry>>;
    async fn ensure_child_session(&self, scope: SessionScope, now_ms: u64) -> StoreResult<()>;
    async fn list_retiring_sessions(&self) -> StoreResult<Vec<(String, String)>>;
    async fn create_library_object_with_mounts(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        max_user_entries: u64,
        max_user_bytes: u64,
        session_mount: Option<&str>,
        project_mount: Option<&str>,
    ) -> StoreResult<LibraryObjectEntry>;
    async fn advance_dashboard_through(
        &self,
        key: &microcrab_storage::ir::StreamKey,
        expected: Option<u64>,
        next_seq: u64,
    ) -> StoreResult<u64>;
    async fn cas_library_object(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
        expected_revision: &str,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>>;
    async fn execute_owner_mutation_with_op(
        &self,
        binding: RequestBinding,
        mutation: crate::storage::orchestrator::receipts::OwnerMutation,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<OwnerReceipt>>;
    async fn project_usage_to_dashboard(
        &self,
        key: &microcrab_storage::ir::StreamKey,
        expected_through: Option<u64>,
        next_through: u64,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<u64>;
    async fn list_lagging_usage_streams(
        &self,
        limit: usize,
    ) -> StoreResult<Vec<microcrab_storage::ir::StreamKey>>;
}

/// Unified scoped storage instance exposed to Server orchestrators and storage contract tests.
pub trait StorageInstance:
    RuntimeStoragePort
    + DirectoryPort
    + ExecutionPinPort
    + DialogueReplyPort
    + OwnerStorePort
    + ServerExtensionPort
{
}

impl<T> StorageInstance for T where
    T: RuntimeStoragePort
        + DirectoryPort
        + ExecutionPinPort
        + DialogueReplyPort
        + OwnerStorePort
        + ServerExtensionPort
{
}
