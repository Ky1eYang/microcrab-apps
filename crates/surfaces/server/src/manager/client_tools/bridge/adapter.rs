//! Session Tool adapter, execution waiter controller, and bind snapshots.
use super::{
    super::{model::*, store::ClientToolWalEntry},
    ClientTools, State,
};
use async_trait::async_trait;
use microcrab_permission::Permission;
use microcrab_protocol::ToolDefinition;
use microcrab_session::{
    Error,
    runtime::{
        execution::{ExecutionController, OutputOptions, ToolFailure, ToolFailureKind, ToolOutput},
        tool::{Tool, ToolContext},
    },
};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::oneshot;

impl ClientTools {
    pub(super) async fn execute(
        self: &Arc<Self>,
        entry: &ClientToolDefinition,
        catalog_digest: &str,
        arguments: Value,
        context: ToolContext,
    ) -> Result<ToolOutput, Error> {
        bounded(&arguments, MAX_JSON_BYTES)?;
        identifier(&context.session_id)?;
        if context.call_id.is_empty() || context.call_id.len() > 1024 {
            return Err(invalid("invalid client tool call identity"));
        }
        if context.cancellation.is_cancelled() {
            return Err(invalid("client tool invocation cancelled"));
        }
        let created_at_ms = now_ms();
        let blocking_mode = entry.interaction_mode(&arguments)?;
        if entry
            .interaction
            .as_ref()
            .is_some_and(|interaction| interaction.secret_writes.is_some())
            && blocking_mode != Some(InteractionMode::Blocking)
        {
            return Err(invalid("private write interaction must be blocking"));
        }

        let timeout_ms = entry
            .interaction
            .as_ref()
            .map(|interaction| {
                interaction
                    .wait_timeout_ms
                    .min(context.interaction_timeout_ms)
            })
            .unwrap_or(0);
        let deadline = if blocking_mode == Some(InteractionMode::Blocking) {
            Some(
                tokio::time::Instant::now()
                    .checked_add(std::time::Duration::from_millis(timeout_ms))
                    .ok_or_else(|| invalid("client interaction deadline is out of range"))?,
            )
        } else {
            None
        };
        let invocation_id = uuid::Uuid::new_v4().to_string();
        let _io = self.io_gate.lock().await;
        let record = {
            let state = self.state.lock().await;
            let requires_connected_client =
                entry.interaction.is_none() || (!entry.reclaimable && state.participants.is_empty());
            if state.lease.is_none() && requires_connected_client {
                return Err(invalid("client tool executor unavailable"));
            }
            if state
                .durable
                .catalogs
                .iter()
                .all(|catalog| catalog.digest != catalog_digest)
            {
                return Err(invalid("client tool adapter belongs to an old catalog"));
            }
            let epoch = context.state.snapshot().epoch_id;
            // A duplicate runtime invocation is an error, not permission to repeat
            // a possibly effectful browser operation. Epoch and history distinguish
            // legitimate identical model call IDs on another branch.
            let anchor = state.anchors.get(&context.session_id).cloned().flatten();
            let ctx_key = (
                context.session_id.clone(),
                context.call_id.clone(),
                epoch,
                context.turn_id,
                context.round_id,
                anchor.clone(),
            );
            if state.calls_by_context.contains(&ctx_key) {
                return Err(invalid("duplicate client tool invocation"));
            }
            let recorded_arguments = context
                .recorded_arguments()
                .map_err(|error| Error::Denied(error.public_reason().into()))?
                .clone();
            CallRecord {
                invocation_id: invocation_id.clone(),
                parent_session_id: self.parent_session_id.clone(),
                session_id: context.session_id.clone(),
                call_id: context.call_id.clone(),
                execution_id: context.execution_id.map(|id| id.0),
                tool: entry.definition.name.clone(),
                arguments: recorded_arguments,
                epoch,
                turn_id: context.turn_id,
                round_id: context.round_id,
                history_anchor: anchor,
                catalog_digest: catalog_digest.into(),
                created_at_ms,
                deadline_ms: if deadline.is_some() {
                    created_at_ms.saturating_add(timeout_ms)
                } else {
                    0
                },
                settled_at_ms: None,
                status: CallStatus::Pending,
                result: None,
                error: None,
                failure: None,
                reclaimable: entry.reclaimable,
                interaction: entry.interaction.is_some(),
                responder_socket: None,
                blocking_mode,
                prepared: false,
                timeout_result: None,
                timeout_applied: false,
            }
        };
        self.store
            .commit_entry_async(ClientToolWalEntry::Calls(vec![record.clone()]))
            .await?;
        let mut state = self.state.lock().await;
        state.upsert_call(record.clone());
        state
            .cancellations
            .insert(invocation_id.clone(), context.cancellation.clone());
        state
            .private_arguments
            .insert(invocation_id.clone(), arguments);
        state
            .redaction_streams
            .insert(invocation_id.clone(), context.redaction_handle().stream());
        state
            .redactions
            .insert(invocation_id.clone(), context.redaction_handle());
        let (sender, receiver) = oneshot::channel();
        state.waiters.insert(invocation_id.clone(), sender);
        let (buffered_sender, mut buffered_receiver) = oneshot::channel();
        state
            .buffered
            .insert(invocation_id.clone(), buffered_sender);
        state
            .contexts
            .insert(invocation_id.clone(), context.clone());
        let mut guard = PendingGuard {
            bridge: self.clone(),
            invocation_id: invocation_id.clone(),
            armed: true,
        };
        // Deferred interaction is an adapter-owned producer. The Runtime never
        // chooses its observation window or interprets its business timeout.
        if blocking_mode == Some(InteractionMode::Deferred) && context.execution_id.is_some() {
            let (writer, output) = context.open_output(
                OutputOptions::default(),
                Arc::new(ClientController {
                    bridge: self.clone(),
                    invocation_id: invocation_id.clone(),
                }),
            )?;
            state.writers.insert(invocation_id.clone(), writer);
            state.implicit_buffers.insert(invocation_id.clone());
            state.contexts.remove(&invocation_id);
            state.waiters.remove(&invocation_id);
            state.buffered.remove(&invocation_id);
            guard.armed = false;
            self.emit(ClientToolPhase::Requested, record);
            return Ok(ToolOutput::Buffered(output));
        }
        self.emit(ClientToolPhase::Requested, record);
        drop(state);
        drop(_io);
        let mut receiver = receiver;
        let mut wait_deadline = deadline;
        let outcome = loop {
            let budget = async {
                match wait_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                // A producer can finish in the same scheduling slice as its
                // initial handoff. Adopt its retained bytes before final wakeups.
                biased;
                response = &mut buffered_receiver => {
                    let output = response.map_err(|_| invalid("client producer handoff closed"))?;
                    self.state.lock().await.waiters.remove(&invocation_id);
                    guard.armed = false;
                    return Ok(output);
                }
                response = &mut receiver => break response.map_err(|_| invalid("client tool waiter closed")),
                _ = context.cancellation.cancelled() => {
                    {
                        let state = self.state.lock().await;
                        if let Some(call) = state.durable.calls.iter().find(|call| call.invocation_id == invocation_id) {
                            self.emit(ClientToolPhase::CancelRequested, call.clone());
                        }
                    }
                    // A socket request cannot prove that an in-flight remote
                    // effect stopped. End ownership honestly without replay.
                    self.settle_one(&invocation_id, CallStatus::Interrupted, "Cancellation requested; external effects may be unknown").await?;
                    break receiver.await.map_err(|_| invalid("client tool waiter closed"));
                }
                _ = budget => {
                    wait_deadline = None;
                    if self.interaction_expired(&invocation_id).await?
                        && let Some(progress) = context.execution_progress.as_ref()
                    {
                        progress.mark_paused_waiting();
                    }
                }
            }
        };
        guard.armed = false;
        let settled = outcome?;
        self.state.lock().await.buffered.remove(&invocation_id);
        match settled.status {
            CallStatus::Interrupted => Err(Error::ExecutionInterrupted),
            CallStatus::Completed => match settled.result {
                Some(Value::String(text)) => Ok(ToolOutput::text(text)),
                Some(value) => serde_json::to_string(&value)
                    .map(ToolOutput::text)
                    .map_err(|_| invalid("invalid client tool result")),
                None => Err(invalid("client tool result missing")),
            },
            _ => {
                let failure = settled
                    .failure
                    .clone()
                    .or(self.state.lock().await.failures.remove(&invocation_id))
                    .unwrap_or_else(|| ToolFailure {
                        kind: if settled.status == CallStatus::Cancelled {
                            ToolFailureKind::Cancelled
                        } else {
                            ToolFailureKind::Failed
                        },
                        code: "external_failed".into(),
                        message: settled
                            .error
                            .unwrap_or_else(|| "Client tool invocation interrupted".into()),
                        retryable: false,
                    });
                Ok(ToolOutput::failed(
                    settled
                        .result
                        .and_then(|value| value.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    failure,
                ))
            }
        }
    }
}

pub(super) struct Adapter {
    pub(super) entry: ClientToolDefinition,
    pub(super) catalog_digest: String,
    pub(super) bridge: Arc<ClientTools>,
}
#[async_trait]
impl Tool for Adapter {
    fn definition(&self) -> ToolDefinition {
        self.entry.definition.clone()
    }
    fn secret_delivery(&self) -> microcrab_session::runtime::tool::SecretDelivery {
        if self.entry.interaction.is_some() {
            microcrab_session::runtime::tool::SecretDelivery::ForwardPlaceholders
        } else {
            microcrab_session::runtime::tool::SecretDelivery::Resolve
        }
    }
    fn permission_defaults(&self) -> Vec<Permission> {
        self.entry.permissions.clone()
    }
    async fn execute(&self, arguments: Value, context: ToolContext) -> Result<ToolOutput, Error> {
        self.bridge
            .execute(&self.entry, &self.catalog_digest, arguments, context)
            .await
    }
}
/// Dropping an invocation before explicit producer handoff settles its durable
/// waiter. Returning Buffered transfers that lifetime to its controller instead.
struct PendingGuard {
    pub(super) bridge: Arc<ClientTools>,
    invocation_id: String,
    armed: bool,
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let bridge = self.bridge.clone();
        let invocation_id = self.invocation_id.clone();
        let status = CallStatus::Interrupted;
        let reason = "External invocation future dropped; effects may be unknown";
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Err(error) = bridge.settle_one(&invocation_id, status, reason).await {
                    tracing::error!(error_code = %super::super::super::safe(error).code, "Could not persist client tool cancellation");
                }
            });
        }
    }
}
pub(super) fn participant_snapshot(
    state: &State,
    socket: &str,
    role: ClientRole,
    lease: Option<String>,
) -> BindSnapshot {
    let mut result = snapshot(state, role, lease);
    result.participation_id = state
        .participants
        .get(socket)
        .map(|member| member.id.clone());
    result
}
pub(super) fn snapshot(state: &State, role: ClientRole, lease_id: Option<String>) -> BindSnapshot {
    let catalog = state.durable.catalogs.last();
    let mut snapshot = BindSnapshot {
        role,
        can_interact: matches!(role, ClientRole::Executor | ClientRole::Participant),
        participation_id: None,
        lease_id,
        catalog_digest: catalog
            .map(|catalog| catalog.digest.clone())
            .unwrap_or_default(),
        definitions: catalog
            .map(|catalog| catalog.definitions.clone())
            .unwrap_or_default(),
        pending: vec![],
        calls: vec![],
        calls_truncated: false,
        pending_truncated: false,
        next_cursor: None,
        total_calls: state.durable.calls.len(),
    };
    // Reserve room for changing false->true flags and the page cursor. Catalogs
    // are validated at admission; serialization failure conservatively omits calls.
    let mut used = serde_json::to_vec(&snapshot)
        .map(|bytes| bytes.len() + 64)
        .unwrap_or(MAX_SNAPSHOT_BYTES);
    for call in state
        .durable
        .calls
        .iter()
        .filter(|call| call.status.unsettled())
    {
        let size = serde_json::to_vec(call)
            .map(|bytes| bytes.len() + 1)
            .unwrap_or(MAX_SNAPSHOT_BYTES);
        if used + size <= MAX_SNAPSHOT_BYTES {
            used += size;
            snapshot.pending.push(call.clone());
        } else {
            snapshot.pending_truncated = true;
        }
    }
    // Prefer recent history for the common UI; full reconstruction uses pages.
    for call in state.durable.calls.iter().rev() {
        let size = serde_json::to_vec(call)
            .map(|bytes| bytes.len() + 1)
            .unwrap_or(MAX_SNAPSHOT_BYTES);
        if used + size <= MAX_SNAPSHOT_BYTES {
            used += size;
            snapshot.calls.push(call.clone());
        } else {
            snapshot.calls_truncated = true;
        }
    }
    snapshot.calls.reverse();
    if snapshot.calls_truncated || snapshot.pending_truncated {
        snapshot.next_cursor = Some(0);
    }
    snapshot
}

