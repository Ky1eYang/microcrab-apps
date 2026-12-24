//! Shared pure row-tuple -> IR DTO constructors for SQLite and PostgreSQL.

use super::codecs::{
    decode_digest32, decode_opt_digest32, parse_inbox_status, parse_phase, parse_session_state,
    parse_target_kind,
};
use crate::storage::domain::ir::{
    OperationEntry, OwnerReceipt, RequestBinding, SessionDescriptor,
};
use crate::storage::orchestrator::envelopes::decode_code;
use microcrab_storage::ir::{InboxHeadEntry, InboxMessageEntry, SessionScope, SessionStateKind, StoreError, StoreResult};

/// Both SQL drivers classify writes identically after acquiring the required lock.
pub(crate) fn require_live_session_row(
    row: Option<(String, String)>,
    owner: &str,
    session_id: &str,
    allow_creating: bool,
) -> StoreResult<SessionStateKind> {
    let Some((row_owner, state_str)) = row else {
        return Err(StoreError::NotFound(format!(
            "session {session_id} not found"
        )));
    };
    if row_owner != owner {
        return Err(StoreError::DeniedScope(format!(
            "owner mismatch on session {session_id}"
        )));
    }
    let state = parse_session_state(&state_str)?;
    match state {
        SessionStateKind::Ready => Ok(state),
        SessionStateKind::Creating if allow_creating => Ok(state),
        SessionStateKind::Creating => Err(StoreError::Pending(format!(
            "session {session_id} still creating"
        ))),
        SessionStateKind::Retiring | SessionStateKind::Retired => Err(StoreError::SessionRetired(
            format!("session {session_id} is {state_str}; writes disabled"),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn session_descriptor_from_row(
    owner: String,
    root: String,
    sid: String,
    parent: Option<String>,
    project: Option<String>,
    agent: Option<String>,
    state: &str,
    rev: i64,
    archived: bool,
    title: String,
    pending_op: Option<String>,
    settings: Option<Vec<u8>>,
    creator: Option<Vec<u8>>,
    created: i64,
    updated: i64,
) -> StoreResult<SessionDescriptor> {
    Ok(SessionDescriptor {
        scope: SessionScope {
            owner,
            root_session: root,
            session_id: sid,
            parent_session: parent,
            project_id: project,
        },
        agent,
        state: parse_session_state(state)?,
        rev: rev as u64,
        archived,
        title,
        pending_op,
        settings: decode_opt_digest32(settings)?,
        creator: decode_opt_digest32(creator)?,
        created_ms: created as u64,
        updated_ms: updated as u64,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn operation_entry_from_row(
    owner: String,
    session_id: Option<String>,
    op_id: String,
    subject: Option<String>,
    method: String,
    input: Vec<u8>,
    phase: &str,
    rev: i64,
    result: Option<Vec<u8>>,
    raw_error_code: Option<String>,
    created: i64,
    updated: i64,
    settled_commit: Option<String>,
    target_kind: &str,
    owner_receipt: Option<Vec<u8>>,
) -> StoreResult<OperationEntry> {
    let (error_code, result_expired) = decode_code(raw_error_code)?;
    let owner_receipt: Option<OwnerReceipt> = owner_receipt
        .map(|b| {
            serde_json::from_slice(&b)
                .map_err(|e| StoreError::Corrupt(format!("bad owner_receipt: {e}")))
        })
        .transpose()?;
    Ok(OperationEntry {
        binding: RequestBinding {
            op_id,
            owner,
            target_kind: parse_target_kind(target_kind)?,
            session_id,
            subject,
            method,
            input_hash: decode_digest32(input)?,
        },
        phase: parse_phase(phase)?,
        rev: rev as u64,
        result: decode_opt_digest32(result)?,
        result_expired,
        error_code,
        settled_commit,
        owner_receipt,
        created_ms: created as u64,
        updated_ms: updated as u64,
    })
}

pub(crate) fn inbox_head_from_row(
    owner: String,
    session_id: String,
    agent: String,
    rev: i64,
    next_ordinal: i64,
) -> InboxHeadEntry {
    InboxHeadEntry {
        owner,
        session_id,
        agent,
        rev: rev as u64,
        next_ordinal: next_ordinal as u64,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn inbox_message_from_row(
    owner: String,
    session_id: String,
    agent: String,
    message_op: String,
    ordinal: i64,
    receipt_seq: i64,
    input: Vec<u8>,
    status: &str,
    carrier: Option<Vec<u8>>,
    dialogue_bytes: Option<Vec<u8>>,
) -> StoreResult<InboxMessageEntry> {
    Ok(InboxMessageEntry {
        owner,
        session_id,
        agent,
        message_op,
        ordinal: ordinal as u64,
        receipt_seq: receipt_seq as u64,
        input_hash: decode_digest32(input)?,
        status: parse_inbox_status(status)?,
        carrier: decode_opt_digest32(carrier)?,
        dialogue_bytes,
    })
}
