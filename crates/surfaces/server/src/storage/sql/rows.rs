//! Shared pure row-tuple -> IR DTO constructors for SQLite and PostgreSQL.

use super::codecs::{
    decode_digest32, decode_opt_digest32, parse_inbox_status, parse_mount_target_kind,
    parse_node_kind, parse_phase, parse_session_state, parse_target_kind,
};
use crate::storage::domain::directory::{OperationEntry, SessionDescriptor};
use crate::storage::domain::library::{LibraryMountEntry, LibraryObjectEntry};
use crate::storage::domain::operations::{OwnerReceipt, RequestBinding};
use crate::storage::domain::teamwork::TeamworkEntry;
use crate::storage::orchestrator::envelopes::decode_code;
use crate::storage::recovery::ProjectionRevision;
use microcrab_storage::ir::{
    Digest32, EvidenceSlotRef, EvidenceSourceKind, HistoryNodeEntry, InboxHeadEntry,
    InboxMessageEntry, JournalCommitWitness, JournalHeadEntry, MutationStateEntry, SessionScope,
    SessionStateKind, StoreError, StoreResult,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(crate) struct RedoLinkNode {
    pub(crate) node: Digest32,
    pub(crate) prev: Option<Digest32>,
}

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

#[allow(clippy::too_many_arguments)]
pub(crate) fn journal_commit_witness_from_row(
    owner: String,
    session_id: String,
    commit_id: String,
    op_id: Option<String>,
    step: i64,
    input: Vec<u8>,
    before_rev: i64,
    after_rev: i64,
    prior: Option<Vec<u8>>,
    target: Vec<u8>,
    action: String,
    travel_bytes: Option<Vec<u8>>,
) -> StoreResult<JournalCommitWitness> {
    let travel = travel_bytes
        .map(|b| {
            serde_json::from_slice(&b)
                .map_err(|e| StoreError::Corrupt(format!("bad travel intent: {e}")))
        })
        .transpose()?;
    Ok(JournalCommitWitness {
        owner,
        session_id,
        commit_id,
        op_id,
        step: step as u64,
        input_hash: decode_digest32(input)?,
        before_rev: before_rev as u64,
        after_rev: after_rev as u64,
        prior: decode_opt_digest32(prior)?,
        target: decode_digest32(target)?,
        action,
        travel,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn journal_head_from_row(
    owner: String,
    session_id: String,
    rev: i64,
    selected: Option<Vec<u8>>,
    redo_top: Option<Digest32>,
    witness: Option<String>,
) -> StoreResult<JournalHeadEntry> {
    Ok(JournalHeadEntry {
        owner,
        session_id,
        rev: rev as u64,
        selected: decode_opt_digest32(selected)?,
        redo_top,
        redo_depth: 0,
        witness,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn history_node_from_row(
    owner: String,
    session_id: String,
    node: Digest32,
    parent_node: Option<Vec<u8>>,
    epoch: i64,
    request_head: Option<Vec<u8>>,
    kind: &str,
    payload: Vec<u8>,
    header_bytes: Vec<u8>,
    replay_nodes: i64,
    replay_bytes: i64,
) -> StoreResult<HistoryNodeEntry> {
    Ok(HistoryNodeEntry {
        owner,
        session_id,
        node,
        parent_node: decode_opt_digest32(parent_node)?,
        epoch: epoch as u64,
        request_head: decode_opt_digest32(request_head)?,
        kind: parse_node_kind(kind)?,
        payload: decode_digest32(payload)?,
        header_bytes,
        replay_nodes: replay_nodes as u64,
        replay_bytes: replay_bytes as u64,
    })
}

pub(crate) fn evidence_slot_from_row(
    owner: String,
    session_id: String,
    source_kind: EvidenceSourceKind,
    source_id: String,
    slot: String,
    digest: Digest32,
    length: u64,
) -> EvidenceSlotRef {
    EvidenceSlotRef {
        owner,
        session_id,
        source_kind,
        source_id,
        slot,
        digest,
        length,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mutation_state_from_row(
    owner: String,
    session_id: String,
    rev: i64,
    ledger: Vec<u8>,
    version_rev: i64,
    generation: i64,
    salt: String,
    authority_bytes: Option<Vec<u8>>,
) -> StoreResult<MutationStateEntry> {
    Ok(MutationStateEntry {
        owner,
        session_id,
        rev: rev as u64,
        ledger: decode_digest32(ledger)?,
        version_rev: version_rev as u64,
        generation: generation as u64,
        salt,
        authority_bytes,
    })
}

pub(crate) fn projection_revision_from_row(
    owner: String,
    selected: Vec<u8>,
    journal: u64,
    inbox: u64,
    ledger: u64,
    versions: u64,
) -> StoreResult<ProjectionRevision> {
    Ok(ProjectionRevision {
        owner,
        selected: decode_digest32(selected)?,
        journal,
        inbox,
        ledger,
        versions,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn teamwork_entry_from_row(
    owner: String,
    team_id: String,
    team_session_id: String,
    project_id: String,
    rev: i64,
    name: String,
    description: String,
    members_bytes: Vec<u8>,
    created_ms: i64,
    updated_ms: i64,
) -> TeamworkEntry {
    TeamworkEntry {
        owner,
        team_id,
        team_session_id,
        project_id,
        rev: rev as u64,
        name,
        description,
        members_bytes,
        created_ms: created_ms as u64,
        updated_ms: updated_ms as u64,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn library_object_from_row(
    owner: String,
    object_id: String,
    revision: String,
    digest: Option<Vec<u8>>,
    title: String,
    media_type: String,
    logical_bytes: i64,
    metadata_bytes: Vec<u8>,
    created_ms: i64,
    updated_ms: i64,
) -> StoreResult<LibraryObjectEntry> {
    Ok(LibraryObjectEntry {
        owner,
        object_id,
        revision,
        digest: decode_opt_digest32(digest)?,
        title,
        media_type,
        logical_bytes: logical_bytes as u64,
        metadata_bytes,
        created_ms: created_ms as u64,
        updated_ms: updated_ms as u64,
    })
}

pub(crate) fn library_mount_from_row(
    owner: String,
    target_kind: &str,
    target_id: String,
    object_id: String,
) -> StoreResult<LibraryMountEntry> {
    Ok(LibraryMountEntry {
        owner,
        target_kind: parse_mount_target_kind(target_kind)?,
        target_id,
        object_id,
    })
}
