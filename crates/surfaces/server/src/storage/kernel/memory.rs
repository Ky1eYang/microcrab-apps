//! Diskless `MemoryAppStorage` backed by `AppTableKernel`, chunked in-memory content,
//! and deterministic `FaultInjector` for unit tests and contract verification.

use super::{AppTableKernel, AppWalDelta, ServerDelta};
use crate::storage::domain::client_tools::{
    ClientCallRow, ClientCatalogRow, InteractionReceiptRow,
};
use crate::storage::domain::configuration::ConfigurationEntry;
use crate::storage::domain::dialogue_reply::{DialogueReplyEntry, DialogueReplyPort};
use crate::storage::domain::directory::{
    DirectoryPayload, DirectoryPort, OperationEntry, SessionDescriptor,
};
use crate::storage::domain::execution::{ExecutionPinEntry, ExecutionPinKind, ExecutionPinPort};
use crate::storage::domain::library::{LibraryMountEntry, LibraryObjectEntry, MountTargetKind};
use crate::storage::domain::operations::{OperationPhase, OwnerReceipt, RequestBinding};
use crate::storage::domain::ports::{OwnerStorePort, ServerExtensionPort};
use crate::storage::domain::server_rows::{DashboardEventRow, RelayKeyRow};
use crate::storage::domain::teamwork::TeamworkEntry;
use crate::storage::orchestrator::quota::verify_library_content_length;
use crate::storage::orchestrator::receipts::OwnerMutation;
use crate::storage::recovery::{ProjectionRevision, RecoveryPort};
use async_trait::async_trait;
use microcrab_storage::ir::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct ContentRecord {
    length: u64,
    inline_bytes: Option<Vec<u8>>,
    chunks: Vec<Vec<u8>>,
}

impl ContentRecord {
    fn reconstruct(&self) -> Vec<u8> {
        if let Some(inline) = &self.inline_bytes {
            return inline.clone();
        }
        let mut out = Vec::with_capacity(self.length as usize);
        for c in &self.chunks {
            out.extend_from_slice(c);
        }
        out
    }

    fn chunk_count(&self) -> u64 {
        self.chunks.len() as u64
    }
}

struct MemoryAppInner {
    meta: StoreMeta,
    frame_cap: usize,
    kernel: AppTableKernel,
    contents: HashMap<(String, String, Digest32), ContentRecord>,
}

impl MemoryAppInner {
    fn put_content(
        &mut self,
        domain: &ContentDomain,
        bytes: &[u8],
        writes: &mut WriteCounts,
    ) -> StoreResult<ContentRef> {
        domain.validate()?;
        if self.frame_cap == 0 {
            return Err(StoreError::InvalidInput(
                "frame cap must be positive".into(),
            ));
        }
        let digest = Digest32::of_bytes(bytes);
        let key = (
            domain.owner().to_owned(),
            domain.scope_key().to_owned(),
            digest,
        );
        if let Some(existing) = self.contents.get(&key) {
            if existing.length != bytes.len() as u64 || existing.reconstruct() != bytes {
                return Err(StoreError::Corrupt(
                    "digest collision or corrupt content bytes in scope".into(),
                ));
            }
            writes.content_reused_hits += 1;
            return Ok(ContentRef {
                domain: domain.clone(),
                digest,
                length: existing.length,
            });
        }
        let record = if bytes.len() <= self.frame_cap {
            ContentRecord {
                length: bytes.len() as u64,
                inline_bytes: Some(bytes.to_vec()),
                chunks: Vec::new(),
            }
        } else {
            let chunks = bytes.chunks(self.frame_cap).map(|c| c.to_vec()).collect();
            ContentRecord {
                length: bytes.len() as u64,
                inline_bytes: None,
                chunks,
            }
        };
        let chunk_count = record.chunk_count();
        self.contents.insert(key, record);
        writes.rows_inserted += 1 + chunk_count;
        writes.content_manifests_added += 1;
        writes.content_chunks_added += chunk_count;
        writes.content_bytes_added += bytes.len() as u64;
        Ok(ContentRef {
            domain: domain.clone(),
            digest,
            length: bytes.len() as u64,
        })
    }

    fn execute_content_ops(
        &mut self,
        ops: Vec<ContentOp>,
        writes: &mut WriteCounts,
    ) -> StoreResult<()> {
        for op in ops {
            match op {
                ContentOp::Put { domain, bytes } => {
                    let _ = self.put_content(&domain, &bytes, writes)?;
                }
                ContentOp::VerifyExisting {
                    domain,
                    digest,
                    expected_len,
                } => {
                    domain.validate()?;
                    let key = (
                        domain.owner().to_owned(),
                        domain.scope_key().to_owned(),
                        digest,
                    );
                    let actual = self.contents.get(&key).map(|body| body.length);
                    verify_library_content_length(actual, expected_len)?;
                }
            }
        }
        Ok(())
    }

    fn commit_prepared<T>(
        &mut self,
        prepared: PreparedCommit<T, AppWalDelta>,
        faults: &FaultInjector,
        fail_on_persist: bool,
    ) -> StoreResult<CommitOutcome<T>> {
        if prepared.replayed && prepared.content_ops.is_empty() && prepared.deltas.is_empty() {
            return Ok(CommitOutcome {
                value: prepared.value,
                replayed: true,
                writes: WriteCounts::zero(),
            });
        }
        if fail_on_persist && let Some(err) = faults.take(FaultPoint::PostStaging) {
            // Strict two-phase guarantee: memory state stays completely unmutated on step-3 failure.
            return Err(err);
        }
        let mut writes = prepared.row_writes;
        self.execute_content_ops(prepared.content_ops, &mut writes)?;
        for delta in prepared.deltas {
            self.kernel.apply(delta);
        }
        Ok(CommitOutcome {
            value: prepared.value,
            replayed: prepared.replayed,
            writes,
        })
    }

    fn get_content(&self, domain: &ContentDomain, digest: Digest32) -> Option<Vec<u8>> {
        let key = (
            domain.owner().to_owned(),
            domain.scope_key().to_owned(),
            digest,
        );
        self.contents.get(&key).map(ContentRecord::reconstruct)
    }
}

