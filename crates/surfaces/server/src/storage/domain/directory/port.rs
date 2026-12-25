//! Storage-layer directory DTOs and `DirectoryPort` trait.

use crate::storage::domain::operations::{OperationPhase, OwnerReceipt, RequestBinding};
use async_trait::async_trait;
use microcrab_storage::ir::{
    CommitOutcome, Digest32, OwnerScope, SessionScope, SessionStateKind, StoreResult,
};
use serde::{Deserialize, Serialize};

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
