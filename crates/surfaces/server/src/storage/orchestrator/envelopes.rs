//! Typed JSON envelopes and receipt operation checks shared by all storage backends.
//!
//! Replaces legacy NUL-prefixed binary headers (`b"\0mc/dir-*\0"`) with strict UTF-8
//! tagged JSON enums (`deny_unknown_fields`). Every unsegmented result payload is wrapped
//! inside `SegmentedBodyEnvelope::Inline { value }` so arbitrary user JSON objects can
//! never collide with segmented envelopes.

use crate::storage::domain::directory::OperationEntry;
use crate::storage::domain::operations::{RequestBinding, TargetKind};
use microcrab_storage::ir::{Digest32, StoreError, StoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Tagged envelope for session settings persisted in `contents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SettingsEnvelope<T> {
    Inline {
        record: T,
    },
    Segmented {
        prompt: Option<Digest32>,
        overrides: Option<Digest32>,
        shell: T,
    },
}

/// Tagged envelope for directory operation result payloads persisted in `contents`.
/// Always wraps unsegmented values in `Inline` to prevent structural collisions with user JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SegmentedBodyEnvelope {
    Inline { value: Value },
    Segmented { body: Value },
}

pub(crate) fn session_id(binding: &RequestBinding) -> StoreResult<&str> {
    binding.validate()?;
    if binding.target_kind != TargetKind::Session || binding.subject.is_some() {
        return Err(StoreError::InvalidInput(
            "expected a session directory operation".into(),
        ));
    }
    binding
        .session_id
        .as_deref()
        .ok_or_else(|| StoreError::InvalidInput("session operation requires sid".into()))
}

// Run under the backend's write lock, before adding any result segments.
pub(crate) fn check_replacement(
    current: &OperationEntry,
    binding: &RequestBinding,
    expected_rev: u64,
    next_rev: u64,
    created_ms: u64,
) -> StoreResult<()> {
    if current.binding != *binding || current.created_ms != created_ms {
        return Err(StoreError::Conflict("operation identity conflict".into()));
    }
    if current.rev != expected_rev || expected_rev.checked_add(1) != Some(next_rev) {
        return Err(StoreError::Conflict("operation revision conflict".into()));
    }
    if current.phase.is_terminal() || current.result_expired || current.settled_commit.is_some() {
        return Err(StoreError::Conflict(
            "cannot replace a terminal receipt".into(),
        ));
    }
    Ok(())
}

// SQL has one nullable text field for the private expiry bit and the original
// error/status. Escape active values in the reserved namespace, including a
// literal occurrence of the escape prefix. NULL and an empty code stay distinct.
#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
mod sql {
    use super::*;

    const TAG: &str = "mc/receipt/1/";

    pub(crate) fn encode_code(code: Option<String>, expired: bool) -> Option<String> {
        match (expired, code) {
            (true, Some(code)) => Some(format!("{TAG}expired/{code}")),
            (true, None) => Some(format!("{TAG}expired")),
            (false, Some(code)) if code.starts_with(TAG) => Some(format!("{TAG}raw/{code}")),
            (false, code) => code,
        }
    }

    pub(crate) fn decode_code(code: Option<String>) -> StoreResult<(Option<String>, bool)> {
        let Some(tagged) = code.as_deref().and_then(|s| s.strip_prefix(TAG)) else {
            return Ok((code, false));
        };
        if tagged == "expired" {
            return Ok((None, true));
        }
        if let Some(value) = tagged.strip_prefix("expired/") {
            return Ok((Some(value.to_owned()), true));
        }
        if let Some(value) = tagged.strip_prefix("raw/").filter(|s| s.starts_with(TAG)) {
            return Ok((Some(value.to_owned()), false));
        }
        Err(StoreError::Corrupt("invalid operation receipt code".into()))
    }
}

#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
pub(crate) use sql::{decode_code, encode_code};