/// Diskless full Server storage authority over `AppTableKernel`.
#[derive(Clone)]
pub struct MemoryAppStorage {
    inner: Arc<Mutex<MemoryAppInner>>,
    faults: FaultInjector,
}

impl MemoryAppStorage {
    pub fn new(namespace: impl Into<String>, frame_cap: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(MemoryAppInner {
                meta: StoreMeta {
                    namespace: namespace.into(),
                    format: crate::storage::schema::SCHEMA_FORMAT_VERSION as u64,
                    writer_epoch: 1,
                    dashboard_since_ms: None,
                    durable: false,
                },
                frame_cap,
                kernel: AppTableKernel::default(),
                contents: HashMap::new(),
            })),
            faults: FaultInjector::new(),
        }
    }

    #[cfg(test)]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryAppInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait]
impl InstanceAuthority for MemoryAppStorage {
    async fn meta(&self) -> StoreResult<StoreMeta> {
        Ok(self.lock().meta.clone())
    }

    async fn is_durable(&self) -> bool {
        false
    }

    async fn drain(&self) -> StoreResult<()> {
        Ok(())
    }

    async fn get_session_scope(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<(SessionScope, SessionStateKind)>> {
        self.lock()
            .kernel
            .runtime
            .get_session_scope(owner, session_id)
    }

    async fn list_session_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionScope>> {
        Ok(self
            .lock()
            .kernel
            .runtime
            .list_session_descendants(owner, root_session))
    }
}

#[async_trait]
impl ContentPort for MemoryAppStorage {
    async fn put_bytes(
        &self,
        domain: &ContentDomain,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<ContentRef>> {
        if let Some(err) = self.faults.take(FaultPoint::PostStaging) {
            return Err(err);
        }
        let mut g = self.lock();
        if let ContentDomain::Session { owner, session_id } = domain {
            let _ = g.kernel.runtime.check_live(owner, session_id, true)?;
        }
        let mut writes = WriteCounts::zero();
        let cref = g.put_content(domain, bytes, &mut writes)?;
        Ok(CommitOutcome {
            replayed: writes.content_manifests_added == 0,
            value: cref,
            writes,
        })
    }

    async fn get_bytes(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<Vec<u8>>> {
        domain.validate()?;
        let g = self.lock();
        Ok(g.get_content(domain, digest))
    }

    async fn chunk_count(
        &self,
        domain: &ContentDomain,
        digest: Digest32,
    ) -> StoreResult<Option<u64>> {
        domain.validate()?;
        let g = self.lock();
        let key = (
            domain.owner().to_owned(),
            domain.scope_key().to_owned(),
            digest,
        );
        Ok(g.contents.get(&key).map(ContentRecord::chunk_count))
    }
}

#[async_trait]
impl JournalPort for MemoryAppStorage {
    async fn get_head(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<JournalHeadEntry>> {
        self.lock()
            .kernel
            .runtime
            .get_journal_head(owner, session_id)
    }

    async fn get_node(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        node: Digest32,
    ) -> StoreResult<Option<HistoryNodeEntry>> {
        self.lock().kernel.runtime.get_node(owner, session_id, node)
    }

    async fn get_commit_witness(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        commit_id: &str,
    ) -> StoreResult<Option<JournalCommitWitness>> {
        self.lock()
            .kernel
            .runtime
            .get_commit_witness(owner, session_id, commit_id)
    }

    async fn get_redo_stack(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        limit: usize,
    ) -> StoreResult<Vec<Digest32>> {
        self.lock()
            .kernel
            .runtime
            .get_redo_stack(owner, session_id, limit)
    }

    async fn commit_history(
        &self,
        commit: HistoryCommit,
    ) -> StoreResult<CommitOutcome<(JournalHeadEntry, JournalCommitWitness)>> {
        if let Some(err) = self.faults.take(FaultPoint::PreJournalCommit) {
            return Err(err);
        }
        let outcome = {
            let mut g = self.lock();
            let prepared = g
                .kernel
                .runtime
                .prepare_commit_history(commit)?
                .map_deltas(AppWalDelta::Runtime);
            g.commit_prepared(prepared, &self.faults, true)?
        };
        if !outcome.replayed
            && let Some(err) = self.faults.take(FaultPoint::PostJournalCommitLostAck)
        {
            return Err(err);
        }
        Ok(outcome)
    }

    async fn put_evidence(
        &self,
        evidence: EvidenceSlotRef,
        bytes: &[u8],
    ) -> StoreResult<CommitOutcome<EvidenceSlotRef>> {
        let outcome = {
            let mut g = self.lock();
            let prepared = g
                .kernel
                .runtime
                .prepare_put_evidence(evidence, bytes)?
                .map_deltas(AppWalDelta::Runtime);
            g.commit_prepared(prepared, &self.faults, false)?
        };
        if !outcome.replayed
            && let Some(err) = self.faults.take(FaultPoint::PostEvidence)
        {
            return Err(err);
        }
        Ok(outcome)
    }

    async fn get_evidence(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        source_kind: EvidenceSourceKind,
        source_id: &str,
        slot: &str,
    ) -> StoreResult<Option<EvidenceSlotRef>> {
        self.lock()
            .kernel
            .runtime
            .get_evidence(owner, session_id, source_kind, source_id, slot)
    }

    async fn get_latest_travel_intent(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<TravelIntent>> {
        self.lock()
            .kernel
            .runtime
            .get_latest_travel_intent(owner, session_id)
    }

    async fn read_recovery(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        include_versions: bool,
    ) -> StoreResult<Option<RecoveryRead>> {
        self.lock()
            .kernel
            .runtime
            .read_recovery(owner, session_id, include_versions)
    }

    async fn write_recovery(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        update: RecoveryWrite,
    ) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_write_recovery(owner, session_id, update)?
            .map_deltas(AppWalDelta::Runtime);
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }
}

#[async_trait]
impl InboxPort for MemoryAppStorage {
    async fn init_agent(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: String,
    ) -> StoreResult<CommitOutcome<InboxHeadEntry>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_init_agent(owner, session_id, agent)?
            .map_deltas(AppWalDelta::Runtime);
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn get_head(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<InboxHeadEntry>> {
        self.lock().kernel.runtime.get_inbox_head(owner, session_id)
    }

    async fn admit_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        message_op: String,
        input_hash: Digest32,
        carrier_bytes: &[u8],
        dialogue_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<(InboxHeadEntry, InboxMessageEntry)>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_admit_message(
                owner,
                session_id,
                agent,
                message_op,
                input_hash,
                carrier_bytes,
                dialogue_bytes,
            )?
            .map_deltas(AppWalDelta::Runtime);
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn consume_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        message_op: &str,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<(InboxHeadEntry, InboxMessageEntry)>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_consume_message(owner, session_id, message_op, expected_rev)?
            .map_deltas(AppWalDelta::Runtime);
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn get_message(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        message_op: &str,
    ) -> StoreResult<Option<InboxMessageEntry>> {
        self.lock()
            .kernel
            .runtime
            .get_inbox_message(owner, session_id, message_op)
    }

    async fn list_queued(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<InboxMessageEntry>> {
        self.lock().kernel.runtime.list_queued(owner, session_id)
    }

    async fn list_inbox_messages(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        limit: Option<usize>,
    ) -> StoreResult<Vec<InboxMessageEntry>> {
        self.lock()
            .kernel
            .runtime
            .list_inbox_messages(owner, session_id, agent, limit)
    }

    async fn apply_inbox_batch(&self, batch: InboxBatchCommit) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_apply_inbox_batch(batch)?
            .map_deltas(AppWalDelta::Runtime);
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }
}

#[async_trait]
impl StreamPort for MemoryAppStorage {
    async fn append_event(
        &self,
        key: StreamKey,
        expected_seq: u64,
        origin: String,
        input_hash: Digest32,
        body_bytes: &[u8],
        event_kind: String,
        prev_hash: Option<Digest32>,
        record_hash: Option<Digest32>,
        attempt: Option<String>,
        occurred_ms: u64,
        metrics_bytes: Option<Vec<u8>>,
        display_blocks: Vec<DisplayBlockEntry>,
        display_links: Vec<DisplayLinkEntry>,
        checkpoint_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_append_event(
                key,
                expected_seq,
                origin,
                input_hash,
                body_bytes,
                Vec::new(),
                event_kind,
                prev_hash,
                record_hash,
                attempt,
                occurred_ms,
                metrics_bytes,
                display_blocks,
                display_links,
                checkpoint_bytes,
            )?
            .map_deltas(AppWalDelta::Runtime);
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn get_head(&self, key: &StreamKey) -> StoreResult<Option<StreamHeadEntry>> {
        self.lock().kernel.runtime.get_stream_head(key)
    }

    async fn read_events(
        &self,
        key: &StreamKey,
        after_seq: u64,
        limit: usize,
    ) -> StoreResult<Vec<StreamEventEntry>> {
        self.lock()
            .kernel
            .runtime
            .read_events(key, after_seq, limit)
    }

    async fn advance_usage_checkpoint(
        &self,
        key: &StreamKey,
        expected_checkpoint_seq: u64,
        new_checkpoint_seq: u64,
        summary_bytes: &[u8],
    ) -> StoreResult<CommitOutcome<StreamHeadEntry>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_usage_checkpoint(
                key,
                expected_checkpoint_seq,
                new_checkpoint_seq,
                summary_bytes,
            )?
            .map_deltas(AppWalDelta::Runtime);
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn read_display_block(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        block_id: &str,
    ) -> StoreResult<Option<DisplayBlockEntry>> {
        self.lock()
            .kernel
            .runtime
            .read_display_block(owner, session_id, block_id)
    }

    async fn read_display_link(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: DisplayLinkKind,
        link_key: &str,
    ) -> StoreResult<Option<DisplayLinkEntry>> {
        self.lock()
            .kernel
            .runtime
            .read_display_link(owner, session_id, kind, link_key)
    }

    async fn append_segmented_event(
        &self,
        event: SegmentedEvent<'_>,
    ) -> StoreResult<CommitOutcome<(StreamHeadEntry, StreamEventEntry)>> {
        let fields = event.details.for_stream(event.key.kind, event.input_hash)?;
        let mut g = self.lock();
        let prepared = g
            .kernel
            .runtime
            .prepare_append_event(
                event.key,
                event.expected_seq,
                event.origin,
                event.input_hash,
                event.envelope_bytes,
                event.extra_blobs,
                fields.event_kind,
                fields.prev_hash,
                fields.record_hash,
                fields.attempt,
                event.occurred_ms,
                None,
                fields.blocks,
                fields.links,
                fields.checkpoint,
            )?
            .map_deltas(AppWalDelta::Runtime);
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn list_display_blocks(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<DisplayBlockEntry>> {
        self.lock()
            .kernel
            .runtime
            .list_display_blocks(owner, session_id)
    }

    async fn list_display_links(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<DisplayLinkEntry>> {
        self.lock()
            .kernel
            .runtime
            .list_display_links(owner, session_id)
    }
}

#[async_trait]
impl DirectoryPort for MemoryAppStorage {
    async fn admit_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        settings_bytes: Option<Vec<u8>>,
        creator_bytes: Option<Vec<u8>>,
        binding: RequestBinding,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>> {
        if let Some(err) = self.faults.take(FaultPoint::PreAdmission) {
            return Err(err);
        }
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_admit_session(
            scope,
            agent,
            title,
            settings_bytes,
            creator_bytes,
            binding,
            now_ms,
        )?;
        g.commit_prepared(prepared, &self.faults, true)
    }

    async fn get_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Option<SessionDescriptor>> {
        self.lock().kernel.server.get_session(owner, session_id)
    }

    async fn list_sessions(&self, owner: &OwnerScope) -> StoreResult<Vec<SessionDescriptor>> {
        Ok(self.lock().kernel.server.list_sessions(owner))
    }

    async fn list_descendants(
        &self,
        owner: &OwnerScope,
        root_session: &str,
    ) -> StoreResult<Vec<SessionDescriptor>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_descendants(owner, root_session))
    }

    async fn get_operation(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<Option<OperationEntry>> {
        self.lock().kernel.server.get_operation(owner, op_id)
    }

    async fn settle_session_operation(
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
    ) -> StoreResult<CommitOutcome<(SessionDescriptor, OperationEntry)>> {
        if let Some(err) = self.faults.take(FaultPoint::PreSettlement) {
            return Err(err);
        }
        let outcome = {
            let mut g = self.lock();
            let prepared = g.kernel.prepare_settle_session_operation(
                owner,
                op_id,
                expected_op_rev,
                expected_session_rev,
                new_session_state,
                settings,
                phase,
                result,
                error_code,
                settled_commit,
                expected_journal_rev,
                now_ms,
            )?;
            g.commit_prepared(prepared, &self.faults, true)?
        };
        if !outcome.replayed
            && let Some(err) = self.faults.take(FaultPoint::PostSettlementLostAck)
        {
            return Err(err);
        }
        Ok(outcome)
    }

    async fn expire_operation_result(
        &self,
        owner: &OwnerScope,
        op_id: &str,
    ) -> StoreResult<CommitOutcome<OperationEntry>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_expire_operation_result(owner, op_id)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn execute_owner_operation(
        &self,
        binding: RequestBinding,
        receipt: OwnerReceipt,
        phase: OperationPhase,
        error_code: Option<String>,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<OperationEntry>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_execute_owner_operation(binding, receipt, phase, error_code, now_ms)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn transition_session_lifecycle(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        target: SessionStateKind,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<SessionDescriptor>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_transition_session_lifecycle(
            owner,
            session_id,
            expected_rev,
            target,
            now_ms,
        )?;
        g.commit_prepared(prepared, &self.faults, false)
    }
}

#[async_trait]
impl ExecutionPinPort for MemoryAppStorage {
    async fn put_pin(
        &self,
        entry: ExecutionPinEntry,
    ) -> StoreResult<CommitOutcome<ExecutionPinEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_put_pin(entry)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn get_pin(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
        binding: &str,
    ) -> StoreResult<Option<ExecutionPinEntry>> {
        Ok(self.lock().kernel.server.get_pin(owner, kind, binding))
    }
}

#[async_trait]
impl DialogueReplyPort for MemoryAppStorage {
    async fn transition_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: String,
        expected_rev: u64,
        next_state: String,
        body_bytes: &[u8],
    ) -> StoreResult<CommitOutcome<DialogueReplyEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_transition_reply(
            owner,
            session_id,
            agent,
            reply_id,
            expected_rev,
            next_state,
            body_bytes,
        )?;
        g.commit_prepared(prepared, &self.faults, false)
    }
}

#[async_trait]
impl OwnerStorePort for MemoryAppStorage {
    async fn cas_configuration(
        &self,
        owner: &OwnerScope,
        kind: String,
        target: String,
        expected_rev: u64,
        deleted: bool,
        value_bytes: Option<Vec<u8>>,
    ) -> StoreResult<CommitOutcome<ConfigurationEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_cas_configuration(
            owner,
            kind,
            target,
            expected_rev,
            deleted,
            value_bytes,
        )?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn get_configuration(
        &self,
        owner: &OwnerScope,
        kind: &str,
        target: &str,
    ) -> StoreResult<Option<ConfigurationEntry>> {
        Ok(self
            .lock()
            .kernel
            .server
            .get_configuration(owner, kind, target))
    }

    async fn put_teamwork(
        &self,
        entry: TeamworkEntry,
        expected_rev: u64,
    ) -> StoreResult<CommitOutcome<TeamworkEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_put_teamwork(entry, expected_rev)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn get_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
    ) -> StoreResult<Option<TeamworkEntry>> {
        Ok(self.lock().kernel.server.get_teamwork(owner, team_id))
    }

    async fn put_library_object(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>> {
        let mut g = self.lock();
        let prepared =
            g.kernel
                .server
                .prepare_put_library_object(entry, bytes, quota_limit_bytes)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn get_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<Option<LibraryObjectEntry>> {
        Ok(self
            .lock()
            .kernel
            .server
            .get_library_object(owner, object_id))
    }

    async fn delete_library_object(
        &self,
        owner: &OwnerScope,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_delete_library_object(owner, object_id)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn mount_library(
        &self,
        mount: LibraryMountEntry,
    ) -> StoreResult<CommitOutcome<LibraryMountEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_mount_library(mount)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn unmount_library(
        &self,
        owner: &OwnerScope,
        target_kind: MountTargetKind,
        target_id: &str,
        object_id: &str,
    ) -> StoreResult<CommitOutcome<bool>> {
        let mut g = self.lock();
        let prepared =
            g.kernel
                .server
                .prepare_unmount_library(owner, target_kind, target_id, object_id)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn owner_library_bytes(&self, owner: &OwnerScope) -> StoreResult<u64> {
        Ok(self.lock().kernel.server.owner_library_bytes(owner))
    }
}

#[async_trait]
impl ServerExtensionPort for MemoryAppStorage {
    async fn get_or_init_dashboard_since(&self, default_ms: u64) -> StoreResult<u64> {
        let mut g = self.lock();
        if let Some(ms) = g.meta.dashboard_since_ms {
            return Ok(ms);
        }
        g.meta.dashboard_since_ms = Some(default_ms);
        g.kernel
            .apply(AppWalDelta::Server(ServerDelta::DashboardSince(default_ms)));
        Ok(default_ms)
    }

    async fn record_dashboard_events(
        &self,
        owner: &OwnerScope,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<u64> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_record_dashboard_events(owner, rows, cutoff_ms, capacity)?;
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn read_dashboard_events(
        &self,
        owner: &OwnerScope,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<DashboardEventRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .read_dashboard_events(owner, cutoff_ms, limit))
    }

    async fn read_all_dashboard_events(
        &self,
        cutoff_ms: u64,
        limit: usize,
    ) -> StoreResult<Vec<crate::storage::domain::server_rows::AggregateDashboardEventRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .read_all_dashboard_events(cutoff_ms, limit))
    }

    async fn count_sessions_aggregate(
        &self,
    ) -> StoreResult<crate::storage::domain::server_rows::SessionAggregateCounts> {
        Ok(self.lock().kernel.server.count_sessions_aggregate())
    }

    async fn prune_dashboard_events(&self, cutoff_ms: u64) -> StoreResult<u64> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_prune_dashboard_events(cutoff_ms);
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn lookup_relay_key(&self, digest: Digest32) -> StoreResult<Option<RelayKeyRow>> {
        Ok(self.lock().kernel.server.lookup_relay_key(digest))
    }

    async fn list_relay_keys(
        &self,
        owner: &OwnerScope,
        limit: usize,
    ) -> StoreResult<Vec<RelayKeyRow>> {
        self.lock().kernel.server.list_relay_keys(owner, limit)
    }

    async fn create_relay_key(&self, row: RelayKeyRow, max_per_owner: usize) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_create_relay_key(row, max_per_owner)?;
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }

    async fn update_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
        credential_bytes: Vec<u8>,
    ) -> StoreResult<RelayKeyRow> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_update_relay_key(
            owner,
            key_id,
            expected_rev,
            credential_bytes,
        )?;
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn delete_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        expected_rev: u64,
    ) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_delete_relay_key(owner, key_id, expected_rev)?;
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }

    async fn touch_relay_key(
        &self,
        owner: &OwnerScope,
        key_id: &str,
        updater: Box<dyn FnOnce(Vec<u8>) -> Option<Vec<u8>> + Send + 'static>,
    ) -> StoreResult<bool> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_touch_relay_key(owner, key_id, updater);
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn put_client_catalog(&self, row: ClientCatalogRow) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_put_client_catalog(row)?;
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }

    async fn list_client_catalogs(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCatalogRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_client_catalogs(owner, session_id))
    }

    async fn commit_client_batch(
        &self,
        calls: Vec<ClientCallRow>,
        receipts: Vec<InteractionReceiptRow>,
    ) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_commit_client_batch(calls, receipts)?;
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }

