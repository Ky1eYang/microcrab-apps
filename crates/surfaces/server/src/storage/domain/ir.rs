//! Server-owned storage IR DTOs and port traits relocated from `microcrab-storage`.
//!
//! Core retains only `RuntimeStoragePort` (`InstanceAuthority`, `ContentPort`,
//! `JournalPort`, `InboxPort`, `StreamPort`) and pure runtime value types.

use async_trait::async_trait;
use microcrab_storage::ir::{
    CommitOutcome, Digest32, OwnerScope, RuntimeStoragePort, SessionScope, SessionStateKind,
    StoreError, StoreResult, validate_id,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Session,
    Configuration,
    Library,
    Teamwork,
    RelayKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationPhase {
    Admitted,
    Running,
    Uncertain,
    Succeeded,
    Failed,
}

impl OperationPhase {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed)
    }
}

/// Typed payload carried on owner-only receipts (replaces JSON-in-string `generated_id`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OwnerOutcomePayload {
    #[default]
    None,
    GeneratedId {
        id: String,
    },
    TeamworkCleanup {
        team_session_id: String,
    },
}

/// Bounded receipt stored on owner-only commands (where `sid` is `None`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerReceipt {
    pub object_id: String,
    pub committed_rev: u64,
    pub outcome: String,
    #[serde(default)]
    pub payload: OwnerOutcomePayload,
}

impl OwnerReceipt {
    pub fn generated_id(&self) -> Option<&str> {
        match &self.payload {
            OwnerOutcomePayload::GeneratedId { id } => Some(id.as_str()),
            _ => None,
        }
    }

