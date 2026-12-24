//! Immutable execution identity records. Apps owns durable pin publication.
use serde::{Deserialize, Serialize};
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
