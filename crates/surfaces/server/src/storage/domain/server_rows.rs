//! Server-only dashboard and relay-key row DTOs shared across storage backends.

use microcrab_storage::ir::Digest32;
use serde::{Deserialize, Serialize};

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