    pub fn teamwork_cleanup_session(&self) -> Option<&str> {
        match &self.payload {
            OwnerOutcomePayload::TeamworkCleanup { team_session_id } => {
                Some(team_session_id.as_str())
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestBinding {
    pub op_id: String,
    pub owner: String,
    pub target_kind: TargetKind,
    pub session_id: Option<String>,
    pub subject: Option<String>,
    pub method: String,
    pub input_hash: Digest32,
}

impl RequestBinding {
    pub fn validate(&self) -> StoreResult<()> {
        validate_id("op_id", &self.op_id)?;
        validate_id("owner", &self.owner)?;
        validate_id("method", &self.method)?;
        if self.target_kind == TargetKind::Session {
            let sid = self.session_id.as_deref().ok_or_else(|| {
                StoreError::InvalidInput("session operation requires session_id".into())
            })?;
            validate_id("session_id", sid)?;
        } else {
            if self.session_id.is_some() {
                return Err(StoreError::InvalidInput(
                    "owner-only operation must not carry session_id".into(),
                ));
            }
            let subject = self.subject.as_deref().ok_or_else(|| {
                StoreError::InvalidInput("owner-only operation requires canonical subject".into())
            })?;
            validate_id("subject", subject)?;
        }
        Ok(())
    }
}

/// One opaque directory manifest and the immutable segments it references.
/// The caller defines the encoding. All bytes belong to the same owner and
/// Session as the directory row, and are published with it in one commit.
/// A terminal replay compares the manifest identity without writing segments.
pub struct DirectoryPayload {
    pub manifest: Vec<u8>,
    pub segments: Vec<Vec<u8>>,
}

impl DirectoryPayload {
    pub fn digest(&self) -> Digest32 {
        Digest32::of_bytes(&self.manifest)
    }
}

impl From<Vec<u8>> for DirectoryPayload {
    fn from(manifest: Vec<u8>) -> Self {
        Self {
            manifest,
            segments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDescriptor {
    pub scope: SessionScope,
    pub agent: Option<String>,
    pub state: SessionStateKind,
    pub rev: u64,
    pub archived: bool,
    pub title: String,
    pub pending_op: Option<String>,
    pub settings: Option<Digest32>,
    pub creator: Option<Digest32>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationEntry {
    pub binding: RequestBinding,
    pub phase: OperationPhase,
    pub rev: u64,
    pub result: Option<Digest32>,
    pub result_expired: bool,
    pub error_code: Option<String>,
    pub settled_commit: Option<String>,
    pub owner_receipt: Option<OwnerReceipt>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPinKind {
    Backend,
    Project,
    Session,
    Grant,
    Component,
    ConversationGrant,
    Conversation,
    ConversationWorkspace,
    ConversationSession,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionPinEntry {
    pub owner: String,
    pub kind: ExecutionPinKind,
    pub binding: String,
    pub scope: String,
    pub digest: Digest32,
    pub pin_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogueReplyEntry {
    pub owner: String,
    pub session_id: String,
    pub agent: String,
    pub reply_id: String,
    pub rev: u64,
    pub state: String,
    pub body: Digest32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigurationEntry {
    pub owner: String,
    pub kind: String,
    pub target: String,
    pub rev: u64,
    pub deleted: bool,
    pub value_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamworkEntry {
    pub owner: String,
    pub team_id: String,
    pub team_session_id: String,
    pub project_id: String,
    pub rev: u64,
    pub name: String,
    pub description: String,
    pub members_bytes: Vec<u8>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryObjectEntry {
    pub owner: String,
    pub object_id: String,
    pub revision: String,
    pub digest: Option<Digest32>,
    pub title: String,
    pub media_type: String,
    pub logical_bytes: u64,
    pub metadata_bytes: Vec<u8>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountTargetKind {
    Session,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryMountEntry {
    pub owner: String,
    pub target_kind: MountTargetKind,
    pub target_id: String,
    pub object_id: String,
}

#[async_trait]
pub trait DirectoryPort: Send + Sync {
    /// Atomically admit a `Creating` session and its initial `operations` claim.
    #[allow(clippy::too_many_arguments)]
    async fn admit_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        settings_bytes: Option<Vec<u8>>,
        creator_bytes: Option<Vec<u8>>,
        binding: RequestBinding,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>>;

    async fn get_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<SessionDescriptor>>;

    async fn list_sessions(&self, owner: &OwnerScope) -> StoreResult<Vec<SessionDescriptor>>;

    async fn list_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionDescriptor>>;

    async fn get_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<Option<OperationEntry>>;

    /// Atomically settle a session operation, updating session metadata, terminal receipt,
    /// and releasing any matching `journal_heads.witness`.
    #[allow(clippy::too_many_arguments)]
    async fn settle_session_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
        expected_op_rev: u64,
        expected_session_rev: u64,
        new_session_state: SessionStateKind,
        settings: Option<DirectoryPayload>,
        phase: OperationPhase,
        result: Option<DirectoryPayload>,
        error_code: Option<String>,
        settled_commit: Option<String>,
        expected_journal_rev: Option<u64>,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>>;

    /// Mark an operation's bulky result expired while keeping its binding and terminal status.
    async fn expire_operation_result(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<CommitOutcome<OperationEntry>>;

    /// Admit and settle an owner-only command without creating a fictitious session.
    async fn execute_owner_operation(
        &self,
        binding: RequestBinding,
        receipt: OwnerReceipt,
        phase: OperationPhase,
        error_code: Option<String>,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<OperationEntry>>;

    /// Transition a session to `Retiring` (disabling writes) or `Retired` (keeping identity fence).
    async fn transition_session_lifecycle(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        target: SessionStateKind,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<SessionDescriptor>>;
}

#[async_trait]
pub trait ExecutionPinPort: Send + Sync {
    async fn put_pin(
        &self,
        entry: ExecutionPinEntry,
    ) -> StoreResult<CommitOutcome<ExecutionPinEntry>>;
    async fn get_pin(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
        binding: &str,
    ) -> StoreResult<Option<ExecutionPinEntry>>;
}

#[async_trait]
pub trait DialogueReplyPort: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    async fn transition_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: String,
        expected_rev: u64,
        next_state: String,
        body_bytes: &[u8],
    ) -> StoreResult<CommitOutcome<DialogueReplyEntry>>;
}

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

/// Server-table row DTOs shared across `AppTableKernel`, SQLite, PostgreSQL, and orchestrators.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardEventRow {
    pub owner: String,
    pub source: String,
    pub origin: String,
    pub input_hash: Digest32,
    pub occurred_ms: u64,
    pub session_ref: Option<String>,
    pub source_id: String,
    pub metrics_bytes: Vec<u8>,
    pub expires_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayKeyRow {
    pub owner: String,
    pub key_id: String,
    pub digest: Digest32,
    pub rev: u64,
    pub credential_bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCatalogRow {
    pub owner: String,
    pub session_id: String,
    pub epoch: u64,
    pub digest: Digest32,
    pub definitions_bytes: Vec<u8>,
    pub configured: bool,
    pub staged: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCallRow {
    pub owner: String,
    pub session_id: String,
    pub invocation: String,
    pub epoch: u64,
    pub catalog: Digest32,
    pub call_id: String,
    pub attempt: String,
    pub status: String,
    pub rev: u64,
    pub request_bytes: Vec<u8>,
    pub outcome_bytes: Option<Vec<u8>>,
    pub created_ms: u64,
    pub deadline_ms: u64,
    pub settled_ms: Option<u64>,
    pub flags_bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractionReceiptRow {
    pub owner: String,
    pub session_id: String,
    pub kind: String,
    pub decision_id: String,
    pub invocation: Option<String>,
    pub input_hash: Digest32,
    pub status: String,
    pub outcome_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawConfigurationRow {
    pub owner: String,
    pub kind: String,
    pub target: String,
    pub rev: u64,
    pub deleted: bool,
    pub value_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawTeamworkRow {
    pub owner: String,
    pub team_id: String,
    pub team_session: String,
    pub project_id: String,
    pub rev: u64,
    pub name: String,
    pub description: String,
    pub members_bytes: Vec<u8>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawLibraryObjectRow {
    pub owner: String,
    pub object_id: String,
    pub revision: String,
    pub digest: Option<Digest32>,
    pub title: String,
    pub media_type: String,
    pub logical_bytes: u64,
    pub metadata_bytes: Vec<u8>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawLibraryMountRow {
    pub owner: String,
    pub target_kind: String,
    pub target_id: String,
    pub object_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawPinRow {
    pub owner: String,
    pub kind: ExecutionPinKind,
    pub binding: String,
    pub digest: Digest32,
    pub value_bytes: Vec<u8>,
}

/// Server-only table operations folded into `StorageInstance` (replacing `storage::ext::AppExtensionPort`).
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
    ) -> StoreResult<Vec<RawConfigurationRow>>;
    async fn list_teamworks(&self, owner: &OwnerScope) -> StoreResult<Vec<RawTeamworkRow>>;
    async fn delete_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
        expected_rev: u64,
    ) -> StoreResult<bool>;
    async fn read_library_blob(&self, owner: &OwnerScope, id: &str) -> StoreResult<Option<Vec<u8>>>;
    async fn collect_library_content(
        &self,
        owner: &OwnerScope,
        digest: Digest32,
    ) -> StoreResult<bool>;
    async fn list_library_objects(
        &self,
        owner: &OwnerScope,
    ) -> StoreResult<Vec<RawLibraryObjectRow>>;
    async fn list_library_mounts(
        &self,
        owner: &OwnerScope,
    ) -> StoreResult<Vec<RawLibraryMountRow>>;
    async fn list_pins_by_kind(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
    ) -> StoreResult<Vec<RawPinRow>>;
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
