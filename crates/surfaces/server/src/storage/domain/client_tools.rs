//! Client-tool catalog, call, and interaction-receipt storage row DTOs.

use microcrab_storage::ir::Digest32;
use serde::{Deserialize, Serialize};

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