    async fn list_client_calls(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<ClientCallRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_client_calls(owner, session_id))
    }

    async fn record_interaction_receipt(&self, row: InteractionReceiptRow) -> StoreResult<bool> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_record_interaction_receipt(row)?;
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn get_interaction_receipt(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: &str,
        decision_id: &str,
    ) -> StoreResult<Option<InteractionReceiptRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .get_interaction_receipt(owner, session_id, kind, decision_id))
    }

    async fn list_interaction_receipts(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        kind: Option<&str>,
    ) -> StoreResult<Vec<InteractionReceiptRow>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_interaction_receipts(owner, session_id, kind))
    }

    async fn session_owner_global(&self, session_id: &str) -> StoreResult<Option<String>> {
        Ok(self.lock().kernel.server.session_owner_global(session_id))
    }

    async fn list_children_page(
        &self,
        owner: &OwnerScope,
        parent_session: &str,
        after_sid: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<String>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_children_page(owner, parent_session, after_sid, limit))
    }

    async fn list_configurations(
        &self,
        owner: &OwnerScope,
        kind: &str,
    ) -> StoreResult<Vec<ConfigurationEntry>> {
        Ok(self.lock().kernel.server.list_configurations(owner, kind))
    }

    async fn list_teamworks(&self, owner: &OwnerScope) -> StoreResult<Vec<TeamworkEntry>> {
        Ok(self.lock().kernel.server.list_teamworks(owner))
    }

    async fn delete_teamwork(
        &self,
        owner: &OwnerScope,
        team_id: &str,
        expected_rev: u64,
    ) -> StoreResult<bool> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_delete_teamwork(owner, team_id, expected_rev)?;
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn read_library_blob(
        &self,
        owner: &OwnerScope,
        id: &str,
    ) -> StoreResult<Option<Vec<u8>>> {
        let domain = ContentDomain::OwnerLibrary {
            owner: owner.owner.clone(),
        };
        domain.validate()?;
        validate_id("library object", id)?;
        let g = self.lock();
        let Some(entry) = g
            .kernel
            .server
            .library_objects
            .get(&format!("{}\0{id}", owner.owner))
        else {
            return Ok(None);
        };
        let Some(digest) = entry.digest else {
            return Ok(None);
        };
        let bytes = g
            .get_content(&domain, digest)
            .ok_or_else(|| StoreError::Corrupt("library content missing".into()))?;
        if bytes.len() as u64 != entry.logical_bytes {
            return Err(StoreError::Corrupt(
                "library content length mismatch".into(),
            ));
        }
        Ok(Some(bytes))
    }

    async fn collect_library_content(
        &self,
        owner: &OwnerScope,
        digest: Digest32,
    ) -> StoreResult<bool> {
        let domain = ContentDomain::OwnerLibrary {
            owner: owner.owner.clone(),
        };
        domain.validate()?;
        let mut g = self.lock();
        if g.kernel
            .server
            .library_objects
            .values()
            .any(|entry| entry.owner == owner.owner && entry.digest == Some(digest))
        {
            return Ok(false);
        }
        let key = (
            domain.owner().to_owned(),
            domain.scope_key().to_owned(),
            digest,
        );
        Ok(g.contents.remove(&key).is_some())
    }

    async fn list_library_objects(
        &self,
        owner: &OwnerScope,
    ) -> StoreResult<Vec<LibraryObjectEntry>> {
        Ok(self.lock().kernel.server.list_library_objects(owner))
    }

    async fn list_library_mounts(&self, owner: &OwnerScope) -> StoreResult<Vec<LibraryMountEntry>> {
        Ok(self.lock().kernel.server.list_library_mounts(owner))
    }

    async fn list_pins_by_kind(
        &self,
        owner: &OwnerScope,
        kind: ExecutionPinKind,
    ) -> StoreResult<Vec<ExecutionPinEntry>> {
        Ok(self.lock().kernel.server.list_pins_by_kind(owner, kind))
    }

    async fn list_session_operations(
        &self,
        owner: &OwnerScope,
        session_id: &str,
    ) -> StoreResult<Vec<OperationEntry>> {
        Ok(self
            .lock()
            .kernel
            .server
            .list_session_operations(owner, session_id))
    }

    async fn upsert_directory_session(
        &self,
        scope: SessionScope,
        agent: Option<String>,
        title: String,
        pending_op: Option<String>,
        archived: bool,
        state: SessionStateKind,
        is_create: bool,
        expected_rev: u64,
        next_rev: u64,
        settings: DirectoryPayload,
        created_ms: u64,
        updated_ms: u64,
    ) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_upsert_directory_session(
            scope,
            agent,
            title,
            pending_op,
            archived,
            state,
            is_create,
            expected_rev,
            next_rev,
            settings,
            created_ms,
            updated_ms,
        )?;
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }

    async fn upsert_directory_operation(
        &self,
        binding: RequestBinding,
        phase: OperationPhase,
        is_create: bool,
        expected_rev: u64,
        next_rev: u64,
        result: Option<DirectoryPayload>,
        error_code: Option<String>,
        created_ms: u64,
        updated_ms: u64,
    ) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_upsert_directory_operation(
            binding,
            phase,
            is_create,
            expected_rev,
            next_rev,
            result,
            error_code,
            created_ms,
            updated_ms,
        )?;
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }

    async fn verify_purge_eligible(
        &self,
        owner: &OwnerScope,
        root: &str,
    ) -> StoreResult<Vec<StreamKey>> {
        Ok(self.lock().kernel.verify_purge_eligible(owner, root)?.1)
    }

    async fn purge_retired_root(&self, owner: &OwnerScope, root: &str) -> StoreResult<()> {
        if let Some(err) = self.faults.take(FaultPoint::DuringPurge) {
            return Err(err);
        }
        let mut g = self.lock();
        let (ids, pending) = g.kernel.verify_purge_eligible(owner, root)?;
        if !pending.is_empty() {
            return Err(StoreError::Pending(
                "project outstanding usage before purge".into(),
            ));
        }
        for sid in &ids {
            g.kernel
                .apply(AppWalDelta::Server(ServerDelta::PurgeSession {
                    owner: owner.owner.clone(),
                    sid: sid.clone(),
                }));
            g.contents
                .retain(|(o, s, _), _| !(o == &owner.owner && s == sid));
        }
        Ok(())
    }

    async fn retire_directory_session(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        expected_rev: u64,
        now_ms: u64,
    ) -> StoreResult<usize> {
        let mut g = self.lock();
        let prepared =
            g.kernel
                .prepare_retire_directory_session(owner, session_id, expected_rev, now_ms)?;
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn get_dialogue_reply(
        &self,
        owner: &OwnerScope,
        session_id: &str,
        agent: &str,
        reply_id: &str,
    ) -> StoreResult<Option<DialogueReplyEntry>> {
        self.lock()
            .kernel
            .server
            .get_dialogue_reply(owner, session_id, agent, reply_id)
    }

    async fn ensure_child_session(&self, scope: SessionScope, now_ms: u64) -> StoreResult<()> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_ensure_child_session(scope, now_ms)?;
        g.commit_prepared(prepared, &self.faults, false).map(|_| ())
    }

    async fn list_retiring_sessions(&self) -> StoreResult<Vec<(String, String)>> {
        Ok(self.lock().kernel.server.list_retiring_sessions())
    }

    async fn create_library_object_with_mounts(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        max_user_entries: u64,
        max_user_bytes: u64,
        session_mount: Option<&str>,
        project_mount: Option<&str>,
    ) -> StoreResult<LibraryObjectEntry> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_create_library_object_with_mounts(
            entry,
            bytes,
            max_user_entries,
            max_user_bytes,
            session_mount,
            project_mount,
        )?;
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn advance_dashboard_through(
        &self,
        key: &StreamKey,
        expected: Option<u64>,
        next_seq: u64,
    ) -> StoreResult<u64> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .prepare_advance_dashboard_through(key, expected, next_seq)?;
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn cas_library_object(
        &self,
        entry: LibraryObjectEntry,
        bytes: Option<&[u8]>,
        quota_limit_bytes: u64,
        expected_revision: &str,
    ) -> StoreResult<CommitOutcome<LibraryObjectEntry>> {
        let mut g = self.lock();
        let prepared = g.kernel.server.prepare_cas_library_object(
            entry,
            bytes,
            quota_limit_bytes,
            expected_revision,
        )?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn execute_owner_mutation_with_op(
        &self,
        binding: RequestBinding,
        mutation: OwnerMutation,
        now_ms: u64,
    ) -> StoreResult<CommitOutcome<OwnerReceipt>> {
        let mut g = self.lock();
        let prepared = g
            .kernel
            .server
            .prepare_execute_owner_mutation_with_op(binding, mutation, now_ms)?;
        g.commit_prepared(prepared, &self.faults, false)
    }

    async fn project_usage_to_dashboard(
        &self,
        key: &StreamKey,
        expected_through: Option<u64>,
        next_through: u64,
        rows: Vec<DashboardEventRow>,
        cutoff_ms: u64,
        capacity: usize,
    ) -> StoreResult<u64> {
        let mut g = self.lock();
        let prepared = g.kernel.prepare_project_usage_to_dashboard(
            key,
            expected_through,
            next_through,
            rows,
            cutoff_ms,
            capacity,
        )?;
        Ok(g.commit_prepared(prepared, &self.faults, false)?.value)
    }

    async fn list_lagging_usage_streams(&self, limit: usize) -> StoreResult<Vec<StreamKey>> {
        Ok(self.lock().kernel.list_lagging_usage_streams(limit))
    }
}

