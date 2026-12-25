//! Immutable execution identity records. Apps owns durable pin publication.
use async_trait::async_trait;
use microcrab_storage::ir::{CommitOutcome, Digest32, OwnerScope, StoreResult};
use serde::{Deserialize, Serialize};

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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectBinding {
    pub project_id: String,
    pub owner: String,
    pub host_id: String,
    pub workspace_id: String,
    pub workspace_root: String,
    pub descriptor_digest: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBinding {
    pub session_id: String,
    pub project: ProjectBinding,
    pub component_digest: Option<String>,
    pub discovery_digest: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionComponent {
    pub session_id: String,
    pub component_digest: Option<String>,
    pub discovery_digest: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectGrant {
    pub project_id: String,
    pub owner: String,
    pub backend_id: String,
    pub binding_id: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationGrant {
    pub conversation_id: String,
    pub browser_id: String,
    pub workspace_id: String,
    pub owner: String,
    pub backend_id: String,
    pub binding_id: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationBinding {
    pub conversation_id: String,
    pub owner: String,
    pub host_id: String,
    pub workspace_id: String,
    pub workspace_root: String,
    pub descriptor_digest: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionBinding {
    pub session_id: String,
    pub conversation: ConversationBinding,
    pub component_digest: Option<String>,
    pub discovery_digest: String,
}