pub(super) struct ClientController {
    pub(super) bridge: Arc<ClientTools>,
    pub(super) invocation_id: String,
}
#[async_trait]
impl ExecutionController for ClientController {
    async fn cancel(&self, _: tokio_util::sync::CancellationToken) -> Result<(), Error> {
        let _io = self.bridge.io_gate.lock().await;
        let state = self.bridge.state.lock().await;
        if state.implicit_buffers.contains(&self.invocation_id) {
            if let Some(&index) = state
                .calls_by_id
                .get(&self.invocation_id)
                .filter(|&&i| state.durable.calls[i].status.unsettled())
            {
                drop(state);
                self.bridge
                    .commit_finish(
                        index,
                        None,
                        CallStatus::Cancelled,
                        None,
                        Some("Waiting interaction cancelled".into()),
                        false,
                    )
                    .await?;
            }
            return Ok(());
        }
        let call = state
            .calls_by_id
            .get(&self.invocation_id)
            .map(|&i| &state.durable.calls[i])
            .ok_or_else(|| invalid("unknown external producer"))?;
        if call.status.unsettled() {
            self.bridge
                .emit(ClientToolPhase::CancelRequested, call.clone());
        }
        Ok(())
    }
    async fn release(&self, _: tokio_util::sync::CancellationToken) -> Result<(), Error> {
        self.bridge
            .settle_one(
                &self.invocation_id,
                CallStatus::Interrupted,
                "External producer released",
            )
            .await
    }
}