#[async_trait]
impl RecoveryPort for MemoryAppStorage {
    async fn projection_revision(
        &self,
        owner: &OwnerScope,
        sid: &str,
    ) -> StoreResult<Option<ProjectionRevision>> {
        self.lock().kernel.projection_revision(owner, sid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::domain::operations::{OwnerOutcomePayload, TargetKind};
    use std::sync::Arc;
    use tokio::sync::Barrier;

    async fn admit_ready(
        store: &MemoryAppStorage,
        owner: &str,
        sid: &str,
        op_id: &str,
    ) -> (SessionDescriptor, OperationEntry) {
        let scope = SessionScope {
            owner: owner.into(),
            root_session: sid.into(),
            session_id: sid.into(),
            parent_session: None,
            project_id: None,
        };
        let binding = RequestBinding {
            op_id: op_id.into(),
            owner: owner.into(),
            target_kind: TargetKind::Session,
            session_id: Some(sid.into()),
            subject: None,
            method: "session.create".into(),
            input_hash: Digest32::of_bytes(format!("create:{sid}").as_bytes()),
        };
        let adm = store
            .admit_session(
                scope,
                Some("agent".into()),
                "title".into(),
                Some(b"{}".to_vec()),
                None,
                binding,
                1,
            )
            .await
            .expect("admit");
        let oscope = OwnerScope::new(owner).expect("owner");
        store
            .settle_session_operation(
                &oscope,
                op_id,
                adm.value.1.rev,
                adm.value.0.rev,
                SessionStateKind::Ready,
                None,
                OperationPhase::Succeeded,
                Some(b"ok".to_vec().into()),
                None,
                None,
                None,
                2,
            )
            .await
            .expect("settle")
            .value
    }

    #[tokio::test]
    async fn two_phase_failure_leaves_memory_state_unmutated() {
        let store = MemoryAppStorage::new("ns-2pc", 1024);
        let owner = OwnerScope::new("alice").unwrap();
        let scope = SessionScope {
            owner: "alice".into(),
            root_session: "s1".into(),
            session_id: "s1".into(),
            parent_session: None,
            project_id: None,
        };
        let binding = RequestBinding {
            op_id: "op-fail".into(),
            owner: "alice".into(),
            target_kind: TargetKind::Session,
            session_id: Some("s1".into()),
            subject: None,
            method: "session.create".into(),
            input_hash: Digest32::of_bytes(b"in"),
        };
        store.faults().arm(
            FaultPoint::PostStaging,
            StoreError::Unknown("simulated WAL failure".into()),
        );
        let err = store
            .admit_session(
                scope,
                None,
                "t".into(),
                Some(b"{}".to_vec()),
                None,
                binding,
                1,
            )
            .await
            .expect_err("must fail before apply");
        assert!(matches!(err, StoreError::Unknown(_)));
        assert!(store.get_session(&owner, "s1").await.unwrap().is_none());
        assert!(
            store
                .get_operation(&owner, "op-fail")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn directory_segments_are_scoped_and_terminal_replay_is_read_only() {
        let store = MemoryAppStorage::new("ns-segments", 64);
        let owner = OwnerScope::new("alice").expect("owner");
        let (sess, _) = admit_ready(&store, "alice", "s1", "op-1").await;
        let domain = ContentDomain::Session {
            owner: "alice".into(),
            session_id: "s1".into(),
        };
        let segment = b"shared-segment".to_vec();
        let manifest = b"manifest-v1".to_vec();
        let payload = DirectoryPayload {
            manifest: manifest.clone(),
            segments: vec![segment.clone()],
        };
        let res = store
            .settle_session_operation(
                &owner,
                "op-1",
                2,
                sess.rev,
                SessionStateKind::Ready,
                None,
                OperationPhase::Succeeded,
                Some(b"ok".to_vec().into()),
                None,
                None,
                None,
                3,
            )
            .await
            .expect("terminal replay");
        assert!(res.replayed);
        assert!(res.writes.is_zero_business_write());

        let scope = SessionScope {
            owner: "alice".into(),
            root_session: "s2".into(),
            session_id: "s2".into(),
            parent_session: None,
            project_id: None,
        };
        let binding = RequestBinding {
            op_id: "op-2".into(),
            owner: "alice".into(),
            target_kind: TargetKind::Session,
            session_id: Some("s2".into()),
            subject: None,
            method: "session.create".into(),
            input_hash: Digest32::of_bytes(b"s2"),
        };
        let adm = store
            .admit_session(scope, None, "t".into(), None, None, binding, 4)
            .await
            .expect("admit s2");
        let settled = store
            .settle_session_operation(
                &owner,
                "op-2",
                adm.value.1.rev,
                adm.value.0.rev,
                SessionStateKind::Ready,
                Some(payload),
                OperationPhase::Succeeded,
                None,
                None,
                None,
                None,
                5,
            )
            .await
            .expect("settle s2");
        assert!(!settled.replayed);
        let d2 = ContentDomain::Session {
            owner: "alice".into(),
            session_id: "s2".into(),
        };
        assert_eq!(
            store
                .get_bytes(&d2, Digest32::of_bytes(&segment))
                .await
                .unwrap(),
            Some(segment)
        );
        assert!(
            store
                .get_bytes(&domain, Digest32::of_bytes(&manifest))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn replay_idempotency_sequential_and_concurrent_contenders() {
        let store = Arc::new(MemoryAppStorage::new("ns-replay", 1024));
        let owner = OwnerScope::new("alice").expect("owner");
        let binding = RequestBinding {
            op_id: "op-race".into(),
            owner: "alice".into(),
            target_kind: TargetKind::Session,
            session_id: Some("s-race".into()),
            subject: None,
            method: "session.create".into(),
            input_hash: Digest32::of_bytes(b"same"),
        };
        let barrier = Arc::new(Barrier::new(16));
        let mut tasks = Vec::new();
        for _ in 0..16 {
            let s = store.clone();
            let b = barrier.clone();
            let bind = binding.clone();
            tasks.push(tokio::spawn(async move {
                b.wait().await;
                s.admit_session(
                    SessionScope {
                        owner: "alice".into(),
                        root_session: "s-race".into(),
                        session_id: "s-race".into(),
                        parent_session: None,
                        project_id: None,
                    },
                    None,
                    "race".into(),
                    None,
                    None,
                    bind,
                    10,
                )
                .await
                .unwrap()
            }));
        }
        let mut fresh = 0usize;
        let mut replayed = 0usize;
        for t in tasks {
            let out = t.await.unwrap();
            if out.replayed {
                assert!(out.writes.is_zero_business_write());
                replayed += 1;
            } else {
                fresh += 1;
            }
        }
        assert_eq!((fresh, replayed), (1, 15));

        let mut conflict = binding;
        conflict.input_hash = Digest32::of_bytes(b"different");
        let err = store
            .admit_session(
                SessionScope {
                    owner: "alice".into(),
                    root_session: "s-race".into(),
                    session_id: "s-race".into(),
                    parent_session: None,
                    project_id: None,
                },
                None,
                "race".into(),
                None,
                None,
                conflict,
                11,
            )
            .await
            .expect_err("conflict");
        assert!(matches!(err, StoreError::Conflict(_)));
        assert!(store.get_session(&owner, "s-race").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn owner_only_operation_requires_no_fictitious_session_and_replays_cleanly() {
        let store = MemoryAppStorage::new("ns-owner-op", 1024);
        let owner = OwnerScope::new("alice").expect("owner");
        let binding = RequestBinding {
            op_id: "op-cfg".into(),
            owner: "alice".into(),
            target_kind: TargetKind::Configuration,
            session_id: None,
            subject: Some("prefs:main".into()),
            method: "config.set".into(),
            input_hash: Digest32::of_bytes(b"dark"),
        };
        let receipt = OwnerReceipt {
            object_id: "prefs:main".into(),
            committed_rev: 1,
            outcome: "updated".into(),
            payload: OwnerOutcomePayload::None,
        };
        let first = store
            .execute_owner_operation(
                binding.clone(),
                receipt.clone(),
                OperationPhase::Succeeded,
                None,
                100,
            )
            .await
            .unwrap();
        assert!(!first.replayed);
        assert!(store.list_sessions(&owner).await.unwrap().is_empty());
        let second = store
            .execute_owner_operation(binding, receipt, OperationPhase::Succeeded, None, 101)
            .await
            .unwrap();
        assert!(second.replayed);
        assert!(second.writes.is_zero_business_write());
    }

    #[tokio::test]
    async fn fault_injection_lost_ack_resolves_by_identity_and_expiry_fences_result() {
        let store = MemoryAppStorage::new("ns-fault", 1024);
        let owner = OwnerScope::new("alice").unwrap();
        let (sess, _) = admit_ready(&store, "alice", "s1", "op-1").await;
        let payload = b"commit-body".to_vec();
        let node = HistoryNodeEntry {
            owner: "alice".into(),
            session_id: "s1".into(),
            node: Digest32::of_bytes(&payload),
            parent_node: None,
            epoch: 0,
            request_head: None,
            kind: HistoryNodeKind::SessionPatch,
            payload: Digest32::of_bytes(&payload),
            header_bytes: b"{}".to_vec(),
            replay_nodes: 1,
            replay_bytes: payload.len() as u64,
        };
        store.faults().arm(
            FaultPoint::PostJournalCommitLostAck,
            StoreError::Unknown("lost ack".into()),
        );
        let err = store
            .commit_history(HistoryCommit {
                owner: "alice".into(),
                session_id: "s1".into(),
                commit_id: "cid-1".into(),
                op_id: Some("op-1".into()),
                step: 1,
                input_hash: node.node,
                expected_rev: 0,
                expected_selected: None,
                node: node.clone(),
                segments: Vec::new(),
                payload_bytes: payload.clone(),
                action: "commit".into(),
                travel: None,
                redo_update: RedoUpdate::Keep,
            })
            .await
            .expect_err("lost ack");
        assert!(matches!(err, StoreError::Unknown(_)));
        assert!(
            store
                .get_commit_witness(&owner, "s1", "cid-1")
                .await
                .unwrap()
                .is_some()
        );
        let exp = store.expire_operation_result(&owner, "op-1").await.unwrap();
        assert!(exp.value.result_expired);
        assert!(store.get_session(&owner, "s1").await.unwrap().unwrap().rev == sess.rev);
        let err = store
            .settle_session_operation(
                &owner,
                "op-1",
                2,
                sess.rev,
                SessionStateKind::Ready,
                None,
                OperationPhase::Succeeded,
                Some(b"ok".to_vec().into()),
                None,
                None,
                None,
                9,
            )
            .await
            .expect_err("expired");
        assert!(matches!(err, StoreError::ExpiredResult(_)));
    }

    #[tokio::test]
    async fn retiring_fence_tombstone_and_library_quota_invariants() {
        let store = MemoryAppStorage::new("ns-lifecycle", 1024);
        let owner = OwnerScope::new("alice").unwrap();
        let (sess, _) = admit_ready(&store, "alice", "s1", "op-1").await;

        let set = store
            .cas_configuration(
                &owner,
                "k".into(),
                "t".into(),
                0,
                false,
                Some(b"v1".to_vec()),
            )
            .await
            .unwrap();
        assert_eq!(set.value.rev, 1);
        let tomb = store
            .cas_configuration(&owner, "k".into(), "t".into(), 1, true, None)
            .await
            .unwrap();
        assert!(tomb.value.deleted && tomb.value.rev == 2);
        assert!(
            store
                .cas_configuration(
                    &owner,
                    "k".into(),
                    "t".into(),
                    0,
                    false,
                    Some(b"stale".to_vec())
                )
                .await
                .is_err()
        );

        let obj1 = LibraryObjectEntry {
            owner: "alice".into(),
            object_id: "o1".into(),
            revision: "r1".into(),
            digest: None,
            title: "doc".into(),
            media_type: "text/plain".into(),
            logical_bytes: 0,
            metadata_bytes: vec![],
            created_ms: 1,
            updated_ms: 1,
        };
        store
            .put_library_object(obj1, Some(b"123456"), 10)
            .await
            .unwrap();
        let obj2 = LibraryObjectEntry {
            owner: "alice".into(),
            object_id: "o2".into(),
            revision: "r1".into(),
            digest: None,
            title: "too-big".into(),
            media_type: "text/plain".into(),
            logical_bytes: 0,
            metadata_bytes: vec![],
            created_ms: 1,
            updated_ms: 1,
        };
        let err = store
            .put_library_object(obj2, Some(b"123456"), 10)
            .await
            .expect_err("quota");
        assert!(matches!(err, StoreError::ExhaustedBudget(_)));
        assert_eq!(store.owner_library_bytes(&owner).await.unwrap(), 6);

        let retiring = store
            .transition_session_lifecycle(&owner, "s1", sess.rev, SessionStateKind::Retiring, 20)
            .await
            .unwrap();
        assert!(
            store
                .put_bytes(
                    &ContentDomain::Session {
                        owner: "alice".into(),
                        session_id: "s1".into(),
                    },
                    b"blocked",
                )
                .await
                .is_err()
        );
        let retired = store
            .transition_session_lifecycle(
                &owner,
                "s1",
                retiring.value.rev,
                SessionStateKind::Retired,
                21,
            )
            .await
            .unwrap();
        assert!(retired.value.settings.is_none());
        assert!(retired.value.creator.is_none());
    }
}
