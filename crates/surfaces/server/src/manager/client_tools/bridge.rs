//! One bridge per parent session. The short state lock serializes durable
//! transitions and event publication; client-result waiting never holds it.
//! The bounded synchronous observer must not reenter the bridge. Child adapters
//! share this bridge while preserving the invoking ToolContext session identity.
use super::{
    model::*,
    store::{ClientToolWalEntry, Store},
};
#[cfg(test)]
use async_trait::async_trait;
#[cfg(test)]
use microcrab_protocol::ToolDefinition;
#[cfg(test)]
use microcrab_session::runtime::ToolRegistration;
use microcrab_session::{
    Error,
    runtime::{
        execution::{OutputWriter, ToolFailure, ToolOutput},
        tool::ToolContext,
    },
};
use serde_json::Value;
#[cfg(test)]
use std::path::Path;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

mod adapter;
mod catalog;
mod input_admission;
mod settlement;

#[path = "interactions.rs"]
mod interactions;

#[cfg(test)]
#[path = "child_secret_tests.rs"]
mod child_secret_tests;

#[cfg(test)]
#[path = "admission_fault_tests.rs"]
mod admission_fault_tests;

#[cfg(test)]
#[path = "private_pipeline_tests.rs"]
mod private_pipeline_tests;

#[cfg(test)]
#[path = "private_read_tests.rs"]
mod private_read_tests;

#[cfg(test)]
#[path = "private_interaction_tests.rs"]
mod private_interaction_tests;

#[cfg(test)]
#[path = "settlement_tests.rs"]
mod settlement_tests;

pub(super) struct Lease {
    pub(super) socket: String,
    pub(super) client: String,
    pub(super) id: String,
}
pub(super) struct Participant {
    pub(super) client: String,
    pub(super) id: String,
    pub(super) catalog_digest: String,
    pub(super) catalog_epoch: Option<u64>,
}
impl Participant {
    pub(super) fn matches_catalog(&self, catalog: &Catalog) -> bool {
        self.catalog_digest == catalog.digest && self.catalog_epoch == Some(catalog.epoch)
    }
}
pub(super) struct DeferredCompletion {
    pub(super) record: CallRecord,
    pub(super) finished: bool,
}
pub(super) type CallContextKey = (
    String,
    String,
    u64,
    Option<u64>,
    Option<u64>,
    Option<String>,
);

pub(super) struct State {
    pub(super) durable: Durable,
    pub(super) calls_by_id: HashMap<String, usize>,
    pub(super) calls_by_context: HashSet<CallContextKey>,
    pub(super) secret_ops_by_id: HashMap<String, usize>,
    pub(super) lease: Option<Lease>,
    committed_inventory: Option<input_admission::CommittedInventory>,
    pub(super) participants: HashMap<String, Participant>,
    pub(super) waiters: HashMap<String, oneshot::Sender<CallRecord>>,
    pub(super) anchors: HashMap<String, Option<String>>,
    pub(super) contexts: HashMap<String, ToolContext>,
    pub(super) secret_states: HashMap<String, (String, microcrab_session::State)>,
    pub(super) cancellations: HashMap<String, tokio_util::sync::CancellationToken>,
    pub(super) private_arguments: HashMap<String, Value>,
    pub(super) interaction_workers: HashMap<String, tokio::task::JoinHandle<()>>,
    pub(super) redactions:
        HashMap<String, microcrab_session::runtime::execution::InvocationRedaction>,
    pub(super) redaction_streams:
        HashMap<String, microcrab_session::runtime::execution::InvocationRedactionStream>,
    pub(super) buffered: HashMap<String, oneshot::Sender<ToolOutput>>,
    pub(super) writers: HashMap<String, OutputWriter>,
    pub(super) failures: HashMap<String, ToolFailure>,
    pub(super) implicit_buffers: HashSet<String>,
    pub(super) deferred_completions: HashMap<String, DeferredCompletion>,
}
impl State {
    pub(super) fn upsert_call(&mut self, call: CallRecord) {
        self.calls_by_context.insert((
            call.session_id.clone(),
            call.call_id.clone(),
            call.epoch,
            call.turn_id,
            call.round_id,
            call.history_anchor.clone(),
        ));
        if let Some(&idx) = self.calls_by_id.get(&call.invocation_id) {
            self.durable.calls[idx] = call;
        } else {
            let idx = self.durable.calls.len();
            self.calls_by_id.insert(call.invocation_id.clone(), idx);
            self.durable.calls.push(call);
        }
    }
    pub(super) fn upsert_secret_op(&mut self, op: SecretOperation) {
        if let Some(&idx) = self.secret_ops_by_id.get(&op.operation_id) {
            self.durable.secret_operations[idx] = op;
        } else {
            let idx = self.durable.secret_operations.len();
            self.secret_ops_by_id.insert(op.operation_id.clone(), idx);
            self.durable.secret_operations.push(op);
        }
    }
    pub(super) fn invalidate_participant_catalogs(&mut self) {
        for member in self.participants.values_mut() {
            member.catalog_epoch = None;
        }
    }

