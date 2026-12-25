//! Canonical SQL text/binary codecs shared by SQLite and PostgreSQL.

use crate::storage::domain::execution::ExecutionPinKind;
use crate::storage::domain::library::MountTargetKind;
use crate::storage::domain::operations::{OperationPhase, TargetKind};
use microcrab_storage::ir::{
    Digest32, DisplayLinkKind, EvidenceSourceKind, HistoryNodeKind, InboxStatus, SessionStateKind,
    StoreError, StoreResult, StreamKind,
};

/// SQL offsets are signed. A larger capacity still means all rows fit.
pub(crate) fn dashboard_offset(capacity: usize) -> i64 {
    i64::try_from(capacity).unwrap_or(i64::MAX)
}

pub(crate) fn decode_digest32(bytes: Vec<u8>) -> StoreResult<Digest32> {
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| StoreError::Corrupt("expected 32-byte digest".into()))?;
    Ok(Digest32::from_bytes(arr))
}

pub(crate) fn decode_opt_digest32(bytes: Option<Vec<u8>>) -> StoreResult<Option<Digest32>> {
    bytes.map(decode_digest32).transpose()
}

pub(crate) fn stream_kind_str(k: StreamKind) -> &'static str {
    match k {
        StreamKind::Audit => "audit",
        StreamKind::Display => "display",
        StreamKind::Usage => "usage",
    }
}

pub(crate) fn display_link_kind_str(k: DisplayLinkKind) -> &'static str {
    match k {
        DisplayLinkKind::Checkpoint => "checkpoint",
        DisplayLinkKind::AttemptParent => "attempt_parent",
        DisplayLinkKind::SelectionIntent => "selection_intent",
    }
}

pub(crate) fn parse_inbox_status(s: &str) -> StoreResult<InboxStatus> {
    match s {
        "queued" => Ok(InboxStatus::Queued),
        "consumed" => Ok(InboxStatus::Consumed),
        other => Err(StoreError::Corrupt(format!(
            "unknown inbox status: {other}"
        ))),
    }
}

pub(crate) fn session_state_str(s: SessionStateKind) -> &'static str {
    match s {
        SessionStateKind::Creating => "creating",
        SessionStateKind::Ready => "ready",
        SessionStateKind::Retiring => "retiring",
        SessionStateKind::Retired => "retired",
    }
}

pub(crate) fn parse_session_state(s: &str) -> StoreResult<SessionStateKind> {
    match s {
        "creating" => Ok(SessionStateKind::Creating),
        "ready" => Ok(SessionStateKind::Ready),
        "retiring" => Ok(SessionStateKind::Retiring),
        "retired" => Ok(SessionStateKind::Retired),
        other => Err(StoreError::Corrupt(format!(
            "unknown session state: {other}"
        ))),
    }
}

pub(crate) fn target_kind_str(k: TargetKind) -> &'static str {
    match k {
        TargetKind::Session => "session",
        TargetKind::Configuration => "configuration",
        TargetKind::Library => "library",
        TargetKind::Teamwork => "teamwork",
        TargetKind::RelayKey => "relay_key",
    }
}

pub(crate) fn parse_target_kind(s: &str) -> StoreResult<TargetKind> {
    match s {
        "session" => Ok(TargetKind::Session),
        "configuration" => Ok(TargetKind::Configuration),
        "library" => Ok(TargetKind::Library),
        "teamwork" => Ok(TargetKind::Teamwork),
        "relay_key" => Ok(TargetKind::RelayKey),
        other => Err(StoreError::Corrupt(format!("unknown target_kind: {other}"))),
    }
}

pub(crate) fn phase_str(p: OperationPhase) -> &'static str {
    match p {
        OperationPhase::Admitted => "admitted",
        OperationPhase::Running => "running",
        OperationPhase::Uncertain => "uncertain",
        OperationPhase::Succeeded => "succeeded",
        OperationPhase::Failed => "failed",
    }
}

pub(crate) fn parse_phase(s: &str) -> StoreResult<OperationPhase> {
    match s {
        "admitted" => Ok(OperationPhase::Admitted),
        "running" => Ok(OperationPhase::Running),
        "uncertain" => Ok(OperationPhase::Uncertain),
        "succeeded" => Ok(OperationPhase::Succeeded),
        "failed" => Ok(OperationPhase::Failed),
        other => Err(StoreError::Corrupt(format!(
            "unknown operation phase: {other}"
        ))),
    }
}

pub(crate) fn pin_kind_str(k: ExecutionPinKind) -> &'static str {
    match k {
        ExecutionPinKind::Backend => "backend",
        ExecutionPinKind::Project => "project",
        ExecutionPinKind::Session => "session",
        ExecutionPinKind::Grant => "grant",
        ExecutionPinKind::Component => "component",
        ExecutionPinKind::ConversationGrant => "conversation_grant",
        ExecutionPinKind::Conversation => "conversation",
        ExecutionPinKind::ConversationWorkspace => "conversation_workspace",
        ExecutionPinKind::ConversationSession => "conversation_session",
    }
}

pub(crate) fn mount_target_str(k: MountTargetKind) -> &'static str {
    match k {
        MountTargetKind::Session => "session",
        MountTargetKind::Project => "project",
    }
}

pub(crate) fn parse_mount_target_kind(s: &str) -> StoreResult<MountTargetKind> {
    match s {
        "session" => Ok(MountTargetKind::Session),
        "project" => Ok(MountTargetKind::Project),
        other => Err(StoreError::Corrupt(format!(
            "unknown library mount target_kind: {other}"
        ))),
    }
}

pub(crate) fn evidence_kind_str(k: EvidenceSourceKind) -> &'static str {
    match k {
        EvidenceSourceKind::Operation => "operation",
        EvidenceSourceKind::Checkpoint => "checkpoint",
        EvidenceSourceKind::Ledger => "ledger",
    }
}

pub(crate) fn node_kind_str(k: HistoryNodeKind) -> &'static str {
    match k {
        HistoryNodeKind::EpochBaseline => "epoch_baseline",
        HistoryNodeKind::SessionPatch => "session_patch",
        HistoryNodeKind::SkipBaseline => "skip_baseline",
    }
}

pub(crate) fn parse_node_kind(s: &str) -> StoreResult<HistoryNodeKind> {
    match s {
        "epoch_baseline" => Ok(HistoryNodeKind::EpochBaseline),
        "session_patch" => Ok(HistoryNodeKind::SessionPatch),
        "skip_baseline" => Ok(HistoryNodeKind::SkipBaseline),
        other => Err(StoreError::Corrupt(format!(
            "unknown history node kind: {other}"
        ))),
    }
}
