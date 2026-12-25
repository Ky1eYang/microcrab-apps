//! Composed two-phase Sans-I/O table kernel unifying `MemoryAppStorage` and `FileStorageInstance`.
//!
//! Enforces the strict 5-step commit order:
//! 1. Validate & prepare against immutable `&self`
//! 2. Emit `PreparedCommit { value, replayed, row_writes, content_ops, deltas }`
//! 3. Persist `content_ops` and WAL frames under `needs_recovery = true`
//! 4. Confirm durable commit succeeded (`needs_recovery = false`)
//! 5. Publish memory state deterministically via `apply(&mut self, delta)`

pub mod memory;
pub mod server;

use crate::storage::domain::directory::{DirectoryPayload, OperationEntry, SessionDescriptor};
use crate::storage::domain::operations::OperationPhase;
use crate::storage::domain::server_rows::DashboardEventRow;
use crate::storage::orchestrator::dashboard::{
    UsageWindowEvent, check_dashboard_watermark, is_aggregate_usage_ledger,
    plan_dashboard_projection,
};
use crate::storage::orchestrator::lifecycle::{
    is_operation_removable_on_retire, validate_purge_root, validate_session_retire,
};
use crate::storage::recovery::ProjectionRevision;
use microcrab_storage::ir::{
    ContentDomain, OwnerScope, PreparedCommit, RuntimeDelta, RuntimeStateKernel, SessionStateKind,
    StoreError, StoreResult, StreamKey, StreamKind, WriteCounts, stream_key_str,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};

pub use memory::MemoryAppStorage;
pub use server::{ServerDelta, ServerStateKernel};

/// Single WAL delta frame combining Core runtime deltas and Server domain deltas.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AppWalDelta {
    Runtime(RuntimeDelta),
    Server(ServerDelta),
}

/// Complete serializable snapshot of all runtime and Server tables.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppTableKernel {
    pub runtime: RuntimeStateKernel,
    pub server: ServerStateKernel,
}