    pub(super) fn execution_idle(&self) -> bool {
        !self
            .durable
            .calls
            .iter()
            .any(|call| call.status.unsettled())
            && self.writers.is_empty()
            && self.contexts.is_empty()
    }
}
pub(crate) struct ClientTools {
    pub(super) parent_session_id: String,
    pub(super) store: Store,
    pub(super) decisions: super::decisions::DecisionStore,
    pub(super) io_gate: AsyncMutex<()>,
    pub(super) state: Arc<AsyncMutex<State>>,
    #[expect(
        clippy::type_complexity,
        reason = "The bridge shares one optional synchronous event callback behind a short registration lock; preserve the erased Send + Sync observer port"
    )]
    pub(super) observer: Mutex<Option<Arc<dyn Fn(ClientToolEvent) + Send + Sync>>>,
    pub(super) executor_changes: tokio::sync::watch::Sender<Option<(String, String)>>,
    pub(super) last_input_handoff_notice: Mutex<Option<(String, String)>>,
    pub(super) membership_changes: tokio::sync::watch::Sender<u64>,
    pub(super) invocation_changes: tokio::sync::watch::Sender<Option<ClientToolEvent>>,
}
impl ClientTools {
    pub async fn open_with_storage(
        storage: crate::storage::app::AppStorage,
        owner: impl Into<String>,
        parent_session_id: &str,
    ) -> Result<Arc<Self>, Error> {
        let owner = owner.into();
        let (store, mut durable) =
            Store::open_with_storage(storage.clone(), owner.clone(), parent_session_id).await?;
        let decisions =
            super::decisions::DecisionStore::open_with_storage(storage, owner, parent_session_id)
                .await?;
        Self::finish_open(parent_session_id, &store, &mut durable).await?;
        let calls_by_id: HashMap<String, usize> = durable
            .calls
            .iter()
            .enumerate()
            .map(|(i, c)| (c.invocation_id.clone(), i))
            .collect();
        let calls_by_context: HashSet<_> = durable
            .calls
            .iter()
            .map(|c| {
                (
                    c.session_id.clone(),
                    c.call_id.clone(),
                    c.epoch,
                    c.turn_id,
                    c.round_id,
                    c.history_anchor.clone(),
                )
            })
            .collect();
        let secret_ops_by_id: HashMap<String, usize> = durable
            .secret_operations
            .iter()
            .enumerate()
            .map(|(i, o)| (o.operation_id.clone(), i))
            .collect();
        Ok(Arc::new(Self {
            parent_session_id: parent_session_id.into(),
            decisions,
            store,
            io_gate: AsyncMutex::new(()),
            state: Arc::new(AsyncMutex::new(State {
                durable,
                calls_by_id,
                calls_by_context,
                secret_ops_by_id,
                lease: None,
                committed_inventory: None,
                participants: HashMap::new(),
                waiters: HashMap::new(),
                anchors: HashMap::new(),
                contexts: HashMap::new(),
                secret_states: HashMap::new(),
                cancellations: HashMap::new(),
                private_arguments: HashMap::new(),
                interaction_workers: HashMap::new(),
                redactions: HashMap::new(),
                redaction_streams: HashMap::new(),
                buffered: HashMap::new(),
                writers: HashMap::new(),
                failures: HashMap::new(),
                implicit_buffers: HashSet::new(),
                deferred_completions: HashMap::new(),
            })),
            observer: Mutex::new(None),
            executor_changes: tokio::sync::watch::channel(None).0,
            last_input_handoff_notice: Mutex::new(None),
            membership_changes: tokio::sync::watch::channel(0).0,
            invocation_changes: tokio::sync::watch::channel(None).0,
        }))
    }

