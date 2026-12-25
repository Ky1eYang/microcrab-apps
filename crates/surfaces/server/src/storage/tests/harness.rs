//! Shared fixtures and imports for the modularized storage test suites.

pub(super) use crate::storage::app::{AppStorage, PostgresOpenOptions};
pub(super) use crate::storage::domain::client_tools::{
    ClientCallRow, ClientCatalogRow, InteractionReceiptRow,
};
pub(super) use crate::storage::domain::directory::{
    Directory, OperationRecord, OperationSettlement, SessionRecord,
};
pub(super) use crate::storage::domain::directory::{OperationEntry, SessionDescriptor};
pub(super) use crate::storage::domain::execution::{
    ProjectBinding, ProjectGrant, SessionBinding, SessionComponent,
};
pub(super) use crate::storage::domain::library::{
    LibraryMountEntry, LibraryObjectEntry, MountTargetKind,
};
pub(super) use crate::storage::domain::operations::{OperationPhase, RequestBinding, TargetKind};
pub(super) use crate::storage::domain::teamwork::TeamworkEntry;
pub(super) use crate::storage::orchestrator::dashboard::AppDashboardStore;
pub(super) use crate::storage::orchestrator::directory::AppDirectory;
pub(super) use crate::storage::orchestrator::execution::AppExecutionPins;
pub(super) use microcrab_session::runtime::journal::{
    AgentMutationRecord, FileVersions, Journal, MutationInvocation, MutationLedger,
    file_versions_types::FileVersionHeader,
};
pub(super) use microcrab_session::state::communication::{
    AgentId,
    inbox::{InboxChange, InboxDelta},
};
pub(super) use microcrab_session::{Limits, Recover, SessionState, context::Context};
pub(super) use microcrab_storage::display::{ArchiveRecord, DisplayArchive, DisplayScope};
pub(super) use microcrab_storage::history::{
    CreatorEnvelope, CreatorJournal, RestoreTarget, RuntimeJournalBackend, Travel, TravelCommit,
};
pub(super) use microcrab_storage::ir::*;
pub(super) use microcrab_storage::ir::{InboxBatchCommit, InboxBatchRow};
pub(super) use serde_json::json;
pub(super) use sha2::{Digest, Sha256};
pub(super) use std::collections::{BTreeMap, BTreeSet};
pub(super) use std::sync::Arc;
pub(super) use std::time::Instant;
pub(super) use tempfile::TempDir;
pub(super) use tokio::sync::Barrier;

pub(super) use super::idempotency_and_owners::round4_review::{self, create, open};
pub(super) use super::journal_inbox_and_travel::{frames, frozen_replay, write_probe};
pub(super) use super::scale_and_concurrency::runtime_scale;
pub(super) use super::streams_display_and_dashboard::dashboard_purge;

pub(super) const CAP: usize = 64 * 1024;

pub(super) fn sample_session(owner: &str, id: &str, rev: u64) -> SessionRecord {
    SessionRecord {
        version: 1,
        id: id.into(),
        owner: owner.into(),
        title: format!("session-{id}"),
        project_id: None,
        project_root: "/tmp/p4".into(),
        agent: None,
        mode: None,
        model_selection: None,
        auto_compaction: None,
        prompt_config: None,
        pending_resolution: None,
        permissions: Vec::new(),
        review: false,
        revision: rev,
        archived: false,
        created_at_ms: 100,
        updated_at_ms: 100 + rev,
    }
}

pub(super) fn sample_op(owner: &str, sid: &str, op_id: &str) -> OperationRecord {
    OperationRecord {
        version: crate::storage::domain::directory::RECORD_VERSION,
        id: op_id.into(),
        session_id: sid.into(),
        owner: owner.into(),
        method: "session.admit".into(),
        payload_hash: "a".repeat(64),
        status: "running".into(),
        result: None,
        revision: 1,
        created_at_ms: 100,
        updated_at_ms: 100,
    }
}

pub(super) fn sample_envelope(sid: &str, text: &str, max_bytes: usize) -> CreatorEnvelope {
    let mut limits = Limits::default();
    limits.max_context_bytes = max_bytes;
    let mut ctx = Context::new("SYS".into(), vec![], max_bytes).unwrap();
    if !text.is_empty() {
        ctx.admit_user(text.to_owned(), &json!({})).unwrap();
    }
    CreatorEnvelope {
        session_id: sid.into(),
        recover: Recover {
            prompt_config: None,
            state: SessionState::new(limits),
            context: ctx.snapshot().unwrap(),
            continuation: None,
            workspace: None,
            cache_report: None,
            agent: None,
        },
        request_head: None,
        model_selection: None,
        route_witness: None,
        navigation_boundary: None,
    }
}

pub(super) fn agent() -> AgentId {
    AgentId::try_from("agt_0123456789abcdef".to_owned()).unwrap()
}

pub(super) fn single_add_delta(op: &str, ord: u64, body: &str) -> InboxDelta {
    let source = json!({"external":{"identity":"speaker"}});
    let speaker = json!({"identity":"speaker"});
    let digest = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(&source, body, &serde_json::Value::Null, &speaker)).unwrap()
        )
    );
    InboxDelta {
        expected_revision: 0,
        next_revision: 1,
        next_ordinal: ord,
        changes: vec![InboxChange {
            receipt: serde_json::from_value(json!({
                "receipt":{"operation_id":op,"ordinal":ord,"status":"queued"},
                "digest":digest
            }))
            .unwrap(),
            carrier: Some(
                serde_json::from_value(json!({
                    "operation_id":op,"ordinal":ord,"body":body,"source":source,"speaker":speaker
                }))
                .unwrap(),
            ),
        }],
    }
}

pub(super) fn repair_sample_envelope(sid: &str, text: &str) -> CreatorEnvelope {
    let limits = Limits::default();
    let mut ctx = Context::new("SYSTEM".into(), vec![], limits.max_context_bytes).unwrap();
    if !text.is_empty() {
        ctx.admit_user(text.to_owned(), &serde_json::json!({}))
            .unwrap();
    }
    CreatorEnvelope {
        session_id: sid.into(),
        recover: Recover {
            prompt_config: None,
            state: SessionState::new(limits),
            context: ctx.snapshot().unwrap(),
            continuation: None,
            workspace: None,
            cache_report: None,
            agent: None,
        },
        request_head: None,
        model_selection: None,
        route_witness: None,
        navigation_boundary: None,
    }
}

pub(super) fn repair_sample_session(owner: &str, sid: &str, rev: u64) -> SessionRecord {
    SessionRecord {
        version: 1,
        id: sid.into(),
        owner: owner.into(),
        title: "Repair test".into(),
        project_id: None,
        project_root: "/tmp/repair".into(),
        agent: None,
        mode: None,
        model_selection: None,
        auto_compaction: None,
        prompt_config: None,
        pending_resolution: None,
        permissions: Vec::new(),
        review: false,
        revision: rev,
        archived: false,
        created_at_ms: 100,
        updated_at_ms: 100 + rev,
    }
}

pub(super) fn repair_sample_op(
    owner: &str,
    sid: &str,
    op_id: &str,
    method: &str,
    status: &str,
    rev: u64,
) -> OperationRecord {
    OperationRecord {
        version: 1,
        id: op_id.into(),
        session_id: sid.into(),
        owner: owner.into(),
        method: method.into(),
        payload_hash: Digest32::of_bytes(op_id.as_bytes()).to_hex(),
        status: status.into(),
        result: Some(serde_json::json!({"ok": true})),
        revision: rev,
        created_at_ms: 100,
        updated_at_ms: 101 + rev,
    }
}