impl AppTableKernel {
    /// Serialize all durable tables once without duplicating `runtime.sessions`.
    /// On reopen, `AppTableKernel::rebuild_indexes()` reconstructs `runtime.sessions`
    /// from the sole authoritative `server.sessions` map.
    pub fn to_snapshot_bytes(&self) -> StoreResult<Vec<u8>> {
        #[derive(Serialize)]
        struct RuntimeSnapshotRef<'a> {
            history_nodes:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::HistoryNodeEntry>,
            redo_links:
                &'a std::collections::BTreeMap<String, Option<microcrab_storage::ir::Digest32>>,
            journal_heads:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::JournalHeadEntry>,
            journal_commits:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::JournalCommitWitness>,
            evidence:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::EvidenceSlotRef>,
            mutation_states:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::MutationStateEntry>,
            mutation_barriers:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::MutationBarrierEntry>,
            file_versions:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::FileVersionEntry>,
            inbox_heads:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::InboxHeadEntry>,
            inbox_messages:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::InboxMessageEntry>,
            streams: &'a std::collections::BTreeMap<String, microcrab_storage::ir::StreamHeadEntry>,
            stream_events:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::StreamEventEntry>,
            stream_origins: &'a std::collections::BTreeMap<String, u64>,
            display_blocks:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::DisplayBlockEntry>,
            display_links:
                &'a std::collections::BTreeMap<String, microcrab_storage::ir::DisplayLinkEntry>,
        }
        #[derive(Serialize)]
        struct AppSnapshotRef<'a> {
            runtime: RuntimeSnapshotRef<'a>,
            server: &'a ServerStateKernel,
        }
        let rt = &self.runtime;
        serde_json::to_vec(&AppSnapshotRef {
            runtime: RuntimeSnapshotRef {
                history_nodes: &rt.history_nodes,
                redo_links: &rt.redo_links,
                journal_heads: &rt.journal_heads,
                journal_commits: &rt.journal_commits,
                evidence: &rt.evidence,
                mutation_states: &rt.mutation_states,
                mutation_barriers: &rt.mutation_barriers,
                file_versions: &rt.file_versions,
                inbox_heads: &rt.inbox_heads,
                inbox_messages: &rt.inbox_messages,
                streams: &rt.streams,
                stream_events: &rt.stream_events,
                stream_origins: &rt.stream_origins,
                display_blocks: &rt.display_blocks,
                display_links: &rt.display_links,
            },
            server: &self.server,
        })
        .map_err(|e| StoreError::InvalidInput(e.to_string()))
    }

    /// Synchronize transient secondary indexes and runtime session mirrors after snapshot + WAL replay.
    pub fn rebuild_indexes(&mut self) {
        self.runtime.sessions.clear();
        for (sid, desc) in &self.server.sessions {
            self.runtime.sessions.insert(
                sid.clone(),
                microcrab_storage::ir::SessionRuntimeRecord {
                    scope: desc.scope.clone(),
                    state: desc.state,
                },
            );
        }
        self.runtime.rebuild_indexes();
    }

    /// Apply one committed `AppWalDelta`, keeping the runtime session mirror in lockstep.
    pub fn apply(&mut self, delta: AppWalDelta) {
        match delta {
            AppWalDelta::Runtime(rt) => self.runtime.apply(rt),
            AppWalDelta::Server(srv) => {
                match &srv {
                    ServerDelta::Session(desc) => {
                        self.runtime.apply(RuntimeDelta::SessionScopeUpserted {
                            scope: desc.scope.clone(),
                            state: desc.state,
                        });
                    }
                    ServerDelta::PurgeSession { owner, sid } => {
                        self.runtime.apply(RuntimeDelta::PurgeSession {
                            owner: owner.clone(),
                            sid: sid.clone(),
                        });
                    }
                    _ => {}
                }
                self.server.apply(srv);
            }
        }
    }

    // ---- Cross-kernel Directory / Lifecycle / Dashboard / Recovery ----

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_settle_session_operation(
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
    ) -> StoreResult<PreparedCommit<(SessionDescriptor, OperationEntry), AppWalDelta>> {
        if !phase.is_terminal() {
            return Err(StoreError::InvalidInput(
                "settlement requires terminal phase".into(),
            ));
        }
        let op = self
            .server
            .operations
            .get(op_id)
            .cloned()
            .ok_or_else(|| StoreError::NotFound("operation not found".into()))?;
        if op.binding.owner != owner.owner {
            return Err(StoreError::DeniedScope(
                "cross-owner settlement denied".into(),
            ));
        }
        let sid = op.binding.session_id.clone().unwrap_or_default();
        if op.phase.is_terminal() {
            if op.result_expired && phase == OperationPhase::Succeeded {
                return Err(StoreError::ExpiredResult(op_id.into()));
            }
            let incoming_result = result.as_ref().map(DirectoryPayload::digest);
            if op.phase != phase
                || op.error_code != error_code
                || op.settled_commit != settled_commit
                || op.result != incoming_result
            {
                return Err(StoreError::Conflict(
                    "operation already settled with different outcome".into(),
                ));
            }
            let sess = self
                .server
                .sessions
                .get(&sid)
                .cloned()
                .ok_or_else(|| StoreError::Corrupt("missing session".into()))?;
            return Ok(PreparedCommit::replayed((sess, op)));
        }
        let mut sess = self
            .server
            .sessions
            .get(&sid)
            .cloned()
            .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        if op.rev != expected_op_rev || sess.rev != expected_session_rev {
            return Err(StoreError::Conflict("stale revision on settlement".into()));
        }
        if matches!(
            sess.state,
            SessionStateKind::Retiring | SessionStateKind::Retired
        ) {
            return Err(StoreError::Conflict(
                "session is retiring or retired".into(),
            ));
        }
        let key = format!("{}\0{}", owner.owner, sid);
        let head = self.runtime.journal_heads.get(&key);
        if expected_journal_rev.is_some() && head.map(|h| h.rev) != expected_journal_rev {
            return Err(StoreError::Conflict("journal head fence conflict".into()));
        }
        let mut deltas = Vec::new();
        if let Some(cid) = &settled_commit {
            let w = self
                .runtime
                .journal_commits
                .get(&format!("{key}\0{cid}"))
                .ok_or_else(|| StoreError::Conflict("missing commit witness".into()))?;
            if w.op_id.as_deref() != Some(op_id) {
                return Err(StoreError::Conflict("operation witness mismatch".into()));
            }
            if let Some(h) = head.filter(|h| h.witness.as_ref() == Some(cid)) {
                let mut next = h.clone();
                next.witness = None;
                deltas.push(AppWalDelta::Runtime(RuntimeDelta::JournalHead(next)));
            }
        }
        let mut content_ops = Vec::new();
        let domain = ContentDomain::Session {
            owner: owner.owner.clone(),
            session_id: sid,
        };
        if let Some(payload) = settings {
            sess.settings = Some(payload.digest());
            server::push_directory_payload_ops(&mut content_ops, &domain, &payload);
        }
        let result_digest = result.map(|payload| {
            let d = payload.digest();
            server::push_directory_payload_ops(&mut content_ops, &domain, &payload);
            d
        });
        sess.state = new_session_state;
        sess.rev += 1;
        sess.pending_op = None;
        sess.updated_ms = now_ms;
        let mut next_op = op;
        next_op.phase = phase;
        next_op.rev += 1;
        next_op.result = result_digest;
        next_op.error_code = error_code;
        next_op.settled_commit = settled_commit;
        next_op.updated_ms = now_ms;
        deltas.push(AppWalDelta::Server(ServerDelta::Session(sess.clone())));
        deltas.push(AppWalDelta::Server(ServerDelta::Operation(next_op.clone())));
        let row_writes = WriteCounts {
            rows_updated: deltas.len() as u64,
            ..WriteCounts::zero()
        };
        Ok(PreparedCommit {
            value: (sess, next_op),
            replayed: false,
            row_writes,
            content_ops,
            deltas,
        })
    }

    pub fn prepare_retire_directory_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        now_ms: u64,
    ) -> StoreResult<PreparedCommit<usize, AppWalDelta>> {
        let Some(mut cur) = self.server.sessions.get(session_id).cloned() else {
            return Err(StoreError::NotFound("session not found".into()));
        };
        validate_session_retire(
            &owner.owner,
            &cur.scope.owner,
            cur.rev,
            expected_rev,
            cur.state,
        )?;
        let prefix = format!("{}\0{session_id}\0", owner.owner);
        let referenced_ops: HashSet<&str> = self
            .runtime
            .journal_commits
            .range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .filter_map(|(_, jc)| jc.op_id.as_deref())
            .collect();
        let removable_ops: Vec<String> = self
            .server
            .operations
            .values()
            .filter(|o| {
                o.binding.owner == owner.owner
                    && o.binding.session_id.as_deref() == Some(session_id)
                    && is_operation_removable_on_retire(
                        o.phase,
                        referenced_ops.contains(o.binding.op_id.as_str()),
                    )
            })
            .map(|o| o.binding.op_id.clone())
            .collect();
        let count = removable_ops.len();
        cur.state = SessionStateKind::Retired;
        cur.rev = cur.rev.saturating_add(1);
        cur.updated_ms = now_ms;
        let mut deltas = Vec::with_capacity(1 + count);
        deltas.push(AppWalDelta::Server(ServerDelta::Session(cur)));
        for op_id in removable_ops {
            deltas.push(AppWalDelta::Server(ServerDelta::OperationRemoved(op_id)));
        }
        Ok(PreparedCommit {
            value: count,
            replayed: false,
            row_writes: WriteCounts {
                rows_updated: 1,
                rows_deleted: count as u64,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas,
        })
    }

    pub fn pending_root_usage(&self, owner: &str, ids: &HashSet<String>) -> Vec<StreamKey> {
        self.runtime
            .streams
            .iter()
            .filter(|(sk, head)| {
                let key = &head.key;
                let after = head.dashboard_through.unwrap_or(0);
                if key.owner != owner
                    || !ids.contains(&key.session_id)
                    || key.kind != StreamKind::Usage
                    || is_aggregate_usage_ledger(&key.ledger)
                    || after == head.seq
                {
                    return false;
                }
                if after > head.seq {
                    return true;
                }
                let first = format!("{sk}\0{:020}", after + 1);
                let last = format!("{sk}\0{:020}", head.seq);
                let metrics_free = self
                    .runtime
                    .stream_events
                    .range(first..=last)
                    .take_while(|(_, event)| event.metrics_bytes.is_none())
                    .count() as u64;
                metrics_free != head.seq - after
            })
            .map(|(_, head)| head.key.clone())
            .collect()
    }

    pub fn verify_purge_eligible(
        &self,
        owner: &OwnerScope,
        root: &str,
    ) -> StoreResult<(HashSet<String>, Vec<StreamKey>)> {
        let root_row = self
            .server
            .sessions
            .get(root)
            .ok_or_else(|| StoreError::NotFound("missing cleanup root".into()))?;
        validate_purge_root(
            root,
            &owner.owner,
            &root_row.scope.owner,
            &root_row.scope.root_session,
            root_row.state,
        )?;
        let ids: HashSet<String> = self
            .server
            .sessions
            .values()
            .filter(|d| d.scope.owner == owner.owner && d.scope.root_session == root)
            .map(|d| d.scope.session_id.clone())
            .collect();
        if self.server.operations.values().any(|o| {
            o.binding.owner == owner.owner
                && o.binding
                    .session_id
                    .as_ref()
                    .is_some_and(|sid| ids.contains(sid))
                && o.phase == OperationPhase::Uncertain
        }) {
            return Err(StoreError::Pending(
                "reconcile uncertain operation before purge".into(),
            ));
        }
        let pending = self.pending_root_usage(&owner.owner, &ids);
        Ok((ids, pending))
    }

    pub fn prepare_advance_dashboard_through(
        &self,
        key: &StreamKey,
        expected: Option<u64>,
        next_seq: u64,
    ) -> StoreResult<PreparedCommit<u64, AppWalDelta>> {
        key.validate()?;
        if key.kind != StreamKind::Usage {
            return Err(StoreError::InvalidInput(
                "dashboard_through applies only to usage streams".into(),
            ));
        }
        let sk = stream_key_str(key);
        let mut head = self
            .runtime
            .streams
            .get(&sk)
            .cloned()
            .ok_or_else(|| StoreError::NotFound("usage stream absent".into()))?;
        check_dashboard_watermark(head.dashboard_through, expected, next_seq, head.seq)?;
        if head.dashboard_through == Some(next_seq) {
            return Ok(PreparedCommit::replayed(next_seq));
        }
        head.dashboard_through = Some(next_seq);
        Ok(PreparedCommit {
            value: next_seq,
            replayed: false,
            row_writes: WriteCounts {
                rows_updated: 1,
                ..WriteCounts::zero()
            },
            content_ops: Vec::new(),
            deltas: vec![AppWalDelta::Runtime(RuntimeDelta::StreamHead(head))],
        })
    }

    pub fn prepare_project_usage_to_dashboard(
        &self,
        key: &StreamKey,
        expected_through: Option<u64>,
        next_through: u64,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<PreparedCommit<u64, AppWalDelta>> {
        key.validate()?;
        if key.kind != StreamKind::Usage || is_aggregate_usage_ledger(&key.ledger) {
            return Err(StoreError::InvalidInput(
                "dashboard projection requires a non-aggregate usage stream".into(),
            ));
        }
        let sk = stream_key_str(key);
        let mut head = self
            .runtime
            .streams
            .get(&sk)
            .cloned()
            .ok_or_else(|| StoreError::NotFound("usage stream absent".into()))?;
        check_dashboard_watermark(
            head.dashboard_through,
            expected_through,
            next_through,
            head.seq,
        )?;
        let start_seq = expected_through.unwrap_or(0);
        let window_events: Vec<UsageWindowEvent> = if next_through > start_seq {
            let range_start = format!("{sk}\0{:020}", start_seq.saturating_add(1));
            let range_end = format!("{sk}\0{:020}", next_through);
            self.runtime
                .stream_events
                .range(range_start..=range_end)
                .map(|(_, ev)| UsageWindowEvent {
                    seq: ev.seq,
                    origin: ev.origin.clone(),
                    metrics_bytes: ev.metrics_bytes.clone(),
                })
                .collect()
        } else if rows.is_empty() {
            Vec::new()
        } else {
            let wanted: BTreeSet<&str> = rows.iter().map(|r| r.origin.as_str()).collect();
            let range_start = format!("{sk}\0{:020}", 0u64);
            let range_end = format!("{sk}\0{:020}", next_through);
            self.runtime
                .stream_events
                .range(range_start..=range_end)
                .filter(|(_, ev)| wanted.contains(ev.origin.as_str()))
                .map(|(_, ev)| UsageWindowEvent {
                    seq: ev.seq,
                    origin: ev.origin.clone(),
                    metrics_bytes: ev.metrics_bytes.clone(),
                })
                .collect()
        };
        let plan =
            plan_dashboard_projection(key, expected_through, next_through, &window_events, rows)?;
        // Empty cleanup targets the hashed owner plus the raw identity. Relay and
        // projection share the same expiry, ordering and retention rules.
        let mut prepared = self.server.prepare_dashboard_rows(
            &plan.dash_owner,
            plan.cleanup_both.then_some(key.owner.as_str()),
            plan.rows,
            plan.replay_only,
            cutoff_ms,
            capacity,
        )?;
        if head.dashboard_through != Some(next_through) {
            head.dashboard_through = Some(next_through);
            prepared
                .deltas
                .push(AppWalDelta::Runtime(RuntimeDelta::StreamHead(head)));
            prepared.row_writes.rows_updated += 1;
            prepared.replayed = false;
        }
        Ok(prepared)
    }

    pub fn list_lagging_usage_streams(&self, limit: usize) -> Vec<StreamKey> {
        self.runtime
            .streams
            .values()
            .filter(|h| {
                h.key.kind == StreamKind::Usage
                    && !is_aggregate_usage_ledger(&h.key.ledger)
                    && h.seq > 0
                    && h.dashboard_through.is_none_or(|w| w < h.seq)
            })
            .take(limit)
            .map(|h| h.key.clone())
            .collect()
    }

    pub fn projection_revision(
        &self,
        owner: &OwnerScope,
        sid: &str,
    ) -> StoreResult<Option<ProjectionRevision>> {
        self.server.check_live(&owner.owner, sid, true)?;
        let key = format!("{}\0{sid}", owner.owner);
        let Some(head) = self.runtime.journal_heads.get(&key) else {
            return Ok(None);
        };
        let state = self.runtime.mutation_states.get(&key);
        Ok(head.selected.map(|selected| ProjectionRevision {
            owner: owner.owner.clone(),
            selected,
            journal: head.rev,
            inbox: self.runtime.inbox_heads.get(&key).map_or(0, |h| h.rev),
            ledger: state.map_or(0, |s| s.rev),
            versions: state.map_or(0, |s| s.version_rev),
        }))
    }
}