    #[cfg(test)]
    pub async fn open(data_dir: &Path, parent_session_id: &str) -> Result<Arc<Self>, Error> {
        let storage = Store::open_test_sqlite(data_dir, parent_session_id)?;
        Self::open_with_storage(storage, "owner", parent_session_id).await
    }

    async fn finish_open(
        parent_session_id: &str,
        store: &Store,
        durable: &mut Durable,
    ) -> Result<(), Error> {
        for (index, catalog) in durable.catalogs.iter().enumerate() {
            validate_catalog(&catalog.definitions).map_err(|error| {
                Error::Config(
                    format!("client tool catalogs[{index}] failed validation: {error}").into(),
                )
            })?;
            if catalog.digest != digest(&catalog.definitions)? {
                return Err(Error::Config(
                    format!("client tool catalogs[{index}].digest mismatch").into(),
                ));
            }
        }
        let call_ids: HashSet<String> = durable
            .calls
            .iter()
            .map(|c| c.invocation_id.clone())
            .collect();
        let mut operations = HashSet::new();
        for operation in &durable.secret_operations {
            let id = uuid::Uuid::parse_str(&operation.operation_id)
                .map_err(|_| invalid("invalid retained secret operation identity"))?;
            if id.to_string() != operation.operation_id
                || !operations.insert(&operation.operation_id)
                || !matches!(
                    operation.status.as_str(),
                    "committing" | "completed" | "failed" | "interrupted"
                )
                || !call_ids.contains(&operation.invocation_id)
            {
                return Err(invalid("invalid retained secret operation receipt"));
            }
        }
        let mut changed_calls = Vec::new();
        for call in &mut durable.calls {
            if call.parent_session_id != parent_session_id {
                return Err(invalid("client tool store session mismatch"));
            }
            if call.status.unsettled() {
                finish(
                    call,
                    CallStatus::Interrupted,
                    None,
                    Some("server restarted".into()),
                );
                changed_calls.push(call.clone());
            }
        }
        let mut changed_ops = Vec::new();
        for operation in &mut durable.secret_operations {
            if operation.status == "committing" {
                operation.status = "interrupted".into();
                changed_ops.push(operation.clone());
            }
        }
        if !changed_calls.is_empty() || !changed_ops.is_empty() {
            store
                .commit_entry_async(ClientToolWalEntry::Batch {
                    calls: changed_calls,
                    secret_ops: changed_ops,
                })
                .await?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub(in crate::manager) fn set_decision_fail_writes(&self, fail: bool) {
        self.decisions.set_fail_writes(fail);
    }
    #[cfg(test)]
    pub(super) async fn use_unlinked_receipt_fixture(&self) {
        let mut state = self.state.lock().await;
        for call in &mut state.durable.calls {
            call.execution_id = None;
        }
    }
    pub(in crate::manager) fn has_active_work(&self) -> bool {
        let Ok(state) = self.state.try_lock() else {
            return true;
        };
        state.lease.is_some()
            || !state.execution_idle()
            || !state.participants.is_empty()
            || !state.waiters.is_empty()
            || !state.interaction_workers.is_empty()
            || !state.buffered.is_empty()
            || !state.deferred_completions.is_empty()
            || !state.cancellations.is_empty()
            || !state.private_arguments.is_empty()
            || !state.redactions.is_empty()
            || !state.redaction_streams.is_empty()
    }
    pub(crate) fn record_decision(&self, kind: &str, id: &str, value: &Value) -> Result<(), Error> {
        self.decisions.record(kind, id, value)
    }
    pub(crate) fn decision(&self, kind: &str, id: &str) -> Option<Value> {
        self.decisions.get(kind, id)
    }
    pub(in crate::manager) fn decisions_for_session(
        &self,
        kind: &str,
        session_id: &str,
    ) -> Vec<Value> {
        self.decisions.for_session(kind, session_id)
    }
    /// The callback is synchronous and must not reenter ClientTools. Holding the
    /// lease lock through approval settlement prevents detach/rebind races.
    pub(crate) async fn with_executor<R>(
        &self,
        callback: impl FnOnce(Option<(&str, &str)>) -> R,
    ) -> R {
        let state = self.state.lock().await;
        callback(
            state
                .lease
                .as_ref()
                .map(|lease| (lease.socket.as_str(), lease.id.as_str())),
        )
    }
    /// Manager authenticates the Principal and exact parent Session before binding.
    /// Hold membership through a synchronous decision transition, never an await.
    pub(crate) async fn with_participant<R>(
        &self,
        socket: &str,
        callback: impl FnOnce(bool) -> R,
    ) -> R {
        let state = self.state.lock().await;
        callback(state.participants.contains_key(socket))
    }
    pub(crate) async fn with_interaction_audience<R>(&self, callback: impl FnOnce(bool) -> R) -> R {
        let state = self.state.lock().await;
        callback(!state.participants.is_empty())
    }
    pub(crate) async fn with_execution_idle<R>(&self, callback: impl FnOnce(bool) -> R) -> R {
        let state = self.state.lock().await;
        callback(state.execution_idle())
    }
    pub(crate) fn membership_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.membership_changes.subscribe()
    }
    pub(crate) fn executor_changes(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<(String, String)>> {
        self.executor_changes.subscribe()
    }
    pub(crate) fn invocation_changes(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<ClientToolEvent>> {
        self.invocation_changes.subscribe()
    }
    /// Read authority is selected atomically with the executor lease. This never
    /// prepares, resumes or replays a browser invocation.
    pub(crate) async fn leased_pending_call(
        &self,
        invocation: &str,
        lease_id: &str,
    ) -> Option<CallRecord> {
        let state = self.state.lock().await;
        if !state
            .lease
            .as_ref()
            .is_some_and(|lease| lease.id == lease_id)
            && !state
                .participants
                .values()
                .any(|member| member.id == lease_id)
        {
            return None;
        }
        let call = state
            .durable
            .calls
            .iter()
            .find(|call| call.invocation_id == invocation && call.status.unsettled())?;
        if state
            .contexts
            .get(invocation)
            .is_some_and(|context| context.cancellation.is_cancelled())
        {
            return None;
        }
        Some(call.clone())
    }
    pub fn set_observer(&self, observer: Arc<dyn Fn(ClientToolEvent) + Send + Sync>) {
        *self
            .observer
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(observer);
    }
    pub(super) fn emit(&self, phase: ClientToolPhase, call: CallRecord) {
        self.invocation_changes.send_replace(Some(ClientToolEvent {
            phase,
            call: call.clone(),
        }));
        let observer = self
            .observer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(observer) = observer {
            observer(ClientToolEvent { phase, call });
        }
    }
    pub async fn snapshot(&self) -> BindSnapshot {
        let state = self.state.lock().await;
        snapshot(&state, ClientRole::Observer, None)
    }
    pub async fn calls_page(&self, offset: usize, limit: usize) -> Result<CallPage, Error> {
        let state = self.state.lock().await;
        let total_calls = state.durable.calls.len();
        if offset > total_calls || limit == 0 || limit > 64 {
            return Err(invalid("invalid client tool call page cursor or limit"));
        }
        let mut page = CallPage {
            calls: vec![],
            next_cursor: None,
            total_calls,
        };
        let mut used = 256;
        for call in state.durable.calls.iter().skip(offset).take(limit) {
            let bytes = bounded(call, MAX_PAGE_BYTES)?.len() + 1;
            if used + bytes > MAX_PAGE_BYTES {
                break;
            }
            used += bytes;
            page.calls.push(call.clone());
        }
        let next = offset + page.calls.len();
        if next < total_calls {
            page.next_cursor = Some(next);
        }
        Ok(page)
    }
    /// Supply an immutable Journal identity before admitting calls at this cursor.
    /// Numeric turn/round values alone cannot distinguish history branches.
    pub async fn set_history_anchor(
        &self,
        session_id: &str,
        anchor: Option<String>,
    ) -> Result<(), Error> {
        identifier(session_id)?;
        if anchor.as_ref().is_some_and(|value| value.len() > 256) {
            return Err(invalid("history anchor too long"));
        }
        self.state
            .lock()
            .await
            .anchors
            .insert(session_id.into(), anchor);
        Ok(())
    }
    pub async fn bind(
        &self,
        socket_id: &str,
        request: &BindRequest,
    ) -> Result<BindSnapshot, Error> {
        identifier(socket_id)?;
        identifier(&request.client_id)?;
        let mut state = self.state.lock().await;
        let current = state
            .durable
            .catalogs
            .last()
            .ok_or_else(|| invalid("client tool catalog not registered"))?;
        if request.catalog_digest != current.digest {
            return Err(invalid("client tool catalog digest mismatch"));
        }
        let catalog_epoch = current.epoch;
        if state.participants.len() >= 128 && !state.participants.contains_key(socket_id) {
            return Err(invalid("client participant limit reached"));
        }
        let member = state
            .participants
            .entry(socket_id.into())
            .or_insert_with(|| Participant {
                client: request.client_id.clone(),
                id: uuid::Uuid::new_v4().to_string(),
                catalog_digest: request.catalog_digest.clone(),
                catalog_epoch: Some(catalog_epoch),
            });
        if member.client != request.client_id {
            return Err(invalid("socket is already bound to a different client"));
        }
        // Existing interaction membership survives a catalog transition, but
        // a fresh exact bind is required before the socket can be selected.
        member.catalog_digest.clone_from(&request.catalog_digest);
        member.catalog_epoch = Some(catalog_epoch);
        self.membership_changes
            .send_modify(|revision| *revision = revision.saturating_add(1));
        if let Some(lease) = &state.lease {
            if lease.socket == socket_id && lease.client == request.client_id {
                return Ok(participant_snapshot(
                    &state,
                    socket_id,
                    ClientRole::Executor,
                    Some(lease.id.clone()),
                ));
            }
            return Ok(participant_snapshot(
                &state,
                socket_id,
                ClientRole::Participant,
                None,
            ));
        }
        let lease_id = uuid::Uuid::new_v4().to_string();
        state.lease = Some(Lease {
            socket: socket_id.into(),
            client: request.client_id.clone(),
            id: lease_id.clone(),
        });
        self.executor_changes
            .send_replace(Some((socket_id.to_owned(), lease_id.clone())));
        Ok(participant_snapshot(
            &state,
            socket_id,
            ClientRole::Executor,
            Some(lease_id),
        ))
    }
    /// Explicit detach validates the exact generation; a stale same-socket
    /// message must never revoke a more recently acquired executor lease.
    pub async fn unbind(&self, socket_id: &str, lease_id: &str) -> Result<bool, Error> {
        self.release(socket_id, Some(lease_id)).await
    }
    /// Socket teardown owns its socket identity and therefore needs no wire
    /// lease token. Other sockets and observer teardown cannot revoke a lease.
    pub async fn detach(&self, socket_id: &str) -> Result<(), Error> {
        self.release(socket_id, None).await?;
        Ok(())
    }
    async fn release(&self, socket_id: &str, lease_id: Option<&str>) -> Result<bool, Error> {
        let _io = self.io_gate.lock().await;
        let indices: Vec<usize> = {
            let mut state = self.state.lock().await;
            if !state.lease.as_ref().is_some_and(|lease| {
                lease.socket == socket_id && lease_id.is_none_or(|id| id == lease.id)
            }) {
                if lease_id.is_none() {
                    state.participants.remove(socket_id);
                    self.membership_changes
                        .send_modify(|revision| *revision = revision.saturating_add(1));
                }
                return Ok(false);
            }
            state
                .durable
                .calls
                .iter()
                .enumerate()
                .filter(|(_, call)| {
                    call.status.unsettled()
                        && (!call.reclaimable
                            || (state.writers.contains_key(&call.invocation_id)
                                && !state.implicit_buffers.contains(&call.invocation_id)))
                })
                .map(|(index, _)| index)
                .collect()
        };
        self.finish_many(
            &indices,
            CallStatus::Interrupted,
            "client tool executor disconnected",
        )
        .await?;
        let mut state = self.state.lock().await;
        state.lease = None;
        state.participants.remove(socket_id);
        self.membership_changes
            .send_modify(|revision| *revision = revision.saturating_add(1));
        self.executor_changes.send_replace(None);
        Ok(true)
    }
}

use adapter::{participant_snapshot, snapshot};
use catalog::digest;
use settlement::finish;
